use core::fmt;
use serde_json::Value;
use std::fmt::Write;
use thiserror::Error;

/// Error type for spools
#[derive(Error, Debug)]
pub enum SpoolsError {
    #[error("{0} not found")]
    NotFound(Types),
    #[error("endpoint returned invalid response")]
    InvalidResponse,
    #[error("endpoint returned the following errors: {0}")]
    ResponseError(String),
    #[error("unable to fetch request: {0}")]
    RequestError(reqwest::Error),
    #[error("Threads took too long to answer")]
    Timeout,
    #[error("Threads is limiting the requests of this instance. Try again in a few minutes")]
    RateLimited,
    #[error("couldn't build client")]
    ClientError,
}

/// Possible objects to be fetched on a request. Used for errors.
#[derive(Debug)]
pub enum Types {
    Post,
    User,
}

impl fmt::Display for Types {
    fn fmt(&self, f: &mut fmt::Formatter) -> std::fmt::Result {
        let out = match self {
            Types::Post => "post",
            Types::User => "user",
        };

        write!(f, "{}", out)
    }
}

impl SpoolsError {
    /// For requests that got no response. The URL is left out, since it can include what the
    /// visitor is reading
    pub(crate) fn from_request(error: reqwest::Error) -> Self {
        if error.is_timeout() {
            SpoolsError::Timeout
        } else {
            SpoolsError::RequestError(error.without_url())
        }
    }

    /// For responses that couldn't be read
    pub(crate) fn from_body(error: reqwest::Error) -> Self {
        if error.is_timeout() {
            SpoolsError::Timeout
        } else {
            SpoolsError::InvalidResponse
        }
    }

    pub(crate) fn deserialize_error(response: Value) -> Self {
        let maybe_error = response.pointer("/errors");

        if let Some(Value::Array(error_array)) = maybe_error {
            if error_array.iter().any(is_rate_limit) {
                return SpoolsError::RateLimited;
            }

            SpoolsError::ResponseError(error_array.iter().fold(String::new(), |mut out, err| {
                let _ = write!(
                    out,
                    "{};",
                    err.pointer("/summary")
                        .unwrap_or(&Value::Null)
                        .as_str()
                        .to_owned()
                        .unwrap_or_default()
                );

                out
            }))
        } else {
            SpoolsError::InvalidResponse
        }
    }
}

/// Whether Threads complains about the amount of requests
fn is_rate_limit(error: &Value) -> bool {
    let says = |key: &str| {
        error[key]
            .as_str()
            .is_some_and(|text| text.to_lowercase().contains("rate limit"))
    };

    error["code"] == 1675004 || says("message") || says("summary")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn recognizes_rate_limits() {
        for error in [
            json!({"code": 1675004}),
            json!({"message": "Rate limit exceeded"}),
            json!({"summary": "Rate limit exceeded", "code": 1}),
        ] {
            let error = SpoolsError::deserialize_error(json!({"errors": [error]}));
            assert!(matches!(error, SpoolsError::RateLimited));
        }

        let other = json!({"errors": [{"message": "a field failed", "code": 1675030}]});
        let error = SpoolsError::deserialize_error(other);
        assert!(matches!(error, SpoolsError::ResponseError(_)));
    }
}
