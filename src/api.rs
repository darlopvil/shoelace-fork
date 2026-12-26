use crate::{common::limit::Client, front::Older, req, ShoelaceData};
use actix_web::{
    get,
    web::{self, Data},
    HttpResponse, Responder, Result,
};

// User API endpoint
#[get("/user/{user}")]
async fn user(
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
        None => req::user(user, client, store)
            .await
            .map(|body| HttpResponse::Ok().json(body)),
    };

    match resp {
        Ok(body) => Ok(body),
        Err(error) => Err(error.into_json()),
    }
}

// Post API endpoint
#[get("/post/{post}")]
async fn post(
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
