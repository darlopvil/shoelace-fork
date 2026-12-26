use std::{iter::repeat_with, time::Duration};

use crate::{
    error::{SpoolsError, Types},
    post::{Post, Subpost},
    raw::{self, RawUser},
    user::User,
};
use reqwest::{header, Client, StatusCode, Url};
use serde::Deserialize;
use serde_json::{Map, Value};
use tracing::warn;

/// Longest wait for a request. Opening a profile takes three in a row, so it can wait for 30 seconds
/// at most.
const TIMEOUT: Duration = Duration::from_secs(10);

/// What the site of Threads says about itself in every query
const SETTINGS: [(&str, bool); 10] = [
    ("IsLoggedIn", false),
    ("ShouldShowFediverseM1Features", false),
    ("IsInlineReelsEnabled", true),
    ("UseCometVideoPlaybackEngine", false),
    ("OptionalCookiesEnabled", true),
    ("ShouldShowFediverseM075Features", false),
    ("IsThreadContextHeaderEnabled", false),
    ("IsSableEnabled", false),
    ("ShowReshareCount", false),
    ("IsLinkVerificationEnabled", false),
];

/// Where to find Threads, and the ID of each query that its site sends (`doc_id`)
///
/// Meta changes these IDs from time to time. The old ones usually keep working for years.
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct Options {
    pub url: String,
    /// Profile of a user, from its username
    pub user: String,
    /// Links in the profile of a user, from its ID
    pub links: String,
    /// Posts of a user, from its ID
    pub posts: String,
    /// A post, along with the ones around it, from its ID
    pub thread: String,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            url: String::from("https://www.threads.com"),
            user: String::from("7394812507255098"),
            links: String::from("25253062544340717"),
            posts: String::from("7357407954367176"),
            thread: String::from("9021231181224706"),
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Query {
    User,
    Links,
    Posts,
    Thread,
}

impl Query {
    /// Name of the query in [`Options`], its ID, and the variable it takes
    fn details(self, options: &Options) -> (&'static str, &str, &'static str) {
        match self {
            Query::User => ("user", &options.user, "username"),
            Query::Links => ("links", &options.links, "userID"),
            Query::Posts => ("posts", &options.posts, "userID"),
            Query::Thread => ("thread", &options.thread, "postID"),
        }
    }
}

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
    options: Options,
}

impl Threads {
    /// Create a new [`Threads`].
    pub fn new() -> Result<Threads, SpoolsError> {
        Self::with_options(Options::default())
    }

    /// Create a new [`Threads`] that sends other queries, or sends them to another address
    pub fn with_options(mut options: Options) -> Result<Threads, SpoolsError> {
        if Url::parse(&options.url).is_err() {
            return Err(SpoolsError::InvalidOption("url"));
        }
        options
            .url
            .truncate(options.url.trim_end_matches('/').len());

        for query in [Query::User, Query::Links, Query::Posts, Query::Thread] {
            let (name, doc_id, _) = query.details(&options);
            if doc_id.is_empty() || !doc_id.bytes().all(|c| c.is_ascii_digit()) {
                return Err(SpoolsError::InvalidOption(name));
            }
        }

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
            options,
        })
    }

    /// Send a GraphQL query to Threads and return a JSON document
    async fn query(&self, query: Query, value: &str) -> Result<Value, SpoolsError> {
        let (name, doc_id, key) = query.details(&self.options);

        // Meta uses 11 characters, though 12 also works
        let lsd: String = repeat_with(fastrand::alphanumeric).take(11).collect();

        let mut variables: Map<String, Value> = SETTINGS
            .iter()
            .map(|(name, enabled)| {
                (
                    format!("__relay_internal__pv__Barcelona{name}relayprovider"),
                    Value::Bool(*enabled),
                )
            })
            .collect();
        variables.insert(key.to_string(), Value::from(value));

        let params = [
            ("lsd", lsd.as_str()),
            ("variables", &Value::Object(variables).to_string()),
            ("doc_id", doc_id),
        ];

        let resp = self
            .client
            .post(format!("{}/api/graphql", self.options.url))
            .form(&params)
            .header("X-FB-LSD", lsd)
            .send()
            .await
            .map_err(SpoolsError::from_request)?;

        if resp.status() == StatusCode::TOO_MANY_REQUESTS {
            return Err(SpoolsError::RateLimited);
        }

        let status = resp.status();
        let deser = resp.json::<Value>().await.map_err(|error| {
            let error = SpoolsError::from_body(error);
            if matches!(error, SpoolsError::InvalidResponse) {
                warn!("The \"{name}\" query ({doc_id}) got no JSON, but a {status}");
            }
            error
        })?;

        // Missing posts fail too, but there's nothing wrong with those
        if deser["data"].is_null() && !is_missing(&deser) {
            let error = SpoolsError::deserialize_error(&deser);
            warn!("Threads rejected the \"{name}\" query ({doc_id}): {error}");
        }

        Ok(deser)
    }

    /// Fetch user information
    pub async fn fetch_user(&self, tag: &str) -> Result<User, SpoolsError> {
        if !is_username(tag) {
            return Err(SpoolsError::NotFound(Types::User));
        }

        // Executes request to get user info from the username. Threads only finds them in lowercase
        let resp = self.query(Query::User, &tag.to_lowercase()).await?;

        // Gets tree location for value
        let parent = resp
            .pointer("/data/xdt_user_by_username")
            .unwrap_or(&Value::Null);

        if let Value::Null = parent {
            let error = SpoolsError::deserialize_error(&resp);

            return Err(if matches!(error, SpoolsError::InvalidResponse) {
                SpoolsError::NotFound(Types::User)
            } else {
                error
            });
        }

        let mut user: RawUser =
            serde_json::from_value(parent.clone()).map_err(|_| SpoolsError::InvalidResponse)?;

        // Executes request to get user's bio links. The profile is still useful without them
        let links = match self.query(Query::Links, &user.id).await {
            Ok(resp) => raw::links(resp.pointer("/data/user/bio_links").unwrap_or(&Value::Null)),
            Err(err) => {
                warn!("Skipped the links of a profile: {err}");
                vec![]
            }
        };

        // Executes a request to get the user's posts, which only its followers can see if it's private
        let private = user.is_private();
        let posts = if private {
            vec![]
        } else {
            let resp = self.query(Query::Posts, &user.id).await?;
            let edges = &resp["data"]["mediaData"]["edges"];

            // Otherwise the profile would look like it has no posts
            if edges.is_null() && resp["errors"].is_array() {
                return Err(SpoolsError::deserialize_error(&resp));
            }

            raw::posts(edges)
        };

        Ok(User {
            id: user.id.parse().map_err(|_| SpoolsError::InvalidResponse)?,
            pfp: user.pfp(),
            name: user.full_name,
            bio: user.biography,
            links,
            verified: user.is_verified,
            private,
            followers: user.follower_count,
            posts: posts.into_iter().map(|post| post.0).collect(),
        })
    }

    /// Fetch post information
    pub async fn fetch_post(&self, code: &str) -> Result<Post, SpoolsError> {
        let id = post_id(code).ok_or(SpoolsError::NotFound(Types::Post))?;

        let resp = self.query(Query::Thread, &id.to_string()).await?;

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
                    quote: out.0.quote.to_owned(),
                    likes: out.0.likes.to_owned(),
                    parents,
                    replies,
                }
            } else {
                return Err(SpoolsError::NotFound(Types::Post));
            }
        } else {
            return Err(if is_missing(&resp) {
                SpoolsError::NotFound(Types::Post)
            } else {
                SpoolsError::deserialize_error(&resp)
            });
        }

        Ok(post)
    }
}

/// Whether something can be a username
pub fn is_username(tag: &str) -> bool {
    (1..=30).contains(&tag.len())
        && tag
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'.')
}

/// Whether something can be the shortcode of a post
pub fn is_shortcode(code: &str) -> bool {
    post_id(code).is_some()
}

/// Whether a post doesn't exist. Threads fails with this error, and gives no other reason
fn is_missing(resp: &Value) -> bool {
    resp["errors"].as_array().is_some_and(|errors| {
        !errors.is_empty()
            && errors
                .iter()
                .all(|error| error["message"] == "execution error" && error["code"].is_null())
    })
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
    use serde_json::json;

    #[test]
    fn checks_options() {
        let change = |change: fn(&mut Options)| {
            let mut options = Options::default();
            change(&mut options);
            Threads::with_options(options)
        };

        let threads = change(|options| options.url.push_str("//")).unwrap();
        assert_eq!(threads.options.url, "https://www.threads.com");

        for (result, name) in [
            (change(|options| options.url.clear()), "url"),
            (change(|options| options.user.clear()), "user"),
            (change(|options| options.thread.push('x')), "thread"),
        ] {
            assert!(matches!(result, Err(SpoolsError::InvalidOption(found)) if found == name));
        }
    }

    #[test]
    fn recognizes_usernames() {
        for tag in ["zuck", "Zuck", "a", "_ana.99_", &"a".repeat(30)] {
            assert!(is_username(tag), "{tag}");
        }

        for tag in [
            "",
            "cant-have-dashes",
            "zuck\",\"userID\":\"1",
            "zuck\\",
            "ana maria",
            "wp-login.php?a=1",
            "ñandu",
            // It becomes a regular "k" in lowercase
            "zuc\u{212a}",
            &"a".repeat(31),
        ] {
            assert!(!is_username(tag), "{tag}");
        }
    }

    #[test]
    fn recognizes_missing_posts() {
        assert!(is_missing(&json!({
            "data": null,
            "errors": [{"message": "execution error", "severity": "CRITICAL", "path": ["data"]}],
        })));

        for other in [
            json!({"data": null}),
            json!({"errors": []}),
            json!({"errors": [{"message": "Rate limit exceeded", "code": 1675004}]}),
            json!({"errors": [{"message": "execution error", "code": 1675004}]}),
        ] {
            assert!(!is_missing(&other), "{other}");
        }
    }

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
