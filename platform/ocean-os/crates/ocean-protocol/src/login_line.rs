//! Who is next at a login that was rate limited a moment ago.
//!
//! Twenty requests that wait for one limit used to go out together when it ended,
//! and most of them ran into the next one. Now the login has a line: one request goes
//! at a time, the oldest first, and everybody whom a person waits for goes before the
//! others. The next one goes once the last has its answer. The line is gone when a
//! request got through and nobody is behind it, so a login without a limit has none.
//!
//! The request loop in `retry.rs` is the only user. When a request has used up its
//! attempts at the limit, those behind it are refused with it: each of them would
//! only find out the same, one after the other. A program's request says nothing for
//! a person's, which always asks for itself.

use std::collections::BTreeMap;
use std::future::Future;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::Notify;
use tokio::time::{sleep_until, Instant};

use crate::retry::MAX_STATED_WAIT;
use crate::{Error, Model, StreamOptions};

/// How long one request holds up the others while its answer is on the way. A login
/// that is still limited says so faster than that.
const ANSWER_LIMIT: Duration = Duration::from_secs(5);
/// How long a limit is remembered when nobody asked after it.
const MEMORY: Duration = Duration::from_secs(60);

/// The smaller one goes first: people, and then who came first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Ticket {
    for_program: bool,
    number: u64,
}

/// A refusal that also counts for the requests behind the one that got it.
#[derive(Debug, Clone)]
pub(crate) struct Refusal {
    status: u16,
    body: String,
    retry_after: Option<Duration>,
}

impl Refusal {
    pub(crate) fn new(error: &Error, retry_after: Option<Duration>) -> Option<Self> {
        match error {
            Error::ProviderError { status, body } => Some(Self {
                status: *status,
                body: body.clone(),
                retry_after,
            }),
            _ => None,
        }
    }

    /// What it is for a request that was sent `attempts` times itself.
    pub(crate) fn after(self, attempts: u32) -> Error {
        Error::RetryExhausted {
            attempts,
            retry_after: self.retry_after,
            source: Box::new(Error::ProviderError {
                status: self.status,
                body: self.body,
            }),
        }
    }
}

struct Line {
    /// When the limit ends, as far as anybody knows.
    opens_at: Instant,
    /// Whose answer the others wait for, and since when.
    asking: Option<(Ticket, Instant)>,
    /// With the refusal that a request ahead has got for them.
    waiting: BTreeMap<Ticket, Option<Refusal>>,
}

impl Line {
    fn is_over(&self, now: Instant) -> bool {
        self.waiting.is_empty() && self.asking.is_none() && now >= self.opens_at + MEMORY
    }
}

/// By login. Hashed, so that no key stays here.
static LINES: Mutex<BTreeMap<u64, Line>> = Mutex::new(BTreeMap::new());
/// Something in a line changed.
static MOVED: Notify = Notify::const_new();

fn lines() -> MutexGuard<'static, BTreeMap<u64, Line>> {
    LINES.lock().unwrap_or_else(PoisonError::into_inner)
}

tokio::task_local! {
    /// The login of the request that is sent in this task, and whether it is a
    /// program's.
    static SENDER: (u64, bool);
}

/// Send `request` as whoever `options` name. Without a login it stands in no line.
pub(crate) async fn stand_in<T>(
    model: &Model,
    options: &StreamOptions,
    request: impl Future<Output = T>,
) -> T {
    let Some(key) = &options.api_key else {
        return request.await;
    };
    let meter = options.meter.as_ref();
    let for_program = !meter.is_some_and(|meter| meter.asker.for_person);
    let sender = (login_of(model, key), for_program);
    SENDER.scope(sender, request).await
}

fn login_of(model: &Model, key: &str) -> u64 {
    let mut login = DefaultHasher::new();
    (&model.provider, key).hash(&mut login);
    login.finish()
}

/// The place of one request, for all of its attempts. Dropping it gives it up.
pub(crate) struct Place {
    login: u64,
    ticket: Ticket,
    /// When it has stood here long enough and goes in any case, as it would
    /// without a line.
    patience: Instant,
}

impl Place {
    /// `None` when the request goes to no login.
    pub(crate) fn new() -> Option<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let (login, for_program) = SENDER.try_with(|sender| *sender).ok()?;
        Some(Self {
            login,
            ticket: Ticket {
                for_program,
                number: NEXT.fetch_add(1, Relaxed),
            },
            patience: Instant::now() + MAX_STATED_WAIT,
        })
    }

    /// Wait until the request may be sent. `on_wait` hears how long the limit still
    /// lasts, if it does. An error is the refusal of a request ahead.
    pub(crate) async fn wait(&self, on_wait: impl FnOnce(Duration)) -> Result<(), Refusal> {
        let mut on_wait = Some(on_wait);
        loop {
            // Made before the look, so that no move in between is missed.
            let moved = MOVED.notified();
            let now = Instant::now();
            let (look_again, limited_for) = {
                let mut lines = lines();
                let Some(line) = lines.get_mut(&self.login) else {
                    return Ok(());
                };
                if let Some(refusal) = line.waiting.remove(&self.ticket).flatten() {
                    return Err(refusal);
                }
                if now >= self.patience {
                    MOVED.notify_waiters();
                    return Ok(());
                }
                let answer = line.asking.map(|(_, since)| since + ANSWER_LIMIT);
                let free_at = answer.unwrap_or(now).max(line.opens_at);
                let is_next = line
                    .waiting
                    .keys()
                    .next()
                    .is_none_or(|next| self.ticket < *next);
                if is_next && free_at <= now {
                    line.asking = Some((self.ticket, now));
                    // The next one has a time to wait for now.
                    MOVED.notify_waiters();
                    return Ok(());
                }
                line.waiting.insert(self.ticket, None);
                // Only a move helps those further back.
                let look_again = if is_next { free_at } else { self.patience };
                (look_again.min(self.patience), line.opens_at - now)
            };
            if !limited_for.is_zero() {
                if let Some(on_wait) = on_wait.take() {
                    on_wait(limited_for);
                }
            }
            tokio::select! {
                () = moved => {}
                () = sleep_until(look_again) => {}
            }
        }
    }

    /// The login took the request.
    pub(crate) fn accepted(&self) {
        let mut lines = lines();
        if let Some(line) = lines.get_mut(&self.login) {
            let asked = line.asking.is_some_and(|(ticket, _)| ticket == self.ticket);
            if asked && line.waiting.is_empty() {
                lines.remove(&self.login);
            }
        }
    }

    /// The login refused the request because of a limit, so nobody asks for `wait`. The
    /// request keeps its place, unless it was the last attempt: then `last` has the
    /// refusal for those behind it.
    pub(crate) fn limited(&self, wait: Duration, last: Option<Refusal>) {
        let now = Instant::now();
        let opens_at = now + wait.min(MAX_STATED_WAIT);
        let mut lines = lines();
        lines.retain(|_, line| !line.is_over(now));
        let line = lines.entry(self.login).or_insert(Line {
            opens_at,
            asking: None,
            waiting: BTreeMap::new(),
        });
        line.opens_at = line.opens_at.max(opens_at);
        line.asking.take_if(|(ticket, _)| *ticket == self.ticket);
        if last.is_none() {
            line.waiting.insert(self.ticket, None);
        } else {
            let first = Ticket {
                number: 0,
                ..self.ticket
            };
            for (_, refusal) in line.waiting.range_mut(first..) {
                refusal.clone_from(&last);
            }
        }
        MOVED.notify_waiters();
    }

    /// The request failed for another reason and holds up nobody while it waits.
    pub(crate) fn step_aside(&self) {
        if let Some(line) = lines().get_mut(&self.login) {
            line.asking.take_if(|(ticket, _)| *ticket == self.ticket);
            line.waiting.remove(&self.ticket);
            MOVED.notify_waiters();
        }
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        self.step_aside();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use ocean_core::usage::{Asker, Login, Purpose};
    use tokio::task::JoinHandle;
    use tokio::time::sleep;
    use tokio_util::sync::CancellationToken;

    use super::*;
    use crate::retry::{with_retry_observed, Attempt, RetryConfig, RetryObserver};
    use crate::{Meter, MeterSink, Result};

    const PERSON: bool = true;
    const PROGRAM: bool = false;

    /// A login that takes 100 milliseconds for an answer.
    #[derive(Default)]
    struct Provider {
        /// How many requests it still refuses, and what wait it states.
        refusals: Mutex<(u32, Option<Duration>)>,
        /// What it got, with the milliseconds since the start.
        got: Mutex<Vec<(&'static str, u128)>>,
    }

    impl Provider {
        fn limited(times: u32, stated_secs: u64) -> Arc<Self> {
            let stated = Duration::from_secs(stated_secs);
            Arc::new(Self {
                refusals: Mutex::new((times, Some(stated))),
                ..Self::default()
            })
        }

        async fn answer(&self, name: &'static str, begin: Instant) -> Attempt<()> {
            let at = begin.elapsed().as_millis();
            self.got.lock().unwrap().push((name, at));
            sleep(Duration::from_millis(100)).await;
            let (left, stated) = &mut *self.refusals.lock().unwrap();
            if *left == 0 {
                return Attempt::Ok(());
            }
            *left -= 1;
            Attempt::refused(429, *stated, "slow down".into())
        }

        fn got(&self) -> Vec<(&'static str, u128)> {
            self.got.lock().unwrap().clone()
        }
    }

    fn model() -> Model {
        Model::codex("fixture", 8_192, 1_024)
    }

    fn options(key: &str, for_person: bool) -> StreamOptions {
        let asker = Asker {
            for_person,
            ..Asker::new(Purpose::Turn)
        };
        let login = Login {
            provider: "fixture".into(),
            key: None,
            label: None,
            pays: None,
        };
        StreamOptions {
            api_key: Some(key.into()),
            meter: Some(Meter {
                sink: MeterSink::new(|_| {}),
                asker,
                login,
            }),
            ..Default::default()
        }
    }

    /// Send a request that `provider` knows by `name`. The key is that of the test.
    fn ask(
        provider: &Arc<Provider>,
        key: &'static str,
        name: &'static str,
        for_person: bool,
    ) -> JoinHandle<Result<()>> {
        let provider = provider.clone();
        let begin = Instant::now();
        tokio::spawn(async move {
            let config = RetryConfig::default();
            let request = with_retry_observed(&config, None, None, |_| {
                let provider = provider.clone();
                async move { provider.answer(name, begin).await }
            });
            stand_in(&model(), &options(key, for_person), request).await
        })
    }

    async fn end(requests: Vec<JoinHandle<Result<()>>>) -> Vec<Result<()>> {
        let all = futures::future::join_all(requests);
        let all = tokio::time::timeout(Duration::from_secs(600), all).await;
        let all = all.expect("a request waits for good").into_iter();
        all.map(std::result::Result::unwrap).collect()
    }

    fn has_line(key: &str) -> bool {
        lines().contains_key(&login_of(&model(), key))
    }

    #[tokio::test(start_paused = true)]
    async fn after_a_limit_requests_go_one_at_a_time_and_a_persons_first() {
        const KEY: &str = "one at a time";
        let provider = Provider::limited(1, 2);
        let mut requests = vec![ask(&provider, KEY, "refused", PROGRAM)];
        sleep(Duration::from_millis(500)).await;
        requests.push(ask(&provider, KEY, "program", PROGRAM));
        requests.push(ask(&provider, KEY, "another", PROGRAM));
        sleep(Duration::from_millis(500)).await;
        requests.push(ask(&provider, KEY, "person", PERSON));
        assert!(end(requests).await.iter().all(Result::is_ok));
        let got = provider.got();
        let names: Vec<_> = got.iter().map(|(name, _)| *name).collect();
        assert_eq!(
            names,
            ["refused", "person", "refused", "program", "another"]
        );
        assert!(!has_line(KEY), "the limit is over");
        // Each one's clock starts when it is asked.
        let started = [0, 1_000, 0, 500, 500];
        let at: Vec<u128> = got.iter().zip(started).map(|(got, t)| got.1 + t).collect();
        assert!(at[1] >= 2_100, "before the limit ended: {at:?}");
        assert!(at[1..].windows(2).all(|two| two[1] >= two[0] + 100));
        assert!(at[4] < 3_000, "{at:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn without_a_limit_there_is_no_line() {
        const KEY: &str = "no limit";
        let provider = Arc::new(Provider::default());
        let requests = (0..20).map(|_| ask(&provider, KEY, "program", PROGRAM));
        assert!(end(requests.collect()).await.iter().all(Result::is_ok));
        assert!(provider.got().iter().all(|(_, at)| *at < 100));
        assert!(!has_line(KEY));
    }

    /// Both would only find out the same three times over.
    #[tokio::test(start_paused = true)]
    async fn the_last_refusal_of_a_program_counts_for_programs_and_not_for_a_person() {
        const KEY: &str = "given up";
        let provider = Provider::limited(3, 1);
        let mut requests = vec![ask(&provider, KEY, "first", PROGRAM)];
        sleep(Duration::from_millis(500)).await;
        requests.push(ask(&provider, KEY, "behind", PROGRAM));
        sleep(Duration::from_millis(1_800)).await;
        // The last attempt of the first one is on its way.
        assert_eq!(provider.got().len(), 3);
        requests.push(ask(&provider, KEY, "person", PERSON));
        let ended = end(requests).await;
        let names: Vec<_> = provider.got().iter().map(|(name, _)| *name).collect();
        assert_eq!(names, ["first", "first", "first", "person"]);
        assert!(ended[2].is_ok());
        for (error, own_attempts) in ended.into_iter().zip([3, 0]) {
            let error = error.unwrap_err();
            assert_eq!(error.failure().class, crate::FailureClass::RateLimited);
            assert_eq!(error.failure().resets_in, Some(Duration::from_secs(1)));
            let Error::RetryExhausted { attempts, .. } = error else {
                panic!("{error}");
            };
            assert_eq!(attempts, own_attempts);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_limit_that_lasts_too_long_keeps_nobody_from_hearing_of_it() {
        const KEY: &str = "for hours";
        let provider = Provider::limited(2, 7_200);
        let first = end(vec![ask(&provider, KEY, "program", PROGRAM)]).await;
        assert!(first[0].is_err());
        let person = end(vec![ask(&provider, KEY, "person", PERSON)]).await;
        assert!(person[0].is_err());
        assert_eq!(provider.got(), [("program", 0), ("person", 0)]);
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_that_does_not_come_holds_the_others_up_only_for_a_while() {
        const KEY: &str = "no answer";
        let provider = Provider::limited(1, 1);
        let refused = ask(&provider, KEY, "refused", PROGRAM);
        sleep(Duration::from_millis(500)).await;
        let silent = tokio::spawn(async {
            let config = RetryConfig::default();
            let request =
                with_retry_observed::<(), _, _>(&config, None, None, |_| std::future::pending());
            stand_in(&model(), &options(KEY, PERSON), request).await
        });
        end(vec![refused]).await.remove(0).unwrap();
        let at = provider.got()[1].1;
        assert!((6_100..6_300).contains(&at), "{at}");
        silent.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn whoever_waits_is_told_once_and_can_leave() {
        const KEY: &str = "cancelled";
        let provider = Provider::limited(1, 30);
        let refused = ask(&provider, KEY, "refused", PROGRAM);
        sleep(Duration::from_secs(10)).await;
        let told = Arc::new(Mutex::new(Vec::new()));
        let seen = told.clone();
        let observer = RetryObserver::new(move |notice| seen.lock().unwrap().push(notice));
        let cancel = CancellationToken::new();
        let person = {
            let cancel = cancel.clone();
            tokio::spawn(async move {
                let config = RetryConfig::default();
                let request = with_retry_observed(&config, Some(&cancel), Some(&observer), |_| {
                    std::future::ready(Attempt::Ok(()))
                });
                stand_in(&model(), &options(KEY, PERSON), request).await
            })
        };
        sleep(Duration::from_secs(1)).await;
        cancel.cancel();
        let left = end(vec![person]).await.remove(0);
        assert!(matches!(left, Err(Error::Cancelled)));
        let told = told.lock().unwrap().clone();
        assert_eq!(told.len(), 1, "{told:?}");
        assert_eq!(told[0].attempt, 1);
        assert!((20_000..=20_100).contains(&told[0].delay_ms), "{told:?}");
        end(vec![refused]).await.remove(0).unwrap();
        assert_eq!(provider.got()[1].1, 30_100, "the other keeps its place");
    }
}
