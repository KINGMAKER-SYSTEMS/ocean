//! Explicit, single-provider credential envelope for a future restricted turn.
//! It never reads environment variables or selects a fallback provider.
use ocean_protocol::{AuthMethod, Model};

const MAX_SECRET_BYTES: usize = 8192;
const MAX_MODEL_ID_BYTES: usize = 128;
const MAX_ACCOUNT_BYTES: usize = 128;

/// A single explicit credential. Deliberately does not implement Debug or Clone.
pub struct FactoryCredential {
    model: Model,
    secret: String,
    auth: AuthMethod,
    account_id: Option<String>,
}

/// Fixed failure class that never embeds model strings or credential material.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidFactoryCredential;

impl std::fmt::Display for InvalidFactoryCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("invalid factory credential or provider route")
    }
}
impl std::error::Error for InvalidFactoryCredential {}

impl FactoryCredential {
    /// Validate one explicit credential and official route. The caller must
    /// separately authorize this model for the Room and operator.
    pub fn new(
        model: Model,
        secret: String,
        auth: AuthMethod,
        account_id: Option<String>,
    ) -> Result<Self, InvalidFactoryCredential> {
        let visible = |value: &str, max: usize| {
            !value.is_empty()
                && value.len() <= max
                && value.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
        };
        let safe_id = |value: &str, max: usize| {
            !value.is_empty()
                && value.len() <= max
                && value.as_bytes()[0].is_ascii_alphanumeric()
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        };
        if !visible(&secret, MAX_SECRET_BYTES)
            || !safe_id(&model.id, MAX_MODEL_ID_BYTES)
            || model.name.is_empty()
            || model.name.len() > 256
            || model.name.chars().any(char::is_control)
            || model.context_window == 0
            || model.context_window > 1_000_000
            || model.max_tokens == 0
            || model.max_tokens > 65_536
            || model.max_tokens > model.context_window
            || account_id
                .as_deref()
                .is_some_and(|id| !safe_id(id, MAX_ACCOUNT_BYTES))
        {
            return Err(InvalidFactoryCredential);
        }
        let codex = match (
            model.api.as_str(),
            model.provider.as_str(),
            model.base_url.as_str(),
            auth,
        ) {
            (
                "anthropic-messages",
                "anthropic",
                "https://api.anthropic.com",
                AuthMethod::ApiKey | AuthMethod::Bearer,
            ) => false,
            (
                "openai-completions" | "openai-responses",
                "openai",
                "https://api.openai.com/v1",
                AuthMethod::Bearer,
            ) => false,
            (
                "codex-responses",
                "openai-codex",
                "https://chatgpt.com/backend-api/codex",
                AuthMethod::Bearer,
            ) => true,
            _ => return Err(InvalidFactoryCredential),
        };
        if !codex && account_id.is_some() {
            return Err(InvalidFactoryCredential);
        }
        Ok(Self {
            model,
            secret,
            auth,
            account_id,
        })
    }

    pub(crate) fn into_parts(self) -> (Model, String, AuthMethod, Option<String>) {
        (self.model, self.secret, self.auth, self.account_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn validate(model: Model, auth: AuthMethod, account: Option<&str>) -> bool {
        FactoryCredential::new(
            model,
            "secret-token".into(),
            auth,
            account.map(str::to_owned),
        )
        .is_ok()
    }

    #[test]
    fn accepts_only_explicit_official_provider_routes() {
        let anthropic = Model::anthropic_claude_sonnet_5();
        assert!(validate(anthropic.clone(), AuthMethod::ApiKey, None));
        assert!(validate(anthropic, AuthMethod::Bearer, None));
        assert!(validate(
            Model::openai_gpt_4o_mini(),
            AuthMethod::Bearer,
            None
        ));
        assert!(validate(
            Model::openai_responses("gpt-6", "https://api.openai.com/v1", 128_000, 16_384),
            AuthMethod::Bearer,
            None
        ));
        assert!(validate(
            Model::codex("gpt-6", 128_000, 16_384),
            AuthMethod::Bearer,
            Some("acct-123")
        ));
        assert!(!validate(
            Model::openai_gpt_4o_mini(),
            AuthMethod::ApiKey,
            None
        ));
        assert!(!validate(
            Model::codex("gpt-6", 128_000, 16_384),
            AuthMethod::ApiKey,
            None
        ));
        assert!(!validate(
            Model::anthropic_claude_sonnet_5(),
            AuthMethod::ApiKey,
            Some("account")
        ));
        assert!(!validate(
            Model::gemini_2_0_flash(),
            AuthMethod::Bearer,
            None
        ));
        for endpoint in [
            "http://api.openai.com/v1",
            "https://api.openai.com/v1/",
            "https://api.openai.com.evil.test/v1",
            "https://user@api.openai.com/v1",
            "https://api.openai.com/v1?secret=x",
        ] {
            let mut model = Model::openai_gpt_4o_mini();
            model.base_url = endpoint.into();
            assert!(!validate(model, AuthMethod::Bearer, None));
        }
        let mut mismatched = Model::codex("gpt-6", 128_000, 16_384);
        mismatched.provider = "openai".into();
        assert!(!validate(mismatched, AuthMethod::Bearer, None));
    }

    #[test]
    fn rejects_unsafe_secrets_model_ids_and_account_headers() {
        let base = Model::codex("gpt-6", 128_000, 16_384);
        for secret in [
            "".to_string(),
            " ".into(),
            "secret\r\nInjected: x".into(),
            "x".repeat(MAX_SECRET_BYTES + 1),
        ] {
            assert!(
                FactoryCredential::new(base.clone(), secret, AuthMethod::Bearer, None).is_err()
            );
        }
        for id in [
            "",
            "../secret",
            "gpt 6",
            "gpt/other",
            "gpt\nheader",
            ".hidden",
        ] {
            let mut model = base.clone();
            model.id = id.into();
            assert!(!validate(model, AuthMethod::Bearer, None));
        }
        for account in ["", "bad id", "acct\r\nheader", "acct/other"] {
            assert!(!validate(base.clone(), AuthMethod::Bearer, Some(account)));
        }
        let mut invalid = base.clone();
        invalid.max_tokens = 0;
        assert!(!validate(invalid, AuthMethod::Bearer, None));
        let envelope = FactoryCredential::new(
            base,
            "single-secret".into(),
            AuthMethod::Bearer,
            Some("acct-123".into()),
        )
        .unwrap();
        let (_, secret, auth, account) = envelope.into_parts();
        assert_eq!(secret, "single-secret");
        assert_eq!(auth, AuthMethod::Bearer);
        assert_eq!(account.as_deref(), Some("acct-123"));
    }
}
