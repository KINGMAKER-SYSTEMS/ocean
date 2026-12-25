//! Whether a failed model round is sent again, and after which wait.
//!
//! The request loop in `ocean-protocol` repeats a refused request. This rule
//! covers what that loop cannot: a reply that breaks off, a refusal inside a
//! reply, and a limit or an outage that outlasts the loop when finished work is
//! at stake. What a failure means comes from [`ocean_protocol::Error::failure`].
//!
//! | Failure                                                   | Sent again |
//! |-----------------------------------------------------------|------------|
//! | Any, once a native client has shown something             | Never      |
//! | Final for the login or the content, or a busy local model | Never      |
//! | A reply that breaks off or fails after visible output     | Once       |
//! | A limit, an overload or a failed connection               | Twice, and three times after long waits when finished rounds or a long wait are at stake |
//! | Any other, in the last round                              | Twice      |

use std::time::Duration;

use ocean_protocol::retry::{RetryReason, MAX_STATED_WAIT};
use ocean_protocol::{Error, FailureClass};

use crate::error::AgentError;

/// The waits before the attempts after the first. A longer wait that the server
/// states takes the place of one.
const WAITS: [Duration; 5] = [
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(30),
    Duration::from_secs(60),
    Duration::from_secs(60),
];
/// How many of [`WAITS`] every round has. The long ones are only for a turn that
/// would lose finished rounds.
const QUICK: usize = 2;
/// The most that a round of such a turn waits in all. Any other round waits at
/// most [`MAX_STATED_WAIT`], so that failover comes soon.
const MAX_PATIENCE: Duration = Duration::from_secs(300);

/// The next attempt of a round.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Retry {
    pub delay: Duration,
    pub max_attempts: u32,
    /// Fixed words, never the provider's own.
    pub reason: &'static str,
    /// Send one request, without the request loop's own repeats.
    pub single_request: bool,
}

/// The attempts of one round so far.
pub(crate) struct RoundRetry {
    work_at_stake: bool,
    last_round: bool,
    /// Failed attempts.
    pub attempt: u32,
    /// How many of [`WAITS`] are used up.
    step: usize,
    waited: Duration,
    replayed: bool,
}

impl RoundRetry {
    /// `work_at_stake`: the turn would lose finished rounds or hours of waiting, and
    /// can wait for the provider.
    pub(crate) fn new(work_at_stake: bool, last_round: bool) -> Self {
        Self {
            work_at_stake,
            last_round,
            attempt: 0,
            step: 0,
            waited: Duration::ZERO,
            replayed: false,
        }
    }

    /// The next attempt after one failed with `error`, or `None` to give up.
    /// `visible`: that attempt showed text or thinking. `native_started`: a
    /// native client showed anything or ran a tool, whose effects a new attempt
    /// would repeat.
    pub(crate) fn after(
        &mut self,
        error: &AgentError,
        visible: bool,
        native_started: bool,
    ) -> Option<Retry> {
        self.attempt += 1;
        let error = match error {
            _ if native_started => return None,
            AgentError::IdleTimeout { .. } => return self.replay("provider idle stall", None),
            AgentError::Timeout { .. } | AgentError::NativeTimeout { .. } => {
                return self.replay("provider total ceiling", None)
            }
            AgentError::Provider(Error::StreamDropped(_)) => {
                return self.replay("stream dropped", None)
            }
            // A request error means that no answer came at all.
            AgentError::Provider(Error::Http(error)) if !error.is_request() => {
                return self.replay("stream dropped", None)
            }
            // Another copy would only queue behind the work already on that
            // server. Failover can answer now.
            AgentError::Provider(error) if error.is_local_unavailable() => return None,
            AgentError::Provider(error) => error,
            _ => return None,
        };
        let failure = error.failure();
        let reason = RetryReason::classify(error).as_str();
        let steps = match failure.class {
            FailureClass::RateLimited | FailureClass::Overloaded | FailureClass::Unreachable => {
                if visible {
                    return self.replay(reason, failure.resets_in);
                }
                // The request loop has already used up the quick attempts.
                if matches!(error, Error::RetryExhausted { .. }) {
                    self.step = self.step.max(QUICK);
                }
                if self.work_at_stake && failure.wait_helps {
                    WAITS.len()
                } else {
                    QUICK
                }
            }
            FailureClass::BadRequest | FailureClass::Other if self.last_round && !visible => QUICK,
            _ => return None,
        };
        let wait = *WAITS[..steps].get(self.step)?;
        let left = steps - self.step;
        self.step += 1;
        self.again(reason, wait, failure.resets_in, left)
    }

    /// The one attempt that a round gets after a reply that broke off, also when
    /// some of it was already visible.
    fn replay(&mut self, reason: &'static str, stated: Option<Duration>) -> Option<Retry> {
        if std::mem::replace(&mut self.replayed, true) {
            return None;
        }
        self.step = self.step.max(QUICK);
        self.again(reason, WAITS[0], stated, 1)
    }

    fn again(
        &mut self,
        reason: &'static str,
        wait: Duration,
        stated: Option<Duration>,
        left: usize,
    ) -> Option<Retry> {
        let delay = wait.max(stated.unwrap_or_default());
        self.waited = self.waited.saturating_add(delay);
        let limit = if self.work_at_stake {
            MAX_PATIENCE
        } else {
            MAX_STATED_WAIT
        };
        (self.waited <= limit).then_some(Retry {
            delay,
            max_attempts: self.attempt + left as u32,
            reason,
            single_request: self.step > QUICK,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(status: u16, body: &str) -> AgentError {
        AgentError::Provider(Error::ProviderError {
            status,
            body: body.into(),
        })
    }

    /// The error of a request loop that gave up, with the wait stated last.
    fn exhausted(status: u16, body: &str, secs: Option<u64>) -> AgentError {
        AgentError::Provider(Error::RetryExhausted {
            attempts: 8,
            retry_after: secs.map(Duration::from_secs),
            source: Box::new(Error::ProviderError {
                status,
                body: body.into(),
            }),
        })
    }

    fn overloaded() -> AgentError {
        refused(529, "overloaded")
    }

    fn dropped() -> AgentError {
        AgentError::Provider(Error::StreamDropped("cut".into()))
    }

    /// The error of a request loop that never reached the provider.
    fn offline() -> AgentError {
        let error = reqwest::Client::new().get("nowhere").build().unwrap_err();
        AgentError::Provider(Error::RetryExhausted {
            attempts: 8,
            retry_after: None,
            source: Box::new(error.into()),
        })
    }

    /// The same without a request loop, as from a hub that is restarting.
    async fn refused_connection() -> AgentError {
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", closed.local_addr().unwrap());
        drop(closed);
        AgentError::Provider(reqwest::get(url).await.unwrap_err().into())
    }

    fn first_round() -> RoundRetry {
        RoundRetry::new(false, false)
    }

    fn later_round() -> RoundRetry {
        RoundRetry::new(true, false)
    }

    fn last_round() -> RoundRetry {
        RoundRetry::new(true, true)
    }

    /// The waits in milliseconds until the round gives up, when every attempt
    /// fails the same way without output.
    fn waits(mut retry: RoundRetry, error: &AgentError) -> Vec<u128> {
        std::iter::from_fn(|| retry.after(error, false, false))
            .map(|retry| retry.delay.as_millis())
            .collect()
    }

    #[tokio::test]
    async fn long_waits_are_for_finished_rounds_only() {
        for error in [
            overloaded(),
            refused(429, "slow down"),
            refused_connection().await,
        ] {
            assert_eq!(waits(first_round(), &error), [500, 1_000]);
            assert_eq!(
                waits(later_round(), &error),
                [500, 1_000, 30_000, 60_000, 60_000]
            );
        }
        for error in [exhausted(429, "slow down", None), offline()] {
            assert_eq!(waits(first_round(), &error), [0; 0]);
            assert_eq!(waits(later_round(), &error), [30_000, 60_000, 60_000]);
        }
    }

    #[test]
    fn a_long_wait_ends_in_a_single_request() {
        let mut retry = later_round();
        let next: Vec<_> = std::iter::from_fn(|| retry.after(&overloaded(), false, false))
            .map(|retry| (retry.max_attempts, retry.single_request))
            .collect();
        assert_eq!(
            next,
            [(6, false), (6, false), (6, true), (6, true), (6, true)]
        );
        assert_eq!(
            first_round().after(&refused(429, ""), false, false),
            Some(Retry {
                delay: WAITS[0],
                max_attempts: 3,
                reason: "rate limited",
                single_request: false,
            })
        );
    }

    /// A stated wait takes the place of a shorter one, within a limit for the
    /// whole round.
    #[test]
    fn a_stated_wait_is_obeyed_within_the_limit_of_the_round() {
        for (secs, expected) in [
            (5, &[30_000, 60_000, 60_000][..]),
            (45, &[45_000, 60_000, 60_000]),
            (100, &[100_000, 100_000, 100_000]),
            (200, &[200_000]),
            (301, &[]),
        ] {
            let error = exhausted(429, "slow down", Some(secs));
            assert_eq!(waits(later_round(), &error), expected, "{secs}");
            assert_eq!(waits(first_round(), &error), [0; 0], "{secs}");
        }
        // Inside a reply, where no request loop has seen the refusal.
        for (secs, expected) in [(20, &[20_000, 20_000][..]), (40, &[40_000]), (61, &[])] {
            let body = format!(
                r#"{{"error":{{"code":"rate_limit_exceeded","message":"Please try again in {secs}s."}}}}"#
            );
            let error = refused(429, &body);
            assert_eq!(waits(first_round(), &error), expected, "{secs}");
        }
    }

    #[test]
    fn what_waiting_does_not_lift_gets_no_long_wait() {
        let fair_use = r#"{"error":{"code":"1313"}}"#;
        assert_eq!(waits(later_round(), &refused(429, fair_use)), [500, 1_000]);
        assert_eq!(
            waits(later_round(), &exhausted(429, fair_use, None)),
            [0; 0]
        );
        let unwanted = AgentError::Provider(Error::RetryExhausted {
            attempts: 1,
            retry_after: Some(ocean_protocol::retry::NEVER),
            source: Box::new(Error::ProviderError {
                status: 503,
                body: "unavailable".into(),
            }),
        });
        assert_eq!(waits(later_round(), &unwanted), [0; 0]);
    }

    #[test]
    fn final_failures_are_sent_once_even_in_the_last_round() {
        let local = format!("{}m is busy", ocean_protocol::error::LOCAL_UNAVAILABLE);
        for error in [
            refused(429, "usage_limit_reached"),
            refused(402, ""),
            refused(401, ""),
            refused(429, r#"{"error":{"code":"1311"}}"#),
            refused(400, r#"{"error":{"code":"content_policy_violation"}}"#),
            refused(503, &local),
            AgentError::Provider(Error::Cancelled),
            AgentError::Cancelled,
        ] {
            assert_eq!(waits(last_round(), &error), [0; 0], "{error}");
        }
    }

    /// The last round holds the answer to all the work before it.
    #[test]
    fn only_the_last_round_repeats_any_other_failure() {
        for error in [
            refused(400, "bad request"),
            AgentError::Provider(Error::InvalidResponse("garbage".into())),
        ] {
            assert_eq!(waits(later_round(), &error), [0; 0], "{error}");
            assert_eq!(waits(last_round(), &error), [500, 1_000], "{error}");
            assert_eq!(last_round().after(&error, true, false), None, "{error}");
        }
    }

    #[test]
    fn a_round_is_replayed_once_after_visible_output() {
        for error in [
            overloaded(),
            refused(429, "slow down"),
            dropped(),
            AgentError::IdleTimeout { secs: 60 },
            AgentError::Timeout { secs: 60 },
        ] {
            let mut retry = later_round();
            let replay = retry.after(&error, true, false).expect("one replay");
            assert_eq!((replay.delay, replay.max_attempts), (WAITS[0], 2));
            assert!(!replay.single_request);
            assert_eq!(retry.after(&error, true, false), None, "{error}");
        }
    }

    /// An outage that cuts off a reply also refuses the attempts after it. They
    /// show nothing, so finished rounds are still worth the wait.
    #[tokio::test]
    async fn what_follows_a_replay_can_be_waited_out() {
        for error in [offline(), overloaded(), refused_connection().await] {
            let mut retry = later_round();
            retry.after(&dropped(), true, false).expect("one replay");
            let next = retry.after(&error, false, false).expect("a long wait");
            assert_eq!((next.delay, next.single_request), (WAITS[QUICK], true));
            assert_eq!(retry.after(&dropped(), false, false), None);

            let mut retry = first_round();
            retry.after(&dropped(), true, false).expect("one replay");
            assert_eq!(retry.after(&error, false, false), None, "{error}");
        }
    }

    #[test]
    fn native_work_is_never_repeated() {
        for error in [
            overloaded(),
            dropped(),
            AgentError::NativeTimeout { secs: 60 },
        ] {
            assert_eq!(last_round().after(&error, false, true), None, "{error}");
        }
    }
}
