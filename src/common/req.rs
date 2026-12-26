use crate::{
    common::{cache::Cache, limit::Client},
    proxy, Error, ShoelaceData,
};
use actix_web::web::Data;
use spools::{
    is_shortcode, is_username, Media, Post, Quote, SpoolsError, Subpost, Threads, Types, User,
};
use std::sync::Arc;

// Queries that Threads gets for each profile and post
const USER_COST: u32 = 3;
const POST_COST: u32 = 1;

lazy_static! {
    // Every visit shares the same client, and with it its open connections
    static ref THREADS: Threads = Threads::new().expect("Couldn't build the Threads client");

    // Shared by pages, the API and feeds
    static ref USERS: Cache<User> = Cache::new();
    static ref POSTS: Cache<Post> = Cache::new();
}

// Makes the attachments of a post go through this instance
fn proxy_media(media: &mut Vec<Media>, data: &ShoelaceData) {
    for file in media.iter_mut() {
        file.content = proxy::link(&file.content, data);
        file.thumbnail = proxy::link(&file.thumbnail, data);
    }

    media.retain(|file| !file.content.is_empty());
}

fn proxy_post(post: &mut Subpost, data: &ShoelaceData) {
    post.author.pfp = proxy::link(&post.author.pfp, data);
    proxy_media(&mut post.media, data);
    proxy_quote(&mut post.quote, data);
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
    client: Client,
    store: Data<ShoelaceData>,
) -> Result<User, Error> {
    if !is_username(&user) {
        return Err(Arc::new(SpoolsError::NotFound(Types::User)).into());
    }

    // Fetch user
    let fetched = USERS
        .get(
            &user.to_lowercase(),
            store.max_age,
            || store.queries.spend(client, USER_COST),
            || THREADS.fetch_user(&user),
        )
        .await?;
    let mut resp = User::clone(&fetched);

    // Every post should have the same profile picture
    for post in resp.posts.iter_mut() {
        post.author.pfp.clone_from(&resp.pfp);
    }

    resp.pfp = proxy::link(&resp.pfp, &store);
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
            || THREADS.fetch_post(&post),
        )
        .await?;
    let mut resp = Post::clone(&fetched);

    resp.author.pfp = proxy::link(&resp.author.pfp, &store);
    proxy_media(&mut resp.media, &store);
    proxy_quote(&mut resp.quote, &store);
    proxy_posts(&mut resp.parents, &store);
    proxy_posts(&mut resp.replies, &store);

    Ok(resp)
}
