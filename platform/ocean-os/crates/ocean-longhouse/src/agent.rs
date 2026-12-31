//! Real LLM worker agents on **cheap** models.
//!
//! Each longhouse worker is one focused, single-turn LLM call. We reuse the
//! existing unified provider machinery — `ocean_protocol::stream_simple` plus
//! `ocean_providers` for credential + model-alias resolution — rather than
//! writing any new HTTP client. Keys come from `~/.config/ocean-rs/auth.json`
//! (the same path the daemon already resolves), so deepseek + kimi work with
//! zero extra config.
//!
//! Prompts are deliberately short (these are cheap models doing one turn each),
//! and every call is best-effort: if a model errors or times out, that agent
//! simply doesn't contribute. A council never crashes because one worker fell
//! over.

use std::time::Duration;

use futures::StreamExt;
use ocean_core::usage::Asker;
use ocean_protocol::{
    stream_simple, AssistantMessageEvent, AuthMethod, Content, Context, Message, Meter, MeterSink,
    Model, StreamOptions, ThinkingLevel,
};
use ocean_providers::{ProviderConfig, ProviderEnv};

use crate::tokens::{reported_usage, Asked};

/// How long any single cheap-model turn is allowed to run before we give up on
/// that agent (it just doesn't contribute its mark).
const AGENT_TURN_TIMEOUT: Duration = Duration::from_secs(45);

/// Max output tokens per worker turn. Kept small — proposals and votes are short.
const AGENT_MAX_TOKENS: u32 = 512;

/// The same for a model that cannot stop thinking: its thoughts count too, and one
/// that spends the cap on them answers nothing.
const THINKING_AGENT_MAX_TOKENS: u32 = 4_096;

/// A resolved model handle plus its API key, ready to drive `stream_simple`.
#[derive(Clone)]
pub struct ModelHandle {
    /// The alias the operator/council asked for (e.g. "deepseek-v4-flash").
    pub alias: String,
    model: Model,
    auth: AuthMethod,
    api_key: Option<String>,
    base_url: String,
    /// The council belongs to a chat that stays on its owner's own computers.
    local_only: bool,
    meter: Option<Meter>,
}

impl ModelHandle {
    /// The model id as the provider sees it.
    pub fn model_id(&self) -> &str {
        &self.model.id
    }

    /// Durable correlation identity used by the Longhouse evidence engine.
    /// Replicas routed to the same provider/model share one evidence budget,
    /// even when the roster gave them different display labels.
    pub fn correlation_group(&self) -> String {
        format!("{}:{}", self.model.provider, self.model.id)
    }

    /// Whether a usable credential was found for this model.
    pub fn has_credential(&self) -> bool {
        self.api_key.is_some()
    }

    /// Resolve a model alias (e.g. `deepseek-v4-flash`, `kimi-k2.6`) into a
    /// ready-to-call handle, pulling the credential from the standard auth.json.
    ///
    /// This reuses `ocean_providers::resolve_provider_config` exactly as the
    /// daemon does, just with `OCEAN_MODEL` pinned to the requested alias, so a
    /// council can mix models per-agent without touching the daemon's globally
    /// selected model. Each request leaves a row for `asker` with `sink`.
    pub fn resolve(alias: &str, sink: Option<MeterSink>, asker: &Asker) -> anyhow::Result<Self> {
        let config = ocean_providers::resolve_provider_config(&Self::env(alias))
            .map_err(|e| anyhow::anyhow!("resolve model '{alias}': {e}"))?;
        let login = config.login();
        let mut handle = Self::from_provider_config(alias, config);
        handle.meter = sink.map(|sink| Meter {
            sink,
            asker: asker.clone(),
            login,
        });
        Ok(handle)
    }

    /// Whether requests to this model would leave the owner's own computers.
    pub fn runs_elsewhere(alias: &str) -> bool {
        ocean_providers::resolve_model_selection(&Self::env(alias))
            .is_ok_and(|selection| !ocean_providers::selection_stays_local(&selection))
    }

    /// The environment with the model selection pinned to the requested alias. We
    /// intentionally drop any inherited OCEAN_MODEL/OCEAN_PROVIDER so the alias
    /// decides routing.
    fn env(alias: &str) -> ProviderEnv {
        let mut env = ProviderEnv::from_process();
        env.vars
            .insert("OCEAN_MODEL".to_string(), alias.to_string());
        env.vars.remove("OCEAN_PROVIDER");
        env
    }

    /// Build a handle from an already-resolved provider config.
    pub fn from_provider_config(alias: &str, config: ProviderConfig) -> Self {
        let credential = config.credential.as_ref();
        Self {
            alias: alias.to_string(),
            model: Model::from_selection(&config.selection),
            auth: AuthMethod::of(credential),
            // This handle opens a direct provider connection. A hub key belongs
            // exclusively to the relay transport.
            api_key: credential
                .filter(|_| config.hub.is_none())
                .map(|c| c.secret.expose().to_string()),
            base_url: config.selection.base_url,
            local_only: false,
            meter: None,
        }
    }

    pub fn with_local_only(mut self, local_only: bool) -> Self {
        self.local_only = local_only;
        self
    }

    fn options(&self) -> StreamOptions {
        let can_stop_thinking = self.model.thinking.contains(ThinkingLevel::Off);
        StreamOptions {
            // Intentionally leave `temperature` unset: some cheap models
            // (e.g. kimi-k2.6) reject any value other than their default and
            // return a 400. Letting each provider use its own default keeps a
            // mixed-model council from dropping a worker over a sampling param.
            max_tokens: Some(if can_stop_thinking {
                AGENT_MAX_TOKENS
            } else {
                THINKING_AGENT_MAX_TOKENS
            }),
            // The least that the model can do.
            reasoning: Some(ThinkingLevel::Off),
            api_key: self.api_key.clone(),
            auth: self.auth,
            base_url: Some(self.base_url.clone()),
            local_only: self.local_only,
            meter: self.meter.clone(),
            ..Default::default()
        }
    }

    /// Run one focused turn: send `system` + `user` to the model and return the
    /// assistant's text. Best-effort — returns `None` on any error, timeout, or
    /// missing credential, so a downed worker never breaks the council.
    pub async fn ask(&self, system: &str, user: &str) -> Option<String> {
        self.ask_counted(system, user)
            .await
            .map(|asked| asked.text)
            .filter(|text| !text.is_empty())
    }

    /// [`ask`](Self::ask) that also returns the usage the provider reported. An
    /// answer without text comes back as `Some` with empty `text` only when the
    /// provider reported usage for it, so the caller can count the call.
    pub async fn ask_counted(&self, system: &str, user: &str) -> Option<Asked> {
        if self.api_key.is_none() {
            tracing::warn!(alias = %self.alias, "no credential for model; skipping agent");
            return None;
        }

        let ctx = Context {
            system_prompt: Some(system.to_string()),
            messages: vec![Message::user_text(user)],
            tools: Vec::new(),
            dynamic_tool_declarations: Vec::new(),
            tool_choice: ocean_protocol::ToolChoice::Auto,
        };
        let fut = run_once(&self.model, ctx, self.options());
        match tokio::time::timeout(AGENT_TURN_TIMEOUT, fut).await {
            Ok(Ok((text, reported))) => {
                let text = text.trim().to_string();
                if text.is_empty() {
                    tracing::warn!(alias = %self.alias, "agent answered without text");
                    // The provider billed the call; keep its usage, empty text.
                    reported.map(|reported| Asked {
                        text,
                        reported: Some(reported),
                    })
                } else {
                    Some(Asked { text, reported })
                }
            }
            Ok(Err(e)) => {
                tracing::warn!(alias = %self.alias, error = %e, "agent turn failed");
                None
            }
            Err(_) => {
                tracing::warn!(alias = %self.alias, "agent turn timed out");
                None
            }
        }
    }
}

/// Drive `stream_simple` to completion and collect the assistant text and the
/// usage the terminal message reported.
async fn run_once(
    model: &Model,
    ctx: Context,
    options: StreamOptions,
) -> anyhow::Result<(String, Option<(u64, u64)>)> {
    let mut stream = stream_simple(model, &ctx, &options)
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;

    let mut buf = String::new();
    let mut reported = None;
    while let Some(ev) = stream.next().await {
        match ev.map_err(|e| anyhow::anyhow!("{e}"))? {
            AssistantMessageEvent::TextDelta { delta, .. } => buf.push_str(&delta),
            AssistantMessageEvent::Done { message, .. } => {
                reported = reported_usage(&message.usage);
                // Prefer the terminal message's text if deltas were sparse.
                if buf.trim().is_empty() {
                    for c in &message.content {
                        if let Content::Text { text } = c {
                            buf.push_str(text);
                        }
                    }
                }
                break;
            }
            AssistantMessageEvent::Error { error, .. } => {
                let msg = error
                    .error_message
                    .unwrap_or_else(|| "provider error".into());
                return Err(anyhow::anyhow!(msg));
            }
            _ => {}
        }
    }
    Ok((buf, reported))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocean_providers::{
        CredentialKind, CredentialSource, ModelSelection, ProviderId, ResolvedCredential,
        SecretString,
    };

    /// Hand-written provider config: no network, no real keys, no env reads.
    fn config(provider: ProviderId, model: &str, key: Option<&str>) -> ProviderConfig {
        ProviderConfig {
            hub: None,
            selection: ModelSelection {
                provider,
                model: model.to_string(),
                base_url: "https://example.test/v1".to_string(),
                context_window: 65_536,
                max_output_tokens: 4_096,
            },
            credential: key.map(|k| ResolvedCredential {
                secret: SecretString::new(k).expect("non-empty test key"),
                source: CredentialSource::Env {
                    name: "TEST_KEY".to_string(),
                },
                kind: CredentialKind::ApiKey,
            }),
            account_id: None,
        }
    }

    fn deepseek(key: Option<&str>) -> ProviderConfig {
        config(ProviderId::DeepSeek, "deepseek-v4-flash", key)
    }

    #[tokio::test]
    async fn a_council_of_a_local_chat_asks_no_hosted_model() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mut config = deepseek(Some("sk-x"));
        config.selection.base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let seat = ModelHandle::from_provider_config("seat", config);
        let asked = async {
            tokio::time::timeout(Duration::from_millis(300), listener.accept())
                .await
                .is_ok()
        };
        let seat = seat.with_local_only(true);
        let (answer, asked) = tokio::join!(seat.ask("", "secret"), asked);
        assert_eq!(answer, None);
        assert!(!asked);
    }

    #[test]
    fn model_id_is_the_underlying_model_not_the_alias() {
        let handle = ModelHandle::from_provider_config("my-local-alias", deepseek(Some("sk-x")));
        assert_eq!(handle.model_id(), "deepseek-v4-flash");
        // The alias is carried separately and never reinterpreted as the id.
        assert_eq!(handle.alias, "my-local-alias");
    }

    #[test]
    fn correlation_group_groups_aliases_of_one_provider() {
        // Two roster aliases that resolve to the same provider/model share one
        // evidence budget.
        let a = ModelHandle::from_provider_config("seat-alpha", deepseek(Some("sk-x")));
        let b = ModelHandle::from_provider_config("seat-beta", deepseek(Some("sk-y")));
        assert_eq!(a.correlation_group(), b.correlation_group());
        assert_eq!(a.correlation_group(), "deepseek:deepseek-v4-flash");
    }

    #[test]
    fn correlation_group_separates_two_providers() {
        let deep = ModelHandle::from_provider_config("seat-deep", deepseek(Some("sk-x")));
        let kimi = ModelHandle::from_provider_config(
            "seat-kimi",
            config(ProviderId::Kimi, "deepseek-v4-flash", Some("sk-y")),
        );
        // Same model id, different provider: still distinct groups.
        assert_eq!(deep.model_id(), kimi.model_id());
        assert_ne!(deep.correlation_group(), kimi.correlation_group());
        assert_eq!(kimi.correlation_group(), "kimi:deepseek-v4-flash");
    }

    #[test]
    fn a_seat_speaks_the_wire_of_its_provider() {
        for (provider, model, api) in [
            (
                ProviderId::Anthropic,
                "claude-haiku-5-5",
                "anthropic-messages",
            ),
            (
                ProviderId::ClaudeCode,
                "claude-haiku-5-5",
                "anthropic-messages",
            ),
            (ProviderId::Google, "gemini-9-flash", "google-generative-ai"),
            (ProviderId::OpenAi, "gpt-6-luna", "openai-responses"),
            (
                ProviderId::DeepSeek,
                "deepseek-v4-flash",
                "openai-completions",
            ),
        ] {
            let handle = ModelHandle::from_provider_config("seat", config(provider, model, None));
            assert_eq!(handle.model.api, api, "{model}");
        }
    }

    /// The token of a Claude login goes out as a bearer token, not as an API key.
    #[test]
    fn a_login_authenticates_as_a_bearer_token() {
        let mut claude = config(ProviderId::ClaudeCode, "claude-haiku-5-5", Some("token"));
        let as_key = ModelHandle::from_provider_config("seat", claude.clone());
        assert_eq!(as_key.auth, AuthMethod::ApiKey);
        claude.credential.as_mut().unwrap().kind = CredentialKind::OAuthBearer;
        let as_login = ModelHandle::from_provider_config("seat", claude);
        assert_eq!(as_login.auth, AuthMethod::Bearer);
    }

    /// A seat thinks as little as its model can, and one that has to think keeps
    /// room for an answer.
    #[test]
    fn thinking_leaves_a_seat_room_to_answer() {
        for (provider, model, cap) in [
            (ProviderId::DeepSeek, "deepseek-flash", 512),
            (ProviderId::Google, "gemini-4-neon", 4_096),
            (ProviderId::Xai, "grok-4.7", 4_096),
            (ProviderId::Glm, "glm-5.4", 4_096),
        ] {
            let seat = ModelHandle::from_provider_config("seat", config(provider, model, None));
            let options = seat.options();
            assert_eq!(options.max_tokens, Some(cap), "{model}");
            assert_eq!(options.reasoning, Some(ThinkingLevel::Off), "{model}");
        }
    }

    #[test]
    fn has_credential_reflects_the_resolved_key() {
        assert!(
            ModelHandle::from_provider_config("seat-1", deepseek(Some("sk-x"))).has_credential()
        );
        assert!(!ModelHandle::from_provider_config("seat-2", deepseek(None)).has_credential());
    }

    /// Nothing listens there: the request fails, and is one of the council.
    #[tokio::test]
    async fn a_worker_leaves_a_row_for_its_council() {
        let mut config = deepseek(Some("sk-x"));
        config.selection.base_url = "http://127.0.0.1:9".into();
        let rows = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let kept = rows.clone();
        let meter = Meter {
            sink: MeterSink::new(move |row| kept.lock().unwrap().push(row)),
            asker: Asker::new(ocean_core::usage::Purpose::Council),
            login: config.login(),
        };
        let seat = ModelHandle {
            meter: Some(meter.clone()),
            ..ModelHandle::from_provider_config("seat", config)
        };
        assert_eq!(seat.ask("system", "user").await, None);
        let rows = rows.lock().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].asker, meter.asker);
        assert_eq!(rows[0].login, meter.login);
    }
}
