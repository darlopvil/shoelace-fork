use crate::{
    browser::{Answer, Browser, Visit},
    error::{SpoolsError, Types},
    media::MediaKind,
    page::Page,
    post::{Post, Subpost},
    raw::{self, RawUser},
    user::User,
};
use reqwest::Url;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;
use tracing::warn;

/// Query that the site sends when someone scrolls down a profile
const MORE_POSTS: &str = "BarcelonaProfileThreadsTabRefetchableDirectWWWQuery";

/// How to reach Threads, and which browser to be
#[derive(Clone, Debug, Deserialize)]
#[serde(default)]
pub struct Options {
    pub url: String,
    /// Address of the sidecar that sends the requests, or none to send them directly
    pub sidecar: Option<String>,
    pub user_agent: String,
    /// `Accept-Language` of the browser
    pub language: String,
    /// ID of the query for more posts of a profile (`doc_id`). Meta changes it from time to time
    pub posts: String,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            url: String::from("https://www.threads.com"),
            sidecar: None,
            user_agent: String::from(
                "Mozilla/5.0 (X11; Linux x86_64; rv:162.0) Gecko/20100101 Firefox/162.0",
            ),
            language: String::from("en-US,en;q=0.9"),
            posts: String::from("30143737748566401"),
        }
    }
}

/// Threads pseudo-client
///
/// It opens the pages of Threads as a browser without an account, and reads the data they carry.
/// It keeps its cookies and connections, so it's better to create one and share it.
#[derive(Debug)]
pub struct Threads {
    browser: Browser,
    posts: String,
}

impl Threads {
    /// Create a new [`Threads`].
    pub fn new() -> Result<Threads, SpoolsError> {
        Self::with_options(Options::default())
    }

    /// Create a new [`Threads`] that goes somewhere else, or that is another browser
    pub fn with_options(options: Options) -> Result<Threads, SpoolsError> {
        let url = Url::parse(&options.url).map_err(|_| SpoolsError::InvalidOption("url"))?;
        let sidecar = options.sidecar.filter(|sidecar| !sidecar.is_empty());

        if sidecar
            .as_ref()
            .is_some_and(|sidecar| Url::parse(sidecar).is_err())
        {
            return Err(SpoolsError::InvalidOption("sidecar"));
        }
        for (value, name) in [
            (&options.user_agent, "user_agent"),
            (&options.language, "language"),
        ] {
            if value.is_empty() || !value.bytes().all(|c| (b' '..=b'~').contains(&c)) {
                return Err(SpoolsError::InvalidOption(name));
            }
        }
        if options.posts.is_empty() || !options.posts.bytes().all(|c| c.is_ascii_digit()) {
            return Err(SpoolsError::InvalidOption("posts"));
        }

        Ok(Threads {
            browser: Browser::new(url, sidecar, options.user_agent, options.language)?,
            posts: options.posts,
        })
    }

    /// Fetch user information
    pub async fn fetch_user(&self, tag: &str) -> Result<User, SpoolsError> {
        if !is_username(tag) {
            return Err(SpoolsError::NotFound(Types::User));
        }

        // Threads only finds them in lowercase
        let visit = self
            .browser
            .visit(&format!("/@{}", tag.to_lowercase()))
            .await?;
        let Visit::Page(address, html) = visit else {
            return Err(SpoolsError::NotFound(Types::User));
        };

        let page = Page::read(&html);
        let user = page
            .find_where("/user", |user| user["username"].is_string())
            .ok_or_else(|| unknown("profile"))?;
        let mut user: RawUser = serde_json::from_value(user.clone()).map_err(|err| {
            warn!("Couldn't read a profile: {err}");
            SpoolsError::InvalidResponse
        })?;

        // Only its followers can see the posts if it's private
        let private = user.is_private();
        let mut posts = vec![];
        if !private {
            let feed = page
                .find("/mediaData")
                .ok_or_else(|| unknown("list of posts"))?;
            posts = raw::feed(&feed["edges"]);

            // A page only has the first ones. The profile is still useful without the rest
            match self.more_posts(&address, &page, feed).await {
                Ok(more) => posts.extend(more),
                Err(err) => warn!("Skipped some posts of a profile: {err}"),
            }

            // Pinned posts can appear twice
            let mut seen = HashSet::new();
            posts.retain(|post| seen.insert(post.code.clone()));
        }

        Ok(User {
            id: user.id.parse().map_err(|_| SpoolsError::InvalidResponse)?,
            pfp: user.pfp(),
            links: user.links(),
            name: user.full_name,
            bio: user.biography,
            verified: user.is_verified,
            private,
            followers: user.follower_count,
            posts,
        })
    }

    /// Fetch the posts that follow the ones of a page, as if someone scrolled down
    async fn more_posts(
        &self,
        address: &str,
        page: &Page,
        feed: &Value,
    ) -> Result<Vec<Subpost>, SpoolsError> {
        let info = &feed["page_info"];
        let (Some(cursor), true) = (info["end_cursor"].as_str(), info["has_next_page"] == true)
        else {
            return Ok(vec![]);
        };

        let mut variables = json!({
            "after": cursor, "allow_page_info_for_lox_user": true, "before": null, "first": 11,
            "last": null,
        });
        // The rest are the ones that the page used for its own query
        let used = page
            .variables("ThreadsTab")
            .ok_or_else(|| unknown("query for posts"))?;
        for (name, value) in used {
            if variables.get(name).is_none() {
                variables[name] = value.clone();
            }
        }

        let response = self
            .browser
            .query(
                address,
                MORE_POSTS,
                &page.tokens.headers(),
                &page
                    .tokens
                    .form(MORE_POSTS, variables.to_string(), &self.posts),
            )
            .await?;

        match response.pointer("/data/mediaData/edges") {
            Some(edges @ Value::Array(_)) => Ok(raw::feed(edges)),
            _ => Err(SpoolsError::deserialize_error(&response)),
        }
    }

    /// Fetch post information
    pub async fn fetch_post(&self, code: &str) -> Result<Post, SpoolsError> {
        let id = post_id(code).ok_or(SpoolsError::NotFound(Types::Post))?;

        let visit = self.browser.visit(&format!("/t/{code}")).await?;
        let Visit::Page(address, html) = visit else {
            return Err(SpoolsError::NotFound(Types::Post));
        };

        let page = Page::read(&html);
        if is_missing(&page, &address, code) {
            return Err(SpoolsError::NotFound(Types::Post));
        }
        read_post(&page, id, code)
    }

    /// Fetch a picture or a video. Only videos have ranges. Redirects aren't followed, so that
    /// whoever asks decides which addresses are fine
    pub async fn fetch_file(
        &self,
        url: &Url,
        kind: MediaKind,
        range: Option<&str>,
    ) -> Result<Answer, SpoolsError> {
        self.browser.open(url, kind, range).await
    }
}

/// Whether a post doesn't exist. Threads takes the short address of a post to the long one, but it
/// stays there, in a page with nothing, when there's no such post
fn is_missing(page: &Page, address: &str, code: &str) -> bool {
    address.ends_with(&format!("/t/{code}"))
        && page
            .find_where("/media", |post| post["code"] == code)
            .is_none()
}

/// For pages that don't have what they should. The log tells it apart from other failures
fn unknown(what: &str) -> SpoolsError {
    warn!("A page of Threads came without its {what}");
    SpoolsError::InvalidResponse
}

/// Reads a post, along with the conversation around it
fn read_post(page: &Page, id: u64, code: &str) -> Result<Post, SpoolsError> {
    let post = page
        .find_where("/media", |post| post["code"] == code)
        .or_else(|| find_post(page, code))
        .and_then(raw::post)
        .ok_or_else(|| unknown("post"))?;

    // Everything about the conversation is optional
    let place = |place: &str| {
        page.find(&format!("/media/text_post_app_info/{place}/edges"))
            .unwrap_or(&Value::Null)
    };
    let (parents, replies) = conversation(
        &post,
        raw::thread(place("containing_thread/posts")),
        raw::thread(place("self_thread/posts")),
        [
            raw::threads(place("pinned_replies")),
            raw::threads(place("direct_replies")),
        ]
        .concat(),
    );
    let more = page.find("/media/text_post_app_info/direct_replies/page_info/has_next_page");

    Ok(Post {
        id: id.to_string(),
        author: post.author,
        date: post.date,
        body: post.body,
        media: post.media,
        quote: post.quote,
        likes: post.likes,
        reply_count: post.reply_count,
        more_replies: more.is_some_and(|more| *more == true),
        parents,
        replies,
    })
}

/// Finds a post in the thread that contains it
fn find_post<'a>(page: &'a Page, code: &str) -> Option<&'a Value> {
    page.find("/media/text_post_app_info/containing_thread/posts/edges")?
        .as_array()?
        .iter()
        .map(|edge| &edge["node"])
        .find(|post| post["code"] == code)
}

/// Puts a conversation in order: the posts above another one, and its replies
fn conversation(
    post: &Subpost,
    containing: Vec<Subpost>,
    own: Vec<Subpost>,
    answers: Vec<Vec<Subpost>>,
) -> (Vec<Subpost>, Vec<Subpost>) {
    let mut seen = HashSet::from([post.code.clone()]);

    let position = containing.iter().position(|other| other.code == post.code);
    let mut parents = containing;
    let mut below = position.map_or_else(Vec::new, |position| parents.split_off(position));
    parents.retain(|other| seen.insert(other.code.clone()));
    below.extend(own);
    below.retain(|other| seen.insert(other.code.clone()));

    // The author can go on in more posts. Those are as important as this one, so they go one by one
    let count = below
        .iter()
        .take_while(|reply| reply.author.username == post.author.username)
        .count();
    let rest = below.split_off(count);
    let mut replies = below;
    match replies.last_mut() {
        Some(last) => last.replies = rest,
        None => replies.extend(together(rest)),
    }

    for mut thread in answers {
        thread.retain(|other| seen.insert(other.code.clone()));
        replies.extend(together(thread));
    }

    (parents, replies)
}

/// Puts the posts of a thread inside the first one
fn together(mut thread: Vec<Subpost>) -> Option<Subpost> {
    let rest = thread.split_off(thread.len().min(1));
    let mut first = thread.pop()?;
    first.replies = rest;

    Some(first)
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
    use crate::page::tests::page;

    #[test]
    fn checks_options() {
        let change = |change: fn(&mut Options)| {
            let mut options = Options::default();
            change(&mut options);
            Threads::with_options(options)
        };

        assert!(change(|options| options.sidecar = Some(String::new())).is_ok());

        for (result, name) in [
            (change(|options| options.url.clear()), "url"),
            (
                change(|options| options.sidecar = Some(String::from("sidecar"))),
                "sidecar",
            ),
            (
                change(|options| options.user_agent.push('\n')),
                "user_agent",
            ),
            (change(|options| options.language.clear()), "language"),
            (change(|options| options.posts.push('x')), "posts"),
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

    // A post is its code, which starts with its author
    fn node(code: &str) -> Value {
        let user = json!({ "username": &code[..1] });
        json!({ "node": { "code": code, "user": user, "taken_at": 1 } })
    }

    fn thread(codes: &str) -> Value {
        codes.split_whitespace().map(node).collect()
    }

    fn threads(list: &[&str]) -> Value {
        list.iter()
            .map(|codes| json!({ "node": { "posts": { "edges": thread(codes) } } }))
            .collect()
    }

    #[test]
    fn keeps_the_whole_conversation() {
        let show = |posts: &[Subpost]| -> String {
            posts
                .iter()
                .map(|post| {
                    let codes: Vec<_> = post.replies.iter().map(|post| &*post.code).collect();
                    format!("{}({}) ", post.code, codes.join(" "))
                })
                .collect()
        };

        for (code, containing, own, answers, expected) in [
            // Replies to other replies
            (
                "a1",
                "",
                "",
                &["b1 c1 b2", "c2"][..],
                ("", "b1(c1 b2) c2() "),
            ),
            // The author goes on
            ("a1", "", "a2 a3", &["b1"], ("", "a2() a3() b1() ")),
            (
                "a1",
                "a1 a2",
                "a2 b1 a3",
                &["a4 c1"],
                ("", "a2(b1 a3) a4(c1) "),
            ),
            // A reply, with what's above
            ("b1", "a1", "a2 b2", &["c1"], ("a1() ", "a2(b2) c1() ")),
            ("b1", "a1 b1", "", &[], ("a1() ", "")),
            // Nothing appears twice
            ("a1", "a1", "a2", &["a2 b1", "b1", "a1"], ("", "a2() b1() ")),
        ] {
            let post = raw::post(&node(code)["node"]).unwrap();
            let (parents, replies) = conversation(
                &post,
                raw::thread(&thread(containing)),
                raw::thread(&thread(own)),
                raw::threads(&threads(answers)),
            );
            assert_eq!(
                (&*show(&parents), &*show(&replies)),
                expected,
                "{answers:?}"
            );
        }
    }

    #[test]
    fn reads_the_page_of_a_post() {
        let mut target = node("b1")["node"].clone();
        target["text_post_app_info"] = json!({ "direct_reply_count": 9 });
        let info = |info: Value| json!({ "media": { "id": "1", "text_post_app_info": info } });
        let above = info(json!({ "containing_thread": { "posts": { "edges": thread("a1") } } }));
        let below = info(json!({ "direct_replies": {
            "edges": threads(&["c1 a2", "d1"]), "page_info": { "has_next_page": true },
        }}));

        let found = page(&[above.clone(), below, json!({ "media": target })]);
        let post = read_post(&found, 7, "b1").unwrap();
        assert_eq!((post.id.as_str(), post.reply_count), ("7", 9));
        assert_eq!(post.author.username, "b");
        assert_eq!((post.parents.len(), post.replies.len()), (1, 2));
        assert_eq!(post.replies[0].replies[0].code, "a2");
        assert!(post.more_replies);

        // Only the thread that contains it has it
        let post = read_post(&page(std::slice::from_ref(&above)), 7, "a1").unwrap();
        assert!(post.parents.is_empty() && post.replies.is_empty() && !post.more_replies);

        // It's only missing if Threads didn't take it anywhere. Otherwise, something went wrong
        for (address, code, missing) in [
            ("https://www.threads.com/t/zz", "zz", true),
            ("https://www.threads.com/@z/post/zz", "zz", false),
            ("https://www.threads.com/t/b1", "b1", false),
        ] {
            assert_eq!(is_missing(&found, address, code), missing, "{address}");
        }

        for other in [&[above][..], &[]] {
            let error = read_post(&page(other), 7, "zz").unwrap_err();
            assert!(matches!(error, SpoolsError::InvalidResponse));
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
