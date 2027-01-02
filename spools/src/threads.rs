use crate::{
    browser::{Answer, Browser, Visit},
    error::{SpoolsError, Types},
    media::MediaKind,
    page::{Page, Tokens},
    post::{Post, Subpost},
    raw::{self, RawUser},
    search::{is_query, search_path, SearchKind},
    user::{Feed, Tab, User},
};
use reqwest::Url;
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};
use tracing::warn;

/// Query that the site sends when someone scrolls down a profile
const MORE_POSTS: &str = "BarcelonaProfileThreadsTabRefetchableDirectWWWQuery";

/// Profiles that stay open, to go on scrolling down, and for how long
const MAX_OPEN: usize = 200;
const OPEN_TIME: Duration = Duration::from_secs(60 * 60);

/// How long to leave the query for more posts alone when Threads limits it. Profiles are still shown
/// without them, and insisting only makes it last longer
const RATE_LIMITED: Duration = Duration::from_secs(10 * 60);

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
    open: Mutex<HashMap<String, Arc<Profile>>>,
    limited_until: Mutex<Option<Instant>>,
}

/// The page of a profile, with what it needs to ask for more posts
#[derive(Debug)]
struct Profile {
    opened: Instant,
    address: String,
    tokens: Tokens,
    variables: Map<String, Value>,
}

impl Profile {
    fn new(address: String, page: Page) -> Result<Profile, SpoolsError> {
        // The ones that the page used for its own query
        let variables = page
            .variables("ThreadsTab")
            .ok_or_else(|| unknown("query for posts"))?
            .clone();

        Ok(Profile {
            opened: Instant::now(),
            address,
            tokens: page.tokens,
            variables,
        })
    }

    /// Variables to ask for the posts that begin at a cursor
    fn after(&self, cursor: &str) -> Value {
        let mut variables = json!({
            "after": cursor, "allow_page_info_for_lox_user": true, "before": null, "first": 11,
            "last": null,
        });
        for (name, value) in &self.variables {
            if variables.get(name).is_none() {
                variables[name] = value.clone();
            }
        }

        variables
    }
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
            open: Mutex::default(),
            limited_until: Mutex::default(),
        })
    }

    /// Fetch user information
    pub async fn fetch_user(&self, tag: &str) -> Result<User, SpoolsError> {
        self.fetch_tab(tag, Tab::Threads).await
    }

    /// Fetch user information, with the posts of one of its tabs. Only the first tab goes on after
    /// the first page, as Threads asks for an account in the others
    pub async fn fetch_tab(&self, tag: &str, tab: Tab) -> Result<User, SpoolsError> {
        if !is_username(tag) {
            return Err(SpoolsError::NotFound(Types::User));
        }

        let (address, page) = self.open_profile(tag, tab).await?;
        let user = page
            .find_where("/user", |user| user["username"].is_string())
            .ok_or_else(|| unknown("profile"))?;
        let mut user: RawUser = serde_json::from_value(user.clone()).map_err(|err| {
            warn!("Couldn't read a profile: {err}");
            SpoolsError::InvalidResponse
        })?;

        // Only its followers can see the posts if it's private
        let private = user.is_private();
        let mut found = Feed::default();
        let mut older = None;
        // Without a tab, Threads could show the profile, and its posts are other ones
        if !private && address.ends_with(tab.path()) {
            found = page
                .find("/mediaData")
                .and_then(feed)
                .ok_or_else(|| unknown("list of posts"))?;
            let next = found.next.take().filter(|_| tab == Tab::Threads);

            // A page only has the first ones. The profile is still useful without the rest
            if let Some(cursor) = next {
                let profile = Profile::new(address, page).map(|page| self.keep_open(tag, page));
                let more = match profile {
                    Ok(profile) => self.scroll(&profile, &cursor).await,
                    Err(err) => Err(err),
                };
                match more {
                    Ok(more) => {
                        found.posts.extend(more.posts);
                        found.next = more.next;
                        older = Some(Ok(()));
                    }
                    Err(err) => {
                        warn!("Skipped some posts of a profile: {err}");
                        found.next = Some(cursor);
                        older = Some(Err(Arc::new(err)));
                    }
                }
            }

            // Pinned posts can appear twice
            without_repeated(&mut found.posts);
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
            posts: found.posts,
            next: found.next,
            older,
        })
    }

    /// Fetch the posts of a profile that begin at a cursor, as if someone scrolled down
    pub async fn fetch_older(&self, tag: &str, cursor: &str) -> Result<Feed, SpoolsError> {
        if !is_username(tag) || !is_cursor(cursor) {
            return Err(SpoolsError::NotFound(Types::User));
        }
        // Opening the profile would be for nothing
        if self.is_limited() {
            return Err(SpoolsError::RateLimited);
        }

        let profile = match self.opened(tag) {
            Some(profile) => profile,
            None => {
                let (address, page) = self.open_profile(tag, Tab::Threads).await?;
                self.keep_open(tag, Profile::new(address, page)?)
            }
        };

        let mut found = self.scroll(&profile, cursor).await.inspect_err(|_| {
            // It could be too old, so the next time it's opened again
            self.opened_profiles().remove(&tag.to_lowercase());
        })?;
        without_repeated(&mut found.posts);
        // It would never end
        found.next = found.next.filter(|next| next != cursor);

        Ok(found)
    }

    /// Whether a profile is still open, so that its older posts only take one request
    pub fn is_open(&self, tag: &str) -> bool {
        self.opened(tag).is_some()
    }

    async fn open_profile(&self, tag: &str, tab: Tab) -> Result<(String, Page), SpoolsError> {
        // Threads only finds them in lowercase
        let visit = self
            .browser
            .visit(&format!("/@{}{}", tag.to_lowercase(), tab.path()))
            .await?;

        match visit {
            Visit::Page(address, html) => Ok((address, Page::read(&html))),
            Visit::Missing => Err(SpoolsError::NotFound(Types::User)),
        }
    }

    fn opened_profiles(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<Profile>>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn opened(&self, tag: &str) -> Option<Arc<Profile>> {
        self.opened_profiles()
            .get(&tag.to_lowercase())
            .filter(|profile| profile.opened.elapsed() < OPEN_TIME)
            .cloned()
    }

    fn keep_open(&self, tag: &str, profile: Profile) -> Arc<Profile> {
        let mut open = self.opened_profiles();
        let tag = tag.to_lowercase();

        if open.len() >= MAX_OPEN && !open.contains_key(&tag) {
            let oldest = open.iter().min_by_key(|(_, profile)| profile.opened);
            if let Some(oldest) = oldest.map(|(tag, _)| tag.clone()) {
                open.remove(&oldest);
            }
        }

        let profile = Arc::new(profile);
        open.insert(tag, profile.clone());
        profile
    }

    /// Sends the query that the page of a profile makes at its end
    async fn scroll(&self, profile: &Profile, cursor: &str) -> Result<Feed, SpoolsError> {
        if self.is_limited() {
            return Err(SpoolsError::RateLimited);
        }

        let result = self.ask_for_more(profile, cursor).await;
        if matches!(result, Err(SpoolsError::RateLimited)) {
            warn!(
                "Threads is limiting the older posts. Not asking for them again for {} minutes",
                RATE_LIMITED.as_secs() / 60
            );
            *self.limited_until() = Some(Instant::now() + RATE_LIMITED);
        }

        result
    }

    fn limited_until(&self) -> std::sync::MutexGuard<'_, Option<Instant>> {
        self.limited_until
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn is_limited(&self) -> bool {
        self.limited_until()
            .is_some_and(|until| until > Instant::now())
    }

    /// Forgets that Threads was limiting it, as if the time had passed
    #[cfg(test)]
    pub(crate) fn rest(&self) {
        *self.limited_until() = Some(Instant::now());
    }

    async fn ask_for_more(&self, profile: &Profile, cursor: &str) -> Result<Feed, SpoolsError> {
        let variables = profile.after(cursor).to_string();
        let response = self
            .browser
            .query(
                &profile.address,
                MORE_POSTS,
                &profile.tokens.headers(),
                &profile.tokens.form(MORE_POSTS, variables, &self.posts),
            )
            .await?;

        response
            .pointer("/data/mediaData")
            .and_then(feed)
            .ok_or_else(|| SpoolsError::deserialize_error(&response))
    }

    /// Look for posts. Threads only gives the first results without an account
    pub async fn search(&self, query: &str, kind: SearchKind) -> Result<Feed, SpoolsError> {
        if !is_query(query) {
            return Ok(Feed::default());
        }

        let visit = self.browser.visit(&search_path(query, kind)).await?;
        let Visit::Page(_, html) = visit else {
            return Err(unknown("search"));
        };

        let page = Page::read(&html);
        let mut found = match page.find("/searchResults").and_then(feed) {
            Some(found) => found,
            // It looked for it, but there was nothing
            None if page.variables("SearchResultsWWW").is_some() => Feed::default(),
            None => return Err(unknown("search results")),
        };
        without_repeated(&mut found.posts);

        Ok(found)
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

/// Reads a list of posts, and where the next one begins
fn feed(data: &Value) -> Option<Feed> {
    let edges = data.get("edges").filter(|edges| edges.is_array())?;
    let info = &data["page_info"];
    let next = info["end_cursor"]
        .as_str()
        .filter(|cursor| info["has_next_page"] == true && is_cursor(cursor));

    Some(Feed {
        posts: raw::feed(edges),
        next: next.map(String::from),
    })
}

fn without_repeated(posts: &mut Vec<Subpost>) {
    let mut seen = HashSet::new();
    posts.retain(|post| seen.insert(post.code.clone()));
}

/// Whether a text could be a cursor of Threads
pub fn is_cursor(text: &str) -> bool {
    (1..=1024).contains(&text.len()) && text.bytes().all(|c| c.is_ascii_graphic())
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
        topic: post.topic,
        card: post.card,
        poll: post.poll,
        likes: post.likes,
        reposts: post.reposts,
        quotes: post.quotes,
        shares: post.shares,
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
    fn knows_where_older_posts_begin() {
        let list = |info: Value| {
            let edges = json!([{ "node": { "thread_items": [{ "post": node("a1")["node"] }] } }]);
            feed(&json!({ "edges": edges, "page_info": info })).unwrap()
        };
        let found = list(json!({ "end_cursor": "Q=/+", "has_next_page": true }));
        assert_eq!(
            (found.posts.len(), found.next.as_deref()),
            (1, Some("Q=/+"))
        );

        for info in [
            json!(null),
            json!({ "end_cursor": "Q", "has_next_page": false }),
            json!({ "end_cursor": null, "has_next_page": true }),
            json!({ "end_cursor": "", "has_next_page": true }),
        ] {
            assert_eq!(list(info).next, None);
        }
        assert!(feed(&json!({ "edges": null })).is_none());

        // Searches wrap each thread
        let results = json!([{ "node": { "thread": { "thread_items": [
            { "post": node("a1")["node"] }
        ]}}}]);
        assert_eq!(feed(&json!({ "edges": results })).unwrap().posts.len(), 1);

        for (cursor, valid) in [
            ("a_1|2:3==", true),
            ("", false),
            ("a b", false),
            ("ñ", false),
        ] {
            assert_eq!(is_cursor(cursor), valid, "{cursor}");
        }
        assert!(!is_cursor(&"a".repeat(1025)));
    }

    #[test]
    fn keeps_some_profiles_open() {
        let threads = Threads::new().unwrap();
        for i in 0..MAX_OPEN + 5 {
            let profile = Profile::new(String::new(), page(&[])).unwrap();
            assert_eq!(profile.after("Q")["userID"], "7");
            assert_eq!(profile.after("Q")["after"], "Q");
            threads.keep_open(&format!("User{i}"), profile);
        }

        assert_eq!(threads.opened_profiles().len(), MAX_OPEN);
        assert!(threads.is_open(&format!("user{}", MAX_OPEN + 4)));
        assert!(!threads.is_open("user0"));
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
