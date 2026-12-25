//! Whose bill a request is, and what it costs at list price.

use chrono::{DateTime, Datelike, Timelike, Utc, Weekday};
use ocean_core::usage::{Cost, Login, ModelRequest, Pays, Tokens};

use crate::{
    is_local_route, model_facts, CredentialKind, LoginKey, ModelSelection, Price, ProviderConfig,
    ProviderId, ResolvedCredential, PRIMARY_ACCOUNT,
};

/// The label of the login behind a hub, whose own name stays there.
const HUB_LABEL: &str = "login hub";

impl ProviderConfig {
    /// The login that a request with this configuration goes out with.
    pub fn login(&self) -> Login {
        let ModelSelection {
            provider, base_url, ..
        } = &self.selection;
        let label = self.hub.as_ref().map_or(PRIMARY_ACCOUNT, |_| HUB_LABEL);
        login(provider, base_url, self.credential.as_ref(), label)
    }
}

pub fn login(
    provider: &ProviderId,
    base_url: &str,
    credential: Option<&ResolvedCredential>,
    label: &str,
) -> Login {
    Login {
        provider: provider.as_str().into(),
        key: credential.map(|it| LoginKey::new(provider, &it.secret).as_str().to_owned()),
        label: credential.map(|_| label.to_owned()),
        pays: Some(pays(provider, base_url, credential)),
    }
}

fn pays(provider: &ProviderId, base_url: &str, credential: Option<&ResolvedCredential>) -> Pays {
    use ProviderId::{
        Antigravity, ClaudeCode, Cursor, Fake, Glm, Grok, KimiCoding, OpenAiChatGpt, OpenAiCodex,
    };
    match provider {
        Fake => Pays::Local,
        _ if is_local_route(provider.as_str(), base_url) => Pays::Local,
        OpenAiCodex | OpenAiChatGpt | ClaudeCode | KimiCoding | Grok | Cursor | Antigravity => {
            Pays::Plan
        }
        // Z.AI's Coding Plan has an address of its own.
        Glm if base_url.contains("/coding/") => Pays::Plan,
        _ if credential.is_some_and(|it| it.kind == CredentialKind::OAuthBearer) => Pays::Plan,
        _ => Pays::Key,
    }
}

/// What `request` costs at the price that its provider lists. `None` when the
/// tokens or the price are not known.
pub fn list_cost(request: &ModelRequest) -> Option<Cost> {
    let tokens = request.tokens?;
    let price = model_facts(&request.login.provider, &request.model).price?;
    let price_read_on = price.source?.read_on.to_owned();
    let at = DateTime::from_timestamp_millis(request.at_ms)?;
    // A program reports the sum of its own rounds. How long the prompt of each one
    // was is not known, so all of them count as short.
    let one_prompt = request.api != "native-cli";
    Some(Cost {
        nano_usd: price.nano_usd(tokens, at, one_prompt),
        price_read_on,
    })
}

impl Price {
    fn nano_usd(&self, tokens: Tokens, at: DateTime<Utc>, one_prompt: bool) -> i64 {
        let long = self
            .long_prompt
            .filter(|long| one_prompt && tokens.prompt() > u64::from(long.above));
        let (input_factor, output_factor) =
            long.map_or((1.0, 1.0), |long| (long.input_factor, long.output_factor));
        let prompt = tokens.fresh as f64 * self.input
            + tokens.cached as f64 * self.cached_input
            + tokens.written as f64 * self.cache_write;
        let dollars_per_million =
            prompt * input_factor + tokens.output as f64 * self.output * output_factor;
        let factor = self.changes.map_or(1.0, |changes| changes.factor(at));
        (dollars_per_million * factor * 1_000.0).round() as i64
    }
}

/// When a provider charges a multiple of its list price.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PriceChange {
    /// DeepSeek charges twice as much on weekdays from 01:00 to 04:00 and from
    /// 06:00 to 10:00 UTC. It does not on China's public holidays, which Ocean does
    /// not know: a request in these hours then counts double here.
    DeepSeekPeak,
    /// Google charges half until the end of 2026.
    HalfIn2026,
}

impl PriceChange {
    fn factor(self, at: DateTime<Utc>) -> f64 {
        match self {
            Self::DeepSeekPeak => {
                let weekend = matches!(at.weekday(), Weekday::Sat | Weekday::Sun);
                let peak = !weekend && matches!(at.hour(), 1..4 | 6..10);
                if peak {
                    2.0
                } else {
                    1.0
                }
            }
            Self::HalfIn2026 if at.year() <= 2026 => 0.5,
            Self::HalfIn2026 => 1.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CredentialSource, SecretString};
    use ocean_core::usage::{Asker, Purpose};

    const MILLION: u64 = 1_000_000;

    /// What a request at `time` costs.
    fn nano_usd(route: &str, tokens: Tokens, time: &str) -> Option<i64> {
        let (provider, model) = route.split_once('/').unwrap();
        let request = ModelRequest {
            at_ms: time.parse::<DateTime<Utc>>().unwrap().timestamp_millis(),
            asker: Asker::new(Purpose::Turn),
            login: Login {
                provider: provider.into(),
                key: None,
                label: None,
                pays: None,
            },
            api: if provider == "grok" { "native-cli" } else { "" }.into(),
            model: model.into(),
            tokens: Some(tokens),
            first_token_ms: None,
            total_ms: 0,
            tries: 1,
            cost: None,
            failure: None,
            request_id: None,
            limits: None,
        };
        let cost = list_cost(&request)?;
        let source = model_facts(provider, model).price.unwrap().source;
        assert_eq!(cost.price_read_on, source.unwrap().read_on);
        assert_eq!(
            list_cost(&ModelRequest {
                tokens: None,
                ..request
            }),
            None,
            "unknown tokens have no cost"
        );
        Some(cost.nano_usd)
    }

    fn nano(dollars: f64) -> i64 {
        (dollars * 1e9).round() as i64
    }

    const NOON: &str = "2027-02-03T12:00:00Z";

    #[test]
    fn each_kind_of_token_has_its_own_price() {
        let tokens = |fresh, cached, written, output| Tokens {
            fresh,
            cached,
            written,
            output,
            // A part of the output, which must not count twice.
            reasoning: output,
        };
        for (route, tokens, expected) in [
            (
                "claude-code/claude-opus-5-6",
                tokens(MILLION, 0, 0, 0),
                Some(4.0),
            ),
            (
                "anthropic/claude-opus-5-6",
                tokens(100_000, 500_000, 20_000, 10_000),
                Some(0.4 + 0.1 + 0.1 + 0.2),
            ),
            // The whole request is dearer once its prompt is long, cached or not.
            (
                "openai-codex/gpt-6.2-sol",
                tokens(72_000, 200_000, 0, 10_000),
                Some(0.144 + 0.02 + 0.1),
            ),
            (
                "openai-codex/gpt-6.2-sol",
                tokens(72_001, 200_000, 0, 10_000),
                Some(0.288004 + 0.04 + 0.15),
            ),
            // The CLI counts all of its rounds, which can each be short.
            (
                "xai/grok-4.7",
                tokens(300_000, 0, 0, 10_000),
                Some(1.2 + 0.12),
            ),
            (
                "grok/grok-4.7",
                tokens(300_000, 0, 0, 10_000),
                Some(0.6 + 0.06),
            ),
            // One token of the cheapest kind is not rounded away.
            (
                "deepseek/deepseek-flash",
                tokens(0, 1, 0, 0),
                Some(0.000_000_003),
            ),
            ("glm/glm-4.5-flash", tokens(MILLION, 0, 0, 0), Some(0.0)),
            // No price is not zero.
            ("cursor/auto", tokens(MILLION, 0, 0, 0), None),
            ("ollama/qwen3:8b", tokens(MILLION, 0, 0, 0), None),
            (
                "openai-compatible/vendor/model",
                tokens(MILLION, 0, 0, 0),
                None,
            ),
            ("anthropic/claude-opus-9", tokens(MILLION, 0, 0, 0), None),
        ] {
            assert_eq!(nano_usd(route, tokens, NOON), expected.map(nano), "{route}");
        }
    }

    #[test]
    fn a_price_that_changes_with_the_time_is_the_one_of_the_request() {
        let output = Tokens {
            output: MILLION,
            ..Tokens::default()
        };
        for (route, time, expected) in [
            // A Wednesday, a Saturday and a Sunday.
            ("deepseek/deepseek-v4-pro", "2027-02-03T00:59:59Z", 1.98),
            ("deepseek/deepseek-v4-pro", "2027-02-03T01:00:00Z", 3.96),
            ("deepseek/deepseek-v4-pro", "2027-02-03T04:00:00Z", 1.98),
            ("deepseek/deepseek-v4-pro", "2027-02-03T09:59:59Z", 3.96),
            ("deepseek/deepseek-v4-pro", "2027-02-03T10:00:00Z", 1.98),
            ("deepseek/deepseek-v4-pro", "2027-02-06T02:00:00Z", 1.98),
            ("deepseek/deepseek-v4-pro", "2027-02-07T02:00:00Z", 1.98),
            ("google/gemini-3.8-flash", "2026-12-31T23:59:59Z", 3.75),
            ("google/gemini-3.8-flash", "2027-01-01T00:00:00Z", 7.50),
        ] {
            assert_eq!(
                nano_usd(route, output, time),
                Some(nano(expected)),
                "{time}"
            );
        }
    }

    #[test]
    fn a_login_says_what_pays_and_never_its_secret() {
        let credential = |kind| ResolvedCredential {
            secret: SecretString::new("the-secret").unwrap(),
            source: CredentialSource::NotRequired,
            kind,
        };
        let key = credential(CredentialKind::ApiKey);
        let token = credential(CredentialKind::OAuthBearer);
        const PUBLIC: &str = "https://api.example.com/v1";
        for (provider, base_url, credential, expected) in [
            (ProviderId::Anthropic, PUBLIC, Some(&key), Pays::Key),
            (ProviderId::ClaudeCode, PUBLIC, Some(&token), Pays::Plan),
            (ProviderId::OpenAiCodex, PUBLIC, Some(&token), Pays::Plan),
            (ProviderId::KimiCoding, PUBLIC, Some(&key), Pays::Plan),
            (ProviderId::Glm, crate::GLM_BASE_URL, Some(&key), Pays::Plan),
            (
                ProviderId::Glm,
                "https://api.z.ai/api/paas/v4",
                Some(&key),
                Pays::Key,
            ),
            (ProviderId::Grok, "", None, Pays::Plan),
            (
                ProviderId::Ollama,
                "http://127.0.0.1:11434/v1",
                None,
                Pays::Local,
            ),
            (ProviderId::OpenAiCompatible, PUBLIC, Some(&key), Pays::Key),
            (
                ProviderId::OpenAiCompatible,
                "http://192.168.1.5:8080/v1",
                None,
                Pays::Local,
            ),
        ] {
            let login = login(&provider, base_url, credential, "work");
            assert_eq!(login.pays, Some(expected), "{login:?}");
            assert_eq!(login.label.as_deref(), credential.map(|_| "work"));
            assert_eq!(login.key.is_some(), credential.is_some());
            assert!(!format!("{login:?}").contains("the-secret"));
        }
    }

    #[test]
    fn a_configuration_names_its_own_login() {
        let config = ProviderConfig {
            selection: ModelSelection {
                provider: ProviderId::DeepSeek,
                model: "deepseek-flash".into(),
                base_url: "https://api.deepseek.com".into(),
                context_window: 1,
                max_output_tokens: 1,
            },
            credential: Some(ResolvedCredential {
                secret: SecretString::new("key").unwrap(),
                source: CredentialSource::NotRequired,
                kind: CredentialKind::ApiKey,
            }),
            hub: None,
            account_id: None,
        };
        let login = config.login();
        assert_eq!(login.provider, "deepseek");
        assert_eq!(login.label.as_deref(), Some(PRIMARY_ACCOUNT));
        assert_eq!(login.pays, Some(Pays::Key));
    }
}
