//! Observe requested inference only; never probe an account to compute readiness.
use crate::{
    AssistantMessageEvent, AssistantMessageEventStream, Error, Model, Result, StreamOptions,
};
use futures::StreamExt;
type Refusal = (&'static str, bool, Option<u64>);
pub type ReadinessObserver =
    fn(&str, &str, &str, Option<(&str, bool, Option<u64>)>) -> std::io::Result<()>;
fn classify(error: &Error, model: &str) -> Option<Refusal> {
    let (status, body) = match error {
        Error::ProviderError { status, body } => (*status, body),
        Error::RetryExhausted { source, .. } => return classify(source, model),
        _ => return None,
    };
    let body = body.to_ascii_lowercase();
    let mentions = |words: &[&str]| words.iter().any(|word| body.contains(word));
    let model_specific = mentions(&[
        "model_not_found",
        "unknown model",
        "model not found",
        "model_not_supported",
    ]) || (body.contains(&model.to_ascii_lowercase())
        && mentions(&["permission", "access", "plan", "not available"]));
    let reset = crate::error::quota_reset_secs(&body)
        .map(|secs| (crate::now_ms() as u64 / 1000).saturating_add(secs));
    let reason = if crate::error::quota_exhausted_body(&body) && reset.is_some() {
        "quota_exhausted"
    } else {
        match status {
            401 => "unauthenticated",
            402 | 403 if mentions(&["balance", "billing", "payment", "credit"]) => "no_balance",
            403 if mentions(&["subscription", "permission", "access", "plan"]) => "no_subscription",
            400 | 403 | 404 if model_specific => "no_subscription",
            _ => return None,
        }
    };
    Some((reason, model_specific && reason == "no_subscription", reset))
}
type Identity = (String, String, String);
async fn record(observer: ReadinessObserver, identity: Identity, refusal: Option<Refusal>) {
    let result = tokio::task::spawn_blocking(move || {
        observer(&identity.0, &identity.1, &identity.2, refusal)
    })
    .await;
    if !matches!(result, Ok(Ok(()))) {
        tracing::warn!("could not persist provider readiness observation");
    }
}
pub(crate) async fn observe(
    model: &Model,
    options: &StreamOptions,
    result: Result<AssistantMessageEventStream>,
) -> Result<AssistantMessageEventStream> {
    let (Some(credential), Some(provider), Some(observer)) = (
        options.api_key.as_deref(),
        options.readiness_provider.as_deref(),
        options.readiness_observer,
    ) else {
        return result;
    };
    let identity = (provider.to_owned(), credential.to_owned(), model.id.clone());
    match result {
        Err(error) => {
            if let Some(refusal) = classify(&error, &identity.2) {
                record(observer, identity, Some(refusal)).await;
            }
            Err(error)
        }
        Ok(mut stream) => Ok(Box::pin(async_stream::stream! {
            while let Some(event) = stream.next().await {
                match &event {
                    Ok(AssistantMessageEvent::Done { .. }) => record(observer, identity.clone(), None).await,
                    Err(error) => if let Some(refusal) = classify(error, &identity.2) {
                        record(observer, identity.clone(), Some(refusal)).await;
                    },
                    _ => {}
                }
                yield event;
            }
        })),
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refusal_classification() {
        let quota = r#"{"type":"usage_limit_reached","resets_in_seconds":60}"#;
        for (status, body, expected) in [
            (401, "invalid_api_key", "unauthenticated"),
            (403, "subscription denied", "no_subscription"),
            (403, "model_not_supported", "no_subscription"),
            (403, "k3 is not available", "no_subscription"),
            (403, "model_not_supported balance", "no_balance"),
            (403, "content_filter", ""),
            (429, "rate_limit_error", ""),
            (429, "insufficient_quota", ""),
            (429, quota, "quota_exhausted"),
        ] {
            let error = Error::ProviderError {
                status,
                body: body.into(),
            };
            assert_eq!(classify(&error, "k3").map(|r| r.0).unwrap_or(""), expected);
        }
    }
}
