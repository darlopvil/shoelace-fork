use crate::{
    common::limit::Client,
    front::{Older, Search},
    req, ShoelaceData,
};
use actix_web::{
    get,
    web::{self, Data},
    HttpResponse, Responder, Result,
};
use spools::Tab;

// User API endpoint
#[get("/user/{user}")]
pub(crate) async fn user(
    path: web::Path<String>,
    older: web::Query<Older>,
    client: Client,
    store: Data<ShoelaceData>,
) -> Result<impl Responder> {
    let user = path.into_inner();

    // Fetch older posts, or the user
    let resp = match older.into_inner().after {
        Some(cursor) => req::older(user, cursor, client, store)
            .await
            .map(|body| HttpResponse::Ok().json(body)),
        None => req::user(user, Tab::Threads, client, store)
            .await
            .map(|body| HttpResponse::Ok().json(body)),
    };

    match resp {
        Ok(body) => Ok(body),
        Err(error) => Err(error.into_json()),
    }
}

// User API endpoint, for the other tabs
#[get("/user/{user}/{tab:replies|media|reposts}")]
pub(crate) async fn profile_tab(
    path: web::Path<(String, Tab)>,
    client: Client,
    store: Data<ShoelaceData>,
) -> Result<impl Responder> {
    let (name, tab) = path.into_inner();

    req::user(name, tab, client, store)
        .await
        .map(web::Json)
        .map_err(|error| error.into_json())
}

// Search API endpoint
#[get("/search")]
pub(crate) async fn search(
    request: web::Query<Search>,
    client: Client,
    store: Data<ShoelaceData>,
) -> Result<impl Responder> {
    req::search(&request.q, request.kind(), client, store)
        .await
        .map(web::Json)
        .map_err(|error| error.into_json())
}

// Post API endpoint
#[get("/post/{post}")]
pub(crate) async fn post(
    path: web::Path<String>,
    client: Client,
    store: Data<ShoelaceData>,
) -> Result<impl Responder> {
    let resp = req::post(path.into_inner(), client, store).await;

    match resp {
        Ok(body) => Ok(web::Json(body)),
        Err(error) => Err(error.into_json()),
    }
}
