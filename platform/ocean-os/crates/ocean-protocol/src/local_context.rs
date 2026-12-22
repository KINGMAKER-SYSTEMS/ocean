//! Read the serving context for a native local route without starting a model.

use crate::Model;
use reqwest::{Client, RequestBuilder, Url};
use serde_json::Value;
use std::{sync::OnceLock, time::Duration};

const PROBE_TIMEOUT: Duration = Duration::from_millis(750);
const MAX_METADATA_BYTES: usize = 1024 * 1024;

/// What a native local route's backend reports about the selected model.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct BackendServing {
    /// The serving context. Training context metadata alone does not describe
    /// the loaded runner.
    pub context_window: Option<u32>,
    /// The backend's `/api/show` lists `vision` for this model. False when it
    /// does not, or when nothing is known (llama.cpp, an unreachable peer, a
    /// server too old to report capabilities).
    pub vision: bool,
}

/// Read what the selected route's backend reports. An operator's `configured`
/// context window wins, and only the capability is then asked for.
pub async fn backend_serving(model: &Model, configured: Option<u32>) -> BackendServing {
    let mut serving = BackendServing::default();
    let window = read_backend(model, configured, &mut serving.vision).await;
    serving.context_window = configured.or(window);
    serving
}

/// The context window the backend reports; sets `vision` when it reports that.
async fn read_backend(model: &Model, configured: Option<u32>, vision: &mut bool) -> Option<u32> {
    // A mesh peer is read like Ollama first, the server most peers run; a
    // server without Ollama's endpoints answers them with an error and is read
    // from its `/v1/models` listing instead.
    if !matches!(model.provider.as_str(), "ollama" | "llama-cpp" | "mesh") {
        return None;
    }
    let mut root = Url::parse(&model.base_url).ok()?;
    if !matches!(root.scheme(), "http" | "https")
        || !root.username().is_empty()
        || root.password().is_some()
        || root.query().is_some()
        || root.fragment().is_some()
    {
        return None;
    }
    // The listing is read where discovery reads it, `{base_url}/models`, so the
    // picker and the session see one answer whatever the route's base path.
    let mut listing_url = root.clone();
    listing_url.set_path(&format!("{}/models", root.path().trim_end_matches('/')));
    let path = root.path().trim_end_matches('/');
    let path = path.strip_suffix("/v1").unwrap_or(path);
    root.set_path(&format!("{path}/"));

    static CLIENT: OnceLock<Option<Client>> = OnceLock::new();
    let client = CLIENT
        .get_or_init(|| {
            Client::builder()
                .timeout(PROBE_TIMEOUT)
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .ok()
        })
        .as_ref()?;
    if model.provider == "llama-cpp" {
        // It has no capability report, so a configured window leaves nothing to ask.
        if configured.is_some() {
            return None;
        }
        let props = metadata(llama_cpp_props(client, root.join("props").ok()?, &model.id)).await?;
        return llama_cpp_context(&props);
    }

    if let Some(info) = metadata(
        client
            .post(root.join("api/show").ok()?)
            .json(&serde_json::json!({ "model": model.id })),
    )
    .await
    {
        *vision = info["capabilities"]
            .as_array()
            .is_some_and(|listed| listed.iter().any(|capability| capability == "vision"));
        if let Some(window) = configured_ollama_context(&info) {
            return Some(window);
        }
    }
    if configured.is_some() {
        return None;
    }
    // A server that does not answer at all (an offline peer) is asked nothing
    // more, so the probe costs such a route no more time than before.
    let ps = client.get(root.join("api/ps").ok()?).send().await.ok()?;
    if let Some(ps) = json_body(ps).await {
        if let Some(window) = loaded_ollama_context(&ps, &model.id) {
            return Some(window);
        }
    }
    // A server that answered without an Ollama endpoint (vLLM, or an MLX server
    // that follows it) still lists the context it serves.
    let listing = metadata(client.get(listing_url)).await?;
    listing["data"]
        .as_array()?
        .iter()
        .find(|entry| entry["id"].as_str() == Some(model.id.as_str()))
        .and_then(listed_context)
}

/// The serving context one entry of an OpenAI-style `/v1/models` listing
/// reports: `context_window`, `context_length`, vLLM's `max_model_len` (the
/// longest sequence it serves) or `num_ctx`, first found. Discovery labels a
/// route with the same value, so the picker and a session agree.
pub fn listed_context(entry: &Value) -> Option<u32> {
    token_count(&entry["context_window"])
        .or_else(|| token_count(&entry["context_length"]))
        .or_else(|| token_count(&entry["max_model_len"]))
        .or_else(|| token_count(&entry["num_ctx"]))
}

pub fn llama_cpp_props(client: &Client, url: Url, model: &str) -> RequestBuilder {
    client
        .get(url)
        .query(&[("model", model), ("autoload", "false")])
}

pub fn llama_cpp_context(props: &Value) -> Option<u32> {
    token_count(&props["default_generation_settings"]["n_ctx"])
}

pub fn served_ollama_quantization(info: &Value) -> Option<String> {
    let quantization = info["model_info"]["general.quantization_level"]
        .as_str()
        .or_else(|| info["details"]["quantization_level"].as_str())?
        .trim();
    let quantization = quantization.strip_suffix("-MTP").unwrap_or(quantization);
    if quantization.is_empty() {
        return None;
    }
    Some(
        quantization
            .chars()
            .map(|ch| if ch.is_alphanumeric() { ch } else { '_' })
            .collect(),
    )
}

pub fn configured_ollama_context(info: &Value) -> Option<u32> {
    if let Some(window) = token_count(&info["serving_context_length"]) {
        return Some(window);
    }

    let value = info["parameters"].as_str()?.lines().find_map(|line| {
        let line = line.trim();
        let (key, value) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        (key == "num_ctx").then_some(value)
    })?;
    // Older Ollama servers can format this JSON number in scientific notation.
    let number = value.trim().parse::<f64>().ok()?;
    let window = (number >= 1.0 && number <= f64::from(u32::MAX) && number.fract() == 0.0)
        .then_some(number as u32)?;
    let model_info = &info["model_info"];
    let native_limit = model_info["general.architecture"]
        .as_str()
        .and_then(|architecture| model_info.get(format!("{architecture}.context_length")))
        .and_then(token_count);
    // Older Ollama versions expose the raw model parameter without clamping.
    Some(native_limit.map_or(window, |limit| limit.min(window)))
}

pub async fn metadata(request: RequestBuilder) -> Option<Value> {
    json_body(request.send().await.ok()?).await
}

/// A response's JSON body; `None` for an error status, a body over
/// [`MAX_METADATA_BYTES`] or one that is not JSON.
async fn json_body(response: reqwest::Response) -> Option<Value> {
    let mut response = response.error_for_status().ok()?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if chunk.len() > MAX_METADATA_BYTES - bytes.len() {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).ok()
}

pub fn token_count(value: &Value) -> Option<u32> {
    u32::try_from(value.as_u64()?).ok().filter(|n| *n > 0)
}

fn loaded_ollama_context(ps: &Value, wire_id: &str) -> Option<u32> {
    ollama_running_models(ps)?
        .iter()
        .filter(|entry| ollama_runner_matches(entry, wire_id))
        .find_map(ollama_runner_context)
}

pub fn ollama_running_models(ps: &Value) -> Option<&[Value]> {
    let models = ps["models"].as_array()?;
    models
        .iter()
        .all(|entry| {
            ["name", "model"]
                .iter()
                .any(|key| entry[*key].as_str().is_some_and(|name| !name.is_empty()))
        })
        .then_some(models)
}

pub fn ollama_runner_matches(entry: &Value, wire_id: &str) -> bool {
    let wire_id = canonical_ollama_name(wire_id);
    ["name", "model"].iter().any(|key| {
        entry[*key]
            .as_str()
            .is_some_and(|name| canonical_ollama_name(name) == wire_id)
    })
}

pub fn ollama_runner_context(entry: &Value) -> Option<u32> {
    token_count(&entry["context_length"]).or_else(|| token_count(&entry["num_ctx"]))
}

/// Normalize Ollama's default registry, namespace and tag for identity comparisons.
pub fn canonical_ollama_name(wire_id: &str) -> String {
    let wire_id = wire_id.to_ascii_lowercase();
    let short = wire_id
        .strip_prefix("registry.ollama.ai/")
        .unwrap_or(&wire_id);
    let short = match short.split_once('/') {
        Some(("library", model)) if !model.contains('/') => model,
        _ => short,
    };
    if short
        .rsplit('/')
        .next()
        .is_some_and(|part| part.contains(':'))
    {
        short.to_owned()
    } else {
        format!("{short}:latest")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn llama_cpp_props_builds_get_with_model_and_no_autoload() {
        let request = llama_cpp_props(
            &Client::new(),
            Url::parse("http://127.0.0.1:1/props").unwrap(),
            "qwen 3/x",
        )
        .build()
        .unwrap();
        let query = request
            .url()
            .query_pairs()
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect::<Vec<_>>();

        assert_eq!(request.method(), reqwest::Method::GET);
        assert_eq!(request.url().path(), "/props");
        assert_eq!(
            query,
            [
                ("model".to_owned(), "qwen 3/x".to_owned()),
                ("autoload".to_owned(), "false".to_owned())
            ]
        );
    }

    #[test]
    fn llama_cpp_props_preserves_existing_query_params() {
        let request = llama_cpp_props(
            &Client::new(),
            Url::parse("http://127.0.0.1:1/props?slot=2").unwrap(),
            "qwen 3/x",
        )
        .build()
        .unwrap();
        let query = request
            .url()
            .query_pairs()
            .map(|(key, value)| (key.into_owned(), value.into_owned()))
            .collect::<Vec<_>>();

        assert_eq!(
            query,
            [
                ("slot".to_owned(), "2".to_owned()),
                ("model".to_owned(), "qwen 3/x".to_owned()),
                ("autoload".to_owned(), "false".to_owned())
            ]
        );
    }

    #[tokio::test]
    async fn llama_cpp_reads_the_selected_slot_without_autoload() {
        for (base, endpoint) in [
            ("/proxy/v1/", "/proxy/props"),
            ("", "/props"),
            ("/proxy/", "/proxy/props"),
        ] {
            assert_llama_cpp_probe(base, endpoint).await;
        }
    }

    async fn assert_llama_cpp_probe(base: &str, endpoint: &str) {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let expected = format!("GET {endpoint}?model=owner%2Fmodel%3Atag&autoload=false HTTP/1.1");
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            let mut request = String::new();
            loop {
                let mut line = String::new();
                assert!(socket.read_line(&mut line).await.unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                request.push_str(&line);
            }
            assert!(request.starts_with(&expected));
            assert!(!request.to_ascii_lowercase().contains("authorization:"));
            let body = r#"{"default_generation_settings":{"n_ctx":32768},"total_slots":4}"#;
            socket
                .get_mut()
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        });
        let model = Model::openai_compat(
            "llama-cpp",
            "owner/model:tag",
            format!("http://{address}{base}"),
            16_384,
            2_048,
        );
        assert_eq!(
            backend_serving(&model, None).await,
            BackendServing {
                context_window: Some(32_768),
                vision: false
            }
        );
        server.await.unwrap();
    }

    /// A route body that makes the fixture close the connection unanswered.
    const HANG_UP: &str = "hang up";

    /// A local HTTP server that answers each connection's one request from a
    /// fixed table (anything else is a JSON 404) and records the requests.
    struct Fixture {
        address: std::net::SocketAddr,
        requests: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        server: tokio::task::JoinHandle<()>,
    }

    impl Fixture {
        async fn serve(routes: Vec<(&'static str, String)>) -> Self {
            use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let log = requests.clone();
            let server = tokio::spawn(async move {
                loop {
                    let (socket, _) = listener.accept().await.unwrap();
                    let mut socket = BufReader::new(socket);
                    let (mut request, mut length) = (String::new(), 0);
                    loop {
                        let mut line = String::new();
                        if socket.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" {
                            break;
                        }
                        if let Some(value) =
                            line.to_ascii_lowercase().strip_prefix("content-length:")
                        {
                            length = value.trim().parse().unwrap();
                        }
                        if request.is_empty() {
                            request = line.rsplit_once(' ').unwrap().0.to_owned();
                        }
                    }
                    socket.read_exact(&mut vec![0; length]).await.unwrap();
                    let (status, body) = routes.iter().find(|(route, _)| *route == request).map_or(
                        ("404 Not Found", r#"{"detail":"Not Found"}"#),
                        |(_, body)| ("200 OK", body.as_str()),
                    );
                    log.lock().unwrap().push(request);
                    if body == HANG_UP {
                        continue;
                    }
                    let response = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    socket
                        .get_mut()
                        .write_all(response.as_bytes())
                        .await
                        .unwrap();
                }
            });
            Self {
                address,
                requests,
                server,
            }
        }

        async fn context_window(&self, provider: &str, id: &str) -> Option<u32> {
            self.context_window_at("/v1", provider, id).await
        }

        async fn context_window_at(&self, path: &str, provider: &str, id: &str) -> Option<u32> {
            let base = format!("http://{}{path}", self.address);
            backend_serving(
                &Model::openai_compat(provider, id, base, 16_384, 2_048),
                None,
            )
            .await
            .context_window
        }

        async fn serving(&self, provider: &str, configured: Option<u32>) -> BackendServing {
            let base = format!("http://{}/v1", self.address);
            let model = Model::openai_compat(provider, "m", base, 16_384, 2_048);
            backend_serving(&model, configured).await
        }

        fn take_requests(&self) -> Vec<String> {
            std::mem::take(&mut *self.requests.lock().unwrap())
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            self.server.abort();
        }
    }

    #[tokio::test]
    async fn a_route_without_ollama_endpoints_reads_its_listed_serving_context() {
        let listing = json!({"object": "list", "data": [
            {"id": "qwen:35b-long", "object": "model", "max_model_len": 2_097_152},
            {"id": "qwen:35b", "object": "model", "max_model_len": 1_048_576},
            {"id": "bench", "object": "model"},
            {"id": "huge", "object": "model", "max_model_len": 4_294_967_296_u64},
            // The fields discovery reads, in discovery's order.
            {"id": "lm", "context_length": 131_072},
            {"id": "both", "context_window": 65_536, "max_model_len": 1_048_576},
            {"id": "ctx", "num_ctx": 8_192}
        ]});
        let server = Fixture::serve(vec![("GET /v1/models", listing.to_string())]).await;
        for (provider, id, expected) in [
            ("mesh", "qwen:35b", Some(1_048_576)),
            ("ollama", "qwen:35b", Some(1_048_576)),
            ("mesh", "lm", Some(131_072)),
            ("mesh", "both", Some(65_536)),
            ("mesh", "ctx", Some(8_192)),
            // Only the exact id counts, and only a usable length.
            ("mesh", "QWEN:35b", None),
            ("mesh", "qwen", None),
            ("mesh", "bench", None),
            ("mesh", "huge", None),
            ("mesh", "missing", None),
        ] {
            assert_eq!(
                server.context_window(provider, id).await,
                expected,
                "{provider}/{id}"
            );
            assert_eq!(
                server.take_requests(),
                ["POST /api/show", "GET /api/ps", "GET /v1/models"],
                "{provider}/{id}"
            );
        }
        // Not the probe's own business: hosted routes and a broken listing.
        assert_eq!(
            server.context_window("openai-compatible", "qwen:35b").await,
            None
        );
        assert!(server.take_requests().is_empty());
        let broken = Fixture::serve(vec![("GET /v1/models", "{\"data\":".into())]).await;
        assert_eq!(broken.context_window("mesh", "qwen:35b").await, None);
    }

    /// The listing comes from `{base_url}/models`, the URL discovery labels the
    /// route from, while the Ollama endpoints stay beside any `/v1`.
    #[tokio::test]
    async fn the_listing_is_read_where_discovery_reads_it() {
        let listing =
            |window: u32| json!({"data": [{"id": "m", "max_model_len": window}]}).to_string();
        let server = Fixture::serve(vec![
            ("GET /models", listing(131_072)),
            ("GET /v1/models", listing(262_144)),
            ("GET /proxy/v1/models", listing(1_048_576)),
            ("GET /openai/models", listing(65_536)),
        ])
        .await;
        for (path, expected, requests) in [
            (
                "",
                131_072,
                ["POST /api/show", "GET /api/ps", "GET /models"],
            ),
            (
                "/",
                131_072,
                ["POST /api/show", "GET /api/ps", "GET /models"],
            ),
            (
                "/v1",
                262_144,
                ["POST /api/show", "GET /api/ps", "GET /v1/models"],
            ),
            (
                "/proxy/v1/",
                1_048_576,
                [
                    "POST /proxy/api/show",
                    "GET /proxy/api/ps",
                    "GET /proxy/v1/models",
                ],
            ),
            (
                "/openai",
                65_536,
                [
                    "POST /openai/api/show",
                    "GET /openai/api/ps",
                    "GET /openai/models",
                ],
            ),
        ] {
            assert_eq!(
                server.context_window_at(path, "mesh", "m").await,
                Some(expected),
                "{path}"
            );
            assert_eq!(server.take_requests(), requests, "{path}");
        }
    }

    /// An `/api/ps` that gets no answer at all (an offline or stuck peer) ends
    /// the probe: the listing would cost every turn another timeout.
    #[tokio::test]
    async fn an_unanswered_runner_lookup_ends_the_probe() {
        let listing = json!({"data": [{"id": "qwen:35b", "max_model_len": 1_048_576}]}).to_string();
        let server = Fixture::serve(vec![
            ("GET /api/ps", HANG_UP.into()),
            ("GET /v1/models", listing),
        ])
        .await;
        assert_eq!(server.context_window("mesh", "qwen:35b").await, None);
        assert_eq!(server.take_requests(), ["POST /api/show", "GET /api/ps"]);
    }

    #[tokio::test]
    async fn ollamas_own_context_reports_come_before_the_listing() {
        let listing = json!({"data": [{"id": "qwen:35b", "max_model_len": 1_048_576}]}).to_string();
        let ps = json!({"models": [{"name": "qwen:35b", "context_length": 32_768}]}).to_string();
        let show = json!({"serving_context_length": 65_536}).to_string();

        let loaded = Fixture::serve(vec![
            ("GET /api/ps", ps.clone()),
            ("GET /v1/models", listing.clone()),
        ])
        .await;
        assert_eq!(
            loaded.context_window("mesh", "qwen:35b").await,
            Some(32_768)
        );
        assert_eq!(loaded.take_requests(), ["POST /api/show", "GET /api/ps"]);

        let configured = Fixture::serve(vec![
            ("POST /api/show", show),
            ("GET /api/ps", ps),
            ("GET /v1/models", listing),
        ])
        .await;
        assert_eq!(
            configured.context_window("mesh", "qwen:35b").await,
            Some(65_536)
        );
        assert_eq!(configured.take_requests(), ["POST /api/show"]);
    }

    #[tokio::test]
    async fn vision_is_true_only_when_the_backend_reports_it() {
        for (show, expected) in [
            (
                json!({"capabilities": ["completion", "vision", "tools"]}),
                true,
            ),
            (json!({"capabilities": ["completion", "tools"]}), false),
            // An older server, or a report of another shape, says nothing.
            (json!({"model_info": {}}), false),
            (json!({"capabilities": "vision"}), false),
        ] {
            let server = Fixture::serve(vec![("POST /api/show", show.to_string())]).await;
            for provider in ["ollama", "mesh"] {
                let serving = server.serving(provider, None).await;
                assert_eq!(serving.vision, expected, "{provider} {show}");
            }
        }

        // No `/api/show` at all, or no answer to it.
        let without = Fixture::serve(vec![]).await;
        assert!(!without.serving("ollama", None).await.vision);
        let silent = Fixture::serve(vec![
            ("POST /api/show", HANG_UP.into()),
            ("GET /api/ps", HANG_UP.into()),
        ])
        .await;
        assert_eq!(
            silent.serving("ollama", None).await,
            BackendServing::default()
        );
    }

    #[tokio::test]
    async fn a_configured_window_wins_and_asks_only_for_the_capability() {
        let show = json!({"capabilities": ["vision"], "serving_context_length": 65_536});
        let server = Fixture::serve(vec![("POST /api/show", show.to_string())]).await;
        assert_eq!(
            server.serving("ollama", Some(8_192)).await,
            BackendServing {
                context_window: Some(8_192),
                vision: true
            }
        );
        assert_eq!(server.take_requests(), ["POST /api/show"]);

        let older = Fixture::serve(vec![("POST /api/show", "{}".into())]).await;
        assert_eq!(
            older.serving("mesh", Some(8_192)).await.context_window,
            Some(8_192)
        );
        assert_eq!(older.take_requests(), ["POST /api/show"]);

        // llama.cpp has no capability report, and hosted routes are not probed.
        for provider in ["llama-cpp", "openai-compatible"] {
            assert_eq!(
                server.serving(provider, Some(8_192)).await,
                BackendServing {
                    context_window: Some(8_192),
                    vision: false
                },
                "{provider}"
            );
        }
        assert!(server.take_requests().is_empty());
    }

    #[test]
    fn listed_context_uses_the_first_valid_window_in_priority_order() {
        let mut entry = json!({
            "context_window": 32768,
            "context_length": 16384,
            "max_model_len": 8192,
            "num_ctx": 4096
        });
        assert_eq!(listed_context(&entry), Some(32_768));
        entry["context_window"] = json!(0);
        assert_eq!(listed_context(&entry), Some(16_384));
        entry["context_length"] = json!("16384");
        assert_eq!(listed_context(&entry), Some(8192));
        entry["max_model_len"] = json!(0);
        assert_eq!(listed_context(&entry), Some(4096));
    }

    #[test]
    fn token_count_accepts_only_positive_u32_integers() {
        assert_eq!(token_count(&json!(0)), None);
        assert_eq!(token_count(&json!(-1)), None);
        assert_eq!(token_count(&json!(1.5)), None);
        assert_eq!(token_count(&json!(4_294_967_296u64)), None);
        assert_eq!(token_count(&json!(u32::MAX)), Some(u32::MAX));
        assert_eq!(token_count(&json!(8192)), Some(8192));
    }

    #[test]
    fn llama_cpp_context_reads_n_ctx_from_default_generation_settings() {
        let props = json!({"default_generation_settings": {"n_ctx": 8192}});
        assert_eq!(llama_cpp_context(&props), Some(8192));
        assert_eq!(llama_cpp_context(&json!({"n_ctx": 8192})), None);
    }

    #[test]
    fn ollama_running_models_requires_a_name_or_model_for_every_entry() {
        let valid = json!({"models": [{"name": "a"}, {"model": "b"}]});
        assert_eq!(
            ollama_running_models(&valid),
            Some(&[json!({"name": "a"}), json!({"model": "b"})][..])
        );
        let invalid = json!({"models": [{"name": "a"}, {"size": 1}]});
        assert_eq!(ollama_running_models(&invalid), None);
        assert_eq!(ollama_running_models(&json!({"models": {}})), None);
    }

    #[test]
    fn ollama_runner_context_prefers_context_length_over_num_ctx() {
        let runner = json!({"context_length": 8192, "num_ctx": 4096});
        assert_eq!(ollama_runner_context(&runner), Some(8192));
        assert_eq!(ollama_runner_context(&json!({"num_ctx": 4096})), Some(4096));
    }

    #[test]
    fn canonical_ollama_name_normalizes_defaults_and_preserves_custom_namespaces() {
        let qwen = canonical_ollama_name("qwen");
        assert_eq!(
            canonical_ollama_name("registry.ollama.ai/library/Qwen:latest"),
            qwen
        );
        assert_ne!(canonical_ollama_name("acme/qwen"), qwen);
    }

    #[test]
    fn ollama_runner_matches_name_or_model_after_canonicalization() {
        assert!(ollama_runner_matches(
            &json!({"name": "qwen:latest"}),
            "qwen"
        ));
        assert!(ollama_runner_matches(
            &json!({"model": "qwen"}),
            "qwen:latest"
        ));
        assert!(ollama_runner_matches(
            &json!({"name": "registry.ollama.ai/library/Qwen:latest"}),
            "qwen"
        ));
        assert!(ollama_runner_matches(&json!({"model": "QWEN"}), "qwen"));
        assert!(!ollama_runner_matches(
            &json!({"name": "acme/qwen"}),
            "qwen"
        ));
        assert!(!ollama_runner_matches(
            &json!({"name": "qwen"}),
            "acme/qwen"
        ));
        assert!(!ollama_runner_matches(
            &json!({"name": "acme/qwen:latest"}),
            "registry.ollama.ai/library/qwen:latest"
        ));
        assert!(!ollama_runner_matches(&json!({"size": 4096}), "qwen"));
        assert!(!ollama_runner_matches(
            &json!({"name": 7, "model": null}),
            "qwen"
        ));
    }

    #[test]
    fn serving_context_takes_priority_and_legacy_overrides_respect_the_model_limit() {
        let mut info = json!({
            "serving_context_length": 32768,
            "parameters": "num_ctx invalid",
            "model_info": {"general.architecture": "qwen", "qwen.context_length": 262144}
        });
        assert_eq!(configured_ollama_context(&info), Some(32_768));
        info.as_object_mut()
            .unwrap()
            .remove("serving_context_length");
        info["parameters"] = json!("temperature 0.7\nnum_ctx 1048576");
        assert_eq!(configured_ollama_context(&info), Some(262_144));
        info["parameters"] = json!("num_ctx 1.048576e+06");
        assert_eq!(configured_ollama_context(&info), Some(262_144));
        info["parameters"] = json!("num_ctx 32768.5");
        assert_eq!(configured_ollama_context(&info), None);
        info["parameters"] = json!("num_ctx invalid\nnum_ctx 32768");
        assert_eq!(configured_ollama_context(&info), None);
        info["parameters"] = json!("num_ctx\nnum_ctx 32768");
        assert_eq!(configured_ollama_context(&info), None);
        info["parameters"] = json!("temperature 0.7");
        assert_eq!(configured_ollama_context(&info), None);
        info.as_object_mut().unwrap().remove("parameters");
        assert_eq!(configured_ollama_context(&info), None);
    }

    #[test]
    fn served_quantization_prefers_model_info_and_normalizes_reports() {
        for (reported, expected) in [
            ("oQ4e", Some("oQ4e")),
            (" oQ4e-MTP ", Some("oQ4e")),
            ("Q4_K_M", Some("Q4_K_M")),
            ("Q4-K/M", Some("Q4_K_M")),
            ("oQ4e-mtp", Some("oQ4e_mtp")),
            ("  ", None),
            ("-MTP", None),
        ] {
            let info = json!({
                "model_info": {"general.quantization_level": reported},
                "details": {"quantization_level": "Q8_0"}
            });
            assert_eq!(served_ollama_quantization(&info).as_deref(), expected);
        }
        let info = json!({"details": {"quantization_level": "Q4_K_M"}});
        assert_eq!(served_ollama_quantization(&info).as_deref(), Some("Q4_K_M"));
        assert_eq!(served_ollama_quantization(&json!({})), None);
    }

    #[test]
    fn loaded_context_matches_only_the_selected_ollama_route() {
        let ps = json!({
            "models": [
                {"name": "qwen:other", "context_length": 8192},
                {"name": "qwen:latest", "context_length": 65536},
                {"name": "acme/qwen:latest", "context_length": 131072},
                {"name": "library/acme/qwen:latest", "context_length": 32768},
                {"model": "owner/qwen:latest", "context_length": 262144},
                {"name": "bad:latest", "context_length": 4294967296_u64}
            ]
        });
        assert_eq!(loaded_ollama_context(&ps, "owner/qwen"), Some(262_144));
        assert_eq!(
            loaded_ollama_context(&ps, "owner/qwen:latest"),
            Some(262_144)
        );
        assert_eq!(loaded_ollama_context(&ps, "qwen"), Some(65_536));
        assert_eq!(loaded_ollama_context(&ps, "library/QWEN"), Some(65_536));
        assert_eq!(
            loaded_ollama_context(&ps, "registry.ollama.ai/library/qwen:latest"),
            Some(65_536)
        );
        assert_eq!(
            loaded_ollama_context(&ps, "other.registry/library/qwen"),
            None
        );
        assert_eq!(loaded_ollama_context(&ps, "acme/qwen"), Some(131_072));
        assert_eq!(
            loaded_ollama_context(&ps, "library/acme/qwen"),
            Some(32_768)
        );
        assert_eq!(loaded_ollama_context(&ps, "bad"), None);
    }
}
