use crate::{
    common::{address, error::ErrorPage, limit::Client},
    req, Error, ShoelaceData, REVISION, TEMPLATES,
};
use actix_web::{
    get,
    http::header::ContentType,
    web::{self, Data, Redirect},
    HttpResponse, Responder,
};
use serde::{Deserialize, Serialize};
use spools::{
    is_query, is_shortcode, is_username, search_path, Feed, Post, SearchKind, Subpost, Tab, User,
};
use std::time::{SystemTime, SystemTimeError, UNIX_EPOCH};
use tera::Context;

// Where visitors can find the original pages
const ORIGINAL: &str = "https://www.threads.com";

#[derive(Debug, Deserialize, Serialize)]
enum ResponseTypes {
    Post(Box<Post>),
    User(User),
    Older(Feed),
    Search { posts: Vec<Subpost>, tags: bool },
}

// For user template
#[derive(Debug, Deserialize, Serialize)]
struct Response {
    request: String,
    tab: Tab,
    response: ResponseTypes,
    time: u128,
    base_url: String,
    rss: bool,
}

// For user find form
#[derive(Debug, Deserialize)]
struct Find {
    #[serde(default)]
    value: String,
    // The button that only looks for posts
    search: Option<String>,
}

// Same names as in Threads
#[derive(Debug, Deserialize)]
pub(crate) struct Search {
    #[serde(default)]
    pub(crate) q: String,
    #[serde(default)]
    serp_type: String,
}

impl Search {
    pub(crate) fn kind(&self) -> SearchKind {
        match self.serp_type.as_str() {
            "tags" => SearchKind::Tags,
            _ => SearchKind::Default,
        }
    }
}

// Where the posts of a profile begin. Without it, they are the newest ones
#[derive(Debug, Deserialize)]
pub(crate) struct Older {
    pub(crate) after: Option<String>,
}

// Logs current time, in order to determine request times
fn time_log() -> Result<u128, SystemTimeError> {
    let start = SystemTime::now();
    let since_the_epoch = start.duration_since(UNIX_EPOCH)?.as_millis();

    Ok(since_the_epoch)
}

// Landing page
#[get("/")]
pub(crate) async fn home(store: Data<ShoelaceData>) -> Result<HttpResponse, ErrorPage> {
    let mut context = Context::new();
    context.insert("base_url", &store.base_url);
    let resp = TEMPLATES.render("home.html", &context)?;

    Ok(HttpResponse::Ok()
        .insert_header(ContentType::html())
        .body(resp))
}

// What this is, and how it's different from the original
#[get("/about")]
pub(crate) async fn about(store: Data<ShoelaceData>) -> Result<HttpResponse, ErrorPage> {
    let mut context = Context::new();
    context.insert("rev", REVISION);
    context.insert("proxy", &store.proxy);
    context.insert("base_url", &store.base_url);
    let resp = TEMPLATES.render("about.html", &context)?;

    Ok(HttpResponse::Ok()
        .insert_header(ContentType::html())
        .body(resp))
}

// Search frontend
#[get("/search")]
pub(crate) async fn search(
    request: web::Query<Search>,
    client: Client,
    store: Data<ShoelaceData>,
) -> Result<HttpResponse, ErrorPage> {
    let start_time = time_log()?;
    let kind = request.kind();

    let found = req::search(&request.q, kind, client, store.to_owned())
        .await
        .map_err(|error| {
            let original = is_query(&request.q)
                .then(|| format!("{ORIGINAL}{}", search_path(&request.q, kind)));
            ErrorPage::new(error, original)
        })?;

    let data = Response {
        request: request.q.trim().to_string(),
        tab: Tab::Threads,
        response: ResponseTypes::Search {
            posts: found.posts,
            tags: kind == SearchKind::Tags,
        },
        time: time_log()? - start_time,
        base_url: store.base_url.clone(),
        rss: store.rss,
    };
    let resp = TEMPLATES.render("search.html", &Context::from_serialize(data)?)?;

    Ok(HttpResponse::Ok()
        .insert_header(ContentType::html())
        .body(resp))
}

// User frontend, for the other tabs
#[get("/@{user}/{tab:replies|media|reposts}")]
pub(crate) async fn profile_tab(
    path: web::Path<(String, Tab)>,
    client: Client,
    store: Data<ShoelaceData>,
) -> Result<HttpResponse, ErrorPage> {
    let start_time = time_log()?;
    let (name, tab) = path.into_inner();

    let response = req::user(name.clone(), tab, client, store.to_owned())
        .await
        .map_err(|error| {
            let original = is_username(&name).then(|| format!("{ORIGINAL}/@{name}{}", tab.path()));
            ErrorPage::new(error, original)
        })?;

    let data = Response {
        request: name,
        tab,
        response: ResponseTypes::User(response),
        time: time_log()? - start_time,
        base_url: store.base_url.clone(),
        rss: store.rss,
    };
    let resp = TEMPLATES.render("user.html", &Context::from_serialize(data)?)?;

    Ok(HttpResponse::Ok()
        .insert_header(ContentType::html())
        .body(resp))
}

// User frontend
#[get("/@{user}")]
pub(crate) async fn user(
    user: web::Path<String>,
    older: web::Query<Older>,
    client: Client,
    store: Data<ShoelaceData>,
) -> Result<HttpResponse, ErrorPage> {
    // Get current timestamp before request
    let start_time = time_log()?;

    // Process user request
    let (template, response) = match older.into_inner().after {
        Some(cursor) => (
            "older.html",
            req::older(user.clone(), cursor, client, store.to_owned())
                .await
                .map(ResponseTypes::Older),
        ),
        None => (
            "user.html",
            req::user(user.clone(), Tab::Threads, client, store.to_owned())
                .await
                .map(ResponseTypes::User),
        ),
    };
    let response = response.map_err(|error| {
        let original = is_username(&user).then(|| format!("{ORIGINAL}/@{user}"));
        ErrorPage::new(error, original)
    })?;

    // Get request time
    let end_time = time_log()?;
    let response_time = end_time - start_time;

    // Define response values
    let data = Response {
        request: user.into_inner(),
        tab: Tab::Threads,
        response,
        time: response_time,
        base_url: store.base_url.clone(),
        rss: store.rss,
    };

    // Render template from those values
    let resp = TEMPLATES.render(template, &Context::from_serialize(data)?)?;

    Ok(HttpResponse::Ok()
        .insert_header(ContentType::html())
        .body(resp))
}

// Post frontend
#[get("/t/{post}")]
pub(crate) async fn post(
    post: web::Path<String>,
    client: Client,
    store: Data<ShoelaceData>,
) -> Result<HttpResponse, ErrorPage> {
    // Get current timestamp before request
    let start_time = time_log()?;

    // Process post request
    let req = req::post(post.clone(), client, store.to_owned())
        .await
        .map_err(|error| {
            let original = is_shortcode(&post).then(|| format!("{ORIGINAL}/t/{post}"));
            ErrorPage::new(error, original)
        })?;

    // Get request time
    let end_time = time_log()?;
    let total_time = end_time - start_time;

    // Define response values
    let data = Response {
        request: post.into_inner(),
        tab: Tab::Threads,
        response: ResponseTypes::Post(req.into()),
        time: total_time,
        base_url: store.base_url.clone(),
        rss: store.rss,
    };

    // Render template from those values
    let resp = crate::TEMPLATES.render("post.html", &Context::from_serialize(data)?)?;

    Ok(HttpResponse::Ok()
        .insert_header(ContentType::html())
        .body(resp))
}

// Takes visitors from the search box to what they are looking for
#[get("/find")]
pub(crate) async fn find(
    request: web::Query<Find>,
    store: Data<ShoelaceData>,
) -> Result<impl Responder, ErrorPage> {
    let text = request.value.trim();
    let page = address::from_search(text, &store.base_url);
    // A link always leads to its page, whatever the button
    let words = request.search.is_some() && !text.is_empty() && !text.contains('/');

    let path = match page {
        Some(page) if !words => Some(page),
        _ if text.starts_with(['@', '/']) || text.contains("://") => None,
        _ => address::to_search(text),
    }
    .ok_or(Error::BadSearch)?;

    Ok(Redirect::to(path).temporary())
}
