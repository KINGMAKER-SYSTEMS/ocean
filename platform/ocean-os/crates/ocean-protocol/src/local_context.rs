//! Read the serving context for a native local route without starting a model.

use crate::Model;
use reqwest::{Client, RequestBuilder, Url};
use serde_json::Value;
use std::{sync::OnceLock, time::Duration};

const PROBE_TIMEOUT: Duration = Duration::from_millis(750);
const MAX_METADATA_BYTES: usize = 1024 * 1024;

/// Return the serving context for the selected route when the backend reports
/// one. Training context metadata alone does not describe the loaded runner.
pub async fn backend_context_window(model: &Model) -> Option<u32> {
    if !matches!(model.provider.as_str(), "ollama" | "llama-cpp") {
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
    let path = root.path().trim_end_matches('/').strip_suffix("/v1")?;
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
        let props = metadata(
            client
                .get(root.join("props").ok()?)
                .query(&[("model", model.id.as_str()), ("autoload", "false")]),
        )
        .await?;
        return token_count(&props["default_generation_settings"]["n_ctx"]);
    }

    if let Some(ps) = metadata(client.get(root.join("api/ps").ok()?)).await {
        if let Some(window) = loaded_ollama_context(&ps, &model.id) {
            return Some(window);
        }
    }
    let info = metadata(
        client
            .post(root.join("api/show").ok()?)
            .json(&serde_json::json!({ "model": model.id })),
    )
    .await?;
    info["parameters"].as_str()?.lines().find_map(|line| {
        let (key, value) = line.trim().split_once(char::is_whitespace)?;
        (key == "num_ctx")
            .then(|| value.trim().parse::<u32>().ok().filter(|n| *n > 0))
            .flatten()
    })
}

async fn metadata(request: RequestBuilder) -> Option<Value> {
    let mut response = request.send().await.ok()?.error_for_status().ok()?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if chunk.len() > MAX_METADATA_BYTES - bytes.len() {
            return None;
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).ok()
}

fn token_count(value: &Value) -> Option<u32> {
    u32::try_from(value.as_u64()?).ok().filter(|n| *n > 0)
}

fn loaded_ollama_context(ps: &Value, wire_id: &str) -> Option<u32> {
    let last_segment = wire_id.rsplit('/').next()?;
    let implicit_tag = (!last_segment.contains(':')).then(|| format!("{wire_id}:latest"));
    ps["models"].as_array()?.iter().find_map(|entry| {
        let name_matches = ["name", "model"].iter().any(|key| {
            entry[*key]
                .as_str()
                .is_some_and(|name| name == wire_id || Some(name) == implicit_tag.as_deref())
        });
        name_matches
            .then(|| token_count(&entry["context_length"]))
            .flatten()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn llama_cpp_reads_the_selected_slot_without_autoload() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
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
            assert!(request
                .starts_with("GET /proxy/props?model=owner%2Fmodel%3Atag&autoload=false HTTP/1.1"));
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
            format!("http://{address}/proxy/v1/"),
            16_384,
            2_048,
        );
        assert_eq!(backend_context_window(&model).await, Some(32_768));
        server.await.unwrap();
    }

    #[test]
    fn loaded_context_matches_only_the_selected_ollama_route() {
        let ps = json!({
            "models": [
                {"name": "qwen:other", "context_length": 8192},
                {"model": "owner/qwen:latest", "context_length": 262144},
                {"name": "bad:latest", "context_length": 4294967296_u64}
            ]
        });
        assert_eq!(loaded_ollama_context(&ps, "owner/qwen"), Some(262_144));
        assert_eq!(
            loaded_ollama_context(&ps, "owner/qwen:latest"),
            Some(262_144)
        );
        assert_eq!(loaded_ollama_context(&ps, "qwen"), None);
        assert_eq!(loaded_ollama_context(&ps, "bad"), None);
    }
}
