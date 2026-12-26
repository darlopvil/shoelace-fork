use std::{sync::Arc, time::SystemTimeError};

use actix_web::{
    error,
    http::{
        header::{ContentType, RETRY_AFTER},
        StatusCode,
    },
    HttpResponse, ResponseError,
};
use git_version::git_version;
use serde::{Deserialize, Serialize};
use spools::SpoolsError;
use tera::Context;
use thiserror::Error;
use tracing_log::log::SetLoggerError;

// Defines frontend errors
#[derive(Error, Debug)]
pub(crate) enum Error {
    #[error("{0}")]
    Threads(#[from] Arc<SpoolsError>),
    #[error("proxy failed: {0}")]
    Proxy(#[from] crate::proxy::Error),
    #[error("template failed to render: {0}")]
    Template(#[from] tera::Error),
    #[error("couldn't fetch time: {0}")]
    Time(#[from] SystemTimeError),
    #[error("couldn't start logger: {0}")]
    Logger(#[from] SetLoggerError),
    #[error("not found")]
    NotFound,
    #[error("too many requests. Try again in {0} seconds")]
    TooManyRequests(u64),
}

// Constructs the contents for an error page
#[derive(Debug, Deserialize, Serialize)]
struct ErrorResponse {
    base_url: String,
    status_code: String,
    error: String,
    rev: String,
}

// Plaintext error method
impl Error {
    pub(crate) fn into_plaintext(self) -> actix_web::Error {
        match self {
            Error::Threads(ref spools_err) => match **spools_err {
                SpoolsError::NotFound(_) => error::ErrorNotFound(self),
                SpoolsError::RateLimited => error::ErrorServiceUnavailable(self),
                SpoolsError::Timeout => error::ErrorGatewayTimeout(self),
                _ => error::ErrorInternalServerError(self),
            },
            Error::TooManyRequests(seconds) => {
                let response = HttpResponse::TooManyRequests()
                    .insert_header((RETRY_AFTER, seconds))
                    .body(self.to_string());
                error::InternalError::from_response(self, response).into()
            }
            _ => error::ErrorInternalServerError(self),
        }
    }
}

// Fancy error trait
impl error::ResponseError for Error {
    fn error_response(&self) -> HttpResponse {
        // Defines return values
        let body: String;
        let status_code: StatusCode;

        // Renders error template
        let template = crate::TEMPLATES
            .render(
                "common/error.html",
                &Context::from_serialize(ErrorResponse {
                    base_url: String::new(),
                    status_code: self.status_code().as_u16().to_string(),
                    error: self.to_string(),
                    rev: git_version!(
                        args = ["--always", "--dirty=-dirty"],
                        fallback = format!("v{}", env!("CARGO_PKG_VERSION"))
                    )
                    .to_string(), // Needs to be redefined, since in this scope we can't read application data
                })
                .map_err(Error::Template)
                .unwrap(),
            )
            .map_err(Error::Template);

        // Fallback in case the template fails to render.
        if let Ok(template_body) = template {
            body = template_body;
            status_code = self.status_code()
        } else {
            body = format!("{}\n{}", template.unwrap_err(), self);
            status_code = StatusCode::INTERNAL_SERVER_ERROR;
        }

        // Send response
        let mut response = HttpResponse::build(status_code);
        if let Error::TooManyRequests(seconds) = self {
            response.insert_header((RETRY_AFTER, *seconds));
        }

        response.insert_header(ContentType::html()).body(body)
    }

    // Map error codes
    fn status_code(&self) -> StatusCode {
        match self {
            Error::Threads(error) => match **error {
                SpoolsError::NotFound(_) => StatusCode::NOT_FOUND,
                SpoolsError::RateLimited => StatusCode::SERVICE_UNAVAILABLE,
                SpoolsError::Timeout => StatusCode::GATEWAY_TIMEOUT,
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            },
            Error::NotFound => StatusCode::NOT_FOUND,
            Error::TooManyRequests(_) => StatusCode::TOO_MANY_REQUESTS,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

// Handles non-existant routes
pub(crate) async fn not_found(front: bool) -> HttpResponse {
    // Will either serve a fancy or plaintext version, depending on whether the frontend is enabled
    if front {
        Error::NotFound.error_response()
    } else {
        HttpResponse::NotFound().body("not found")
    }
}
