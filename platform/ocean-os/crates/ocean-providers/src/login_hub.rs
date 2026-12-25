use std::{
    collections::BTreeMap,
    ffi::OsStr,
    path::PathBuf,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use crate::{
    config_dir_from, resolve_model_selection, select_alias, CredentialKind, CredentialSource,
    ModelSelection, ProviderEnv, ProviderId, ResolvedCredential, SecretString, OPERATOR_KEY_FILE,
};

pub const LOGIN_HUB_URL_ENV: &str = "OCEAN_LOGIN_HUB_URL";
pub const LOGIN_HUB_KEY_ENV: &str = "OCEAN_LOGIN_HUB_KEY";

const HEALTH_TIMEOUT: Duration = Duration::from_secs(2);
const HEALTH_TTL: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubRoute {
    pub base_url: String,
}

/// Parse an optional daemon base URL. Error text deliberately omits the input.
pub fn parse_login_hub_url(raw: &str) -> Result<Option<String>, &'static str> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    let valid = || {
        let (scheme, endpoint) = raw.split_once("://")?;
        let authority = endpoint.split('/').next()?;
        if !matches!(scheme, "http" | "https")
            || authority.is_empty()
            || authority.contains('@')
            || raw.contains(['?', '#', '\\'])
            || raw.chars().any(char::is_whitespace)
        {
            return None;
        }
        let url = reqwest::Url::parse(raw).ok()?;
        url.host_str()?;
        Some(url.as_str().trim_end_matches('/').to_owned())
    };
    valid()
        .map(Some)
        .ok_or("must be an http(s) daemon base URL without user info, query or fragment")
}

/// A blank value uses the key file. A supplied key must fit in a bearer header.
pub fn valid_login_hub_key(raw: &str) -> bool {
    raw.trim().bytes().all(|byte| byte.is_ascii_graphic())
}

/// Whether another machine can borrow a login for `provider`. A vendor's own program
/// has its login itself, and a model server needs none.
fn lendable(provider: &ProviderId) -> bool {
    matches!(
        provider,
        ProviderId::ClaudeCode
            | ProviderId::Anthropic
            | ProviderId::Google
            | ProviderId::Glm
            | ProviderId::DeepSeek
            | ProviderId::MiniMax
            | ProviderId::Kimi
            | ProviderId::KimiCoding
            | ProviderId::Xai
            | ProviderId::OpenAi
    )
}

/// What this Ocean, as a hub, sends a borrowed request to: `model` at `provider` as its
/// own table has them. `None` for a pair that is not in it or that is not lent.
pub fn lent_selection(env: &ProviderEnv, provider: &str, model: &str) -> Option<ModelSelection> {
    let env = select_alias(env, &format!("{provider}/{model}"));
    let selection = resolve_model_selection(&env).ok()?;
    (selection.provider.as_str() == provider && lendable(&selection.provider)).then_some(selection)
}

pub(crate) fn resolve(
    env: &ProviderEnv,
    provider: &ProviderId,
) -> Option<(HubRoute, Option<ResolvedCredential>)> {
    if !lendable(provider) {
        return None;
    }
    let base_url = parse_login_hub_url(env.get(LOGIN_HUB_URL_ENV)?).ok()??;
    let os_var = |name| env.get(name).map(OsStr::new);
    let key_file = || {
        config_dir_from(
            os_var("OCEAN_CONFIG_DIR"),
            os_var("XDG_CONFIG_HOME"),
            os_var("HOME"),
            os_var("USERPROFILE"),
        )
        .unwrap_or_else(|| PathBuf::from(".ocean-rs"))
        .join(OPERATOR_KEY_FILE)
    };
    let key = match env.get(LOGIN_HUB_KEY_ENV).map(str::trim) {
        Some(key) if !key.is_empty() => SecretString::new(key),
        _ => crate::read_operator_key(&key_file())
            .ok()
            .and_then(SecretString::new),
    };
    let credential = key
        .filter(|key| valid_login_hub_key(key.expose()))
        .map(|secret| ResolvedCredential {
            secret,
            source: CredentialSource::LoginHub,
            kind: CredentialKind::OAuthBearer,
        });
    Some((HubRoute { base_url }, credential))
}

type HealthCache = Mutex<BTreeMap<String, (Instant, bool)>>;

pub(crate) fn healthy(base_url: &str) -> bool {
    static CACHE: OnceLock<HealthCache> = OnceLock::new();
    let mut cache = CACHE.get_or_init(HealthCache::default).lock().unwrap();
    if let Some((checked_at, ready)) = cache.get(base_url) {
        if checked_at.elapsed() < HEALTH_TTL {
            return *ready;
        }
    }
    // Readiness has synchronous callers, including callers inside Tokio.
    let endpoint = format!("{base_url}/health");
    let ready = std::thread::Builder::new()
        .spawn(move || {
            let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return false;
            };
            let ready = runtime.block_on(async {
                let Ok(tls) = rustls::ClientConfig::builder_with_provider(
                    rustls::crypto::ring::default_provider().into(),
                )
                .with_safe_default_protocol_versions() else {
                    return false;
                };
                let tls = tls
                    .with_root_certificates(rustls::RootCertStore::from_iter(
                        webpki_roots::TLS_SERVER_ROOTS.iter().cloned(),
                    ))
                    .with_no_client_auth();
                let Ok(client) = reqwest::Client::builder()
                    .use_preconfigured_tls(tls)
                    .redirect(reqwest::redirect::Policy::none())
                    .no_proxy()
                    .timeout(HEALTH_TIMEOUT)
                    .build()
                else {
                    return false;
                };
                client
                    .get(endpoint)
                    .send()
                    .await
                    .is_ok_and(|response| response.status().is_success())
            });
            // A timed-out system DNS lookup may still be running.
            runtime.shutdown_background();
            ready
        })
        .ok()
        .and_then(|worker| worker.join().ok())
        .unwrap_or(false);
    cache.retain(|_, (checked_at, _)| checked_at.elapsed() < HEALTH_TTL);
    cache.insert(base_url.to_owned(), (Instant::now(), ready));
    ready
}

#[cfg(test)]
mod tests {
    use super::{healthy, lent_selection, ProviderEnv};
    use std::{
        io::{Read, Write},
        net::TcpListener,
        thread::JoinHandle,
    };

    /// Serve one raw HTTP response, returning the base URL and a handle that
    /// yields the requested path. The listener closes after that connection.
    fn serve_once(status: &'static str) -> (String, JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buf = [0u8; 1024];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                let read = stream.read(&mut buf).unwrap();
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buf[..read]);
            }
            let response =
                format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            stream.write_all(response.as_bytes()).unwrap();
            let request = String::from_utf8_lossy(&request).into_owned();
            request
                .lines()
                .next()
                .and_then(|line| line.split_whitespace().nth(1))
                .unwrap_or_default()
                .to_owned()
        });
        (base_url, handle)
    }

    #[test]
    fn a_hub_lends_the_models_of_its_own_table_only() {
        let vars = [
            ("OCEAN_GLM_BASE_URL", "http://127.0.0.1:9/glm"),
            ("OCEAN_OPENAI_BASE_URL", "http://127.0.0.1:9/v1"),
            ("OCEAN_MESH_PEERS", "studio=http://127.0.0.1:9/v1"),
            // A pin for the turns of the hub itself.
            ("OCEAN_PROVIDER", "deepseek"),
        ];
        let env = ProviderEnv {
            vars: vars.map(|(k, v)| (k.into(), v.into())).into(),
            ..ProviderEnv::default()
        };
        for (provider, model, address) in [
            ("glm", "glm-5.4", "http://127.0.0.1:9/glm"),
            (
                "claude-code",
                "claude-sonnet-5-6",
                "https://api.anthropic.com",
            ),
            ("deepseek", "deepseek-flash", "https://api.deepseek.com/v1"),
        ] {
            let selection = lent_selection(&env, provider, model).unwrap();
            assert_eq!(selection.provider.as_str(), provider);
            assert_eq!(selection.base_url, address);
        }
        for (provider, model) in [
            ("no-such-provider", "model"),
            ("", "glm-5.4"),
            ("GLM", "glm-5.4"),
            ("xai", "no-such-model"),
            ("anthropic", "gpt-6-astra"),
            ("glm", "glm-5.4@studio"),
            ("glm", "x/y"),
            ("mesh", "model@studio"),
            ("ollama", "qwen4:35b"),
            ("openai-compatible", "model"),
            ("openai-codex", "gpt-6-astra"),
            ("grok", "grok-4.7"),
            ("fake", "fake-ok"),
        ] {
            let lent = lent_selection(&env, provider, model);
            assert_eq!(lent, None, "{provider}/{model}");
        }
    }

    #[test]
    fn healthy_true_on_200_and_probes_health_path() {
        let (base_url, server) = serve_once("200 OK");
        assert!(healthy(&base_url));
        assert_eq!(server.join().unwrap(), "/health");
    }

    #[test]
    fn healthy_false_on_503() {
        let (base_url, server) = serve_once("503 Service Unavailable");
        assert!(!healthy(&base_url));
        assert_eq!(server.join().unwrap(), "/health");
    }

    #[test]
    fn healthy_false_when_nothing_listens() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        assert!(!healthy(&base_url));
    }

    #[test]
    fn healthy_result_cached_within_ttl() {
        let (base_url, server) = serve_once("200 OK");
        assert!(healthy(&base_url));
        server.join().unwrap();
        // The server is gone; a fresh probe would fail, so true means cached.
        assert!(healthy(&base_url));
    }
}
