use actix_web::{
    error::ResponseError,
    http::{header::RETRY_AFTER, StatusCode},
    HttpResponse,
};
use spools::SpoolsError;
use thiserror::Error;

/// Defines proxy errors
#[derive(Error, Debug)]
pub(crate) enum Error {
    #[error("This instance doesn't serve pictures or videos")]
    NoProxy,
    #[error("This file doesn't exist")]
    ObjectNotFound,
    #[error("{0}")]
    Threads(#[from] SpoolsError),
    #[error("Couldn't get the file from Threads: it answered with a {0}")]
    Refused(u16),
    #[error("Couldn't get the file from Threads: it sent it too far, or to another site")]
    Redirected,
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
            Self::ObjectNotFound | Self::NoProxy | Self::Refused(404 | 410) => {
                StatusCode::NOT_FOUND
            }
            Self::Busy => StatusCode::SERVICE_UNAVAILABLE,
            Self::TooManyRequests(_) => StatusCode::TOO_MANY_REQUESTS,
            Self::Threads(SpoolsError::Timeout) => StatusCode::GATEWAY_TIMEOUT,
            _ => StatusCode::BAD_GATEWAY,
        }
    }
}
