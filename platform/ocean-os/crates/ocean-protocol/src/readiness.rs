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
    /// A rate limit that outlasted the whole request retry.
    RateLimited,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadinessObservation {
    pub reason: ReadinessReason,
    pub model_scoped: bool,
    /// The reset that the provider stated, in Unix seconds.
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

/// What a failure says about the account, read from the failure table.
fn classify(error: &Error, model: &str) -> Option<ReadinessObservation> {
    let (native, status, body) = match error.root() {
        Error::ProviderError { status, body } => (false, *status, body.as_str()),
        // How the failure of a native CLI looks.
        Error::Other(_) => (true, 0, ""),
        _ => return None,
    };
    let failure = error.failure();
    let (reason, model_scoped) = match failure.class {
        FailureClass::LoginRejected => (ReadinessReason::Unauthenticated, false),
        FailureClass::NoBalance => (ReadinessReason::NoBalance, false),
        // Google names the quotas it counts per model. Antigravity counts all so.
        FailureClass::QuotaSpent => (
            ReadinessReason::QuotaExhausted,
            native || body.contains("PerModel"),
        ),
        FailureClass::ModelUnavailable => (ReadinessReason::NoSubscription, true),
        // One 429 is a blip. One that survived the request retry refuses the
        // account right now, so the next turn need not repeat the wait.
        FailureClass::RateLimited if matches!(error, Error::RetryExhausted { .. }) => {
            (ReadinessReason::RateLimited, false)
        }
        FailureClass::BadRequest => refused_access(status, body, model)?,
        _ => return None,
    };
    Some(ReadinessObservation {
        reason,
        model_scoped,
        ready_again_at: failure
            .resets_in
            .map(|wait| (crate::now_ms() / 1_000).saturating_add_unsigned(wait.as_secs())),
    })
}

/// A refused request that is about the account after all, which only the words
/// of its body say.
fn refused_access(status: u16, body: &str, model: &str) -> Option<(ReadinessReason, bool)> {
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
    match status {
        403 if mentions(&[
            "authentication",
            "invalid api key",
            "invalid_api_key",
            "invalid token",
            "invalid credential",
        ]) =>
        {
            Some((ReadinessReason::Unauthenticated, false))
        }
        403 if mentions(&["balance", "billing", "payment", "credit"]) => {
            Some((ReadinessReason::NoBalance, false))
        }
        403 if mentions(&["subscription", "permission", "access", "plan"]) => {
            Some((ReadinessReason::NoSubscription, model_specific))
        }
        400 | 403 | 404 if model_specific => Some((ReadinessReason::NoSubscription, true)),
        _ => None,
    }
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

/// Tell the observer in `options` what `result` says about the account.
/// [`crate::stream_simple`] does it for every request; a caller that puts its own
/// reply in place of one does it here.
pub async fn observe(
    model: &Model,
    options: &StreamOptions,
    result: Result<AssistantMessageEventStream>,
) -> Result<AssistantMessageEventStream> {
    // A native CLI keeps its login to itself: the observer gets an empty one.
    let own_login = (model.api == "native-cli").then_some("");
    let (Some(credential), Some(_provider), Some(observer)) = (
        options.api_key.as_deref().or(own_login),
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
            // The failure table knows a revoked token by its words.
            (
                403,
                "OAuth token has been invalidated",
                Some(ReadinessReason::Unauthenticated),
            ),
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

    /// What a native CLI says about its account counts too. It has no credential that
    /// Ocean knows, so the observer gets an empty one.
    #[tokio::test]
    async fn the_refusals_of_a_native_cli_are_told_without_a_credential() {
        type Told = (String, String, Option<ReadinessObservation>);
        let told = Arc::new(Mutex::new(Vec::<Told>::new()));
        let observer = ReadinessObserver::new({
            let told = told.clone();
            move |credential, model, observation| {
                let row = (credential.into(), model.into(), observation);
                told.lock().unwrap().push(row);
                Ok(())
            }
        });
        let options = StreamOptions {
            readiness_provider: Some("antigravity".into()),
            readiness_observer: Some(observer),
            ..Default::default()
        };
        let mut model = Model::openai_compat("antigravity", "m", "http://localhost", 10, 5);
        let ask = async |model: &Model, error: &str| {
            let refused = Err(Error::Other(error.into()));
            let stream: AssistantMessageEventStream = Box::pin(futures::stream::iter([refused]));
            let mut stream = observe(model, &options, Ok(stream)).await.unwrap();
            assert!(stream.next().await.unwrap().is_err());
            told.lock().unwrap().pop()
        };
        let spent = "antigravity quota exhausted; resets in 4h12m";
        assert!(ask(&model, spent).await.is_none(), "it needs a credential");

        model.api = "native-cli".into();
        let now = crate::now_ms() / 1_000;
        let (credential, id, seen) = ask(&model, spent).await.expect("a refusal");
        assert_eq!((&*credential, &*id), ("", "m"));
        let seen = seen.unwrap();
        assert_eq!(seen.reason, ReadinessReason::QuotaExhausted);
        assert!(seen.model_scoped);
        let wait = seen.ready_again_at.unwrap() - now;
        assert!((15_120..=15_125).contains(&wait), "{wait}");

        for (error, reason) in [
            (
                "antigravity quota exhausted",
                Some(ReadinessReason::QuotaExhausted),
            ),
            (
                "antigravity CLI is not signed in",
                Some(ReadinessReason::Unauthenticated),
            ),
            (
                "native CLI usage balance exhausted (status 402 Payment Required)",
                Some(ReadinessReason::NoBalance),
            ),
            ("native CLI turn failed (check CLI login/status)", None),
        ] {
            let seen = ask(&model, error).await.map(|(_, _, seen)| seen.unwrap());
            assert_eq!(seen.map(|seen| seen.reason), reason, "{error}");
            assert!(seen.is_none_or(|seen| seen.ready_again_at.is_none()));
        }
    }

    /// How long an account rests is for the memory of the caller to say. Here it
    /// gets the reset that the provider stated, or none.
    #[test]
    fn a_limit_carries_only_a_stated_reset() {
        let gemini = r#"{"error":{"code":429,"status":"RESOURCE_EXHAUSTED","details":[{
            "@type":"type.googleapis.com/google.rpc.QuotaFailure",
            "violations":[{"quotaId":"GenerateRequestsPerDayPerProjectPerModel-FreeTier"}]}]}}"#;
        // Anthropic's words when it refuses for the limit of a minute.
        let minute = r#"{"type":"error","error":{"type":"rate_limit_error","message":"This request would exceed your account's rate limit. Please try again later."}}"#;
        let seconds = Duration::from_secs;
        for (body, retry_after, reason, model_scoped, stated) in [
            (minute, None, ReadinessReason::RateLimited, false, None),
            (
                minute,
                Some(seconds(14_400)),
                ReadinessReason::RateLimited,
                false,
                Some(14_400),
            ),
            (
                r#"{"error":{"type":"usage_limit_reached","resets_in_seconds":3600}}"#,
                None,
                ReadinessReason::QuotaExhausted,
                false,
                Some(3_600),
            ),
            (
                r#"{"error":{"code":"1310","message":"Your limit will reset at 2026-12-29 08:00:00"}}"#,
                None,
                ReadinessReason::QuotaExhausted,
                false,
                None,
            ),
            (
                r#"{"error":{"code":"1113","message":"Insufficient balance"}}"#,
                None,
                ReadinessReason::NoBalance,
                false,
                None,
            ),
            // Google counts this quota per model.
            (gemini, None, ReadinessReason::QuotaExhausted, true, None),
        ] {
            let before = crate::now_ms() / 1_000;
            let refused = Error::RetryExhausted {
                attempts: 8,
                retry_after,
                source: Box::new(Error::ProviderError {
                    status: 429,
                    body: body.into(),
                }),
            };
            let seen = classify(&refused, "model-a").expect("recorded");
            assert_eq!(
                (seen.reason, seen.model_scoped),
                (reason, model_scoped),
                "{body}"
            );
            let wait = seen.ready_again_at.map(|at| at - before);
            assert_eq!(wait.is_some(), stated.is_some(), "{body}");
            if let (Some(wait), Some(stated)) = (wait, stated) {
                assert!((stated..=stated + 5).contains(&wait), "{body}: {wait}");
            }
        }
    }

    /// A login hub answers with what the refusal of its own login means.
    #[test]
    fn a_refusal_behind_a_login_hub_is_recorded_too() {
        let spent = Error::ProviderError {
            status: 429,
            body: r#"{"error":{"type":"usage_limit_reached","resets_in_seconds":3600}}"#.into(),
        };
        let refusal = crate::providers::hub::HubRefusal::new("kimi", &spent);
        let relayed = Error::ProviderError {
            status: 502,
            body: serde_json::to_string(&refusal).unwrap(),
        };
        let seen = classify(&relayed, "model-a").expect("recorded");
        assert_eq!(seen.reason, ReadinessReason::QuotaExhausted);
        assert!(seen.ready_again_at.is_some());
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
