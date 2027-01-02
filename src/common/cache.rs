use crate::Error;
use spools::SpoolsError;
use std::{
    collections::HashMap,
    future::Future,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};
use tokio::sync::Mutex as AsyncMutex;
use tracing::warn;

// Most profiles, or posts, to remember. The ones nobody has opened for longer are forgotten first
const MAX_ENTRIES: usize = 500;

// How long to wait before asking again for something that doesn't exist, or that failed
const NOT_FOUND: Duration = Duration::from_secs(60);
const FAILED: Duration = Duration::from_secs(10);

// How long to leave Threads alone when it says that there have been too many requests. Insisting
// only makes it last longer
const RATE_LIMITED: Duration = Duration::from_secs(10 * 60);

// While Threads fails, what was already known can still be shown for this long
const MAX_AGE: Duration = Duration::from_secs(60 * 60);

// Remembers what Threads has answered, so that it doesn't get the same question again and again.
// Profiles and posts have a cache each, since Threads can limit one of them and not the other.
pub(crate) struct Cache<T> {
    entries: Mutex<HashMap<String, Entry<T>>>,
    paused_until: Mutex<Option<Instant>>,
}

struct Entry<T> {
    used: Instant,
    // Whoever holds this lock is the one asking Threads. The rest wait here for the answer
    answer: Arc<AsyncMutex<Answer<T>>>,
}

struct Answer<T> {
    value: Option<(Arc<T>, Instant)>,
    error: Option<Arc<SpoolsError>>,
    valid_until: Option<Instant>,
}

impl<T> Answer<T> {
    // The last copy, if it can still be shown
    fn old(&self) -> Option<Arc<T>> {
        self.value
            .as_ref()
            .filter(|(_, fetched)| fetched.elapsed() < MAX_AGE)
            .map(|(value, _)| value.clone())
    }
}

impl<T> Cache<T> {
    pub(crate) fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            paused_until: Mutex::new(None),
        }
    }

    // Returns what's known about a key, and only fetches it when that's older than `max_age`. Before
    // that, `charge` can refuse, and the visitor gets its error
    pub(crate) async fn get<F>(
        &self,
        key: &str,
        max_age: Duration,
        charge: impl FnOnce() -> Result<(), Error>,
        fetch: impl FnOnce() -> F,
    ) -> Result<Arc<T>, Error>
    where
        F: Future<Output = Result<T, SpoolsError>>,
    {
        if max_age.is_zero() {
            charge()?;
            return Ok(Arc::new(fetch().await.map_err(Arc::new)?));
        }

        let answer = self.entry(key);
        let mut answer = answer.lock().await;

        if answer.valid_until.is_none_or(|time| time <= Instant::now()) {
            let result = if self.pause_left().is_some() {
                Err(SpoolsError::RateLimited)
            } else {
                // Only this client has to wait, so it isn't remembered for the rest
                if let Err(error) = charge() {
                    return answer.old().ok_or(error);
                }
                fetch().await
            };
            self.update(&mut answer, result, max_age);
        }

        match (&answer.value, &answer.error) {
            (Some((value, _)), None) => Ok(value.clone()),
            (_, Some(error)) => answer.old().ok_or_else(|| error.clone().into()),
            (None, None) => Err(Arc::new(SpoolsError::InvalidResponse).into()),
        }
    }

    fn update(&self, answer: &mut Answer<T>, result: Result<T, SpoolsError>, max_age: Duration) {
        let now = Instant::now();

        let wait = match result {
            Ok(value) => {
                answer.value = Some((Arc::new(value), now));
                answer.error = None;
                max_age
            }
            Err(error) => {
                let wait = match error {
                    // It may have been deleted, so the old copy goes too
                    SpoolsError::NotFound(_) => {
                        answer.value = None;
                        NOT_FOUND
                    }
                    SpoolsError::RateLimited => self.pause_left().unwrap_or_else(|| self.pause()),
                    _ => FAILED,
                };
                if answer.value.is_some() {
                    warn!("Showing an old copy: {error}");
                }
                answer.error = Some(Arc::new(error));
                wait
            }
        };

        answer.valid_until = Some(now + wait);
    }

    fn entry(&self, key: &str) -> Arc<AsyncMutex<Answer<T>>> {
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();

        if let Some(entry) = entries.get_mut(key) {
            entry.used = now;
            return entry.answer.clone();
        }

        if entries.len() >= MAX_ENTRIES {
            let oldest = entries
                .iter()
                .min_by_key(|(_, entry)| entry.used)
                .map(|(key, _)| key.clone());

            if let Some(oldest) = oldest {
                entries.remove(&oldest);
            }
        }

        let answer = Arc::new(AsyncMutex::new(Answer {
            value: None,
            error: None,
            valid_until: None,
        }));
        entries.insert(
            key.to_string(),
            Entry {
                used: now,
                answer: answer.clone(),
            },
        );

        answer
    }

    fn pause(&self) -> Duration {
        warn!(
            "Threads is limiting this instance. Not asking again for {} minutes",
            RATE_LIMITED.as_secs() / 60
        );
        *self
            .paused_until
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Instant::now() + RATE_LIMITED);

        RATE_LIMITED
    }

    fn pause_left(&self) -> Option<Duration> {
        self.paused_until
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .and_then(|time| time.checked_duration_since(Instant::now()))
            .filter(|left| !left.is_zero())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::future::join_all;
    use spools::Types;
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    use tokio::time::sleep;

    const LONG: Duration = Duration::from_secs(60);
    const SHORT: Duration = Duration::from_millis(20);

    // Pretends to be Threads, and counts what it gets asked
    struct Threads(AtomicUsize);

    impl Threads {
        async fn answer(&self, error: Option<SpoolsError>) -> Result<usize, SpoolsError> {
            let count = self.0.fetch_add(1, SeqCst) + 1;
            sleep(Duration::from_millis(10)).await;
            error.map_or(Ok(count), Err)
        }

        fn asked(&self) -> usize {
            self.0.load(SeqCst)
        }
    }

    // Most tests have no limits
    async fn get<F: Future<Output = Result<usize, SpoolsError>>>(
        cache: &Cache<usize>,
        key: &str,
        max_age: Duration,
        fetch: impl FnOnce() -> F,
    ) -> Result<Arc<usize>, Arc<SpoolsError>> {
        match cache.get(key, max_age, || Ok(()), fetch).await {
            Ok(value) => Ok(value),
            Err(Error::Threads(error)) => Err(error),
            Err(error) => panic!("{error}"),
        }
    }

    #[tokio::test]
    async fn simultaneous_visits_share_a_request() {
        let (cache, threads) = (Cache::new(), Threads(AtomicUsize::new(0)));

        let visits = (0..50).map(|_| get(&cache, "ana", LONG, || threads.answer(None)));
        for visit in join_all(visits).await {
            assert_eq!(*visit.unwrap(), 1);
        }

        get(&cache, "eva", LONG, || threads.answer(None))
            .await
            .unwrap();
        assert_eq!(threads.asked(), 2);
    }

    #[tokio::test]
    async fn a_cancelled_visit_does_not_block_the_rest() {
        let (cache, threads) = (Cache::new(), Threads(AtomicUsize::new(0)));

        let gone = get(&cache, "ana", LONG, || threads.answer(None));
        assert!(tokio::time::timeout(Duration::from_millis(1), gone)
            .await
            .is_err());

        assert!(get(&cache, "ana", LONG, || threads.answer(None))
            .await
            .is_ok());
    }

    #[tokio::test]
    async fn refreshes_what_is_old() {
        let (cache, threads) = (Cache::new(), Threads(AtomicUsize::new(0)));

        for expected in [1, 2] {
            let value = get(&cache, "ana", SHORT, || threads.answer(None)).await;
            assert_eq!(*value.unwrap(), expected);
            sleep(SHORT * 2).await;
        }

        // Zero turns it off
        for expected in [3, 4] {
            let value = get(&cache, "ana", Duration::ZERO, || threads.answer(None)).await;
            assert_eq!(*value.unwrap(), expected);
        }
    }

    #[tokio::test]
    async fn failures_are_shared_too() {
        let (cache, threads) = (Cache::new(), Threads(AtomicUsize::new(0)));

        let visits = (0..50).map(|_| {
            get(&cache, "ana", LONG, || {
                threads.answer(Some(SpoolsError::Timeout))
            })
        });
        for visit in join_all(visits).await {
            assert!(matches!(*visit.unwrap_err(), SpoolsError::Timeout));
        }
        assert_eq!(threads.asked(), 1);
    }

    #[tokio::test]
    async fn shows_the_old_copy_while_threads_fails() {
        let (cache, threads) = (Cache::new(), Threads(AtomicUsize::new(0)));

        get(&cache, "ana", SHORT, || threads.answer(None))
            .await
            .unwrap();
        sleep(SHORT * 2).await;

        let failed = || threads.answer(Some(SpoolsError::Timeout));
        assert_eq!(*get(&cache, "ana", SHORT, failed).await.unwrap(), 1);
        assert_eq!(threads.asked(), 2);
    }

    #[tokio::test]
    async fn forgets_what_was_deleted() {
        let (cache, threads) = (Cache::new(), Threads(AtomicUsize::new(0)));

        get(&cache, "ana", SHORT, || threads.answer(None))
            .await
            .unwrap();
        sleep(SHORT * 2).await;

        for _ in 0..2 {
            let deleted = || threads.answer(Some(SpoolsError::NotFound(Types::User)));
            let error = get(&cache, "ana", SHORT, deleted).await.unwrap_err();
            assert!(matches!(*error, SpoolsError::NotFound(_)));
        }
        assert_eq!(threads.asked(), 2);
    }

    #[tokio::test]
    async fn a_rate_limit_stops_every_request() {
        let (cache, threads) = (Cache::new(), Threads(AtomicUsize::new(0)));

        get(&cache, "ana", SHORT, || threads.answer(None))
            .await
            .unwrap();
        sleep(SHORT * 2).await;

        let limited = || threads.answer(Some(SpoolsError::RateLimited));
        assert!(get(&cache, "eva", SHORT, limited).await.is_err());
        assert_eq!(threads.asked(), 2);

        let error = get(&cache, "leo", SHORT, || threads.answer(None)).await;
        assert!(matches!(*error.unwrap_err(), SpoolsError::RateLimited));
        assert_eq!(
            *get(&cache, "ana", SHORT, || threads.answer(None))
                .await
                .unwrap(),
            1
        );
        assert_eq!(threads.asked(), 2);
    }

    #[tokio::test]
    async fn never_grows_past_its_limit() {
        let cache = Cache::new();

        for i in 0..MAX_ENTRIES * 2 {
            get(&cache, "first", LONG, || async { Ok(0) })
                .await
                .unwrap();
            get(&cache, &i.to_string(), LONG, || async { Ok(i) })
                .await
                .unwrap();
        }

        let entries = cache.entries.lock().unwrap();
        assert_eq!(entries.len(), MAX_ENTRIES);
        assert!(entries.contains_key("first"));
    }

    #[tokio::test]
    async fn refusals_only_affect_one_client() {
        let (cache, threads) = (Cache::new(), Threads(AtomicUsize::new(0)));
        let visit = |allowed: Result<(), u64>| {
            cache.get(
                "ana",
                SHORT,
                move || allowed.map_err(Error::TooManyRequests),
                || threads.answer(None),
            )
        };

        assert!(matches!(
            visit(Err(7)).await,
            Err(Error::TooManyRequests(7))
        ));
        assert_eq!(*visit(Ok(())).await.unwrap(), 1);

        // What's already known is for everyone, even when it's old
        assert_eq!(*visit(Err(7)).await.unwrap(), 1);
        sleep(SHORT * 2).await;
        assert_eq!(*visit(Err(7)).await.unwrap(), 1);
        assert_eq!(*visit(Ok(())).await.unwrap(), 2);
    }
}
