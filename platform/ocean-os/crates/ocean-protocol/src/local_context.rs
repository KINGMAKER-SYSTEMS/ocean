//! Read what a local server serves: the context of the model and whether it
//! takes images. [`crate::model_list`] asks for a turn.

use crate::{providers::openai, Error, Model};
use ocean_providers::{token_count, ListedModel};
use reqwest::{Client, RequestBuilder, Url};
use serde_json::Value;
use std::{sync::OnceLock, time::Duration};

const PROBE_TIMEOUT: Duration = Duration::from_millis(750);
const MAX_METADATA_BYTES: usize = 1024 * 1024;

/// How far to go to learn the context window of a local model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowLookup {
    /// The operator has set it, so ask only what also answers for pictures.
    Known,
    /// Ask the server, which answers at once.
    Ask,
    /// As [`Self::Ask`], and load the model where Ollama knows the window only
    /// then. That can take minutes.
    Load,
}

/// Whether a server refused a request because its context has no room for it. Each
/// one says that in its own words, and few name a code.
pub fn out_of_room(error: &Error) -> bool {
    let Error::ProviderError {
        status: 400 | 413 | 500,
        body,
    } = error.root()
    else {
        return false;
    };
    let body = body.to_lowercase();
    [
        "context_length_exceeded",
        "exceed_context_size_error",
        "context length",
        "context size",
        "context window",
    ]
    .iter()
    .any(|words| body.contains(words))
}

/// Ask a local backend what it serves.
pub(crate) async fn backend_serving(
    model: &Model,
    api_key: Option<&str>,
    window: WindowLookup,
) -> ListedModel {
    let mut images = None;
    let listed = probe(model, api_key, window, &mut images)
        .await
        .unwrap_or_default();
    ListedModel {
        images: images.or(listed.images),
        ..listed
    }
}

/// The client that asks servers about their models. A redirect could take the
/// request to another server, so it follows none.
pub(crate) fn metadata_client() -> Option<&'static Client> {
    static CLIENT: OnceLock<Option<Client>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            Client::builder()
                .timeout(PROBE_TIMEOUT)
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .ok()
        })
        .as_ref()
}

/// The address of a server, or `None` when it holds more than an address.
pub(crate) fn server_url(base_url: &str) -> Option<Url> {
    let url = Url::parse(base_url).ok()?;
    let plain = matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none();
    plain.then_some(url)
}

/// `request` with the key of the route, if it has one.
pub(crate) fn with_key(request: RequestBuilder, api_key: Option<&str>) -> RequestBuilder {
    match api_key {
        Some(key) => request.bearer_auth(key),
        None => request,
    }
}

async fn probe(
    model: &Model,
    api_key: Option<&str>,
    window: WindowLookup,
    images: &mut Option<bool>,
) -> Option<ListedModel> {
    /// The serving context. Training context metadata alone does not describe
    /// the loaded runner.
    fn serves(context_window: u32) -> ListedModel {
        ListedModel {
            context_window: Some(context_window),
            ..Default::default()
        }
    }
    let mut root = server_url(&model.base_url)?;
    // The listing is read where discovery reads it, `{base_url}/models`, so the
    // picker and the session see one answer whatever the route's base path.
    let mut listing_url = root.clone();
    listing_url.set_path(&format!("{}/models", root.path().trim_end_matches('/')));
    let path = root.path().trim_end_matches('/');
    let path = path.strip_suffix("/v1").unwrap_or(path);
    root.set_path(&format!("{path}/"));

    let client = metadata_client()?;
    let get = |url: Url| with_key(client.get(url), api_key);
    let post = |url: Url, body: &Value| with_key(client.post(url).json(body), api_key);
    // A server that does not answer at all (an offline peer) is not asked for
    // its listing, which would cost every turn another timeout.
    if model.provider == "llama-cpp" {
        let props = llama_cpp_props(client, root.join("props").ok()?, &model.id);
        let answer = with_key(props, api_key).send().await.ok()?;
        if let Some(props) = json_body(answer, MAX_METADATA_BYTES).await {
            *images = Some(llama_cpp_vision(&props));
            return llama_cpp_context(&props).map(serves);
        }
    } else {
        // A mesh peer or an OpenAI-compatible server is read like Ollama, the
        // server most of them run.
        let request = serde_json::json!({ "model": model.id });
        let info = metadata(post(root.join("api/show").ok()?, &request)).await;
        if let Some(info) = &info {
            *images = ollama_vision(info);
            if let Some(window) = configured_ollama_context(info) {
                return Some(serves(window));
            }
        }
        if window == WindowLookup::Known {
            return None;
        }
        let running = root.join("api/ps").ok()?;
        let answer = get(running.clone()).send().await.ok()?;
        if let Some(ps) = json_body(answer, MAX_METADATA_BYTES).await {
            if let Some(window) = loaded_ollama_context(&ps, &model.id) {
                return Some(serves(window));
            }
            let here = info.is_some_and(|info| !runs_in_ollamas_cloud(&info));
            if window == WindowLookup::Load && here && is_idle_in_ollama(&ps, &model.id) {
                // Ollama picks the context while it loads the model, by the
                // memory it finds. The request that follows would wait for the
                // same load. It names no `keep_alive`, which would stay in
                // force for the requests after it.
                let _turn = openai::take_turn(&model.provider, &model.base_url, &model.id, None)
                    .await
                    .ok()?;
                let load = post(root.join("api/generate").ok()?, &request);
                metadata(load.timeout(openai::local_first_token_window())).await?;
                let ps = metadata(get(running)).await?;
                return loaded_ollama_context(&ps, &model.id).map(serves);
            }
        }
    }
    // A server without these endpoints (vLLM, or an MLX server that follows it)
    // still lists the context it serves, and a llama.cpp router the one that it
    // will load an idle model with.
    let listing = metadata(get(listing_url)).await?;
    let entry = listing["data"]
        .as_array()?
        .iter()
        .find(|entry| entry["id"].as_str() == Some(model.id.as_str()))?;
    Some(ListedModel::read(entry))
}

pub fn llama_cpp_props(client: &Client, url: Url, model: &str) -> RequestBuilder {
    client
        .get(url)
        .query(&[("model", model), ("autoload", "false")])
}

pub fn llama_cpp_context(props: &Value) -> Option<u32> {
    token_count(&props["default_generation_settings"]["n_ctx"])
}

/// Whether llama.cpp's `/props` says the model takes images. Builds that do
/// not report `modalities` count as text only.
pub fn llama_cpp_vision(props: &Value) -> bool {
    props["modalities"]["vision"].as_bool() == Some(true)
}

/// Whether Ollama's `/api/show` lists `vision` among the model's capabilities;
/// `None` when it lists no capabilities at all.
pub fn ollama_vision(info: &Value) -> Option<bool> {
    let capabilities = info["capabilities"].as_array()?;
    Some(capabilities.iter().any(|name| name == "vision"))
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

/// Whether `/api/show` describes a model that Ollama runs in its cloud: the
/// weights are not here, so it names no format for them.
fn runs_in_ollamas_cloud(info: &Value) -> bool {
    info["details"]["format"] == ""
}

/// The context an Ollama model has whether or not it is loaded: the one that
/// the server or the model's settings fix, or in Ollama's cloud the model's own.
pub fn configured_ollama_context(info: &Value) -> Option<u32> {
    if let Some(window) = token_count(&info["serving_context_length"]) {
        return Some(window);
    }
    let model_info = &info["model_info"];
    let native_limit = model_info["general.architecture"]
        .as_str()
        .and_then(|architecture| model_info.get(format!("{architecture}.context_length")))
        .and_then(token_count);
    if runs_in_ollamas_cloud(info) {
        return native_limit;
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
    // Older Ollama versions expose the raw model parameter without clamping.
    Some(native_limit.map_or(window, |limit| limit.min(window)))
}

pub async fn metadata(request: RequestBuilder) -> Option<Value> {
    json_body(request.send().await.ok()?, MAX_METADATA_BYTES).await
}

/// A response's JSON body; `None` for an error status, a body over `limit`
/// bytes or one that is not JSON.
pub(crate) async fn json_body(response: reqwest::Response, limit: usize) -> Option<Value> {
    let mut response = response.error_for_status().ok()?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if chunk.len() > limit - bytes.len() {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).ok()
}

fn loaded_ollama_context(ps: &Value, wire_id: &str) -> Option<u32> {
    ollama_running_models(ps)?
        .iter()
        .filter(|entry| ollama_runner_matches(entry, wire_id))
        .find_map(ollama_runner_context)
}

fn is_idle_in_ollama(ps: &Value, wire_id: &str) -> bool {
    ollama_running_models(ps).is_some_and(|running| {
        !running
            .iter()
            .any(|entry| ollama_runner_matches(entry, wire_id))
    })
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
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_full_context_is_read_from_what_servers_say() {
        let refused = |status, body: &str| {
            out_of_room(&Error::ProviderError {
                status,
                body: body.into(),
            })
        };
        for (status, body) in [
            // llama.cpp, vLLM, Ollama.
            (
                400,
                r#"{"error":{"code":400,"message":"request (9012 tokens) exceeds the available context size (8192 tokens)","type":"exceed_context_size_error"}}"#,
            ),
            (
                400,
                r#"{"object":"error","message":"This model's maximum context length is 8192 tokens."}"#,
            ),
            (
                400,
                r#"{"error":{"message":"the input length exceeds the context length"}}"#,
            ),
            (400, r#"{"error":{"code":"context_length_exceeded"}}"#),
        ] {
            assert!(refused(status, body), "{body}");
        }
        assert!(!refused(400, r#"{"error":{"message":"invalid tool"}}"#));
        assert!(!refused(429, r#"{"error":{"message":"context length"}}"#));
        assert!(!out_of_room(&Error::Cancelled));
    }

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
            let body = r#"{"default_generation_settings":{"n_ctx":32768},"total_slots":4,"modalities":{"vision":true,"audio":false}}"#;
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
            backend_serving(&model, None, WindowLookup::Ask).await,
            ListedModel {
                context_window: Some(32_768),
                images: Some(true),
                ..Default::default()
            }
        );
        server.await.unwrap();
    }

    /// A route body that makes the fixture close the connection unanswered.
    const HANG_UP: &str = "hang up";

    /// A local HTTP server that answers each connection's one request from a
    /// table (anything else is a JSON 404) and records the requests. A route
    /// that the table holds twice gives its answers in turn, and an address for
    /// an answer redirects there.
    pub(crate) struct Fixture {
        pub(crate) address: std::net::SocketAddr,
        requests: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        /// The credential of each request, in lower case.
        credentials: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        server: tokio::task::JoinHandle<()>,
    }

    impl Fixture {
        pub(crate) async fn serve(mut routes: Vec<(&'static str, String)>) -> Self {
            use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let credentials = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let (log, seen) = (requests.clone(), credentials.clone());
            let server = tokio::spawn(async move {
                loop {
                    let (socket, _) = listener.accept().await.unwrap();
                    let mut socket = BufReader::new(socket);
                    let (mut request, mut length) = (String::new(), 0);
                    let mut credential = String::new();
                    loop {
                        let mut line = String::new();
                        if socket.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" {
                            break;
                        }
                        let header = line.trim_end().to_ascii_lowercase();
                        if let Some(value) = header.strip_prefix("content-length:") {
                            length = value.trim().parse().unwrap();
                        }
                        if ["authorization:", "x-api-key:", "x-goog-api-key:"]
                            .iter()
                            .any(|name| header.starts_with(name))
                        {
                            credential = header;
                        }
                        if request.is_empty() {
                            request = line.rsplit_once(' ').unwrap().0.to_owned();
                        }
                    }
                    socket.read_exact(&mut vec![0; length]).await.unwrap();
                    let mut answers = (0..routes.len()).filter(|&index| routes[index].0 == request);
                    let (status, body) = match (answers.next(), answers.next()) {
                        (Some(index), Some(_)) => ("200 OK", routes.remove(index).1),
                        (Some(index), None) => ("200 OK", routes[index].1.clone()),
                        (None, _) => ("404 Not Found", r#"{"detail":"Not Found"}"#.into()),
                    };
                    log.lock().unwrap().push(request);
                    seen.lock().unwrap().push(credential);
                    if body == HANG_UP {
                        continue;
                    }
                    let status = if body.starts_with("http://") {
                        format!("302 Found\r\nLocation: {body}")
                    } else {
                        status.into()
                    };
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
                credentials,
                server,
            }
        }

        async fn context_window(&self, provider: &str, id: &str) -> Option<u32> {
            self.context_window_at("/v1", provider, id).await
        }

        async fn context_window_at(&self, path: &str, provider: &str, id: &str) -> Option<u32> {
            let serving = self.serving(path, provider, id, WindowLookup::Load);
            serving.await.context_window
        }

        async fn serving(
            &self,
            path: &str,
            provider: &str,
            id: &str,
            window: WindowLookup,
        ) -> ListedModel {
            let base = format!("http://{}{path}", self.address);
            let model = Model::openai_compat(provider, id, base, 16_384, 2_048);
            backend_serving(&model, None, window).await
        }

        pub(crate) fn take_requests(&self) -> Vec<String> {
            std::mem::take(&mut *self.requests.lock().unwrap())
        }

        pub(crate) fn take_credentials(&self) -> Vec<String> {
            std::mem::take(&mut *self.credentials.lock().unwrap())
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
            ("openai-compatible", "qwen:35b", Some(1_048_576)),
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
    async fn an_idle_ollama_model_is_loaded_to_learn_its_window() {
        const COLD: [&str; 4] = [
            "POST /api/show",
            "GET /api/ps",
            "POST /api/generate",
            "GET /api/ps",
        ];
        const NOT_LOADED: [&str; 3] = ["POST /api/show", "GET /api/ps", "GET /v1/models"];
        let show = || {
            let body = r#"{"details":{"format":"gguf"}}"#;
            ("POST /api/show", body.to_owned())
        };
        let cloud = |info: Value| {
            let body = json!({"details": {"format": ""}, "model_info": info});
            ("POST /api/show", body.to_string())
        };
        let running = |models: Value| ("GET /api/ps", json!({ "models": models }).to_string());
        let load = || {
            let body = r#"{"done":true,"done_reason":"load"}"#;
            ("POST /api/generate", body.to_owned())
        };
        let ready = || running(json!([{"name": "m:latest", "context_length": 4_096}]));
        let other = json!([{"name": "other", "context_length": 32_768}]);
        for (routes, window, requests) in [
            (
                vec![show(), running(json!([])), load(), ready()],
                Some(4_096),
                &COLD[..],
            ),
            (
                vec![show(), running(other), load(), ready()],
                Some(4_096),
                &COLD[..],
            ),
            // The turn's own request will say why the model does not load.
            (vec![show(), running(json!([]))], None, &COLD[..3]),
            // Loaded, by a server that does not say with which window.
            (
                vec![show(), running(json!([{"name": "m"}])), load()],
                None,
                &NOT_LOADED[..],
            ),
            // The server does not have the model.
            (vec![running(json!([])), load()], None, &NOT_LOADED[..]),
            // Ollama's cloud has nothing to load, and serves the whole window.
            (
                vec![
                    cloud(
                        json!({"general.architecture": "gptoss", "gptoss.context_length": 131_072}),
                    ),
                    running(json!([])),
                    load(),
                ],
                Some(131_072),
                &COLD[..1],
            ),
            (
                vec![cloud(json!({})), running(json!([])), load()],
                None,
                &NOT_LOADED[..],
            ),
        ] {
            let case = format!("{routes:?}");
            let server = Fixture::serve(routes).await;
            assert_eq!(server.context_window("ollama", "m").await, window, "{case}");
            assert_eq!(server.take_requests(), requests, "{case}");
        }

        let configured = Fixture::serve(vec![show(), running(json!([])), load()]).await;
        let known = configured.serving("/v1", "ollama", "m", WindowLookup::Known);
        known.await;
        assert_eq!(configured.take_requests(), COLD[..1]);
        let asked = configured.serving("/v1", "ollama", "m", WindowLookup::Ask);
        assert_eq!(asked.await.context_window, None);
        assert_eq!(configured.take_requests(), NOT_LOADED);
    }

    /// Loading a model can push another one out of memory, so it waits in the
    /// same line as the requests to that server.
    #[tokio::test]
    async fn a_load_waits_its_turn() {
        let server = Fixture::serve(vec![
            ("POST /api/show", r#"{"details":{"format":"gguf"}}"#.into()),
            ("GET /api/ps", r#"{"models":[]}"#.into()),
            ("POST /api/generate", r#"{"done":true}"#.into()),
        ])
        .await;
        let base = format!("http://{}/v1", server.address);
        let turn = openai::take_turn("ollama", &base, "m", None).await;
        let mut probe = std::pin::pin!(server.context_window("ollama", "m"));
        let in_line = async {
            while server.requests.lock().unwrap().len() < 2 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        tokio::select! {
            _ = &mut probe => panic!("the load did not wait"),
            () = in_line => {}
        }
        assert_eq!(server.take_requests(), ["POST /api/show", "GET /api/ps"]);
        drop(turn.unwrap());
        probe.await;
        assert_eq!(server.take_requests()[0], "POST /api/generate");
    }

    #[tokio::test]
    async fn a_llama_cpp_router_lists_the_window_of_an_idle_model() {
        const PROPS: &str = "GET /props?model=m&autoload=false";
        let listing = json!({"data": [{
            "id": "m",
            "status": {"value": "unloaded"},
            "context_length": 131_072,
            "architecture": {"input_modalities": ["text", "image"]}
        }]})
        .to_string();
        let router = Fixture::serve(vec![("GET /v1/models", listing.clone())]).await;
        assert_eq!(
            router
                .serving("/v1", "llama-cpp", "m", WindowLookup::Load)
                .await,
            ListedModel {
                context_window: Some(131_072),
                images: Some(true),
                ..Default::default()
            }
        );
        assert_eq!(router.take_requests(), [PROPS, "GET /v1/models"]);

        let offline = Fixture::serve(vec![(PROPS, HANG_UP.into()), ("GET /v1/models", listing)]);
        let offline = offline.await;
        assert_eq!(offline.context_window("llama-cpp", "m").await, None);
        assert_eq!(offline.take_requests(), [PROPS]);
    }

    #[tokio::test]
    async fn the_show_answer_also_says_whether_the_model_takes_images() {
        let show = |capabilities| json!({"capabilities": capabilities}).to_string();
        for (body, vision) in [
            (show(json!(["completion", "tools", "vision"])), Some(true)),
            (show(json!(["completion", "tools"])), Some(false)),
            (show(json!("vision")), None),
            ("{}".to_owned(), None),
        ] {
            let ps = json!({"models": [{"name": "m", "context_length": 32_768}]}).to_string();
            let server = Fixture::serve(vec![("POST /api/show", body), ("GET /api/ps", ps)]).await;
            for provider in ["ollama", "mesh"] {
                let expected = ListedModel {
                    context_window: Some(32_768),
                    images: vision,
                    ..Default::default()
                };
                let asked = server.serving("/v1", provider, "m", WindowLookup::Ask);
                assert_eq!(asked.await, expected);
                // Same requests as before the image question was added.
                assert_eq!(server.take_requests(), ["POST /api/show", "GET /api/ps"]);
                // With the window configured, one request is enough.
                let known = server.serving("/v1", provider, "m", WindowLookup::Known);
                assert_eq!(known.await.images, vision);
                assert_eq!(server.take_requests(), ["POST /api/show"]);
            }
        }
        let silent = Fixture::serve(vec![("POST /api/show", HANG_UP.into())]).await;
        assert_eq!(
            silent
                .serving("/v1", "ollama", "m", WindowLookup::Load)
                .await,
            ListedModel::default()
        );
        let broken = Fixture::serve(vec![("GET /props?model=m&autoload=false", "<html>".into())]);
        assert_eq!(
            broken
                .await
                .serving("/v1", "llama-cpp", "m", WindowLookup::Load)
                .await,
            ListedModel::default()
        );
    }

    #[test]
    fn llama_cpp_vision_needs_a_true_flag() {
        for (props, vision) in [
            (
                json!({"modalities": {"vision": true, "audio": false}}),
                true,
            ),
            (json!({"modalities": {"vision": false}}), false),
            (json!({"modalities": {"vision": "true"}}), false),
            (
                json!({"default_generation_settings": {"n_ctx": 8192}}),
                false,
            ),
        ] {
            assert_eq!(llama_cpp_vision(&props), vision, "{props}");
        }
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
