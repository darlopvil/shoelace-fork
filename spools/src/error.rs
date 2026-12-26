use core::fmt;
use serde_json::Value;
use thiserror::Error;
use tracing::warn;

/// Error type for spools
#[derive(Error, Debug)]
pub enum SpoolsError {
    #[error("This {0} doesn't exist, or it's not on Threads anymore")]
    NotFound(Types),
    #[error("Threads sent an answer that couldn't be understood")]
    InvalidResponse,
    #[error("Threads refused to answer: {0}")]
    ResponseError(String),
    #[error("Couldn't connect to Threads")]
    RequestError(reqwest::Error),
    #[error("Couldn't connect to Threads")]
    SidecarError,
    #[error("Threads took too long to answer")]
    Timeout,
    #[error("Threads is limiting the requests of this instance. Try again in a few minutes")]
    RateLimited,
    #[error("Couldn't build the client for Threads")]
    ClientError,
    #[error("The \"{0}\" option for Threads isn't valid")]
    InvalidOption(&'static str),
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
            let error = error.without_url();
            warn!("Couldn't connect to Threads: {error:?}");
            SpoolsError::RequestError(error)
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

    pub(crate) fn deserialize_error(response: &Value) -> Self {
        let Some(errors) = response["errors"].as_array() else {
            return SpoolsError::InvalidResponse;
        };

        if errors.iter().any(is_rate_limit) {
            return SpoolsError::RateLimited;
        }

        let reasons: Vec<&str> = errors
            .iter()
            .map(|error| {
                ["summary", "message"]
                    .iter()
                    .find_map(|key| error[key].as_str())
                    .unwrap_or("unknown")
            })
            .collect();

        SpoolsError::ResponseError(reasons.join("; "))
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
            let error = SpoolsError::deserialize_error(&json!({"errors": [error]}));
            assert!(matches!(error, SpoolsError::RateLimited));
        }

        let other = json!({"errors": [{"message": "a field failed", "code": 1675030}]});
        let error = SpoolsError::deserialize_error(&other);
        assert!(matches!(error, SpoolsError::ResponseError(reason) if reason == "a field failed"));
    }
}
