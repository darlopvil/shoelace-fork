use actix_web::{
    error::ResponseError,
    http::{header::RETRY_AFTER, StatusCode},
    HttpResponse,
};
use thiserror::Error;

/// Defines proxy errors
#[derive(Error, Debug)]
pub(crate) enum Error {
    #[error("This instance doesn't serve pictures or videos")]
    NoProxy,
    #[error("This file doesn't exist")]
    ObjectNotFound,
    #[error("Couldn't get the file from Threads: {0}")]
    Endpoint(#[from] reqwest::Error),
    #[error("Not an image or a video")]
    NotMedia,
    #[error("File is too large")]
    TooLarge,
    #[error("Too many downloads at once, try again later")]
    Busy,
    #[error("Too many requests. Try again in {0} seconds")]
    TooManyRequests(u64),
}

// Defines plaintext error responses for proxy
impl ResponseError for Error {
    fn error_response(&self) -> HttpResponse {
        let mut response = HttpResponse::build(self.status_code());
        if let Self::TooManyRequests(seconds) = self {
            response.insert_header((RETRY_AFTER, *seconds));
        }

        response.body(self.to_string())
    }

    fn status_code(&self) -> StatusCode {
        match self {
            Self::ObjectNotFound | Self::NoProxy => StatusCode::NOT_FOUND,
            Self::NotMedia | Self::TooLarge => StatusCode::BAD_GATEWAY,
            Self::Busy => StatusCode::SERVICE_UNAVAILABLE,
            Self::TooManyRequests(_) => StatusCode::TOO_MANY_REQUESTS,
            Self::Endpoint(val) if val.is_timeout() => StatusCode::GATEWAY_TIMEOUT,
            Self::Endpoint(val) => {
                if let Some(status) = val.status() {
                    match status {
                        reqwest::StatusCode::NOT_FOUND => StatusCode::NOT_FOUND,
                        _ => StatusCode::BAD_GATEWAY,
                    }
                } else {
                    StatusCode::BAD_GATEWAY
                }
            }
        }
    }
}
