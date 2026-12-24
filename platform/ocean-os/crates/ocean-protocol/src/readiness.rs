//! Observe real provider turns without probing or depending on provider storage.

use std::{fmt, sync::Arc};

use futures::StreamExt;

use crate::{
    AssistantMessageEvent, AssistantMessageEventStream, Error, FailureClass, Model, Result,
    StreamOptions,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadinessReason {
    Unauthenticated,
    NoBalance,
    NoSubscription,
    QuotaExhausted,
    /// A rate limit that outlasted the whole retry loop. Short cooling, unless
    /// the provider stated a longer wait: per-minute limits clear on their own,
    /// so this must not hide the model for long — but the next turn should route
    /// around it instead of burning another full retry loop on a provider that
    /// just refused eight times.
    RateLimited,
}

/// How long a [`ReadinessReason::RateLimited`] observation cools the account at
/// least.
pub const RATE_LIMIT_COOLING_SECS: i64 = 90;

/// How long a spent quota or balance rests the account when the provider
/// stated no reset. Set explicitly: the refusal store reads a missing time as
/// its own, much longer, cap.
const SPENT_COOLING_SECS: i64 = 30 * 60;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadinessObservation {
    pub reason: ReadinessReason,
    pub model_scoped: bool,
    /// Provider reset time in Unix seconds.
    pub ready_again_at: Option<i64>,
}

type ObserverFn =
    dyn Fn(&str, &str, Option<ReadinessObservation>) -> std::io::Result<()> + Send + Sync;

#[derive(Clone)]
pub struct ReadinessObserver(Arc<ObserverFn>);

impl ReadinessObserver {
    pub fn new(
        observer: impl Fn(&str, &str, Option<ReadinessObservation>) -> std::io::Result<()>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        Self(Arc::new(observer))
    }
}

impl fmt::Debug for ReadinessObserver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ReadinessObserver")
    }
}

fn classify(error: &Error, model: &str) -> Option<ReadinessObservation> {
    let Error::ProviderError { status, body } = error.root() else {
        return None;
    };
    // Refused content says nothing about the account, and the body can quote it.
    if error.failure().class == FailureClass::Declined {
        return None;
    }
    let status = *status;
    if status == 429 {
        return classify_limit(error, body);
    }
    let body = body.to_ascii_lowercase();
    let mentions = |words: &[&str]| words.iter().any(|word| body.contains(word));
    let model_specific = mentions(&[
        "model_not_found",
        "unknown model",
        "model not found",
        "model_not_supported",
        "unsupported model",
    ]) || (body.contains(&model.to_ascii_lowercase())
        && mentions(&["permission", "access", "plan", "not available"]));
    let ready_again_at = crate::error::quota_reset_secs(&body)
        .map(|seconds| (crate::now_ms() / 1_000).saturating_add(seconds as i64));
    let reason = if crate::error::quota_exhausted_body(&body) && ready_again_at.is_some() {
        ReadinessReason::QuotaExhausted
    } else {
        match status {
            401 => ReadinessReason::Unauthenticated,
            403 if mentions(&[
                "authentication",
                "invalid api key",
                "invalid_api_key",
                "invalid token",
                "invalid credential",
            ]) =>
            {
                ReadinessReason::Unauthenticated
            }
            402 => ReadinessReason::NoBalance,
            403 if mentions(&["balance", "billing", "payment", "credit"]) => {
                ReadinessReason::NoBalance
            }
            403 if mentions(&["subscription", "permission", "access", "plan"]) => {
                ReadinessReason::NoSubscription
            }
            400 | 403 | 404 if model_specific => ReadinessReason::NoSubscription,
            _ => return None,
        }
    };
    Some(ReadinessObservation {
        reason,
        model_scoped: model_specific && reason == ReadinessReason::NoSubscription,
        ready_again_at,
    })
}

/// A 429, read from the failure table.
fn classify_limit(error: &Error, body: &str) -> Option<ReadinessObservation> {
    let now = crate::now_ms() / 1_000;
    let failure = error.failure();
    let resets_at = failure
        .resets_in
        .map(|wait| now.saturating_add_unsigned(wait.as_secs()));
    // Z.AI states its reset only inside the message ("Your limit will reset
    // at ..."), in no documented format or time zone. It is not parsed, so the
    // default applies.
    let spent_until = Some(resets_at.unwrap_or(now.saturating_add(SPENT_COOLING_SECS)));
    let (reason, model_scoped, ready_again_at) = match failure.class {
        FailureClass::QuotaSpent => (
            ReadinessReason::QuotaExhausted,
            // Google names the quotas it counts per model.
            body.contains("PerModel"),
            spent_until,
        ),
        FailureClass::NoBalance => (ReadinessReason::NoBalance, false, spent_until),
        FailureClass::ModelUnavailable => (ReadinessReason::NoSubscription, true, resets_at),
        // A 429 that survived the full retry loop is no longer a
        // per-minute blip: the account is being refused right now.
        // Cool it briefly so the next turn reroutes at selection time
        // (and the picker shows why) instead of repeating the wait.
        _ if matches!(error, Error::RetryExhausted { .. }) => (
            ReadinessReason::RateLimited,
            false,
            resets_at.max(Some(now.saturating_add(RATE_LIMIT_COOLING_SECS))),
        ),
        _ => return None,
    };
    Some(ReadinessObservation {
        reason,
        model_scoped,
        ready_again_at,
    })
}

async fn record(
    observer: ReadinessObserver,
    credential: String,
    model: String,
    observation: Option<ReadinessObservation>,
) {
    let persisted =
        tokio::task::spawn_blocking(move || (observer.0)(&credential, &model, observation)).await;
    if !matches!(persisted, Ok(Ok(()))) {
        tracing::warn!("could not persist provider readiness observation");
    }
}

pub(crate) async fn observe(
    model: &Model,
    options: &StreamOptions,
    result: Result<AssistantMessageEventStream>,
) -> Result<AssistantMessageEventStream> {
    let (Some(credential), Some(_provider), Some(observer)) = (
        options.api_key.as_deref(),
        options.readiness_provider.as_deref(),
        options.readiness_observer.clone(),
    ) else {
        return result;
    };
    let credential = credential.to_owned();
    let model_id = model.id.clone();
    match result {
        Err(error) => {
            if let Some(observation) = classify(&error, &model_id) {
                record(observer, credential, model_id, Some(observation)).await;
            }
            Err(error)
        }
        Ok(mut stream) => Ok(Box::pin(async_stream::stream! {
            while let Some(event) = stream.next().await {
                match &event {
                    Ok(AssistantMessageEvent::Done { .. }) => {
                        record(observer.clone(), credential.clone(), model_id.clone(), None).await;
                    }
                    Err(error) => {
                        if let Some(observation) = classify(error, &model_id) {
                            record(observer.clone(), credential.clone(), model_id.clone(), Some(observation)).await;
                        }
                    }
                    _ => {}
                }
                yield event;
            }
        })),
    }
}

#[cfg(test)]
mod tests {
    use std::{sync::Mutex, time::Duration};

    use super::*;

    #[test]
    fn classifies_only_durable_account_refusals() {
        for (status, body, expected) in [
            (
                401,
                "invalid_api_key",
                Some(ReadinessReason::Unauthenticated),
            ),
            (
                402,
                "insufficient_balance_error",
                Some(ReadinessReason::NoBalance),
            ),
            (
                403,
                "subscription denied",
                Some(ReadinessReason::NoSubscription),
            ),
            (
                403,
                "model_not_supported",
                Some(ReadinessReason::NoSubscription),
            ),
            (
                403,
                "invalid_api_key",
                Some(ReadinessReason::Unauthenticated),
            ),
            (403, "content_filter", None),
            (
                403,
                r#"{"error":{"code":403,"metadata":{"error_type":"content_policy_violation","flagged_input":"a billing plan"}}}"#,
                None,
            ),
            (
                403,
                r#"{"error":{"code":403,"message":"an access plan","metadata":{"error_type":"refusal"}}}"#,
                None,
            ),
            (
                403,
                r#"{"error":{"code":403,"message":"billing is not active"}}"#,
                Some(ReadinessReason::NoBalance),
            ),
            // A single 429 is a per-minute blip; never durable on its own.
            (429, "rate_limit_error", None),
            (500, "billing", None),
        ] {
            let error = Error::ProviderError {
                status,
                body: body.into(),
            };
            assert_eq!(classify(&error, "model-a").map(|r| r.reason), expected);
        }
        let wrapped = Error::RetryExhausted {
            attempts: 3,
            retry_after: None,
            source: Box::new(Error::ProviderError {
                status: 403,
                body: "model-a access denied".into(),
            }),
        };
        assert!(classify(&wrapped, "model-a").unwrap().model_scoped);
    }

    #[test]
    fn rate_limit_that_outlasts_the_retry_loop_cools_briefly() {
        // Anthropic's subscription-off 429 carries no reset time and no
        // quota marker. After the full retry loop it must still be recorded,
        // provider-wide, with a short horizon — so the next turn reroutes at
        // selection instead of spending another minute on the same wall.
        let cooled_for = |retry_after| {
            let before = crate::now_ms() / 1_000;
            let exhausted = Error::RetryExhausted {
                attempts: 8,
                retry_after,
                source: Box::new(Error::ProviderError {
                    status: 429,
                    body: r#"{"type":"error","error":{"type":"rate_limit_error","message":"This request would exceed your account's rate limit. Please try again later."}}"#.into(),
                }),
            };
            let observation = classify(&exhausted, "claude-opus-5-5").expect("recorded");
            assert_eq!(observation.reason, ReadinessReason::RateLimited);
            assert!(
                !observation.model_scoped,
                "cools the account, not one model"
            );
            observation.ready_again_at.expect("short horizon") - before
        };
        let short = RATE_LIMIT_COOLING_SECS..=RATE_LIMIT_COOLING_SECS + 5;
        assert!(short.contains(&cooled_for(None)));
        assert!(short.contains(&cooled_for(Some(Duration::from_secs(5)))));
        // A limit that lasts for hours keeps its own horizon.
        let hours = cooled_for(Some(Duration::from_secs(4 * 3_600)));
        assert!((14_400..=14_405).contains(&hours), "{hours}");

        let before = crate::now_ms() / 1_000;
        // A quota 429 with a reset time keeps its longer, provider-supplied horizon.
        let quota = Error::RetryExhausted {
            attempts: 8,
            retry_after: None,
            source: Box::new(Error::ProviderError {
                status: 429,
                body: r#"{"error":{"type":"usage_limit_reached","resets_in_seconds":3600}}"#.into(),
            }),
        };
        let observation = classify(&quota, "gpt-6-astra").expect("recorded");
        assert_eq!(observation.reason, ReadinessReason::QuotaExhausted);
        assert!(observation.ready_again_at.unwrap() >= before + 3_600);
    }

    /// A spent quota or balance with no stated reset is remembered for 30
    /// minutes. A missing time would become the refusal store's 6-hour cap.
    #[test]
    fn a_spent_account_without_a_reset_is_recorded_for_thirty_minutes() {
        let gemini = r#"{"error":{"code":429,"status":"RESOURCE_EXHAUSTED","details":[{
            "@type":"type.googleapis.com/google.rpc.QuotaFailure",
            "violations":[{"quotaId":"GenerateRequestsPerDayPerProjectPerModel-FreeTier"}]}]}}"#;
        for (body, reason, model_scoped) in [
            (
                r#"{"error":{"code":"1113","message":"Insufficient balance"}}"#,
                ReadinessReason::NoBalance,
                false,
            ),
            (
                r#"{"error":{"code":"1310","message":"Your limit will reset at 2026-12-29 08:00:00"}}"#,
                ReadinessReason::QuotaExhausted,
                false,
            ),
            // Google counts this quota per model.
            (gemini, ReadinessReason::QuotaExhausted, true),
        ] {
            let before = crate::now_ms() / 1_000;
            let error = Error::ProviderError {
                status: 429,
                body: body.into(),
            };
            let observation = classify(&error, "model-a").expect("recorded");
            assert_eq!(observation.reason, reason, "{body}");
            assert_eq!(observation.model_scoped, model_scoped, "{body}");
            let ready_again_at = observation.ready_again_at.expect("a stated time");
            assert!(
                (before + 1_800..=before + 1_805).contains(&ready_again_at),
                "{body}"
            );
        }
    }

    #[test]
    fn a_429_for_a_model_outside_the_plan_rests_only_that_model() {
        let error = Error::ProviderError {
            status: 429,
            body: r#"{"error":{"type":"usage_not_included"}}"#.into(),
        };
        assert_eq!(
            classify(&error, "model-a"),
            Some(ReadinessObservation {
                reason: ReadinessReason::NoSubscription,
                model_scoped: true,
                ready_again_at: None,
            })
        );
    }

    #[tokio::test]
    async fn observes_wrapped_stream_failures_and_preserves_them() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let observer = ReadinessObserver::new({
            let seen = seen.clone();
            move |_, _, observation| {
                seen.lock().unwrap().push(observation);
                Ok(())
            }
        });
        let options = StreamOptions {
            api_key: Some("credential".into()),
            readiness_provider: Some("provider".into()),
            readiness_observer: Some(observer),
            ..Default::default()
        };
        let expected = Error::RetryExhausted {
            attempts: 2,
            retry_after: None,
            source: Box::new(Error::ProviderError {
                status: 401,
                body: "invalid token".into(),
            }),
        };
        let input: AssistantMessageEventStream = Box::pin(futures::stream::iter([Err(expected)]));
        let model = Model::openai_compat("provider", "model", "http://localhost", 10, 5);
        let mut output = observe(&model, &options, Ok(input)).await.unwrap();
        let error = output.next().await.unwrap().unwrap_err();
        assert!(matches!(error, Error::RetryExhausted { attempts: 2, .. }));
        assert_eq!(
            seen.lock().unwrap().as_slice(),
            &[Some(ReadinessObservation {
                reason: ReadinessReason::Unauthenticated,
                model_scoped: false,
                ready_again_at: None,
            })]
        );
    }
}
