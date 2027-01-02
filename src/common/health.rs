use crate::{proxy, ShoelaceData};
use actix_web::{
    http::{header::CACHE_CONTROL, StatusCode},
    web::Data,
    HttpResponse,
};
use serde::Serialize;
use spools::SpoolsError;
use std::{
    collections::{hash_map::DefaultHasher, HashSet},
    future::Future,
    hash::{Hash, Hasher},
    sync::{Arc, Mutex, PoisonError},
    time::Instant,
};

// A single failure says little, as it could be a slow answer or an odd post
const FAILURES: u32 = 2;

// Threads can also refuse to show anything by saying that it doesn't exist. This many different
// things in a row are too many to be a coincidence
const MISSING: usize = 10;

// How the latest requests to Threads went. It only takes note of those that visitors cause, and
// never says what they were for
#[derive(Debug, Default)]
pub(crate) struct Health {
    pub(crate) profiles: Area,
    // Posts of a profile that come after the ones in its page
    pub(crate) older: Area,
    pub(crate) posts: Area,
    pub(crate) searches: Area,
    pub(crate) media: Area,
}

#[derive(Debug, Default)]
pub(crate) struct Area(Mutex<State>);

#[derive(Debug, Default)]
struct State {
    worked: Option<Instant>,
    failed: Option<Instant>,
    // Since the last time that it worked
    failures: u32,
    limited: bool,
    error: String,
    missing: HashSet<u64>,
}

enum Outcome {
    Works,
    Missing,
    Limited(String),
    Fails(String),
}

#[derive(Debug, Serialize)]
struct Report {
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    // Seconds since then
    last_success: Option<u64>,
    last_failure: Option<u64>,
}

#[derive(Debug, Serialize)]
struct Summary {
    status: &'static str,
    reason: String,
    profiles: Report,
    older: Report,
    posts: Report,
    searches: Report,
    media: Report,
}

impl Area {
    // Waits for an answer of Threads, and takes note of how it went
    pub(crate) async fn watch<T>(
        &self,
        what: &str,
        answer: impl Future<Output = Result<T, SpoolsError>>,
    ) -> Result<T, SpoolsError> {
        let answer = answer.await;
        self.note(
            what,
            match &answer {
                Ok(_) => Outcome::Works,
                Err(error) => outcome(error),
            },
        );

        answer
    }

    // Same, for answers that came along with something else
    pub(crate) fn note_result(&self, what: &str, result: &Result<(), Arc<SpoolsError>>) {
        self.note(
            what,
            match result {
                Ok(()) => Outcome::Works,
                Err(error) => outcome(error),
            },
        );
    }

    // Same, for pictures and videos
    pub(crate) fn note_file<T>(&self, file: &str, answer: &Result<T, proxy::Error>) {
        self.note(
            file,
            match answer {
                Ok(_) => Outcome::Works,
                Err(proxy::Error::Threads(error)) => outcome(error),
                Err(error @ proxy::Error::Refused(429)) => Outcome::Limited(error.to_string()),
                Err(error @ proxy::Error::Refused(500..)) => Outcome::Fails(error.to_string()),
                // Links expire after some days, and readers can still ask for them
                Err(proxy::Error::Refused(_)) => Outcome::Missing,
                // Nothing to do with Threads, or about that file alone
                Err(_) => return,
            },
        );
    }

    fn note(&self, what: &str, outcome: Outcome) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Some(Instant::now());

        match outcome {
            Outcome::Works => {
                *state = State {
                    worked: now,
                    failed: state.failed,
                    ..State::default()
                }
            }
            Outcome::Missing => {
                if state.missing.len() < MISSING {
                    let mut hasher = DefaultHasher::new();
                    what.hash(&mut hasher);
                    state.missing.insert(hasher.finish());
                }
                if state.missing.len() == MISSING {
                    state.failed = now;
                }
            }
            Outcome::Limited(error) => {
                state.limited = true;
                state.failed = now;
                state.error = error;
            }
            Outcome::Fails(error) => {
                state.failures = state.failures.saturating_add(1);
                state.failed = now;
                state.error = error;
            }
        }
    }

    fn report(&self) -> Report {
        let state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let ago = |time: Option<Instant>| time.map(|time| time.elapsed().as_secs());

        let reason = if state.limited || state.failures >= FAILURES {
            Some(state.error.clone())
        } else if state.missing.len() >= MISSING {
            Some(format!(
                "Threads says that the last {MISSING} don't exist. It may be asking for an account"
            ))
        } else {
            None
        };

        Report {
            status: match (&reason, state.worked) {
                (Some(_), _) => "failing",
                (None, Some(_)) => "ok",
                (None, None) => "unknown",
            },
            reason,
            last_success: ago(state.worked),
            last_failure: ago(state.failed),
        }
    }
}

fn outcome(error: &SpoolsError) -> Outcome {
    match error {
        SpoolsError::NotFound(_) => Outcome::Missing,
        SpoolsError::RateLimited => Outcome::Limited(error.to_string()),
        _ => Outcome::Fails(error.to_string()),
    }
}

impl Health {
    fn summary(&self) -> Summary {
        let mut summary = Summary {
            status: "ok",
            reason: String::new(),
            profiles: self.profiles.report(),
            older: self.older.report(),
            posts: self.posts.report(),
            searches: self.searches.report(),
            media: self.media.report(),
        };

        let reasons: Vec<_> = [
            ("profiles", &summary.profiles),
            ("older posts", &summary.older),
            ("posts", &summary.posts),
            ("searches", &summary.searches),
            ("media", &summary.media),
        ]
        .into_iter()
        .filter_map(|(name, report)| Some(format!("{name}: {}", report.reason.as_ref()?)))
        .collect();

        if !reasons.is_empty() {
            summary.status = "failing";
            summary.reason = reasons.join(". ");
        }

        summary
    }
}

// Says whether Threads is answering, without asking it anything
pub(crate) async fn health(store: Data<ShoelaceData>) -> HttpResponse {
    let summary = store.health.summary();
    let status = if summary.status == "ok" {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };

    HttpResponse::build(status)
        .insert_header((CACHE_CONTROL, "no-store"))
        .json(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use spools::Types;

    fn missing() -> Result<(), SpoolsError> {
        Err(SpoolsError::NotFound(Types::User))
    }

    #[tokio::test]
    async fn fails_until_it_works_again() {
        let health = Health::default();
        let status = || health.summary().status;
        assert_eq!(health.summary().profiles.status, "unknown");
        assert_eq!(status(), "ok");

        let answer = |answer| health.profiles.watch("zuck", async { answer });
        answer(Ok(())).await.unwrap();
        assert_eq!(health.summary().profiles.status, "ok");

        // Once isn't enough
        answer(Err(SpoolsError::Timeout)).await.unwrap_err();
        assert_eq!(status(), "ok");
        answer(Err(SpoolsError::Timeout)).await.unwrap_err();
        let summary = health.summary();
        assert_eq!(summary.status, "failing");
        assert_eq!(summary.reason, "profiles: Threads took too long to answer");
        assert_eq!(summary.posts.status, "unknown");

        answer(Ok(())).await.unwrap();
        assert_eq!(status(), "ok");
        assert!(health.summary().profiles.last_failure.is_some());

        // Unless Threads says it clearly
        answer(Err(SpoolsError::RateLimited)).await.unwrap_err();
        assert_eq!(status(), "failing");
        assert!(!health.summary().reason.contains("zuck"));
    }

    #[tokio::test]
    async fn notices_when_nothing_exists() {
        let health = Health::default();
        for _ in 0..50 {
            let _ = health.profiles.watch("gone", async { missing() }).await;
        }
        assert_eq!(health.summary().status, "ok");

        for i in 1..MISSING {
            assert_eq!(health.summary().status, "ok");
            let name = i.to_string();
            let _ = health.profiles.watch(&name, async { missing() }).await;
        }
        assert_eq!(health.summary().status, "failing");

        let _ = health.profiles.watch("zuck", async { Ok(()) }).await;
        assert_eq!(health.summary().status, "ok");
    }

    #[test]
    fn old_links_are_not_failures() {
        let health = Health::default();
        let note = |error| health.media.note_file::<()>("a.jpg", &Err(error));

        for _ in 0..3 {
            note(proxy::Error::Refused(403));
            note(proxy::Error::TooLarge);
            note(proxy::Error::TooManyRequests(1));
        }
        assert_eq!(health.summary().media.status, "unknown");

        note(proxy::Error::Refused(503));
        note(proxy::Error::Threads(SpoolsError::SidecarError));
        assert_eq!(
            health.summary().reason,
            "media: Couldn't connect to Threads"
        );
    }
}
