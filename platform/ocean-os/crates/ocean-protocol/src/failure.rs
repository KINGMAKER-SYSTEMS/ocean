//! The one table that says what a provider failure means.
//!
//! The request retry, the round retry, the account pool, the readiness record
//! and provider failover all read it through [`Error::failure`], so they cannot
//! disagree about the same refusal.

use std::time::Duration;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};

use crate::error::{reset_secs, Error};
use crate::providers::hub::HubRefusal;
use crate::providers::native_cli::{
    antigravity_reset, ANTIGRAVITY_QUOTA_SPENT, ANTIGRAVITY_SIGN_IN, OUT_OF_CREDIT,
};
use crate::retry::NEVER;

/// Start of the error for a reply that the provider refused to give or to finish.
/// What it had shown by then is to be discarded.
const DECLINED: &str = "the provider declined to answer";

/// The error text for such a reply, with the provider's own reason if it has one.
pub(crate) fn declined(reason: Option<&str>) -> String {
    match reason {
        Some(reason) => format!("{DECLINED}: {reason}"),
        None => DECLINED.into(),
    }
}

/// `text` about an `error` value sent inside a stream, marked if it says that the
/// provider refused the content.
pub(crate) fn stream_failure(error: &Value, text: String) -> String {
    match named_class(429, &json!({ "error": error })) {
        Some(FailureClass::Declined) => declined(Some(&text)),
        _ => text,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureClass {
    /// Too many requests for now.
    RateLimited,
    /// The provider or the model is short of capacity, or broke.
    Overloaded,
    /// The plan's usage allowance is spent until it resets.
    QuotaSpent,
    /// The account has no money or no valid plan.
    NoBalance,
    LoginRejected,
    /// The account cannot use this model.
    ModelUnavailable,
    /// The provider refused the content.
    Declined,
    BadRequest,
    /// The reply was cut off.
    Interrupted,
    /// No connection to the provider, or a failed one.
    Unreachable,
    Cancelled,
    Other,
}

impl FailureClass {
    /// Fixed words for log lines, never the provider's own text.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RateLimited => "rate limited",
            Self::Overloaded => "overloaded",
            Self::QuotaSpent => "quota spent",
            Self::NoBalance => "no balance",
            Self::LoginRejected => "login rejected",
            Self::ModelUnavailable => "model unavailable",
            Self::Declined => "declined",
            Self::BadRequest => "bad request",
            Self::Interrupted => "interrupted",
            Self::Unreachable => "unreachable",
            Self::Cancelled => "cancelled",
            Self::Other => "other",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    pub class: FailureClass,
    /// Time until the limit lifts, when the provider stated it.
    pub resets_in: Option<Duration>,
    /// Waiting and sending again can work. True for RateLimited, Overloaded and
    /// Unreachable, except Z.AI 1313, a fair-use restriction that waiting does
    /// not lift, and a server that asked not to get the request again.
    pub wait_helps: bool,
}

impl Error {
    /// The error itself, or the last one behind an exhausted request retry.
    pub fn root(&self) -> &Error {
        match self {
            Self::RetryExhausted { source, .. } => source.root(),
            error => error,
        }
    }

    /// What this failure means. An exhausted request retry reads as the refusal
    /// it ended on, with the wait stated beside it.
    pub fn failure(&self) -> Failure {
        let class = match self {
            Self::RetryExhausted {
                retry_after,
                source,
                ..
            } => {
                let failure = source.failure();
                return if *retry_after == Some(NEVER) {
                    Failure {
                        wait_helps: false,
                        ..failure
                    }
                } else {
                    Failure {
                        resets_in: retry_after.or(failure.resets_in),
                        ..failure
                    }
                };
            }
            Self::ProviderError { status, body } => return classify(*status, body),
            Self::StreamDropped(_) => FailureClass::Interrupted,
            Self::Http(_) => FailureClass::Unreachable,
            Self::Cancelled => FailureClass::Cancelled,
            Self::LeavesOwnComputers { .. } => FailureClass::BadRequest,
            Self::InvalidResponse(text) if text.starts_with(DECLINED) => FailureClass::Declined,
            Self::Other(text) if text.starts_with(ANTIGRAVITY_QUOTA_SPENT) => {
                return Failure {
                    class: FailureClass::QuotaSpent,
                    resets_in: antigravity_reset(text),
                    wait_helps: false,
                };
            }
            Self::Other(text) if text == OUT_OF_CREDIT => FailureClass::NoBalance,
            Self::Other(text) if text == ANTIGRAVITY_SIGN_IN => FailureClass::LoginRejected,
            _ => FailureClass::Other,
        };
        Failure {
            class,
            resets_in: None,
            wait_helps: class == FailureClass::Unreachable,
        }
    }
}

/// [`Error::failure`] for an HTTP error response.
pub(crate) fn classify(status: u16, body: &str) -> Failure {
    if let Some(refusal) = HubRefusal::read(body) {
        return refusal.failure;
    }
    let json = serde_json::from_str::<Value>(body).ok();
    let class = json
        .as_ref()
        .and_then(|json| named_class(status, json))
        .or_else(|| marked_class(status, body))
        .or_else(|| anthropic_spent(status, json.as_ref()?))
        .unwrap_or_else(|| status_class(status, body));
    let fair_use = json
        .as_ref()
        .and_then(|json| code(&json["error"]["code"]))
        .is_some_and(|code| code == "1313");
    let passing = matches!(class, FailureClass::RateLimited | FailureClass::Overloaded);
    let resets_in = json.as_ref().and_then(|json| {
        let reset = reset_secs(json).map(Duration::from_secs);
        reset.or_else(|| stated_wait(&json["error"]).filter(|_| passing))
    });
    Failure {
        class,
        resets_in,
        wait_helps: passing && !fair_use,
    }
}

/// How soon a refused request may be sent again: OpenAI says it in words
/// ("Please try again in 11.054s"), Google in a typed detail ("34s"). It can
/// be seconds even when the account has spent its day, so it counts only for a
/// refusal that passes by itself.
fn stated_wait(error: &Value) -> Option<Duration> {
    let wait = if error["code"] == "rate_limit_exceeded" {
        error["message"].as_str()?.split_once("try again in ")?.1
    } else {
        let details = error["details"].as_array()?.iter();
        details
            .filter(|detail| detail["@type"] == "type.googleapis.com/google.rpc.RetryInfo")
            .find_map(|detail| detail["retryDelay"].as_str())?
    };
    let (count, unit) = wait.split_at(wait.find(|c: char| !c.is_ascii_digit() && c != '.')?);
    match unit.trim_start() {
        unit if unit.starts_with("ms") => duration(count, Duration::from_millis(1)),
        unit if unit.starts_with('s') => duration(count, Duration::from_secs(1)),
        _ => None,
    }
}

/// A number of `unit`s sent as text. Zero states no wait: Google cuts its
/// waits to whole seconds.
pub(crate) fn duration(count: &str, unit: Duration) -> Option<Duration> {
    let count: f64 = count.trim().parse().ok()?;
    Duration::try_from_secs_f64(count * unit.as_secs_f64())
        .ok()
        .filter(|wait| !wait.is_zero())
}

/// The error for an `error` value sent inside a stream that opened with HTTP
/// 200. It carries the status and body of the same refusal before the stream,
/// so [`Error::failure`] reads both alike. `None` for an error without a status
/// that names no known failure or refuses the request.
pub fn in_stream_error(error: &Value) -> Option<Error> {
    let body = json!({ "error": error });
    let sent = code(&error["code"])
        .and_then(|code| code.parse().ok())
        .filter(|status| (400..=599).contains(status));
    let named = |name: &str| error["code"] == name || error["type"] == name;
    let status = match sent {
        Some(status) => status,
        None if refuses_request(error) => return None,
        // Read as a 429, which counts every code in the table.
        None => match named_class(429, &body) {
            Some(
                FailureClass::RateLimited
                | FailureClass::QuotaSpent
                | FailureClass::ModelUnavailable,
            ) => 429,
            Some(FailureClass::NoBalance) => 402,
            Some(FailureClass::Overloaded) if named("overloaded_error") => 529,
            Some(FailureClass::Overloaded) => 503,
            _ if named("timeout_error") => 504,
            _ if named("server_error") || named("api_error") => 500,
            _ => return None,
        },
    };
    Some(Error::ProviderError {
        status,
        body: body.to_string(),
    })
}

/// [`in_stream_error`] for the `base_resp` MiniMax puts in a stream. It has no
/// HTTP status of its own, so the documented code decides which one the same
/// refusal has before the stream. `None` for code 0, a success.
pub(crate) fn in_stream_base_resp(base_resp: &Value) -> Option<Error> {
    let status = match base_resp["status_code"].as_u64()? {
        0 => return None,
        1004 | 2049 | 2057 => 401,
        1008 | 2053 | 2067 => 402,
        1026 | 1027 | 1042 | 1046 | 2013 | 2014 | 2022 => 400,
        1002 | 1039 | 1041 | 2045..=2047 | 2056 | 2061 | 2062 | 2068 | 2069 => 429,
        2064 => 503,
        1001 | 2066 => 504,
        _ => 500,
    };
    Some(Error::ProviderError {
        status,
        body: json!({ "base_resp": base_resp }).to_string(),
    })
}

/// Names in `code` or `type` that refuse the request itself, so sending it again
/// cannot help. They count only inside a stream, where no HTTP status says so.
/// Refused content is in [`code_class`].
const REFUSED_REQUEST_CODES: [&str; 18] = [
    "invalid_request_error",
    "invalid_prompt",
    "context_length_exceeded",
    "model_not_found",
    "data_residency_mismatch",
    "invalid_image",
    "invalid_image_format",
    "invalid_base64_image",
    "invalid_image_url",
    "invalid_image_mode",
    "image_too_large",
    "image_too_small",
    "image_parse_error",
    "image_file_too_large",
    "unsupported_image_media_type",
    "empty_image_file",
    "failed_to_download_image",
    "image_file_not_found",
];

/// Whether an `error` value sent inside a stream refuses its content or the
/// request. A refusing code wins over any `type` beside it, and a refusing type
/// over a broad code such as `server_error`.
pub(crate) fn refuses_request(error: &Value) -> bool {
    let refused = |name: &Value| {
        name.as_str()
            .is_some_and(|name| REFUSED_REQUEST_CODES.contains(&name))
    };
    match named_class(429, &json!({ "error": error })) {
        Some(FailureClass::Declined) => true,
        Some(_) => refused(&error["code"]),
        None => refused(&error["code"]) || refused(&error["type"]),
    }
}

/// Decodes an `error` field. One that states nothing is no error.
pub(crate) fn stated_error<'de, D: Deserializer<'de>>(field: D) -> Result<Option<Value>, D::Error> {
    Ok(Some(Value::deserialize(field)?).filter(|error| !states_nothing(error)))
}

/// `null`, `false`, `0`, an empty text, or a list or object of only such values.
pub(crate) fn states_nothing(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Bool(set) => !set,
        Value::Number(number) => number.as_f64() == Some(0.0),
        Value::String(text) => text.is_empty(),
        Value::Array(values) => values.iter().all(states_nothing),
        Value::Object(fields) => fields.values().all(states_nothing),
    }
}

/// The provider's own code for a refusal, a word before a number. It can be any
/// text that the provider sent.
pub(crate) fn provider_code(error: &Error) -> Option<String> {
    let Error::ProviderError { body, .. } = error.root() else {
        return None;
    };
    let body: Value = serde_json::from_str(body).ok()?;
    let error = &body["error"];
    let names = [
        &error["details"]["error_code"],
        &error["code"],
        &error["status"],
        &error["type"],
    ];
    let word = names
        .iter()
        .filter_map(|name| name.as_str())
        .find(|name| !name.is_empty());
    word.map(str::to_owned)
        .or_else(|| code(&error["code"]))
        .or_else(|| code(&body["base_resp"]["status_code"]))
}

/// An error code sent as a string or as a number.
fn code(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// The class a JSON body names. The first code wins, except that a final
/// refusal wins over a rate limit or overload named before it: Anthropic sends
/// a spent spend limit as type `rate_limit_error` with the real cause in
/// `details.error_code`. A rate limit or overload counts only for a 429 or 5xx:
/// waiting does not repair a request refused with another 4xx, such as a 413
/// for one that is larger than the limit.
fn named_class(status: u16, json: &Value) -> Option<FailureClass> {
    let error = &json["error"];
    let named: Vec<FailureClass> = [
        code(&error["code"]),
        code(&error["type"]),
        code(&error["details"]["error_code"]),
        code(&error["metadata"]["error_type"]),
    ]
    .iter()
    .flatten()
    .filter_map(|code| code_class(code))
    .chain(
        json["base_resp"]["status_code"]
            .as_u64()
            .and_then(minimax_class),
    )
    .chain((status == 429 && gemini_day_spent(error)).then_some(FailureClass::QuotaSpent))
    .collect();
    named
        .iter()
        .find(|class| !matches!(class, FailureClass::RateLimited | FailureClass::Overloaded))
        .or(named.first().filter(|_| status == 429 || status >= 500))
        .copied()
}

/// Documented error codes, matched exactly. The numbers are Z.AI's. Its
/// 1000-1005 are left out: MiniMax uses 1000 and 1001 for other things, and the
/// HTTP status covers them.
fn code_class(code: &str) -> Option<FailureClass> {
    Some(match code {
        "1308"
        | "1310"
        | "1316"
        | "1317"
        | "1318"
        | "1319"
        | "1320"
        | "1321"
        | "usage_limit_reached"
        | "insufficient_quota"
        | "organization_spend_limit_exceeded"
        | "project_spend_limit_exceeded"
        | "api_key_spend_limit_exceeded"
        | "organization_usage_limit_exceeded"
        | "enforced_spend_limit_reached"
        | "exceeded_current_quota_error" => FailureClass::QuotaSpent,
        "1113"
        | "1309"
        | "1314"
        | "credit_balance_exhausted"
        | "insufficient_balance"
        | "insufficient_balance_error" => FailureClass::NoBalance,
        "1311" | "1315" | "usage_not_included" => FailureClass::ModelUnavailable,
        "content_policy_violation"
        | "image_content_policy_violation"
        | "cyber_policy"
        | "bio_policy"
        | "misalignment_policy_violation"
        | "refusal" => FailureClass::Declined,
        "1302"
        | "1313"
        | "rate_limit_reached_error"
        | "rate_limit_exceeded"
        | "slow_down"
        | "rate_limit_error" => FailureClass::RateLimited,
        "1305"
        | "engine_overloaded_error"
        | "server_is_overloaded"
        | "service_unavailable_error"
        | "policy_capacity_unavailable"
        | "overloaded_error" => FailureClass::Overloaded,
        _ => return None,
    })
}

/// MiniMax `base_resp.status_code`.
fn minimax_class(code: u64) -> Option<FailureClass> {
    Some(match code {
        2056 => FailureClass::QuotaSpent,
        1008 | 2053 | 2067 => FailureClass::NoBalance,
        2022 | 2061 | 2068 | 2069 => FailureClass::ModelUnavailable,
        1026 | 1027 | 1046 => FailureClass::Declined,
        1002 | 1039 | 1041 | 2045..=2047 | 2062 => FailureClass::RateLimited,
        2064 => FailureClass::Overloaded,
        _ => return None,
    })
}

/// Whether Google's structured detail names a spent daily quota. The ids of
/// the calls Ocean makes start with `Generate`; any other id is not known.
fn gemini_day_spent(error: &Value) -> bool {
    error["details"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|detail| detail["@type"] == "type.googleapis.com/google.rpc.QuotaFailure")
        .filter_map(|detail| detail["violations"].as_array())
        .flatten()
        .filter_map(|violation| violation["quotaId"].as_str())
        .any(|id| id.starts_with("Generate") && id.contains("PerDay"))
}

/// Text markers for a 429 that names no known code: its body is not JSON, or a
/// gateway wrapped or moved the code.
fn marked_class(status: u16, body: &str) -> Option<FailureClass> {
    if status != 429 {
        return None;
    }
    let compact: String = body
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_ascii_lowercase();
    let marked = |markers: &[&str]| markers.iter().any(|marker| compact.contains(marker));
    if marked(&[
        "usage_limit_reached",
        "insufficient_quota",
        "\"code\":\"1310\"",
        "\"code\":1310,",
        "\"code\":1310}",
    ]) {
        Some(FailureClass::QuotaSpent)
    } else if marked(&["insufficient_balance"]) {
        Some(FailureClass::NoBalance)
    } else {
        None
    }
}

/// Anthropic refuses an organization without credit, or past the spend limit that
/// its owner set, with a 400 of the same type as a malformed request. Only the
/// message tells them apart. It has to start with Anthropic's own sentence: a
/// message about a malformed request can quote the prompt further on.
fn anthropic_spent(status: u16, json: &Value) -> Option<FailureClass> {
    let error = &json["error"];
    if status != 400 || json["type"] != "error" || error["type"] != "invalid_request_error" {
        return None;
    }
    let message = error["message"].as_str()?;
    let says = |sentence: &str| message.starts_with(sentence);
    if says("Your credit balance is too low to access the Anthropic API") {
        Some(FailureClass::NoBalance)
    } else if says("You have reached your specified API usage limits")
        || says("You have reached your specified workspace API usage limits")
    {
        Some(FailureClass::QuotaSpent)
    } else {
        None
    }
}

/// The class of the HTTP status, for a body that names nothing in the table.
fn status_class(status: u16, body: &str) -> FailureClass {
    let mentions = |words: &[&str]| {
        let body = body.to_ascii_lowercase();
        words.iter().any(|word| body.contains(word))
    };
    match status {
        401 => FailureClass::LoginRejected,
        400 | 403
            if mentions(&[
                "token_revoked",
                "invalid_token",
                "invalidated oauth token",
                "oauth token has been invalidated",
            ]) =>
        {
            FailureClass::LoginRejected
        }
        402 => FailureClass::NoBalance,
        429 => FailureClass::RateLimited,
        400..=499 => FailureClass::BadRequest,
        500..=599 => FailureClass::Overloaded,
        _ => FailureClass::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use FailureClass::*;

    fn refused(status: u16, body: impl ToString) -> Error {
        Error::ProviderError {
            status,
            body: body.to_string(),
        }
    }

    /// The class of `body`, the same once it states a reset, and whether
    /// waiting helps.
    fn assert_failure(status: u16, body: Value, class: FailureClass, wait_helps: bool) {
        let mut expected = Failure {
            class,
            resets_in: None,
            wait_helps,
        };
        assert_eq!(
            refused(status, &body).failure(),
            expected,
            "{status} {body}"
        );
        let mut body = body;
        body["error"]["resets_in_seconds"] = json!(90);
        expected.resets_in = Some(Duration::from_secs(90));
        assert_eq!(
            refused(status, &body).failure(),
            expected,
            "{status} {body}"
        );
    }

    #[test]
    fn every_documented_code_has_its_class() {
        let zai: [(&[u64], FailureClass); 5] = [
            (
                &[1308, 1310, 1316, 1317, 1318, 1319, 1320, 1321],
                QuotaSpent,
            ),
            (&[1113, 1309, 1314], NoBalance),
            (&[1311, 1315], ModelUnavailable),
            (&[1302, 1313], RateLimited),
            (&[1305], Overloaded),
        ];
        for (codes, class) in zai {
            for code in codes {
                // 1313 is a fair-use restriction, which waiting does not lift.
                let wait_helps = matches!(class, RateLimited | Overloaded) && *code != 1313;
                assert_failure(429, json!({"error": {"code": code}}), class, wait_helps);
                let text = json!({"error": {"code": code.to_string()}});
                assert_failure(429, text, class, wait_helps);
            }
        }

        let words: [(&[&str], FailureClass); 6] = [
            (
                &[
                    "usage_limit_reached",
                    "insufficient_quota",
                    "organization_spend_limit_exceeded",
                    "project_spend_limit_exceeded",
                    "api_key_spend_limit_exceeded",
                    "organization_usage_limit_exceeded",
                    "enforced_spend_limit_reached",
                    "exceeded_current_quota_error",
                ],
                QuotaSpent,
            ),
            (
                &[
                    "credit_balance_exhausted",
                    "insufficient_balance",
                    "insufficient_balance_error",
                ],
                NoBalance,
            ),
            (&["usage_not_included"], ModelUnavailable),
            (
                &[
                    "content_policy_violation",
                    "image_content_policy_violation",
                    "cyber_policy",
                    "bio_policy",
                    "misalignment_policy_violation",
                    "refusal",
                ],
                Declined,
            ),
            (
                &[
                    "rate_limit_reached_error",
                    "rate_limit_exceeded",
                    "slow_down",
                    "rate_limit_error",
                ],
                RateLimited,
            ),
            (
                &[
                    "engine_overloaded_error",
                    "server_is_overloaded",
                    "service_unavailable_error",
                    "policy_capacity_unavailable",
                    "overloaded_error",
                ],
                Overloaded,
            ),
        ];
        for (codes, class) in words {
            let wait_helps = matches!(class, RateLimited | Overloaded);
            for code in codes {
                for error in [
                    json!({"code": code}),
                    json!({"type": code}),
                    json!({"details": {"error_code": code}}),
                    json!({"metadata": {"error_type": code}}),
                ] {
                    for status in [429, 503] {
                        assert_failure(status, json!({"error": error}), class, wait_helps);
                    }
                    // Waiting does not repair a request refused for itself, such
                    // as one that is too large. A final refusal needs no status.
                    let class = if wait_helps { BadRequest } else { class };
                    for status in [400, 413] {
                        assert_failure(status, json!({"error": error}), class, false);
                    }
                }
            }
        }

        let minimax: [(&[u64], FailureClass); 6] = [
            (&[2056], QuotaSpent),
            (&[1008, 2053, 2067], NoBalance),
            (&[2022, 2061, 2068, 2069], ModelUnavailable),
            (&[1026, 1027, 1046], Declined),
            (&[1002, 1039, 1041, 2045, 2046, 2047, 2062], RateLimited),
            (&[2064], Overloaded),
        ];
        for (codes, class) in minimax {
            for code in codes {
                let body = json!({"base_resp": {"status_code": code}});
                assert_failure(429, body, class, matches!(class, RateLimited | Overloaded));
            }
        }
    }

    /// An error inside a stream gets the status of the same refusal before it.
    #[test]
    fn an_in_stream_error_reads_like_a_refused_request() {
        for (error, status, class) in [
            (
                json!({"code": 400, "type": "rate_limit_error"}),
                400,
                BadRequest,
            ),
            (json!({"code": 429}), 429, RateLimited),
            (json!({"code": "502"}), 502, Overloaded),
            (json!({"code": 599}), 599, Overloaded),
            (
                json!({"code": 429, "type": "insufficient_quota"}),
                429,
                QuotaSpent,
            ),
            (json!({"type": "rate_limit_error"}), 429, RateLimited),
            (json!({"code": "1302"}), 429, RateLimited),
            (json!({"code": 1310}), 429, QuotaSpent),
            (json!({"code": "usage_not_included"}), 429, ModelUnavailable),
            (json!({"code": "insufficient_balance"}), 402, NoBalance),
            (json!({"code": "server_is_overloaded"}), 503, Overloaded),
            (json!({"type": "overloaded_error"}), 529, Overloaded),
            (json!({"code": "server_error"}), 500, Overloaded),
            (
                json!({"type": "server_error", "code": "a_new_code"}),
                500,
                Overloaded,
            ),
            (
                json!({"type": "invalid_request_error", "code": "insufficient_quota"}),
                429,
                QuotaSpent,
            ),
            (
                json!({"code": 403, "metadata": {"error_type": "content_policy_violation"}}),
                403,
                Declined,
            ),
            (json!({"type": "api_error"}), 500, Overloaded),
            (json!({"type": "timeout_error"}), 504, Overloaded),
        ] {
            let typed = in_stream_error(&error).unwrap_or_else(|| panic!("{error}"));
            assert_eq!(typed.http_status(), Some(status), "{error}");
            assert_eq!(typed.failure().class, class, "{error}");
            let Error::ProviderError { body, .. } = typed else {
                panic!("{typed:?}");
            };
            assert_eq!(body, json!({ "error": error }).to_string());
        }
        for error in [
            json!({"type": "invalid_request_error", "message": "rate_limit_error"}),
            json!({"type": "authentication_error"}),
            json!({"code": "content_policy_violation"}),
            // A refusal wins over a broad name beside it.
            json!({"type": "server_error", "code": "content_policy_violation"}),
            json!({"type": "api_error", "code": "context_length_exceeded"}),
            json!({"type": "rate_limit_error", "code": "image_too_large"}),
            json!({"type": "invalid_request_error", "code": "server_error"}),
            json!({"code": 200}),
            json!({"code": 399}),
            json!({"code": 600}),
            json!({"type": "", "code": null}),
            json!("rate limited"),
            json!(null),
        ] {
            assert!(in_stream_error(&error).is_none(), "{error}");
        }
    }

    /// Every code on MiniMax's error page that a text request can meet.
    #[test]
    fn a_minimax_code_inside_a_stream_reads_like_a_refused_request() {
        for (codes, status, class) in [
            (&[1000, 1013, 1024, 1033][..], 500, Overloaded),
            (&[1001, 2066], 504, Overloaded),
            (&[2064], 503, Overloaded),
            (
                &[1002, 1039, 1041, 2045, 2046, 2047, 2062],
                429,
                RateLimited,
            ),
            (&[2056], 429, QuotaSpent),
            (&[2061, 2068, 2069], 429, ModelUnavailable),
            (&[2022], 400, ModelUnavailable),
            (&[1008, 2053, 2067], 402, NoBalance),
            (&[1004, 2049, 2057], 401, LoginRejected),
            (&[1026, 1027, 1046], 400, Declined),
            (&[1042, 2013, 2014], 400, BadRequest),
            // Not on the page: the server failed, for all Ocean knows.
            (&[9999], 500, Overloaded),
        ] {
            for code in codes {
                let sent = json!({"status_code": code, "status_msg": "fixture"});
                let typed = in_stream_base_resp(&sent).unwrap();
                assert_eq!(typed.http_status(), Some(status), "{code}");
                assert_eq!(typed.failure().class, class, "{code}");
                let Error::ProviderError { body, .. } = typed else {
                    panic!("{typed:?}");
                };
                assert_eq!(body, json!({ "base_resp": sent }).to_string());
            }
        }
        for sent in [
            json!({"status_code": 0, "status_msg": ""}),
            json!({"status_msg": "fixture"}),
            json!(null),
        ] {
            assert!(in_stream_base_resp(&sent).is_none(), "{sent}");
        }
    }

    #[test]
    fn a_final_refusal_wins_over_a_rate_limit_named_before_it() {
        let body = json!({"type": "error", "error": {
            "type": "rate_limit_error",
            "details": {"error_code": "enforced_spend_limit_reached"},
        }});
        assert_failure(429, body, QuotaSpent, false);
    }

    /// Codes match whole and in their own field only. The numbers that mean
    /// different things at Z.AI and MiniMax are read by the HTTP status.
    #[test]
    fn unknown_codes_fall_back_to_the_http_status() {
        for body in [
            json!({"error": {"code": 13100}}),
            json!({"error": {"code": 1008}}),
            json!({"error": {"code": 1001}}),
            json!({"base_resp": {"status_code": 1310}}),
            json!({"base_resp": {"status_code": 1000}}),
        ] {
            assert_failure(429, body.clone(), RateLimited, true);
            assert_failure(400, body.clone(), BadRequest, false);
            assert_failure(500, body, Overloaded, true);
        }
    }

    #[test]
    fn gemini_daily_quota_ids_are_a_spent_quota() {
        let quota = |detail_type: &str, id: &str| {
            json!({"error": {"code": 429, "status": "RESOURCE_EXHAUSTED", "details": [
                {"@type": detail_type, "violations": [{"quotaId": id}]}
            ]}})
        };
        let typed = "type.googleapis.com/google.rpc.QuotaFailure";
        let daily = "GenerateRequestsPerDayPerProjectPerModel-FreeTier";
        for id in [
            daily,
            "GenerateRequestsPerDayPerProjectPerModel",
            "GenerateContentInputTokensPerModelPerDay-FreeTier",
        ] {
            assert_failure(429, quota(typed, id), QuotaSpent, false);
        }
        let minute = "GenerateRequestsPerMinutePerProjectPerModel-FreeTier";
        assert_failure(429, quota(typed, minute), RateLimited, true);
        let retry_info = "type.googleapis.com/google.rpc.RetryInfo";
        assert_failure(429, quota(retry_info, daily), RateLimited, true);
        assert_failure(503, quota(typed, daily), Overloaded, true);
        let bare = json!({"error": {"code": 429, "status": "RESOURCE_EXHAUSTED"}});
        assert_failure(429, bare, RateLimited, true);
    }

    #[test]
    fn a_refusal_that_passes_states_its_wait_in_its_own_form() {
        let openai =
            |message: &str| json!({"error": {"code": "rate_limit_exceeded", "message": message}});
        let retry_info = |delay: &str| json!({"@type": "type.googleapis.com/google.rpc.RetryInfo", "retryDelay": delay});
        let google = |details: Value| json!({"error": {"code": 429, "status": "RESOURCE_EXHAUSTED", "details": details}});
        let daily = json!({
            "@type": "type.googleapis.com/google.rpc.QuotaFailure",
            "violations": [{"quotaId": "GenerateRequestsPerDayPerProjectPerModel-FreeTier"}],
        });
        for (body, millis) in [
            (
                openai("Limit 30000. Please try again in 11.054s. Visit the docs."),
                Some(11_054),
            ),
            (openai("Please try again in 6ms."), Some(6)),
            (openai("Please try again in 35 seconds."), Some(35_000)),
            (openai("Please try again in 1m30s."), None),
            (openai("Please try again later."), None),
            (
                google(json!([{"@type": "a.b/Help"}, retry_info("34.07s")])),
                Some(34_070),
            ),
            // Cut to whole seconds: some fraction of one.
            (google(json!([retry_info("0s")])), None),
            // The next request can go out soon, but the day stays spent.
            (google(json!([daily, retry_info("34s")])), None),
            // The words are only known to state a wait beside their own code.
            (
                json!({"error": {"code": "slow_down", "message": "try again in 5s"}}),
                None,
            ),
        ] {
            assert_eq!(
                refused(429, &body).failure().resets_in,
                millis.map(Duration::from_millis),
                "{body}"
            );
        }
    }

    #[test]
    fn a_body_without_a_known_code_reads_by_status_and_text() {
        for (status, body, class) in [
            (429, "Usage_Limit_Reached", QuotaSpent),
            (429, "insufficient_quota", QuotaSpent),
            (429, r#"data: {"error":{"code": 1310}}"#, QuotaSpent),
            (429, "insufficient_balance", NoBalance),
            (429, "slow down", RateLimited),
            (429, "", RateLimited),
            (402, "", NoBalance),
            (402, r#"{"error":{"type":"billing_error"}}"#, NoBalance),
            (
                403,
                r#"{"error":{"code":"insufficient_balance"}}"#,
                NoBalance,
            ),
            // A 403 can quote the prompt or come from a proxy, so its words do
            // not make it an empty balance.
            (
                403,
                r#"{"error":{"code":403,"message":"Your input was flagged","metadata":{"flagged_input":"my credit card payment"}}}"#,
                BadRequest,
            ),
            (403, "<html>blocked by load balancer</html>", BadRequest),
            (401, "", LoginRejected),
            (403, r#"{"error":{"code":"token_revoked"}}"#, LoginRejected),
            (400, "invalid_token", LoginRejected),
            (403, "Encountered invalidated OAuth token", LoginRejected),
            (403, "OAuth token has been invalidated", LoginRejected),
            (400, "bad request", BadRequest),
            (403, "forbidden", BadRequest),
            (404, "invalid_token", BadRequest),
            (499, "", BadRequest),
            (500, "insufficient_quota", Overloaded),
            (529, "overloaded", Overloaded),
            (302, "", Other),
            (600, "", Other),
        ] {
            let expected = Failure {
                class,
                resets_in: None,
                wait_helps: matches!(class, RateLimited | Overloaded),
            };
            assert_eq!(refused(status, body).failure(), expected, "{status} {body}");
        }
    }

    /// Anthropic's replies, as its API sends them. Only its own sentence at the
    /// start of its own error says that the account is spent.
    #[test]
    fn an_anthropic_400_for_a_spent_account_is_no_bad_request() {
        let reply = |message: &str| json!({"type": "error", "error": {"type": "invalid_request_error", "message": message}, "request_id": "req_fixture"});
        let credit = "Your credit balance is too low to access the Anthropic API. Please go to Plans & Billing to upgrade or purchase credits.";
        let limit = "You have reached your specified API usage limits. You will regain access on 2027-01-01 at 00:00 UTC.";
        let workspace = "You have reached your specified workspace API usage limits. You will regain access on 2027-01-01 at 00:00 UTC.";
        for (message, class) in [
            (credit, NoBalance),
            (limit, QuotaSpent),
            (workspace, QuotaSpent),
        ] {
            assert_failure(400, reply(message), class, false);
            assert!(refused(400, reply(message)).is_retryable_availability());

            // The same words from anywhere else are an ordinary bad request.
            let quoted = format!("messages.0.content: unexpected value: {message}");
            let mut other_type = reply(message);
            other_type["error"]["type"] = json!("not_found_error");
            for (status, body) in [
                (400, reply(&quoted)),
                (400, other_type),
                (400, json!({"error": {"message": message}})),
                (400, json!(message)),
                (413, reply(message)),
            ] {
                assert_eq!(
                    refused(status, &body).failure().class,
                    BadRequest,
                    "{status} {body}"
                );
            }
        }
        for message in [
            "max_tokens: Field required",
            "prompt is too long: 1000001 tokens > 1000000 maximum",
            "messages.1.content.0.text: my credit balance is too low",
            "",
        ] {
            assert_failure(400, reply(message), BadRequest, false);
        }
    }

    /// A gateway can wrap or move the code of the refusal it passes on.
    #[test]
    fn a_429_with_its_code_in_another_place_is_still_a_spent_account() {
        for (body, class) in [
            (
                json!({"error": {"code": 429, "message": "Provider returned error", "metadata": {
                    "raw": r#"{"error":{"code":"insufficient_quota"}}"#,
                }}}),
                QuotaSpent,
            ),
            (json!({"error": "insufficient_quota"}), QuotaSpent),
            (json!({"code": "1310", "msg": "limit"}), QuotaSpent),
            (
                json!({"detail": {"code": "usage_limit_reached"}}),
                QuotaSpent,
            ),
            (
                json!([{"error": {"code": "insufficient_quota"}}]),
                QuotaSpent,
            ),
            (json!({"message": "insufficient_balance"}), NoBalance),
            // A known code in its own field decides before any text.
            (
                json!({"error": {"type": "rate_limit_error", "message": "insufficient_quota"}}),
                RateLimited,
            ),
        ] {
            assert_eq!(refused(429, &body).failure().class, class, "{body}");
        }
    }

    #[test]
    fn errors_without_a_response_have_a_class() {
        let spent = |text: &str| Error::Other(format!("antigravity quota exhausted{text}"));
        for (text, seconds) in [
            ("", None),
            ("; resets in 4h12m3s", Some(15_123)),
            ("; resets in 2d1h", Some(176_400)),
            ("; resets in 99999999999999999999h", None),
        ] {
            let expected = Failure {
                class: QuotaSpent,
                resets_in: seconds.map(Duration::from_secs),
                wait_helps: false,
            };
            assert_eq!(spent(text).failure(), expected, "{text}");
        }
        for (error, class) in [
            (Error::StreamDropped("cut".into()), Interrupted),
            (Error::Cancelled, Cancelled),
            (Error::Other(OUT_OF_CREDIT.into()), NoBalance),
            (Error::Other(ANTIGRAVITY_SIGN_IN.into()), LoginRejected),
            (Error::Other("boom".into()), Other),
            (Error::MissingApiKey("p".into()), Other),
            (Error::InvalidResponse("garbage".into()), Other),
            (Error::InvalidResponse(declined(None)), Declined),
            (Error::InvalidResponse(declined(Some("no"))), Declined),
        ] {
            let expected = Failure {
                class,
                resets_in: None,
                wait_helps: false,
            };
            assert_eq!(error.failure(), expected, "{error}");
        }
    }

    /// An exhausted request retry is read by the refusal it ended on, with the
    /// wait stated beside it.
    #[test]
    fn an_exhausted_retry_reads_as_its_last_error() {
        let exhausted = |retry_after, source| Error::RetryExhausted {
            attempts: 3,
            retry_after,
            source: Box::new(source),
        };
        let error = exhausted(None, exhausted(None, refused(429, "slow down")));
        assert_eq!(error.failure().class, RateLimited);
        assert!(error.failure().wait_helps);
        assert_eq!(exhausted(None, Error::Cancelled).failure().class, Cancelled);

        let body = json!({"error": {"type": "rate_limit_error", "resets_in_seconds": 90}});
        let secs = Duration::from_secs;
        for (stated, resets_in, wait_helps) in [
            (None, 90, true),
            (Some(secs(40)), 40, true),
            // The server does not want the request again.
            (Some(NEVER), 90, false),
        ] {
            let expected = Failure {
                class: RateLimited,
                resets_in: Some(secs(resets_in)),
                wait_helps,
            };
            assert_eq!(
                exhausted(stated, refused(429, &body)).failure(),
                expected,
                "{stated:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_failed_connection_is_unreachable() {
        let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", closed.local_addr().unwrap());
        drop(closed);
        let error = Error::from(reqwest::get(url).await.unwrap_err());
        assert_eq!(error.failure().class, Unreachable);
        assert!(error.failure().wait_helps);
    }
}
