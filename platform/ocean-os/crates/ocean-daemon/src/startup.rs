//! One-time startup config validation (OCEAN-276).
//!
//! Critical runtime env (telephony, STT/TTS, retry policy, Longhouse) is read
//! *lazily* deep inside the call/token/provider handlers — so a misconfigured
//! deployment looks healthy at boot and only fails when the operator places the
//! first call (or fires the first turn). This module runs ONCE at boot and:
//!
//! - **Fail-fast** on a value that is *set but malformed* — a `LIVEKIT_URL` that
//!   isn't a URL, an `OCEAN_CALL_CALLER_NUMBER` that isn't E.164, a numeric env
//!   (`OCEAN_RETRY_MAX_ATTEMPTS`, the call timeouts, the Longhouse timeout, the
//!   shutdown grace) that isn't a number, a bad `OCEAN_LONGHOUSE_MODE`, an
//!   `OCEAN_ASSISTANTS_DIR` that exists but isn't a directory. The daemon
//!   refuses to boot rather than carry a typo to first use. A Longhouse mode the
//!   daemon cannot honour (`local` / `remote`: nothing in the daemon contacts
//!   `OCEAN_LONGHOUSE_URL`) is refused the same way, so the boot summary never
//!   names a mode that is not in effect (issue #313).
//! - **Warn** on a *partially / inconsistently configured feature* — LiveKit
//!   key without secret, an outbound trunk without LiveKit creds, telephony
//!   configured but no publish token — so the operator sees the gap at boot,
//!   not at first call.
//! - **Log a readiness summary** — which optional features (telephony, in-room
//!   voice, STT, TTS, providers, Longhouse) are configured/ready vs unconfigured
//!   — one boot line so the operator knows what's live.
//!
//! Crucially this NEVER *requires* an optional feature: a daemon with no
//! telephony/STT/provider creds must still boot fine for non-call use. We only
//! fail-fast on MALFORMED values, and warn on partial feature config.

use std::env;
use std::net::SocketAddr;
use std::path::Path;

use ocean_agent::{
    old_helpers,
    own_agents::{self, Outcome},
    Settings,
};
use ocean_longhouse::LonghouseMode;
use ocean_runtime::tools::delete_guard::{self, GuardConfig, GuardState};

/// The daemon's default listen address, used when `OCEAN_BIND` is unset,
/// empty, or whitespace-only. Single source of truth for validation and
/// listen-time resolution (they previously disagreed — see OCEAN-259).
const DEFAULT_BIND: &str = "127.0.0.1:4780";

/// Validated startup configuration resolved by [`validate_startup_config`].
#[derive(Debug)]
pub struct StartupConfig {
    /// The exact addresses the daemon binds: the entries of `OCEAN_BIND`, or the
    /// loopback when it has none. `main` listens on this value directly, so the
    /// validated and the used addresses cannot diverge.
    pub bind: Vec<SocketAddr>,
    /// The Longhouse mode the daemon will actually run in (issue #313):
    /// `Embedded` (the default) mounts the `/v1/longhouse/*` routes and the
    /// `longhouse__*` capability tools; `Disabled` mounts neither. `local` and
    /// `remote` never reach here — they are refused as unsupported, because no
    /// daemon code contacts `OCEAN_LONGHOUSE_URL`. `main` consumes this value
    /// instead of re-reading the variable, exactly like [`StartupConfig::bind`].
    pub longhouse_mode: LonghouseMode,
}

/// A single fatal config problem: an env var is set but its value is malformed.
struct ConfigError {
    var: &'static str,
    value: String,
    reason: String,
}

/// Run the full startup validation pass. Returns `Err` (so `main` aborts boot)
/// when any set env var is malformed; otherwise `Ok(StartupConfig)` after
/// emitting any partial-feature warnings and the readiness summary. The
/// returned config carries the resolved `OCEAN_BIND` addresses so `main`
/// never re-reads the raw variable and diverges from what validated here.
///
/// Pure over the process environment, so the tests below drive it by setting /
/// clearing real env vars. It performs no I/O beyond a single `Path::is_dir`
/// stat for `OCEAN_ASSISTANTS_DIR`.
pub fn validate_startup_config() -> anyhow::Result<StartupConfig> {
    let mut errors: Vec<ConfigError> = Vec::new();

    let bind = resolve_bind(&mut errors);
    let longhouse_mode = validate_longhouse(&mut errors);
    validate_longhouse_prepare(&mut errors);
    validate_allowed_hosts(&mut errors);
    validate_mesh_peers(&mut errors);
    validate_login_hub(&mut errors);
    validate_livekit_url(&mut errors);
    validate_caller_number(&mut errors);
    validate_u64_envs(&mut errors);
    validate_assistants_dir(&mut errors);

    if !errors.is_empty() {
        // Log each malformed var clearly (operators read the daemon log), then
        // return a single aggregated error so the process exits non-zero with a
        // message naming everything that's wrong — not just the first.
        for e in &errors {
            tracing::error!(
                var = e.var,
                value = %redact_if_secret(e.var, &e.value),
                reason = %e.reason,
                "startup config invalid"
            );
        }
        let summary = errors
            .iter()
            .map(|e| format!("{} ({})", e.var, e.reason))
            .collect::<Vec<_>>()
            .join("; ");
        anyhow::bail!("startup config validation failed: {summary}");
    }

    // Past fail-fast: nothing malformed. Now surface partial-feature gaps and the
    // readiness summary so the operator sees, at boot, exactly what's live.
    warn_partial_features();
    log_readiness_summary(longhouse_mode);

    Ok(StartupConfig {
        bind,
        longhouse_mode,
    })
}

/// Read an env var as a trimmed, non-empty `Option<String>`. Unset, empty, and
/// whitespace-only all collapse to `None` — the "absent" case every optional
/// feature treats as "not configured".
fn opt(key: &str) -> Option<String> {
    env::var(key)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// True when the var is set to a non-empty value.
fn is_set(key: &str) -> bool {
    opt(key).is_some()
}

/// Redact obvious secrets in log output. Keys/secrets/tokens never belong in a
/// log line even when malformed.
fn redact_if_secret(var: &str, value: &str) -> String {
    let upper = var.to_ascii_uppercase();
    if upper.contains("KEY") || upper.contains("SECRET") || upper.contains("TOKEN") {
        "<redacted>".to_string()
    } else {
        value.to_string()
    }
}

/// The listen addresses in `OCEAN_BIND`, separated by commas, exactly as `main` will
/// bind them (OCEAN-259), or [`DEFAULT_BIND`] when it holds none. An entry that is no
/// socket address records an error, which callers must treat as fatal (the aggregate
/// error return in `validate_startup_config` enforces that before boot proceeds).
fn resolve_bind(errors: &mut Vec<ConfigError>) -> Vec<SocketAddr> {
    let raw = opt("OCEAN_BIND").unwrap_or_else(|| DEFAULT_BIND.into());
    let mut addresses = Vec::new();
    for entry in raw.split(',').map(str::trim) {
        match entry.parse() {
            Ok(address) => addresses.push(address),
            Err(_) => errors.push(ConfigError {
                var: "OCEAN_BIND",
                value: entry.to_string(),
                reason: "not a valid host:port socket address".to_string(),
            }),
        }
    }
    addresses
}

/// Every `OCEAN_ALLOWED_HOSTS` entry must parse. A malformed entry used to be
/// dropped silently, after which every request by that name got a 421 with no
/// hint why; failing boot names the entry instead.
fn validate_allowed_hosts(errors: &mut Vec<ConfigError>) {
    let Some(raw) = opt(crate::host_guard::ALLOWED_HOSTS_ENV) else {
        return;
    };
    for (entry, parsed) in crate::host_guard::allowed_host_entries(&raw) {
        if let Err(reason) = parsed {
            errors.push(ConfigError {
                var: crate::host_guard::ALLOWED_HOSTS_ENV,
                value: entry,
                reason,
            });
        }
    }
}

/// `OCEAN_MESH_PEERS`, when set, must be comma-separated `name=url` entries
/// with a lowercase slug name, a plain http(s) URL and no repeated name. A bad
/// entry would otherwise silently drop that peer's models from the picker.
fn validate_mesh_peers(errors: &mut Vec<ConfigError>) {
    let Some(raw) = opt(ocean_providers::MESH_PEERS_ENV) else {
        return;
    };
    for entry in ocean_providers::parse_mesh_peers(&raw).1 {
        errors.push(ConfigError {
            var: ocean_providers::MESH_PEERS_ENV,
            value: entry,
            reason: "must be name=http(s)://host[:port]/path, with a lowercase \
                     [a-z0-9_-] name used once and no user info in the URL"
                .to_string(),
        });
    }
}

fn validate_login_hub(errors: &mut Vec<ConfigError>) {
    let var = ocean_providers::LOGIN_HUB_URL_ENV;
    if let Some(raw) = opt(var) {
        if let Err(reason) = ocean_providers::parse_login_hub_url(&raw) {
            errors.push(ConfigError {
                var,
                value: "<redacted>".into(),
                reason: reason.into(),
            });
        }
    }
    let var = ocean_providers::LOGIN_HUB_KEY_ENV;
    if opt(var).is_some_and(|key| !ocean_providers::valid_login_hub_key(&key)) {
        errors.push(ConfigError {
            var,
            value: "<redacted>".into(),
            reason: "must be a bearer token without embedded whitespace".into(),
        });
    }
}

/// `LIVEKIT_URL`, when set, must be an http(s)/wss URL — the exact shape
/// `ocean_call::{SipConfig,LiveKitTokenConfig}::validate` enforce at call time.
fn validate_livekit_url(errors: &mut Vec<ConfigError>) {
    if let Some(url) = opt("LIVEKIT_URL") {
        if !url.starts_with("http") && !url.starts_with("wss") {
            errors.push(ConfigError {
                var: "LIVEKIT_URL",
                value: url,
                reason: "must be an http(s)/wss URL".to_string(),
            });
        }
    }
}

/// `OCEAN_CALL_CALLER_NUMBER`, when set, must normalize to a valid E.164 number
/// — the same check `SipConfig::validate` makes, hoisted to boot so a bad caller
/// id fails the daemon at startup instead of at first dial.
fn validate_caller_number(errors: &mut Vec<ConfigError>) {
    if let Some(num) = opt("OCEAN_CALL_CALLER_NUMBER") {
        if ocean_call::normalize_e164(&num).is_none() {
            errors.push(ConfigError {
                var: "OCEAN_CALL_CALLER_NUMBER",
                value: num,
                reason: "not a valid E.164 phone number".to_string(),
            });
        }
    }
}

/// Numeric env vars that are read lazily with lenient `parse().ok()` fallbacks
/// deep in the providers / call loop / shutdown path. A typo today is silently
/// ignored (and the default used), so a deliberate operator override that's
/// fat-fingered quietly does nothing. Validate them up front: if set, they must
/// parse as `u64`.
fn validate_u64_envs(errors: &mut Vec<ConfigError>) {
    const NUMERIC_U64_ENVS: &[&str] = &[
        // Provider retry policy (ocean-protocol::retry).
        ocean_protocol::retry::ENV_MAX_ATTEMPTS,
        ocean_protocol::retry::ENV_BASE_BACKOFF_MS,
        ocean_protocol::retry::ENV_MAX_BACKOFF_MS,
        // Call-loop turn timeouts (ocean-call::session_task).
        "OCEAN_CALL_SUMMARY_TIMEOUT_MS",
        "OCEAN_CALL_ANSWER_TIMEOUT_MS",
        // Longhouse request timeout (ocean-longhouse::config).
        "OCEAN_LONGHOUSE_TIMEOUT_MS",
        // Graceful-shutdown drain budget (this crate's `shutdown_grace`).
        "OCEAN_SHUTDOWN_GRACE_SECS",
    ];

    for &key in NUMERIC_U64_ENVS {
        if let Some(raw) = opt(key) {
            if raw.parse::<u64>().is_err() {
                errors.push(ConfigError {
                    var: key,
                    value: raw,
                    reason: "must be a non-negative integer".to_string(),
                });
            }
        }
    }
}

/// Longhouse mode + URL. `OCEAN_LONGHOUSE_MODE`, when set, must be one of the
/// recognized modes (otherwise `LonghouseConfig::from_env` silently keeps the
/// default `embedded`, masking the operator's intent). Only `disabled` and
/// `embedded` are honoured by this daemon (issue #313): nothing in the daemon
/// contacts `OCEAN_LONGHOUSE_URL`, so `local` / `remote` would boot, log a mode
/// that has no effect and then keep running embedded — refuse them rather than
/// lie. `OCEAN_LONGHOUSE_URL`, when set, must look like an http(s)/wss URL.
///
/// Returns the mode the daemon will run in, so `main` and the readiness summary
/// consume one resolved value instead of each re-reading the variable.
fn validate_longhouse(errors: &mut Vec<ConfigError>) -> LonghouseMode {
    let mut resolved = LonghouseMode::default();
    if let Some(mode) = opt("OCEAN_LONGHOUSE_MODE") {
        match LonghouseMode::parse(&mode) {
            Some(mode @ (LonghouseMode::Disabled | LonghouseMode::Embedded)) => {
                // The URL check below still applies: a set-but-garbage URL is a
                // typo worth naming even when the mode ignores it.
                resolved = mode;
            }
            Some(_) => errors.push(ConfigError {
                var: "OCEAN_LONGHOUSE_MODE",
                value: mode.clone(),
                reason: "local and remote are not supported by this daemon; use \
                         disabled or embedded (OCEAN_LONGHOUSE_URL is never contacted)"
                    .to_string(),
            }),
            None => errors.push(ConfigError {
                var: "OCEAN_LONGHOUSE_MODE",
                value: mode,
                reason: "must be one of: disabled | embedded | local | remote".to_string(),
            }),
        }
    }
    if let Some(url) = opt("OCEAN_LONGHOUSE_URL") {
        if !url.starts_with("http") && !url.starts_with("wss") {
            errors.push(ConfigError {
                var: "OCEAN_LONGHOUSE_URL",
                value: url,
                reason: "must be an http(s)/wss URL".to_string(),
            });
        }
    }

    resolved
}

/// `OCEAN_LONGHOUSE_PREPARE`, when set, is the pre-turn consult switch. Any
/// value is accepted by the turn path (only an explicit off spelling disables
/// it), so an operator who typos `OCEAN_LONGHOUSE_PREPARE=nope` gets a
/// default-ON consult and no hint. Fail fast on anything but a recognised
/// on/off spelling — the same posture `OCEAN_BIND` and the mode get.
fn validate_longhouse_prepare(errors: &mut Vec<ConfigError>) {
    const OFF: &[&str] = &["0", "false", "no", "off"];
    const ON: &[&str] = &["1", "true", "yes", "on"];
    if let Some(raw) = opt("OCEAN_LONGHOUSE_PREPARE") {
        // Same normalisation as the turn gate: trimmed, case-insensitive.
        let value = raw.trim().to_ascii_lowercase();
        if !OFF.contains(&value.as_str()) && !ON.contains(&value.as_str()) {
            errors.push(ConfigError {
                var: "OCEAN_LONGHOUSE_PREPARE",
                value: raw,
                reason: "must be an on/off switch (1|true|yes|on|0|false|no|off)".to_string(),
            });
        }
    }
}

/// `OCEAN_ASSISTANTS_DIR`, when set, points at the editable per-surface profile
/// tree the agent reads at turn time. If the path exists but is a *file* (not a
/// directory), every profile read silently misses and surfaces fall back to the
/// compiled-in seed — a confusing, silent misconfig. If it doesn't exist yet
/// that's fine (it's created/optional), so we only fail on exists-but-not-a-dir.
fn validate_assistants_dir(errors: &mut Vec<ConfigError>) {
    if let Some(dir) = opt("OCEAN_ASSISTANTS_DIR") {
        let path = std::path::Path::new(&dir);
        if path.exists() && !path.is_dir() {
            errors.push(ConfigError {
                var: "OCEAN_ASSISTANTS_DIR",
                value: dir,
                reason: "path exists but is not a directory".to_string(),
            });
        }
    }
}

/// Warn on partially / inconsistently configured optional features. None of
/// these abort boot — the daemon runs fine without the feature — but each gap
/// means a feature the operator *partly* configured silently won't work, so we
/// say so at boot rather than at first use.
fn warn_partial_features() {
    let lk_url = is_set("LIVEKIT_URL");
    let lk_key = is_set("LIVEKIT_API_KEY");
    let lk_secret = is_set("LIVEKIT_API_SECRET");
    let trunk = is_set("OCEAN_CALL_OUTBOUND_TRUNK");
    let caller = is_set("OCEAN_CALL_CALLER_NUMBER");

    // LiveKit auth pair: one half without the other mints nothing (in-room voice
    // tokens AND the call tap both need both halves).
    if lk_key != lk_secret {
        let missing = if lk_key {
            "LIVEKIT_API_SECRET"
        } else {
            "LIVEKIT_API_KEY"
        };
        tracing::warn!(
            missing,
            "LiveKit partially configured: in-room voice tokens and the call tap \
             need BOTH LIVEKIT_API_KEY and LIVEKIT_API_SECRET — minting is disabled \
             until {missing} is set"
        );
    }

    // Outbound telephony needs the full set (LIVEKIT_URL/_KEY/_SECRET + trunk +
    // caller). If the operator set *some* call vars but not the whole set,
    // outbound dialing 503s at first call — surface exactly what's missing now.
    let any_telephony = lk_url || lk_key || lk_secret || trunk || caller;
    let all_telephony = lk_url && lk_key && lk_secret && trunk && caller;
    if any_telephony && !all_telephony {
        let mut missing = Vec::new();
        if !lk_url {
            missing.push("LIVEKIT_URL");
        }
        if !lk_key {
            missing.push("LIVEKIT_API_KEY");
        }
        if !lk_secret {
            missing.push("LIVEKIT_API_SECRET");
        }
        if !trunk {
            missing.push("OCEAN_CALL_OUTBOUND_TRUNK");
        }
        if !caller {
            missing.push("OCEAN_CALL_CALLER_NUMBER");
        }
        tracing::warn!(
            missing = ?missing,
            "outbound telephony partially configured: POST /v1/calls/place will 503 \
             until these are set"
        );
    }

    // Telephony fully wired, but no publish token → fail-closed: no HTTP caller
    // can publish audio/video into a room. That's the intended default, but worth
    // a one-line heads-up so a silent "why can't the web client speak" is visible.
    if all_telephony && !is_set("OCEAN_LIVEKIT_PUBLISH_TOKEN") {
        tracing::warn!(
            "telephony is configured but OCEAN_LIVEKIT_PUBLISH_TOKEN is unset: \
             no HTTP caller can mint a publish-capable LiveKit token (fail-closed). \
             Set it to let the operator's surface publish into call rooms."
        );
    }

    // STT entitlement: streaming is gated on DEEPGRAM_API_KEY AND the
    // `deepgram-stt` build feature. With the key but not the feature, the live
    // call silently falls back to batch xAI STT — warn so the operator knows the
    // key isn't buying streaming in this binary.
    #[cfg(not(feature = "deepgram-stt"))]
    if is_set("DEEPGRAM_API_KEY") {
        tracing::warn!(
            "DEEPGRAM_API_KEY is set but this daemon was not built with the \
             `deepgram-stt` feature: live calls will use batch xAI STT, not \
             Deepgram streaming. Rebuild with --features deepgram-stt to enable it."
        );
    }

    // The live audio loop only exists under `livekit-tap`. Without it, STT/TTS
    // keys configure nothing in this binary — note it once so the keys aren't
    // assumed to be active.
    #[cfg(not(feature = "livekit-tap"))]
    if is_set("DEEPGRAM_API_KEY") || is_set("XAI_API_KEY") {
        tracing::warn!(
            "STT/TTS keys (DEEPGRAM_API_KEY/XAI_API_KEY) are set but this daemon \
             was not built with the `livekit-tap` feature: the live call audio \
             loop is not compiled in, so these keys are inert. Lifecycle + demo \
             call paths still work. Rebuild with --features livekit-tap to activate."
        );
    }
}

/// Read `ocean.toml` for this daemon, and log what of it is not in effect.
pub fn load_settings(config_dir: &Path) -> Settings {
    let state_dir = ocean_providers::default_state_dir();
    let settings = Settings::load_and_keep(config_dir, state_dir.as_deref());
    for problem in &settings.problems {
        tracing::error!(%problem, "a setting in ocean.toml is not in effect");
    }
    if let Some(refusal) = settings.refusal() {
        tracing::error!("{refusal}");
    }
    settings
}

/// Protect the bash tool of every session in this process. The guard logs when
/// it becomes active or broken; this logs what the operator chose or got wrong.
pub fn install_delete_guard(settings: &Settings, config_dir: &Path, revision: &str) {
    // Without its own path or a state folder the guard reports `broken`.
    let program = env::current_exe().unwrap_or_default();
    let state = ocean_providers::default_state_dir().unwrap_or_default();
    let mut config = GuardConfig::from_env(program, revision, state, config_dir.to_path_buf());
    config.protect = settings.config.delete_guard.protect.clone();
    config.keep_children = settings.config.delete_guard.keep_children.clone();
    config.problems = settings
        .delete_guard_problems()
        .map(ToString::to_string)
        .collect();
    let status = delete_guard::install(config).status();
    if status.state == GuardState::Off {
        tracing::warn!("delete guard is off; shell commands can delete protected folders");
    }
    if let Some(reason) = status.reason {
        tracing::warn!(state = ?status.state, %reason, "delete guard");
    }
}

/// Put Ocean's own agents into the agents folder. A daemon that cannot do that still runs.
pub fn install_own_agents(agents: &Path) {
    match own_agents::install(agents, false) {
        Ok(done) => {
            let written = done
                .iter()
                .filter(|(_, outcome)| *outcome == Outcome::Written);
            for (agent, _) in written {
                tracing::info!(agent, folder = %agents.display(), "installed one of Ocean's own agents");
            }
        }
        Err(error) => {
            tracing::warn!(%error, folder = %agents.display(), "Ocean's own agents are not installed");
        }
    }
}

/// Remove the plugin and the agent that started helpers before Ocean did. What somebody has
/// changed stays, and the log names it. A daemon that cannot do that still runs.
pub fn remove_old_helpers(plugins: &Path, agents: &Path) {
    use old_helpers::Outcome::{Kept, Removed};
    match old_helpers::remove(plugins, agents) {
        Ok(done) => {
            for outcome in done {
                match outcome {
                    Removed(folder) => {
                        tracing::info!(folder = %folder.display(), "removed the old way to start helpers");
                    }
                    Kept(path) => {
                        tracing::warn!(
                            path = %path.display(),
                            "the old way to start helpers stays, because this is not as Ocean installed it; delete its folder if you do not need it"
                        );
                    }
                }
            }
        }
        Err(error) => tracing::warn!(%error, "the old way to start helpers is not removed"),
    }
}

/// Emit a one-time readiness summary so the operator knows, at boot, which
/// optional features are live vs unconfigured. Read-only over the environment;
/// logs at INFO. Mirrors the exact entitlement each feature actually checks at
/// runtime so the summary can't lie.
///
/// `longhouse_mode` is the one value [`validate_longhouse`] resolved for this
/// boot (issue #313) — the same value `main` runs the daemon in — rather than a
/// second read of the variable that could name a mode that is not in effect.
/// Pure over its inputs: the summary text is a free function so a test can pin
/// what each boot mode logs without capturing the process environment a second
/// time.
fn log_readiness_summary(longhouse_mode: LonghouseMode) {
    // Longhouse mode: the validated, resolved value — the same one `main` runs
    // the daemon in (issue #313). `local` / `remote` were refused above and
    // never reach here.
    let longhouse = longhouse_readiness_label(longhouse_mode, is_set("OCEAN_LONGHOUSE_MODE"));

    // Telephony (outbound dialing): full SIP set required.
    let telephony_ready = is_set("LIVEKIT_URL")
        && is_set("LIVEKIT_API_KEY")
        && is_set("LIVEKIT_API_SECRET")
        && is_set("OCEAN_CALL_OUTBOUND_TRUNK")
        && is_set("OCEAN_CALL_CALLER_NUMBER");

    // In-room voice/video token minting: just the LiveKit auth triple.
    let livekit_tokens_ready =
        is_set("LIVEKIT_URL") && is_set("LIVEKIT_API_KEY") && is_set("LIVEKIT_API_SECRET");

    // STT: the lane the voice handlers will actually use (see `stt_readiness`).
    let stt = stt_readiness();

    // TTS: the active lane speaks via xAI (feature-gated) using XAI_API_KEY.
    let tts = if is_set("XAI_API_KEY") { "xai" } else { "none" };

    // Provider credentials present. Names mirror
    // `ocean_providers::ProviderId::credential_env_names` — kept as a local table
    // so the daemon needn't take a new dependency just to print a boot summary.
    let providers = configured_providers();

    tracing::info!(
        telephony = if telephony_ready {
            "ready"
        } else {
            "unconfigured"
        },
        livekit_voice = if livekit_tokens_ready {
            "ready"
        } else {
            "unconfigured"
        },
        stt = stt.provider,
        stt_ready = stt.ready,
        stt_reason = stt.reason.unwrap_or("ready"),
        tts,
        providers = if providers.is_empty() {
            "<none with creds>".to_string()
        } else {
            providers.join(",")
        },
        longhouse,
        live_audio_loop = cfg!(feature = "livekit-tap"),
        "startup config validated; optional-feature readiness summary"
    );
}

/// Which speech-to-text lane the voice handlers will use, and whether
/// dictation is ready. `provider` mirrors the runtime order — the Deepgram
/// streaming lane first (only when the `deepgram-stt` feature is built), then
/// the xAI batch lane (or `openai-batch` fallback, #1718). `ready` is *dictation* readiness (issue #1717 review):
/// it tracks the xAI (or OpenAI Realtime) credential `POST /v1/voice/stt` — the transcription seam
/// every first-party surface uses — actually requires, independent of the
/// streaming lane. A Deepgram key alone runs the live-call streaming loop but
/// cannot transcribe dictation, so `ready` stays false and `reason` names the
/// missing dictation credential. `/v1/voice/stt` is xAI-first with an OpenAI
/// `whisper-1` fallback, so either the xAI key or the dedicated OpenAI voice
/// key (`resolve_openai_realtime_api_key`, never the agent `openai` block)
/// makes dictation ready; the lane names xAI when both exist. Keys are
/// resolved exactly as `/v1/voice/stt` resolves them (env first, then the
/// Ocean auth file), so the boot log names the real cause when voice breaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SttReadiness {
    pub(crate) provider: &'static str,
    pub(crate) ready: bool,
    pub(crate) reason: Option<&'static str>,
}

pub(crate) fn stt_readiness() -> SttReadiness {
    let streaming_lane = cfg!(feature = "deepgram-stt") && is_set("DEEPGRAM_API_KEY");
    let batch_lane = if ocean_providers::resolve_xai_api_key().is_some() {
        Some("xai-batch")
    } else if ocean_providers::resolve_openai_realtime_api_key().is_some() {
        Some("openai-batch")
    } else {
        None
    };
    if let Some(batch_lane) = batch_lane {
        return SttReadiness {
            provider: if streaming_lane {
                "deepgram-streaming"
            } else {
                batch_lane
            },
            ready: true,
            reason: None,
        };
    }
    let reason = if streaming_lane {
        "deepgram streaming configured but dictation needs an xAI (XAI_API_KEY / auth file) or OpenAI Realtime voice (OCEAN_OPENAI_REALTIME_API_KEY / OPENAI_REALTIME_API_KEY / auth file) credential"
    } else if is_set("DEEPGRAM_API_KEY") {
        "DEEPGRAM_API_KEY set but deepgram-stt feature is off; no xAI or OpenAI Realtime voice key"
    } else {
        "no XAI_API_KEY or OpenAI Realtime voice key (OCEAN_OPENAI_REALTIME_API_KEY / OPENAI_REALTIME_API_KEY) in env or Ocean auth file"
    };
    SttReadiness {
        provider: if streaming_lane {
            "deepgram-streaming"
        } else {
            "none"
        },
        ready: false,
        reason: Some(reason),
    }
}

/// The `/health` `stt.provider` wire value for an STT lane (issue #1717). The
/// boot summary logs the precise lane (`deepgram-streaming` / `xai-batch` /
/// `openai-batch`); the wire field carries the coarse provider family
/// (`deepgram` / `xai` / `openai` / `none`) so voice clients can branch without parsing
/// build-specific lane names.
pub(crate) fn stt_wire_provider(lane: &str) -> &'static str {
    match lane {
        "deepgram-streaming" => "deepgram",
        "xai-batch" => "xai",
        "openai-batch" => "openai",
        _ => "none",
    }
}

/// Upper bound on how long `/health` waits for the credential-file read behind
/// STT readiness (issue #1717 review). The auth file is optional configuration:
/// a slow or stalled filesystem must fail the probe fast, never the installer's
/// two-second health checks on an otherwise healthy daemon.
const STT_READINESS_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(250);

/// Single-flight permit for the auth-file read behind STT readiness (issue
/// #1717 review). `/health` is polled, and a timed-out probe must not merely
/// abandon its still-running blocking read — every abandoned probe would start
/// another one until Tokio's shared blocking pool is exhausted. The permit is
/// moved INTO the blocking task, so it stays held until the read itself
/// finishes; while it is out, further probes degrade to not-ready instead of
/// queueing more reads.
pub(crate) static STT_READ_PERMIT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

/// The STT lane the environment alone selects, without touching the
/// filesystem. Keeps the degraded `provider` meaningful while the credential
/// read is pending or has timed out.
fn stt_env_lane() -> &'static str {
    if cfg!(feature = "deepgram-stt") && is_set("DEEPGRAM_API_KEY") {
        "deepgram-streaming"
    } else if is_set("OCEAN_OPENAI_REALTIME_API_KEY") || is_set("OPENAI_REALTIME_API_KEY") {
        "openai-batch"
    } else {
        "xai-batch"
    }
}

/// Async [`stt_readiness`] for request paths (issue #1717 review): the env
/// sniffing stays inline (cheap, lock-free), but the only blocking part — the
/// Ocean auth-file read and JSON parse — rides `spawn_blocking` under a bounded
/// wait. On timeout or join failure the field degrades to not ready with an
/// explicit reason (or stays ready on `openai-batch` if an OpenAI Realtime env
/// key is set, #1718) instead of stalling the health probe. The xAI env fast path
/// never touches the filesystem; a Deepgram key alone is NOT dictation-ready
/// (dictation needs an xAI or OpenAI Realtime credential, which may live only
/// in the auth file), so that configuration takes the bounded read too.
pub(crate) async fn stt_readiness_bounded() -> SttReadiness {
    let ready = |provider| SttReadiness {
        provider,
        ready: true,
        reason: None,
    };
    let streaming_lane = cfg!(feature = "deepgram-stt") && is_set("DEEPGRAM_API_KEY");
    let has_openai_env =
        is_set("OCEAN_OPENAI_REALTIME_API_KEY") || is_set("OPENAI_REALTIME_API_KEY");
    if is_set("XAI_API_KEY") {
        return stt_readiness();
    }
    if streaming_lane && has_openai_env {
        return ready("deepgram-streaming");
    }
    let degraded = |reason: &'static str| {
        if has_openai_env {
            ready("openai-batch")
        } else {
            SttReadiness {
                provider: stt_env_lane(),
                ready: false,
                reason: Some(reason),
            }
        }
    };
    // One outstanding credential read at a time (see `STT_READ_PERMIT`).
    let permit = match STT_READ_PERMIT.try_acquire() {
        Ok(permit) => permit,
        Err(_) => {
            return degraded(
                "STT credential check already in progress; set XAI_API_KEY or OPENAI_REALTIME_API_KEY in env",
            )
        }
    };
    // The permit moves into the task: it is released only when the read
    // finishes, never when this probe times out or its handle is dropped.
    let task = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        stt_readiness()
    });
    match tokio::time::timeout(STT_READINESS_TIMEOUT, task).await {
        Ok(Ok(readiness)) => readiness,
        Ok(Err(_)) => degraded(
            "STT credential check failed; set XAI_API_KEY or OPENAI_REALTIME_API_KEY in env",
        ),
        Err(_) => degraded(
            "STT credential check timed out; set XAI_API_KEY or OPENAI_REALTIME_API_KEY in env",
        ),
    }
}

pub(crate) async fn resolve_stt_key_bounded_with<F>(
    sem: &'static tokio::sync::Semaphore,
    timeout: std::time::Duration,
    lookup: F,
) -> Option<String>
where
    F: FnOnce() -> Option<String> + Send + 'static,
{
    let deadline = tokio::time::Instant::now() + timeout;
    let permit = tokio::time::timeout_at(deadline, sem.acquire())
        .await
        .ok()?
        .ok()?;
    let task = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        lookup()
    });
    tokio::time::timeout_at(deadline, task).await.ok()?.ok()?
}

pub(crate) async fn resolve_xai_stt_key_bounded() -> Option<String> {
    if let Some(key) = opt("XAI_API_KEY") {
        return Some(key);
    }
    let f = ocean_providers::resolve_xai_api_key;
    resolve_stt_key_bounded_with(&STT_READ_PERMIT, STT_READINESS_TIMEOUT, f).await
}

pub(crate) async fn resolve_openai_stt_key_bounded() -> Option<String> {
    if let Some(key) =
        opt("OCEAN_OPENAI_REALTIME_API_KEY").or_else(|| opt("OPENAI_REALTIME_API_KEY"))
    {
        return Some(key);
    }
    let f = ocean_providers::resolve_openai_realtime_api_key;
    resolve_stt_key_bounded_with(&STT_READ_PERMIT, STT_READINESS_TIMEOUT, f).await
}

/// The `longhouse=` field of the readiness summary for a boot mode. Pure, so
/// the boot summary can be pinned without re-reading the environment. The
/// default is labelled as such only when the operator did not set the variable;
/// `local` / `remote` are exhaustive arms that startup refuses before this runs
/// and must never be reported as live (issue #313).
fn longhouse_readiness_label(mode: LonghouseMode, mode_env_set: bool) -> &'static str {
    match (mode, mode_env_set) {
        (LonghouseMode::Disabled, _) => "disabled",
        (LonghouseMode::Embedded, true) => "embedded",
        (LonghouseMode::Embedded, false) => "embedded (default)",
        (LonghouseMode::Local, _) | (LonghouseMode::Remote, _) => "unsupported",
    }
}

/// Which LLM providers have a credential present in the environment. Static
/// table of the canonical env var names per provider (mirrors
/// `ocean_providers::ProviderId::credential_env_names`); used only for the boot
/// summary, so it intentionally avoids pulling `ocean-providers` as a dep.
fn configured_providers() -> Vec<&'static str> {
    const PROVIDER_CREDS: &[(&str, &[&str])] = &[
        (
            "anthropic",
            &["OCEAN_ANTHROPIC_API_KEY", "ANTHROPIC_API_KEY"],
        ),
        ("openai", &["OCEAN_OPENAI_API_KEY", "OPENAI_API_KEY"]),
        (
            "google",
            &["OCEAN_GOOGLE_API_KEY", "GOOGLE_API_KEY", "GEMINI_API_KEY"],
        ),
        ("deepseek", &["OCEAN_DEEPSEEK_API_KEY", "DEEPSEEK_API_KEY"]),
        ("minimax", &["OCEAN_MINIMAX_API_KEY", "MINIMAX_API_KEY"]),
        (
            "kimi",
            &["OCEAN_MOONSHOT_API_KEY", "MOONSHOT_API_KEY", "KIMI_API_KEY"],
        ),
    ];

    PROVIDER_CREDS
        .iter()
        .filter(|(_, keys)| keys.iter().any(|k| is_set(k)))
        .map(|(name, _)| *name)
        .collect()
}

// ---------------------------------------------------------------------------
// Launchd supervision guard (TASK-23)
//
// Long-lived TUIs keep old autostart code in memory, so the orphan race cannot
// be closed client-side: installing a fixed binary does not upgrade running
// processes. The durable invariant lives here — if launchd owns the
// `dev.risingtides.ocean-daemon` job and this process was not launched by it,
// refuse to bind and exit cleanly. `OCEAN_UNSUPERVISED=1` is the explicit
// escape hatch for deliberately supervisor-free runs (dev boxes, tests).

/// True for a daemon that somebody started without a supervisor on purpose.
#[cfg(unix)]
pub fn unsupervised() -> bool {
    matches!(
        env::var("OCEAN_UNSUPERVISED").as_deref(),
        Ok("1") | Ok("true") | Ok("yes") | Ok("on")
    )
}

/// The launchd job label whose ownership of the port this guard enforces.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub const LAUNCHD_LABEL: &str = "dev.risingtides.ocean-daemon";

/// Probe result for the launchd job: `None` = no job registered;
/// `Some(None)` = job registered but not currently running;
/// `Some(Some(pid))` = job running as `pid`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub type LaunchdJob = Option<Option<u32>>;

/// What the supervision guard decided at boot.
#[derive(Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub enum SupervisionVerdict {
    /// Bind normally.
    Proceed,
    /// Launchd owns the job and this process is not it: do not bind, exit 0.
    RefuseForeignSupervisor {
        /// The supervised daemon's pid, when the job is currently running.
        job_pid: Option<u32>,
    },
}

/// Pure decision: refuse whenever the launchd job exists and this process is
/// not the one it launched — including a registered-but-idle job, which
/// launchd may kickstart onto the port at any moment.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn supervision_verdict(
    job: LaunchdJob,
    self_pid: u32,
    unsupervised_override: bool,
) -> SupervisionVerdict {
    if unsupervised_override {
        return SupervisionVerdict::Proceed;
    }
    match job {
        None => SupervisionVerdict::Proceed,
        Some(Some(pid)) if pid == self_pid => SupervisionVerdict::Proceed,
        Some(job_pid) => SupervisionVerdict::RefuseForeignSupervisor { job_pid },
    }
}

/// Extract `pid = N` from `launchctl print` output. Absent for idle jobs.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn parse_launchd_pid(output: &str) -> Option<u32> {
    output.lines().find_map(|line| {
        let trimmed = line.trim();
        trimmed
            .strip_prefix("pid = ")
            .and_then(|value| value.trim().parse::<u32>().ok())
    })
}

/// Ask launchd about the job in the current user's GUI domain. Non-macOS
/// platforms have no launchd; the guard is a no-op there.
#[cfg(target_os = "macos")]
pub fn probe_launchd_job(label: &str) -> LaunchdJob {
    print_launchd_job(label).map(|job| parse_launchd_pid(&job))
}

/// What `launchctl print` says about that job. `None` when there is no such
/// job, and when launchd cannot be asked: a broken launchctl must not brick a
/// dev box; the installer still owns prod.
#[cfg(target_os = "macos")]
pub fn print_launchd_job(label: &str) -> Option<String> {
    let uid = std::process::Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| {
            String::from_utf8_lossy(&out.stdout)
                .trim()
                .parse::<u32>()
                .ok()
        })?;
    let printed = std::process::Command::new("launchctl")
        .arg("print")
        .arg(format!("gui/{uid}/{label}"))
        .output()
        .ok()?;
    printed
        .status
        .success()
        .then(|| String::from_utf8_lossy(&printed.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Share the daemon-wide environment lock with route and configuration tests.
    // Capture restoration after the guard so every original value is restored
    // before another test can acquire the process environment.

    /// All env vars the validator inspects — cleared before each test so a stray
    /// value from the real environment (or a previous test) can't leak in.
    const ALL_VARS: &[&str] = &[
        "OCEAN_BIND",
        "LIVEKIT_URL",
        "LIVEKIT_API_KEY",
        "LIVEKIT_API_SECRET",
        "OCEAN_CALL_OUTBOUND_TRUNK",
        "OCEAN_CALL_CALLER_NUMBER",
        "OCEAN_LIVEKIT_PUBLISH_TOKEN",
        "OCEAN_RETRY_MAX_ATTEMPTS",
        "OCEAN_RETRY_BASE_BACKOFF_MS",
        "OCEAN_RETRY_MAX_BACKOFF_MS",
        "OCEAN_CALL_SUMMARY_TIMEOUT_MS",
        "OCEAN_CALL_ANSWER_TIMEOUT_MS",
        "OCEAN_LONGHOUSE_TIMEOUT_MS",
        "OCEAN_SHUTDOWN_GRACE_SECS",
        "OCEAN_LONGHOUSE_MODE",
        "OCEAN_LONGHOUSE_PREPARE",
        "OCEAN_LONGHOUSE_URL",
        "OCEAN_ASSISTANTS_DIR",
        "DEEPGRAM_API_KEY",
        "XAI_API_KEY",
        "OCEAN_OPENAI_REALTIME_API_KEY",
        "OPENAI_REALTIME_API_KEY",
        "ANTHROPIC_API_KEY",
        "OPENAI_API_KEY",
        "OCEAN_ALLOWED_HOSTS",
        "OCEAN_MESH_PEERS",
        "OCEAN_LOGIN_HUB_URL",
        "OCEAN_LOGIN_HUB_KEY",
    ];

    fn clear_all() {
        for v in ALL_VARS {
            env::remove_var(v);
        }
    }

    #[test]
    fn allowed_hosts_accepts_urls_and_host_ports_but_fails_boot_on_garbage() {
        let _g = crate::tests::process_env_guard();
        let _restore = crate::tests::TestEnvRestore::capture(ALL_VARS);
        clear_all();
        env::set_var(
            "OCEAN_ALLOWED_HOSTS",
            "http://mini.ts.net:4780/, studio, [fd7a::1]:4780, 100.64.0.7",
        );
        assert!(validate_startup_config().is_ok());
        env::set_var("OCEAN_ALLOWED_HOSTS", "studio, mini.ts.net:47x0");
        let err = validate_startup_config().unwrap_err().to_string();
        assert!(err.contains("OCEAN_ALLOWED_HOSTS"), "got: {err}");
        assert!(
            err.contains("mini.ts.net:47x0"),
            "names the bad entry: {err}"
        );
        env::set_var("OCEAN_ALLOWED_HOSTS", "user@mini.ts.net");
        let err = validate_startup_config().unwrap_err().to_string();
        assert!(err.contains("userinfo"), "got: {err}");
        clear_all();
    }

    #[test]
    fn redact_if_secret_masks_key_secret_token_names_in_any_case() {
        for var in [
            "XAI_API_KEY",
            "xai_api_key",
            "Livekit_Api_Secret",
            "OCEAN_LIVEKIT_PUBLISH_TOKEN",
            "my_Token_var",
        ] {
            assert_eq!(redact_if_secret(var, "hunter2"), "<redacted>", "{var}");
        }
        for var in ["OCEAN_BIND", "LIVEKIT_URL", "OCEAN_CALL_CALLER_NUMBER"] {
            assert_eq!(redact_if_secret(var, "visible"), "visible", "{var}");
        }
    }

    #[test]
    fn mesh_peers_unset_and_valid_push_no_error() {
        let _g = crate::tests::process_env_guard();
        let _restore = crate::tests::TestEnvRestore::capture(ALL_VARS);
        clear_all();
        let mut errors = Vec::new();
        validate_mesh_peers(&mut errors);
        assert!(errors.is_empty());
        env::set_var("OCEAN_MESH_PEERS", "studio=http://10.0.0.2:11434/v1");
        validate_mesh_peers(&mut errors);
        assert!(errors.is_empty());
        clear_all();
    }

    #[test]
    fn mesh_peers_push_one_error_per_bad_entry_naming_it() {
        let _g = crate::tests::process_env_guard();
        let _restore = crate::tests::TestEnvRestore::capture(ALL_VARS);
        clear_all();
        for bad in ["Studio=http://x", "a=ftp://x", "a=http://u:p@x"] {
            env::set_var("OCEAN_MESH_PEERS", bad);
            let mut errors = Vec::new();
            validate_mesh_peers(&mut errors);
            assert_eq!(errors.len(), 1, "{bad}");
            assert_eq!(errors[0].var, "OCEAN_MESH_PEERS");
            assert_eq!(errors[0].value, bad);
        }
        env::set_var("OCEAN_MESH_PEERS", "a=http://x, a=http://y");
        let mut errors = Vec::new();
        validate_mesh_peers(&mut errors);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].value, "a=http://y");
        env::set_var("OCEAN_MESH_PEERS", "ok=http://x,Bad=http://y,a=ftp://z");
        let mut errors = Vec::new();
        validate_mesh_peers(&mut errors);
        let values: Vec<&str> = errors.iter().map(|e| e.value.as_str()).collect();
        assert_eq!(values, ["Bad=http://y", "a=ftp://z"]);
        clear_all();
    }

    #[test]
    fn login_hub_errors_redact_the_value() {
        let _g = crate::tests::process_env_guard();
        let _restore = crate::tests::TestEnvRestore::capture(ALL_VARS);
        clear_all();
        let mut errors = Vec::new();
        validate_login_hub(&mut errors);
        assert!(errors.is_empty());
        env::set_var("OCEAN_LOGIN_HUB_URL", "https://hub.example.com");
        env::set_var("OCEAN_LOGIN_HUB_KEY", "sk-validbearer");
        validate_login_hub(&mut errors);
        assert!(errors.is_empty());

        env::set_var(
            "OCEAN_LOGIN_HUB_URL",
            "ftp://user:pw-secret@hub.example.com",
        );
        env::set_var("OCEAN_LOGIN_HUB_KEY", "super secret-key");
        validate_login_hub(&mut errors);
        assert_eq!(errors.len(), 2);
        assert_eq!(errors[0].var, "OCEAN_LOGIN_HUB_URL");
        assert_eq!(errors[1].var, "OCEAN_LOGIN_HUB_KEY");
        for error in &errors {
            assert_eq!(error.value, "<redacted>");
            assert!(!error.reason.contains("pw-secret"));
            assert!(!error.reason.contains("super secret-key"));
        }
        clear_all();
    }

    #[test]
    fn caller_number_validator_accepts_e164_and_rejects_garbage() {
        let _g = crate::tests::process_env_guard();
        let _restore = crate::tests::TestEnvRestore::capture(ALL_VARS);
        clear_all();
        let mut errors = Vec::new();
        validate_caller_number(&mut errors);
        assert!(errors.is_empty());
        env::set_var("OCEAN_CALL_CALLER_NUMBER", "+14155550123");
        validate_caller_number(&mut errors);
        assert!(errors.is_empty());
        env::set_var("OCEAN_CALL_CALLER_NUMBER", "abc");
        validate_caller_number(&mut errors);
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].var, "OCEAN_CALL_CALLER_NUMBER");
        assert_eq!(errors[0].value, "abc");
        clear_all();
    }

    #[test]
    fn empty_env_boots_clean() {
        let _g = crate::tests::process_env_guard();
        let _restore = crate::tests::TestEnvRestore::capture(ALL_VARS);
        clear_all();
        // No optional feature configured → default to the loopback listener.
        let config = validate_startup_config().unwrap();
        assert_eq!(
            config.bind,
            ["127.0.0.1:4780".parse::<SocketAddr>().unwrap()]
        );
        clear_all();
    }

    #[test]
    fn malformed_retry_max_attempts_is_fatal() {
        let _g = crate::tests::process_env_guard();
        let _restore = crate::tests::TestEnvRestore::capture(ALL_VARS);
        clear_all();
        env::set_var("OCEAN_RETRY_MAX_ATTEMPTS", "lots");
        let err = validate_startup_config().unwrap_err().to_string();
        assert!(err.contains("OCEAN_RETRY_MAX_ATTEMPTS"), "got: {err}");
        clear_all();
    }

    #[test]
    fn non_e164_caller_number_is_fatal() {
        let _g = crate::tests::process_env_guard();
        let _restore = crate::tests::TestEnvRestore::capture(ALL_VARS);
        clear_all();
        env::set_var("OCEAN_CALL_CALLER_NUMBER", "not-a-number");
        let err = validate_startup_config().unwrap_err().to_string();
        assert!(err.contains("OCEAN_CALL_CALLER_NUMBER"), "got: {err}");
        clear_all();
    }

    #[test]
    fn valid_e164_caller_number_is_ok() {
        let _g = crate::tests::process_env_guard();
        let _restore = crate::tests::TestEnvRestore::capture(ALL_VARS);
        clear_all();
        env::set_var("OCEAN_CALL_CALLER_NUMBER", "+17035081859");
        // Caller number alone is a partial-telephony WARN, never a hard error.
        assert!(validate_startup_config().is_ok());
        clear_all();
    }

    #[test]
    fn bad_livekit_url_is_fatal() {
        let _g = crate::tests::process_env_guard();
        let _restore = crate::tests::TestEnvRestore::capture(ALL_VARS);
        clear_all();
        env::set_var("LIVEKIT_URL", "ftp://nope");
        let err = validate_startup_config().unwrap_err().to_string();
        assert!(err.contains("LIVEKIT_URL"), "got: {err}");
        clear_all();
    }

    #[test]
    fn wss_livekit_url_is_ok() {
        let _g = crate::tests::process_env_guard();
        let _restore = crate::tests::TestEnvRestore::capture(ALL_VARS);
        clear_all();
        env::set_var("LIVEKIT_URL", "wss://my-project.livekit.cloud");
        assert!(validate_startup_config().is_ok());
        clear_all();
    }

    #[test]
    fn bad_bind_is_fatal() {
        let _g = crate::tests::process_env_guard();
        let _restore = crate::tests::TestEnvRestore::capture(ALL_VARS);
        clear_all();
        for value in ["not-a-socket", "127.0.0.1:4780,192.0.2.7"] {
            env::set_var("OCEAN_BIND", value);
            let err = validate_startup_config().unwrap_err().to_string();
            assert!(err.contains("OCEAN_BIND"), "got: {err}");
        }
        clear_all();
    }

    #[test]
    fn empty_bind_resolves_to_default_and_boots() {
        let _g = crate::tests::process_env_guard();
        let _restore = crate::tests::TestEnvRestore::capture(ALL_VARS);
        clear_all();
        // Set-but-empty (common in service templates) previously passed
        // validation via `opt()` while `main` parsed the raw "" and failed.
        // It must validate and resolve to the default loopback address.
        env::set_var("OCEAN_BIND", "");
        let config = validate_startup_config().expect("empty OCEAN_BIND boots");
        assert_eq!(
            config.bind,
            [DEFAULT_BIND
                .parse::<SocketAddr>()
                .expect("default is valid")]
        );
        clear_all();
    }

    #[test]
    fn whitespace_bind_resolves_to_default_and_boots() {
        let _g = crate::tests::process_env_guard();
        let _restore = crate::tests::TestEnvRestore::capture(ALL_VARS);
        clear_all();
        for value in ["   ", "\t\n", "\u{2003}"] {
            env::set_var("OCEAN_BIND", value);
            let config = validate_startup_config().expect("whitespace OCEAN_BIND validates");
            assert_eq!(
                config.bind,
                ["127.0.0.1:4780".parse::<SocketAddr>().unwrap()]
            );
        }
        clear_all();
    }

    #[test]
    fn padded_bind_resolves_trimmed_and_boots() {
        let _g = crate::tests::process_env_guard();
        let _restore = crate::tests::TestEnvRestore::capture(ALL_VARS);
        clear_all();
        // Surrounding whitespace previously validated trimmed but failed
        // untrimmed in `main`. One resolution path now serves both.
        for (value, expected) in [
            ("  127.0.0.1:4791  ", &["127.0.0.1:4791"][..]),
            ("\t[::1]:4792\n", &["[::1]:4792"]),
            (
                "127.0.0.1:4791, 192.0.2.7:4791",
                &["127.0.0.1:4791", "192.0.2.7:4791"],
            ),
        ] {
            env::set_var("OCEAN_BIND", value);
            let config = validate_startup_config().expect("padded OCEAN_BIND validates");
            let expected: Vec<SocketAddr> = expected.iter().map(|it| it.parse().unwrap()).collect();
            assert_eq!(config.bind, expected);
        }
        clear_all();
    }

    #[test]
    fn explicit_bind_round_trips_the_exact_address() {
        let _g = crate::tests::process_env_guard();
        let _restore = crate::tests::TestEnvRestore::capture(ALL_VARS);
        clear_all();
        env::set_var("OCEAN_BIND", "0.0.0.0:4780");
        let config = validate_startup_config().expect("explicit OCEAN_BIND boots");
        assert_eq!(
            config.bind,
            ["0.0.0.0:4780"
                .parse::<SocketAddr>()
                .expect("literal is valid")]
        );
        clear_all();
    }

    #[test]
    fn bad_longhouse_mode_is_fatal() {
        let _g = crate::tests::process_env_guard();
        let _restore = crate::tests::TestEnvRestore::capture(ALL_VARS);
        clear_all();
        env::set_var("OCEAN_LONGHOUSE_MODE", "sideways");
        let err = validate_startup_config().unwrap_err().to_string();
        assert!(err.contains("OCEAN_LONGHOUSE_MODE"), "got: {err}");
        clear_all();
    }

    /// Issue #313: `local` / `remote` parse, but nothing in the daemon contacts
    /// `OCEAN_LONGHOUSE_URL`, so booting would log a mode that has no effect.
    /// They are refused at startup exactly like a typo.
    #[test]
    fn unsupported_longhouse_modes_are_fatal() {
        let _g = crate::tests::process_env_guard();
        let _restore = crate::tests::TestEnvRestore::capture(ALL_VARS);
        clear_all();
        for mode in ["local", "remote", " LOCAL "] {
            env::set_var("OCEAN_LONGHOUSE_MODE", mode);
            let err = validate_startup_config().unwrap_err().to_string();
            assert!(err.contains("OCEAN_LONGHOUSE_MODE"), "got: {err}");
            assert!(err.contains("not supported"), "got: {err}");
        }
        clear_all();
    }

    /// Issue #313: the honoured modes resolve to the exact value `main` acts
    /// on, by canonical spelling AND by the aliases `LonghouseMode::parse`
    /// accepts — one resolution path for boot, the summary and the router.
    #[test]
    fn honoured_longhouse_modes_resolve_for_main() {
        let _g = crate::tests::process_env_guard();
        let _restore = crate::tests::TestEnvRestore::capture(ALL_VARS);
        clear_all();
        for (raw, expected) in [
            ("disabled", LonghouseMode::Disabled),
            (" off ", LonghouseMode::Disabled),
            ("embedded", LonghouseMode::Embedded),
            (" in-process ", LonghouseMode::Embedded),
        ] {
            env::set_var("OCEAN_LONGHOUSE_MODE", raw);
            let config = validate_startup_config()
                .unwrap_or_else(|err| panic!("OCEAN_LONGHOUSE_MODE={raw:?} must boot: {err}"));
            assert_eq!(
                config.longhouse_mode, expected,
                "OCEAN_LONGHOUSE_MODE={raw:?}"
            );
        }
        // Unset, empty and whitespace-only all keep the documented default.
        for unset in [None, Some(""), Some("  ")] {
            match unset {
                Some(v) => env::set_var("OCEAN_LONGHOUSE_MODE", v),
                None => env::remove_var("OCEAN_LONGHOUSE_MODE"),
            }
            let config = validate_startup_config().expect("default mode boots");
            assert_eq!(config.longhouse_mode, LonghouseMode::Embedded);
        }
        clear_all();
    }

    /// The boot summary reports the mode that is actually in effect: never an
    /// unimplemented `local`/`remote`, and the default is labelled only when the
    /// operator left the variable unset.
    #[test]
    fn readiness_summary_labels_the_resolved_longhouse_mode() {
        assert_eq!(
            longhouse_readiness_label(LonghouseMode::Disabled, true),
            "disabled"
        );
        assert_eq!(
            longhouse_readiness_label(LonghouseMode::Embedded, true),
            "embedded"
        );
        assert_eq!(
            longhouse_readiness_label(LonghouseMode::Embedded, false),
            "embedded (default)"
        );
        for unimplemented in [LonghouseMode::Local, LonghouseMode::Remote] {
            assert_eq!(
                longhouse_readiness_label(unimplemented, true),
                "unsupported"
            );
        }
    }

    /// Startup STT readiness reports the lane the voice handler will use, and
    /// an xAI key kept only in the Ocean auth file counts as ready.
    #[test]
    fn stt_readiness_resolves_xai_key_from_env_or_auth_file() {
        let _g = crate::tests::process_env_guard();
        let _restore = crate::tests::TestEnvRestore::capture(ALL_VARS);
        let _auth = crate::tests::TestEnvRestore::capture(&["OCEAN_AUTH_FILE"]);
        clear_all();
        let tmp = tempfile::tempdir().unwrap();
        let auth = tmp.path().join("auth.json");
        std::fs::write(
            &auth,
            r#"{"providers":{"xai":{"api_key":"synthetic-xai"}}}"#,
        )
        .unwrap();
        env::set_var("OCEAN_AUTH_FILE", &auth);

        // Auth-file-only xAI key: the handler resolves it, so the log must too.
        assert_eq!(
            stt_readiness(),
            SttReadiness {
                provider: "xai-batch",
                ready: true,
                reason: None,
            }
        );

        // Env key is also honoured.
        env::set_var("OCEAN_AUTH_FILE", tmp.path().join("missing.json"));
        env::set_var("XAI_API_KEY", "synthetic-env");
        assert_eq!(stt_readiness().provider, "xai-batch");
        env::remove_var("XAI_API_KEY");

        // Auth-file and env OpenAI Realtime keys are ready; ordinary OPENAI_API_KEY is not.
        std::fs::write(
            &auth,
            r#"{"providers":{"openai-realtime":{"api_key":"oai-rt"}}}"#,
        )
        .unwrap();
        env::set_var("OCEAN_AUTH_FILE", &auth);
        let openai_ready = SttReadiness {
            provider: "openai-batch",
            ready: true,
            reason: None,
        };
        assert_eq!(stt_readiness(), openai_ready);
        env::set_var("OCEAN_AUTH_FILE", tmp.path().join("missing.json"));
        env::set_var("OPENAI_REALTIME_API_KEY", "oai-rt-env");
        assert_eq!(stt_readiness(), openai_ready);
        env::remove_var("OPENAI_REALTIME_API_KEY");
        env::set_var("OPENAI_API_KEY", "ordinary-openai");
        assert!(!stt_readiness().ready && stt_readiness().provider == "none");
        env::remove_var("OPENAI_API_KEY");

        // No key anywhere: none, not ready, with a reason naming both credentials.
        assert_eq!(
            stt_readiness(),
            SttReadiness {
                provider: "none",
                ready: false,
                reason: Some(
                    "no XAI_API_KEY or OpenAI Realtime voice key (OCEAN_OPENAI_REALTIME_API_KEY / OPENAI_REALTIME_API_KEY) in env or Ocean auth file"
                ),
            }
        );
        clear_all();
    }

    /// A Deepgram key alone must not report dictation ready (issue #1717
    /// review): `/v1/voice/stt` — the transcription seam every first-party
    /// surface's dictation uses — needs an xAI credential even when the
    /// Deepgram streaming lane is configured. The provider still names the
    /// configured lane so the client knows streaming could run.
    #[test]
    fn stt_readiness_deepgram_alone_is_not_dictation_ready() {
        let _g = crate::tests::process_env_guard();
        let _restore = crate::tests::TestEnvRestore::capture(ALL_VARS);
        let _auth = crate::tests::TestEnvRestore::capture(&["OCEAN_AUTH_FILE"]);
        clear_all();
        env::set_var("OCEAN_AUTH_FILE", "/nonexistent/ocean-auth.json");
        env::set_var("DEEPGRAM_API_KEY", "synthetic-deepgram");
        let readiness = stt_readiness();
        if cfg!(feature = "deepgram-stt") {
            assert_eq!(readiness.provider, "deepgram-streaming");
        } else {
            assert_eq!(readiness.provider, "none");
        }
        assert!(
            !readiness.ready,
            "a Deepgram key alone must not pass the dictation preflight"
        );
        let reason = readiness.reason.unwrap();
        assert!(reason.contains("xAI") && reason.contains("OpenAI Realtime"));
        env::set_var("OPENAI_REALTIME_API_KEY", "oai-rt");
        let r2 = stt_readiness();
        assert!(r2.ready && r2.reason.is_none());
        let expected = if cfg!(feature = "deepgram-stt") {
            "deepgram-streaming"
        } else {
            "openai-batch"
        };
        assert_eq!(r2.provider, expected);
        clear_all();
    }

    /// Only the dedicated OpenAI voice credential (env or auth file
    /// `openai-realtime` block) makes dictation ready through the OpenAI
    /// fallback lane; the agent `openai` provider key never does.
    #[test]
    fn stt_readiness_openai_realtime_key_alone_is_dictation_ready() {
        let _g = crate::tests::process_env_guard();
        let _restore = crate::tests::TestEnvRestore::capture(ALL_VARS);
        let _auth = crate::tests::TestEnvRestore::capture(&["OCEAN_AUTH_FILE"]);
        clear_all();
        let tmp = tempfile::tempdir().unwrap();
        let auth = tmp.path().join("auth.json");
        std::fs::write(
            &auth,
            r#"{"providers":{"openai-realtime":{"api_key":"synthetic-rt"}}}"#,
        )
        .unwrap();
        env::set_var("OCEAN_AUTH_FILE", &auth);
        let ready = SttReadiness {
            provider: "openai-batch",
            ready: true,
            reason: None,
        };
        assert_eq!(stt_readiness(), ready);

        env::set_var("OCEAN_AUTH_FILE", tmp.path().join("missing.json"));
        env::set_var("OCEAN_OPENAI_REALTIME_API_KEY", "synthetic-env");
        assert_eq!(stt_readiness(), ready);
        env::remove_var("OCEAN_OPENAI_REALTIME_API_KEY");

        // The agent `openai` key is not a dictation credential.
        env::set_var("OPENAI_API_KEY", "synthetic-agent");
        assert!(!stt_readiness().ready);

        // xAI wins the lane when both keys exist.
        env::set_var("OPENAI_REALTIME_API_KEY", "synthetic-env");
        env::set_var("XAI_API_KEY", "synthetic-xai");
        assert_eq!(stt_readiness().provider, "xai-batch");
        clear_all();
    }

    /// The `/health` wire provider is the coarse family (`deepgram`/`xai`/
    /// `openai`/`none`), not the build-specific lane name the boot summary logs.
    #[test]
    fn stt_wire_provider_maps_lanes_to_provider_families() {
        assert_eq!(stt_wire_provider("deepgram-streaming"), "deepgram");
        assert_eq!(stt_wire_provider("xai-batch"), "xai");
        assert_eq!(stt_wire_provider("openai-batch"), "openai");
        assert_eq!(stt_wire_provider("none"), "none");
    }

    /// The request-path resolver (`stt_readiness_bounded`) resolves the same
    /// lanes as [`stt_readiness`]: env-only keys stay on the inline fast path,
    /// and a missing key yields not-ready with a reason (no credential
    /// material in it) instead of blocking the health probe on the auth file.
    #[tokio::test]
    async fn stt_readiness_bounded_matches_stt_readiness_lanes() {
        let _g = crate::tests::process_env_guard_async().await;
        let _restore = crate::tests::TestEnvRestore::capture(ALL_VARS);
        let _auth = crate::tests::TestEnvRestore::capture(&["OCEAN_AUTH_FILE"]);
        clear_all();
        env::set_var("OCEAN_AUTH_FILE", "/nonexistent/ocean-auth.json");

        // Env xAI key: inline fast path, ready, filesystem never touched.
        env::set_var("XAI_API_KEY", "synthetic-env");
        let bounded = stt_readiness_bounded().await;
        assert_eq!(bounded.provider, "xai-batch");
        assert!(bounded.ready);
        assert_eq!(bounded.reason, None);
        env::remove_var("XAI_API_KEY");

        // Env OpenAI Realtime key: ready on openai-batch.
        env::set_var("OCEAN_OPENAI_REALTIME_API_KEY", "synthetic-openai-rt");
        let bounded = stt_readiness_bounded().await;
        assert_eq!(bounded.provider, "openai-batch");
        assert!(bounded.ready);
        assert_eq!(bounded.reason, None);
        env::remove_var("OCEAN_OPENAI_REALTIME_API_KEY");

        // No key anywhere: same verdict as the sync helper, with a reason.
        let bounded = stt_readiness_bounded().await;
        assert_eq!(bounded, stt_readiness());
        assert!(!bounded.ready);
        assert!(bounded.reason.unwrap().contains("no XAI_API_KEY"));

        clear_all();
    }

    /// Regression for the review's P2 (issue #1717): a timed-out probe must
    /// not abandon its still-running blocking read and let the next probe
    /// spawn another one — polled health checks would exhaust Tokio's shared
    /// blocking pool. The permit stays held until the read finishes, so a
    /// probe that arrives while a read is pending degrades immediately and
    /// never queues a second blocking task.
    #[tokio::test]
    async fn stt_readiness_bounded_single_flights_the_credential_read() {
        let _g = crate::tests::process_env_guard_async().await;
        let _restore = crate::tests::TestEnvRestore::capture(ALL_VARS);
        let _auth = crate::tests::TestEnvRestore::capture(&["OCEAN_AUTH_FILE"]);
        clear_all();
        env::set_var("OCEAN_AUTH_FILE", "/nonexistent/ocean-auth.json");
        env::remove_var("XAI_API_KEY");
        env::remove_var("DEEPGRAM_API_KEY");

        // Acquire the single permit the way an in-flight read holds it (with a
        // short retry so a read left over from a concurrent test can't flake
        // this), then prove a concurrent probe degrades without spawning a
        // blocking task on the shared pool.
        let held = {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            loop {
                match tokio::sync::Semaphore::try_acquire(&STT_READ_PERMIT) {
                    Ok(permit) => break permit,
                    Err(_) if std::time::Instant::now() < deadline => {
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await
                    }
                    Err(_) => panic!("stt readiness permit never became available"),
                }
            }
        };
        let bounded = stt_readiness_bounded().await;
        assert!(
            !bounded.ready,
            "a probe while a credential read is pending must degrade, not queue"
        );
        assert!(
            bounded.reason.unwrap().contains("already in progress"),
            "reason must name the in-flight read, got: {:?}",
            bounded.reason
        );
        drop(held);

        // Once the permit is back, the probe resolves normally again.
        let bounded = stt_readiness_bounded().await;
        assert_eq!(bounded, stt_readiness());
        clear_all();
    }

    /// The consult switch accepts the same spellings the turn gate does, and
    /// refuses a typo instead of silently running a default-on consult.
    #[test]
    fn longhouse_prepare_switch_validates_its_spellings() {
        let _g = crate::tests::process_env_guard();
        let _restore = crate::tests::TestEnvRestore::capture(ALL_VARS);
        clear_all();
        for on in ["1", "true", "yes", "on", "TRUE"] {
            env::set_var("OCEAN_LONGHOUSE_PREPARE", on);
            validate_startup_config()
                .unwrap_or_else(|err| panic!("OCEAN_LONGHOUSE_PREPARE={on:?} must boot: {err}"));
        }
        for off in ["0", "false", "no", "off"] {
            env::set_var("OCEAN_LONGHOUSE_PREPARE", off);
            validate_startup_config()
                .unwrap_or_else(|err| panic!("OCEAN_LONGHOUSE_PREPARE={off:?} must boot: {err}"));
        }
        env::set_var("OCEAN_LONGHOUSE_PREPARE", "nope");
        let err = validate_startup_config().unwrap_err().to_string();
        assert!(err.contains("OCEAN_LONGHOUSE_PREPARE"), "got: {err}");
        clear_all();
    }

    /// `OCEAN_ASSISTANTS_DIR` pointing at an existing *file*: every profile
    /// read silently misses and surfaces fall back to the compiled-in seed
    /// — a confusing, silent misconfig. Boot must refuse it naming the
    /// variable, like every other set-but-malformed value.
    #[test]
    fn assistants_dir_pointing_at_a_file_is_fatal() {
        let _g = crate::tests::process_env_guard();
        let _restore = crate::tests::TestEnvRestore::capture(ALL_VARS);
        clear_all();
        let file = tempfile::NamedTempFile::new().expect("temp file");
        env::set_var("OCEAN_ASSISTANTS_DIR", file.path());
        let err = validate_startup_config().unwrap_err().to_string();
        assert!(err.contains("OCEAN_ASSISTANTS_DIR"), "got: {err}");
        assert!(err.contains("not a directory"), "got: {err}");
        clear_all();
    }

    /// An existing directory boots, and so does a path that does not exist
    /// yet: the profile tree is optional and created on demand, so only
    /// exists-but-not-a-directory is a typo worth naming.
    #[test]
    fn assistants_dir_directory_or_missing_path_boots() {
        let _g = crate::tests::process_env_guard();
        let _restore = crate::tests::TestEnvRestore::capture(ALL_VARS);
        clear_all();
        let dir = tempfile::tempdir().expect("temp dir");
        env::set_var("OCEAN_ASSISTANTS_DIR", dir.path());
        assert!(validate_startup_config().is_ok());
        env::set_var("OCEAN_ASSISTANTS_DIR", dir.path().join("not-created"));
        assert!(validate_startup_config().is_ok());
        clear_all();
    }

    /// `OCEAN_LONGHOUSE_URL` is never contacted by this daemon (issue #313),
    /// so the check is purely about shape — but a scheme typo is still a
    /// typo worth refusing at boot with the variable named.
    #[test]
    fn bad_longhouse_url_is_fatal() {
        let _g = crate::tests::process_env_guard();
        let _restore = crate::tests::TestEnvRestore::capture(ALL_VARS);
        clear_all();
        env::set_var("OCEAN_LONGHOUSE_URL", "ftp://lh.example");
        let err = validate_startup_config().unwrap_err().to_string();
        assert!(err.contains("OCEAN_LONGHOUSE_URL"), "got: {err}");
        clear_all();
    }

    /// Both schemes a set-but-uncontacted URL may legitimately carry boot:
    /// `https` (the web origin) and `wss` (the same origin over websocket).
    #[test]
    fn http_and_wss_longhouse_urls_boot() {
        let _g = crate::tests::process_env_guard();
        let _restore = crate::tests::TestEnvRestore::capture(ALL_VARS);
        clear_all();
        for url in ["https://lh.example", "wss://lh.example"] {
            env::set_var("OCEAN_LONGHOUSE_URL", url);
            validate_startup_config()
                .unwrap_or_else(|err| panic!("OCEAN_LONGHOUSE_URL={url:?} must boot: {err}"));
        }
        clear_all();
    }

    #[test]
    fn partial_livekit_is_warn_not_fatal() {
        let _g = crate::tests::process_env_guard();
        let _restore = crate::tests::TestEnvRestore::capture(ALL_VARS);
        clear_all();
        // Key without secret: a partial-feature WARN, never a hard error.
        env::set_var("LIVEKIT_API_KEY", "lk_key");
        assert!(validate_startup_config().is_ok());
        clear_all();
    }

    #[test]
    fn aggregated_errors_name_every_bad_var() {
        let _g = crate::tests::process_env_guard();
        let _restore = crate::tests::TestEnvRestore::capture(ALL_VARS);
        clear_all();
        env::set_var("OCEAN_BIND", "bad");
        env::set_var("OCEAN_RETRY_MAX_ATTEMPTS", "nan");
        let err = validate_startup_config().unwrap_err().to_string();
        assert!(err.contains("OCEAN_BIND"), "got: {err}");
        assert!(err.contains("OCEAN_RETRY_MAX_ATTEMPTS"), "got: {err}");
        clear_all();
    }

    // ---- TASK-23 supervision guard -------------------------------------

    #[test]
    fn supervision_verdict_is_exhaustive_over_job_states() {
        use SupervisionVerdict::*;
        // No job registered: any process may bind.
        assert_eq!(supervision_verdict(None, 42, false), Proceed);
        // Job running as this process: launchd launched us.
        assert_eq!(supervision_verdict(Some(Some(42)), 42, false), Proceed);
        // Job running as someone else: refuse.
        assert_eq!(
            supervision_verdict(Some(Some(7)), 42, false),
            RefuseForeignSupervisor { job_pid: Some(7) }
        );
        // Job registered but idle: launchd may kickstart any moment — refuse.
        assert_eq!(
            supervision_verdict(Some(None), 42, false),
            RefuseForeignSupervisor { job_pid: None }
        );
        // Explicit override always proceeds, even against a running job.
        assert_eq!(supervision_verdict(Some(Some(7)), 42, true), Proceed);
        assert_eq!(supervision_verdict(Some(None), 42, true), Proceed);
    }

    #[test]
    fn launchd_pid_parses_from_print_output_only_when_present() {
        let running = "\tstate = running\n\tpid = 16021\n\tprogram = /x\n";
        assert_eq!(parse_launchd_pid(running), Some(16021));
        let idle = "\tstate = not running\n\tprogram = /x\n";
        assert_eq!(parse_launchd_pid(idle), None);
        // A pid-like token inside another key must not match.
        let tricky = "\tspawn pid = abc\n\txpid = 99\n";
        assert_eq!(parse_launchd_pid(tricky), None);
    }
}
