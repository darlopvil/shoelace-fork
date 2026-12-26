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

    /// Retrieve post ID from shortcode
    async fn fetch_post_id(&self, code: &str) -> Result<String, SpoolsError> {
        let fetch = self
            .client
            .get(format!("https://www.threads.net/post/{}", code))
            .header("Sec-Fetch-Node", "navigate")
            .send()
            .await
            .map_err(SpoolsError::from_request)?;

        match fetch.error_for_status() {
            Ok(fetch) => {
                let resp = fetch.text().await.map_err(SpoolsError::from_body)?;

                // Finds the ID, located in a meta tag containing JSON data
                let id_location = resp.find("post_id");

                if id_location.is_none() {
                    return Err(SpoolsError::NotFound(Types::Post));
                }

                // Prepare values to select the ID
                let mut cur = id_location.unwrap() + 10;
                let mut curchar = resp.as_bytes()[cur] as char;
                let mut id = String::new();

                while curchar != '\"' {
                    id.push(curchar);
                    cur += 1;
                    curchar = resp.as_bytes()[cur] as char;
                }

                return Ok(id);
            }
            Err(err) if err.status() == Some(StatusCode::TOO_MANY_REQUESTS) => {
                return Err(SpoolsError::RateLimited);
            }
            Err(err) => {
                return Err(SpoolsError::ResponseError(
                    err.status()
                        .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
                        .to_string(),
                ));
            }
        }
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
        // Since there's no endpoint for getting full IDs out of short ones, fetch it from post URL
        let inner_code = code.to_owned();
        let cloned = self.clone();
        let id = cloned.fetch_post_id(inner_code.as_str()).await?;

        // Now we can fetch the actual post
        let variables = format!("\"postID\":\"{}\"", &id);
        let resp = cloned.query(&variables, "9021231181224706").await?;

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
                    id,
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
            return Err(SpoolsError::deserialize_error(resp));
        }

        Ok(post)
    }
}
