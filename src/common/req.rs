use crate::{
    common::{address::from_url, cache::Cache, limit::Client},
    proxy, Error, ShoelaceData,
};
use actix_web::web::Data;
use reqwest::Url;
use spools::{
    is_cursor, is_query, is_shortcode, is_username, Card, Feed, Media, Post, Quote, SearchKind,
    SpoolsError, Subpost, Tab, Types, User,
};
use std::sync::Arc;

// Requests that Threads gets for each profile and post
const USER_COST: u32 = 2;
const POST_COST: u32 = 1;
const OLDER_COST: u32 = 1;
const TAB_COST: u32 = 1;
const SEARCH_COST: u32 = 1;

lazy_static! {
    // Shared by pages, the API and feeds
    static ref USERS: Cache<User> = Cache::new();
    static ref POSTS: Cache<Post> = Cache::new();
    static ref OLDER: Cache<Feed> = Cache::new();
    static ref SEARCHES: Cache<Feed> = Cache::new();
}

// Makes the attachments of a post go through this instance
fn proxy_media(media: &mut Vec<Media>, data: &ShoelaceData) {
    for file in media.iter_mut() {
        file.content = proxy::link(&file.content, data);
        file.thumbnail = proxy::link(&file.thumbnail, data);
    }

    media.retain(|file| !file.content.is_empty());
}

// Makes the picture of a linked page go through this instance, which also shows Threads itself
fn proxy_card(card: &mut Option<Card>, data: &ShoelaceData) {
    if let Some(card) = card {
        card.image = proxy::link(&card.image, data);

        let page = Url::parse(&card.url).ok().and_then(|url| from_url(&url));
        if let Some(page) = page {
            card.url = format!("{}{page}", data.base_url);
        }
    }
}

fn proxy_post(post: &mut Subpost, data: &ShoelaceData) {
    post.author.pfp = proxy::link(&post.author.pfp, data);
    proxy_media(&mut post.media, data);
    proxy_quote(&mut post.quote, data);
    proxy_card(&mut post.card, data);
    proxy_posts(&mut post.replies, data);
}

fn proxy_quote(quote: &mut Option<Quote>, data: &ShoelaceData) {
    if let Some(Quote::Post(post)) = quote {
        proxy_post(post, data);
    }
}

fn proxy_posts(posts: &mut [Subpost], data: &ShoelaceData) {
    for post in posts {
        proxy_post(post, data);
    }
}

// Fetches a user, and proxies its media
#[tracing::instrument(err(Display), skip_all, fields(error))]
pub(crate) async fn user(
    user: String,
    tab: Tab,
    client: Client,
    store: Data<ShoelaceData>,
) -> Result<User, Error> {
    if !is_username(&user) {
        return Err(Arc::new(SpoolsError::NotFound(Types::User)).into());
    }

    // Only the first tab asks for more posts than those in the page
    let cost = if tab == Tab::Threads {
        USER_COST
    } else {
        TAB_COST
    };

    // Fetch user
    let key = format!("{}{}", user.to_lowercase(), tab.path());
    let fetched = USERS
        .get(
            &key,
            store.max_age,
            || store.queries.spend(client, cost),
            || async {
                let answer = store.threads.fetch_tab(&user, tab);
                let fetched = store.health.profiles.watch(&key, answer).await?;
                // The profile is shown without them, so nobody would notice
                if let Some(older) = &fetched.older {
                    store.health.older.note_result(&key, older);
                }
                Ok(fetched)
            },
        )
        .await?;
    let mut resp = User::clone(&fetched);

    // All of their posts should have the same profile picture
    for post in resp.posts.iter_mut() {
        if post.author.username.eq_ignore_ascii_case(&user) {
            post.author.pfp.clone_from(&resp.pfp);
        }
    }

    resp.pfp = proxy::link(&resp.pfp, &store);
    proxy_posts(&mut resp.posts, &store);

    Ok(resp)
}

// Fetches the posts of a user that begin at a cursor, and proxies their media
#[tracing::instrument(err(Display), skip_all, fields(error))]
pub(crate) async fn older(
    user: String,
    cursor: String,
    client: Client,
    store: Data<ShoelaceData>,
) -> Result<Feed, Error> {
    if !is_username(&user) || !is_cursor(&cursor) {
        return Err(Error::NotFound);
    }

    // Its profile has to be opened again if it was too long ago
    let cost = if store.threads.is_open(&user) {
        OLDER_COST
    } else {
        USER_COST
    };
    let fetched = OLDER
        .get(
            &format!("{} {cursor}", user.to_lowercase()),
            store.max_age,
            || store.queries.spend(client, cost),
            || (store.health.older).watch(&user, store.threads.fetch_older(&user, &cursor)),
        )
        .await?;
    let mut resp = Feed::clone(&fetched);

    proxy_posts(&mut resp.posts, &store);

    Ok(resp)
}

// Looks for posts, and proxies their media
#[tracing::instrument(err(Display), skip_all, fields(error))]
pub(crate) async fn search(
    query: &str,
    kind: SearchKind,
    client: Client,
    store: Data<ShoelaceData>,
) -> Result<Feed, Error> {
    if !is_query(query) {
        return Err(Error::BadSearch);
    }

    let fetched = SEARCHES
        .get(
            &format!("{kind:?} {}", query.trim().to_lowercase()),
            store.max_age,
            || store.queries.spend(client, SEARCH_COST),
            || (store.health.searches).watch(query, store.threads.search(query, kind)),
        )
        .await?;
    let mut resp = Feed::clone(&fetched);

    proxy_posts(&mut resp.posts, &store);

    Ok(resp)
}

// Fetches a post, and proxies its media
#[tracing::instrument(err(Display), skip_all, fields(error))]
pub(crate) async fn post(
    post: String,
    client: Client,
    store: Data<ShoelaceData>,
) -> Result<Post, Error> {
    if !is_shortcode(&post) {
        return Err(Arc::new(SpoolsError::NotFound(Types::Post)).into());
    }

    // Fetch post
    let fetched = POSTS
        .get(
            &post,
            store.max_age,
            || store.queries.spend(client, POST_COST),
            || (store.health.posts).watch(&post, store.threads.fetch_post(&post)),
        )
        .await?;
    let mut resp = Post::clone(&fetched);

    resp.author.pfp = proxy::link(&resp.author.pfp, &store);
    proxy_media(&mut resp.media, &store);
    proxy_quote(&mut resp.quote, &store);
    proxy_card(&mut resp.card, &store);
    proxy_posts(&mut resp.parents, &store);
    proxy_posts(&mut resp.replies, &store);

    Ok(resp)
}
