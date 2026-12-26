use std::{iter::repeat_with, time::Duration};

use crate::{
    error::{SpoolsError, Types},
    post::{Post, Subpost},
    raw::{self, RawUser},
    user::User,
};
use reqwest::{header, Client, StatusCode};
use serde_json::Value;
use tracing::warn;

/// Longest wait for a request. Opening a profile takes three in a row, so it can wait for 30 seconds
/// at most.
const TIMEOUT: Duration = Duration::from_secs(10);

/// Threads pseudo-client
///
/// All requests to the Threads API are done through [`Threads`] methods, which run the requests
/// through a [`reqwest::Client`] prefilled with the correct headers and keys Threads wants us to
/// comply with.
///
/// It keeps its connections open, so it's better to create one and share it.
#[derive(Debug, Clone)]
pub struct Threads {
    client: Client,
}

impl Threads {
    /// Create a new [`Threads`].
    pub fn new() -> Result<Threads, SpoolsError> {
        let mut headers = header::HeaderMap::new();
        headers.insert(
            "Sec-Fetch-Site",
            header::HeaderValue::from_static("same-origin"),
        );
        headers.insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("x-www-form-urlencoded"),
        );

        Ok(Threads {
            client: Client::builder()
                .default_headers(headers)
                .user_agent(
                    "Mozilla/5.0 (X11; Linux x86_64; rv:125.0) Gecko/20100101 Firefox/125.0",
                )
                .connect_timeout(Duration::from_secs(5))
                .timeout(TIMEOUT)
                // Finds out that a connection is dead while a request waits, so that the next one
                // opens another instead of waiting for the same
                .http2_keep_alive_interval(Duration::from_secs(5))
                .http2_keep_alive_timeout(TIMEOUT)
                .build()
                .map_err(|_| SpoolsError::ClientError)?,
        })
    }

    /// Send a GraphQL query to Threads and return a JSON document
    async fn query(&self, variables: &str, doc_id: &str) -> Result<Value, SpoolsError> {
        // Meta uses 11 characters, though 12 also works
        let lsd: String = repeat_with(fastrand::alphanumeric).take(11).collect();

        let params = [
            ("lsd", lsd.as_str()),
            (
                "variables",
                &format!(
                    "{{{},
\"__relay_internal__pv__BarcelonaIsLoggedInrelayprovider\":false,
\"__relay_internal__pv__BarcelonaShouldShowFediverseM1Featuresrelayprovider\":false,
\"__relay_internal__pv__BarcelonaIsInlineReelsEnabledrelayprovider\":true,
\"__relay_internal__pv__BarcelonaUseCometVideoPlaybackEnginerelayprovider\":false,
\"__relay_internal__pv__BarcelonaOptionalCookiesEnabledrelayprovider\":true,
\"__relay_internal__pv__BarcelonaShouldShowFediverseM075Featuresrelayprovider\":false,
\"__relay_internal__pv__BarcelonaIsThreadContextHeaderEnabledrelayprovider\":false,
\"__relay_internal__pv__BarcelonaIsSableEnabledrelayprovider\":false,
\"__relay_internal__pv__BarcelonaShowReshareCountrelayprovider\":false,
\"__relay_internal__pv__BarcelonaIsThreadContextHeaderEnabledrelayprovider\":false,
\"__relay_internal__pv__BarcelonaIsLinkVerificationEnabledrelayprovider\":false,
            }}",
                    variables
                ),
            ),
            ("doc_id", doc_id),
        ];

        let resp = self
            .client
            .post("https://www.threads.net/api/graphql")
            .form(&params)
            .header("X-FB-LSD", lsd)
            .send()
            .await
            .map_err(SpoolsError::from_request)?;

        if resp.status() == StatusCode::TOO_MANY_REQUESTS {
            return Err(SpoolsError::RateLimited);
        }

        let deser = resp.json::<Value>().await.map_err(SpoolsError::from_body)?;

        Ok(deser)
    }

    /// Fetch user information
    pub async fn fetch_user(&self, tag: &str) -> Result<User, SpoolsError> {
        // Threads only finds usernames in lowercase
        let tag = tag.to_lowercase();

        // Executes request to get user info from the username
        let variables = format!("\"username\":\"{}\"", tag);
        let cloned = self.clone();

        let resp = cloned.query(&variables, "7394812507255098").await?;

        // Gets tree location for value
        let parent = resp
            .pointer("/data/xdt_user_by_username")
            .unwrap_or(&Value::Null);

        if let Value::Null = parent {
            let error = SpoolsError::deserialize_error(resp);

            return Err(if matches!(error, SpoolsError::InvalidResponse) {
                SpoolsError::NotFound(Types::User)
            } else {
                error
            });
        }

        let mut user: RawUser =
            serde_json::from_value(parent.clone()).map_err(|_| SpoolsError::InvalidResponse)?;
        let id_var = format!("\"userID\":\"{}\"", user.id);

        // Executes request to get user's bio links. The profile is still useful without them
        let links = match cloned.query(&id_var, "25253062544340717").await {
            Ok(resp) => raw::links(resp.pointer("/data/user/bio_links").unwrap_or(&Value::Null)),
            Err(err) => {
                warn!("Skipped the links of a profile: {err}");
                vec![]
            }
        };

        // Executes a request to get the user's posts
        let resp = cloned.query(&id_var, "7357407954367176").await?;
        let edges = resp
            .pointer("/data/mediaData/edges")
            .unwrap_or(&Value::Null);

        // Otherwise the profile would look like it has no posts
        if edges.is_null() && resp["errors"].is_array() {
            return Err(SpoolsError::deserialize_error(resp));
        }

        Ok(User {
            id: user.id.parse().map_err(|_| SpoolsError::InvalidResponse)?,
            pfp: user.pfp(),
            name: user.full_name,
            bio: user.biography,
            links,
            verified: user.is_verified,
            followers: user.follower_count,
            posts: raw::posts(edges).into_iter().map(|post| post.0).collect(),
        })
    }

    /// Fetch post information
    pub async fn fetch_post(&self, code: &str) -> Result<Post, SpoolsError> {
        let id = post_id(code).ok_or(SpoolsError::NotFound(Types::Post))?;

        let variables = format!("\"postID\":\"{}\"", id);
        let resp = self.query(&variables, "9021231181224706").await?;

        let check = resp.pointer("/data/data/edges");
        let post: Post;

        if let Some(edges @ Value::Array(_)) = check {
            let subposts = raw::posts(edges);

            if let Some(out) = subposts.iter().find(|post| post.0.code == code) {
                let slices: Vec<_> = subposts
                    .split(|out| out.0.code == code)
                    .collect::<Vec<&[(Subpost, String)]>>();

                let parents = match slices.first() {
                    Some(val) => val.iter().map(|post| post.clone().0).collect(),
                    None => vec![],
                };

                let replies = match slices.iter().last() {
                    Some(val) => val
                        .iter()
                        .filter(|val| val.1 == out.0.author.username)
                        .map(|post| post.clone().0)
                        .collect(),
                    None => vec![],
                };

                post = Post {
                    id: id.to_string(),
                    author: out.0.author.to_owned(),
                    date: out.0.date,
                    body: out.0.body.to_owned(),
                    media: out.0.media.to_owned(),
                    likes: out.0.likes.to_owned(),
                    parents,
                    replies,
                }
            } else {
                return Err(SpoolsError::NotFound(Types::Post));
            }
        } else {
            let error = SpoolsError::deserialize_error(resp);

            // Threads answers without a reason when there's no post with that ID
            return Err(if matches!(error, SpoolsError::InvalidResponse) {
                SpoolsError::NotFound(Types::Post)
            } else {
                error
            });
        }

        Ok(post)
    }
}

/// Finds the ID of a post, which is what its shortcode says in base 64
///
/// IDs grow with time, and those from 2016 to 2081 take 11 characters. Threads has no older posts,
/// so anything else can't be one.
fn post_id(code: &str) -> Option<u64> {
    const ALPHABET: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

    if code.len() != 11 || code.starts_with('A') {
        return None;
    }

    code.chars().try_fold(0u64, |id, char| {
        id.checked_mul(64)?.checked_add(ALPHABET.find(char)? as u64)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_shortcodes() {
        assert_eq!(post_id("DZaExc0ESvs"), Some(3916463816330783724));
        assert_eq!(post_id("C2QBoRaRmR1"), Some(3283131293873103989));
        assert_eq!(post_id("P__________"), Some(u64::MAX));

        for code in [
            "",
            "foo",
            "DZaExc0ESv",
            "DZaExc0ESvsA",
            "DZaExc0ESv.",
            "DZaExc0ESv\"",
            "DZaExc0ESñ",
            "favicon.ico",
            "AAAAAAAAAAA",
            // Over 64 bits
            "QAAAAAAAAAA",
        ] {
            assert_eq!(post_id(code), None, "{code}");
        }
    }
}
