use crate::common::address;
use std::{sync::Arc, time::SystemTimeError};

use actix_web::{
    error::{InternalError, ResponseError},
    http::{
        header::{ContentType, LOCATION, RETRY_AFTER},
        StatusCode,
    },
    HttpRequest, HttpResponse, HttpResponseBuilder,
};
use git_version::git_version;
use serde::Serialize;
use serde_json::json;
use spools::SpoolsError;
use tera::Context;
use thiserror::Error;
use tracing_log::log::SetLoggerError;

// Seconds to wait when Threads doesn't say it. The cache leaves it alone for ten minutes
const RATE_LIMITED: u64 = 600;

// Defines frontend errors
#[derive(Error, Debug)]
pub(crate) enum Error {
    #[error("{0}")]
    Threads(#[from] Arc<SpoolsError>),
    #[error("Something went wrong in this instance: {0}")]
    Template(#[from] tera::Error),
    #[error("Something went wrong in this instance: {0}")]
    Time(#[from] SystemTimeError),
    #[error("Something went wrong in this instance: {0}")]
    Logger(#[from] SetLoggerError),
    #[error("There's nothing here")]
    NotFound,
    #[error("You have opened too many new pages. Try again in {0} seconds")]
    TooManyRequests(u64),
    #[error("Write a username, a link to Threads, or up to 100 characters to look for")]
    BadSearch,
}

impl Error {
    fn status(&self) -> StatusCode {
        match self {
            Error::Threads(error) => match **error {
                SpoolsError::NotFound(_) => StatusCode::NOT_FOUND,
                SpoolsError::RateLimited => StatusCode::SERVICE_UNAVAILABLE,
                SpoolsError::Timeout => StatusCode::GATEWAY_TIMEOUT,
                SpoolsError::InvalidResponse
                | SpoolsError::ResponseError(_)
                | SpoolsError::SidecarError
                | SpoolsError::RequestError(_) => StatusCode::BAD_GATEWAY,
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            },
            Error::NotFound => StatusCode::NOT_FOUND,
            Error::TooManyRequests(_) => StatusCode::TOO_MANY_REQUESTS,
            Error::BadSearch => StatusCode::BAD_REQUEST,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    // Response for this error, still without contents
    fn response(&self) -> HttpResponseBuilder {
        let mut response = HttpResponse::build(self.status());

        match self {
            Error::TooManyRequests(seconds) => {
                response.insert_header((RETRY_AFTER, *seconds));
            }
            Error::Threads(error) if matches!(**error, SpoolsError::RateLimited) => {
                response.insert_header((RETRY_AFTER, RATE_LIMITED));
            }
            _ => {}
        }

        response
    }

    pub(crate) fn into_plaintext(self) -> actix_web::Error {
        let response = self.response().body(self.to_string());
        InternalError::from_response(self, response).into()
    }

    pub(crate) fn into_json(self) -> actix_web::Error {
        let response = self.response().json(json!({
            "error": self.to_string(),
            "status": self.status().as_u16(),
        }));
        InternalError::from_response(self, response).into()
    }
}

// An error in a page, along with the address of the original one
#[derive(Debug)]
pub(crate) struct ErrorPage {
    error: Error,
    original: Option<String>,
}

impl ErrorPage {
    pub(crate) fn new(error: Error, original: Option<String>) -> Self {
        Self { error, original }
    }
}

impl<E: Into<Error>> From<E> for ErrorPage {
    fn from(error: E) -> Self {
        Self::new(error.into(), None)
    }
}

impl std::fmt::Display for ErrorPage {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        self.error.fmt(f)
    }
}

// Constructs the contents for an error page
#[derive(Debug, Serialize)]
struct ErrorResponse<'a> {
    base_url: &'a str,
    status_code: u16,
    error: String,
    original: Option<&'a str>,
    rev: String,
}

impl ResponseError for ErrorPage {
    fn status_code(&self) -> StatusCode {
        self.error.status()
    }

    fn error_response(&self) -> HttpResponse {
        let contents = ErrorResponse {
            base_url: "",
            status_code: self.status_code().as_u16(),
            error: self.to_string(),
            original: self.original.as_deref(),
            // Needs to be redefined, since in this scope we can't read application data
            rev: git_version!(
                args = ["--always", "--dirty=-dirty"],
                fallback = format!("v{}", env!("CARGO_PKG_VERSION"))
            )
            .to_string(),
        };
        let page = Context::from_serialize(contents)
            .and_then(|context| crate::TEMPLATES.render("common/error.html", &context));

        match page {
            Ok(page) => self
                .error
                .response()
                .insert_header(ContentType::html())
                .body(page),
            // Fallback in case the template fails to render
            Err(error) => HttpResponse::InternalServerError().body(format!("{error}\n{self}")),
        }
    }
}

// Handles non-existant routes. Threads has several for the same page, so they lead to the one here
pub(crate) async fn not_found(req: HttpRequest, front: bool) -> HttpResponse {
    if front {
        if let Some(path) = address::from_path(req.path()).filter(|path| path != req.path()) {
            return HttpResponse::TemporaryRedirect()
                .insert_header((LOCATION, path))
                .finish();
        }
    }

    // Will either serve a fancy or plaintext version, depending on whether the frontend is enabled
    if front {
        ErrorPage::from(Error::NotFound).error_response()
    } else {
        HttpResponse::NotFound().body(Error::NotFound.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use actix_web::{body::to_bytes, rt};
    use spools::Types;

    fn text(response: HttpResponse) -> String {
        let body = rt::System::new().block_on(to_bytes(response.into_body()));
        String::from_utf8(body.unwrap().to_vec()).unwrap()
    }

    #[test]
    fn errors_have_their_own_status() {
        let threads = |error| Error::from(Arc::new(error));

        for (error, status, wait) in [
            (threads(SpoolsError::NotFound(Types::User)), 404, None),
            (Error::NotFound, 404, None),
            (Error::TooManyRequests(7), 429, Some("7")),
            (threads(SpoolsError::InvalidResponse), 502, None),
            (threads(SpoolsError::ResponseError("no".into())), 502, None),
            (threads(SpoolsError::RateLimited), 503, Some("600")),
            (threads(SpoolsError::Timeout), 504, None),
            (threads(SpoolsError::ClientError), 500, None),
        ] {
            let message = error.to_string();
            let json = error.into_json().error_response();
            assert_eq!(json.status(), status, "{message}");
            let after = json.headers().get(RETRY_AFTER);
            assert_eq!(after.map(|wait| wait.to_str().unwrap()), wait, "{message}");
            assert_eq!(
                text(json),
                json!({"error": message, "status": status}).to_string()
            );
        }
    }

    #[test]
    fn pages_link_to_the_original() {
        let hostile = String::from("https://www.threads.com/@a\"><script>");
        let page = text(ErrorPage::new(Error::NotFound, Some(hostile)).error_response());
        assert!(page.contains("404") && page.contains("Open it on Threads"));
        assert!(!page.contains("<script>"));

        let page = text(ErrorPage::from(Error::NotFound).error_response());
        assert!(!page.contains("Open it on Threads"));
    }
}
