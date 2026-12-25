use actix_web::{error::ResponseError, http::StatusCode, HttpResponse};
use thiserror::Error;

/// Defines proxy errors
#[derive(Error, Debug)]
pub(crate) enum Error {
    #[error("Proxy is unavailable")]
    NoProxy,
    #[error("Couldn't find object")]
    ObjectNotFound,
    #[error("Endpoint error: {0}")]
    Endpoint(#[from] reqwest::Error),
    #[error("Not an image or a video")]
    NotMedia,
    #[error("File is too large")]
    TooLarge,
    #[error("Too many downloads at once, try again later")]
    Busy,
}

// Defines plaintext error responses for proxy
impl ResponseError for Error {
    fn error_response(&self) -> HttpResponse {
        HttpResponse::build(self.status_code()).body(self.to_string())
    }

    fn status_code(&self) -> StatusCode {
        match self {
            Self::ObjectNotFound => StatusCode::NOT_FOUND,
            Self::NotMedia | Self::TooLarge => StatusCode::BAD_GATEWAY,
            Self::Busy => StatusCode::SERVICE_UNAVAILABLE,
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
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}
