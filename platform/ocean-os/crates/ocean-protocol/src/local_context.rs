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
    // A mesh peer is read like Ollama, the server the mesh routes to today;
    // any other server answers `api/show` with an error and keeps the default.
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
        if let Some(window) = configured_ollama_context(&info) {
            return Some(window);
        }
    }
    let ps = metadata(client.get(root.join("api/ps").ok()?)).await?;
    loaded_ollama_context(&ps, &model.id)
}

pub fn llama_cpp_props(client: &Client, url: Url, model: &str) -> RequestBuilder {
    client
        .get(url)
        .query(&[("model", model), ("autoload", "false")])
}

pub fn llama_cpp_context(props: &Value) -> Option<u32> {
    token_count(&props["default_generation_settings"]["n_ctx"])
}

pub fn configured_ollama_context(info: &Value) -> Option<u32> {
    if let Some(window) = token_count(&info["serving_context_length"]) {
        return Some(window);
    }
    let model_info = &info["model_info"];
    let native = model_info["general.architecture"]
        .as_str()
        .and_then(|architecture| model_info.get(format!("{architecture}.context_length")))
        .and_then(token_count);

    let window = info["parameters"].as_str().and_then(|parameters| {
        parameters.lines().find_map(|line| {
            let (key, value) = line.trim().split_once(char::is_whitespace)?;
            if key != "num_ctx" {
                return None;
            }
            // Older Ollama servers can format this JSON number in scientific notation.
            let number = value.trim().parse::<f64>().ok()?;
            (number >= 1.0 && number <= f64::from(u32::MAX) && number.fract() == 0.0)
                .then_some(number as u32)
        })
    });
    match window {
        // Older Ollama versions expose the raw model parameter without
        // clamping to the model's native limit.
        Some(window) => Some(window.min(native.unwrap_or(window))),
        // Training-length metadata alone does not describe the runner that
        // would serve a turn; stay unknown so the caller probes `/api/ps`
        // and falls back conservatively.
        None => None,
    }
}

/// Ollama reports the quantization a model really serves as
/// `general.quantization_level` (recent builds; oMLX serves `oQ4e-MTP`,
/// GGUF builds `Q4_K_M`). Older versions report nothing here. The value
/// is reported as the endpoint spelled it, except that a decoding
/// qualifier like oMLX's `-MTP` (multi-token prediction) is dropped: it
/// says how tokens are decoded, not how the weights are quantized.
pub fn served_ollama_quantization(info: &Value) -> Option<String> {
    // oMLX-style relays report the level beside the model's other metadata;
    // stock Ollama serves it as `details.quantization_level`.
    let level = info["model_info"]["general.quantization_level"]
        .as_str()
        .or_else(|| info["details"]["quantization_level"].as_str())?;
    let level = level.trim();
    if level.is_empty() {
        return None;
    }
    // oMLX appends `-MTP`; a GGUF quant never carries a hyphen. Any other
    // hyphenated report is kept whole rather than half-parsed.
    let level = match level.split_once('-') {
        Some((quant, "MTP")) if !quant.is_empty() => quant,
        Some(("", _)) => return None,
        _ => level,
    };
    let normalized: String = level
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    (normalized.chars().any(|c| c.is_ascii_alphanumeric())).then_some(normalized)
}

pub async fn metadata(request: RequestBuilder) -> Option<Value> {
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

fn canonical_ollama_name(wire_id: &str) -> String {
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
        assert_eq!(backend_context_window(&model).await, Some(32_768));
        server.await.unwrap();
    }

    #[test]
    fn served_quantization_reads_the_reported_level_and_drops_decoding_qualifiers() {
        let quant =
            |model_info: Value| served_ollama_quantization(&json!({ "model_info": model_info }));
        // The endpoint's own spelling stands: oMLX keeps its lower-case o.
        assert_eq!(
            quant(json!({"general.quantization_level": "oQ4e"})),
            Some("oQ4e".into())
        );
        // A trailing decoding qualifier is not part of the quant.
        assert_eq!(
            quant(json!({"general.quantization_level": "oQ4e-MTP"})),
            Some("oQ4e".into())
        );
        // Only the exact oMLX suffix counts as a qualifier; anything else
        // is kept as spelled (separators become `_`).
        assert_eq!(
            quant(json!({"general.quantization_level": "oQ4e_mtp"})),
            Some("oQ4e_mtp".into())
        );
        assert_eq!(
            quant(json!({"general.quantization_level": "Q4_K_M"})),
            Some("Q4_K_M".into())
        );
        assert_eq!(
            quant(json!({"general.quantization_level": "Q8_0"})),
            Some("Q8_0".into())
        );
        // No report, or an empty one, is no quant.
        assert_eq!(quant(json!({"general.architecture": "qwen4moe"})), None);
        assert_eq!(quant(json!({"general.quantization_level": ""})), None);
        // A qualifier-only report degrades to nothing rather than lying.
        assert_eq!(quant(json!({"general.quantization_level": "-MTP"})), None);
        // Stock Ollama reports the level in `details`, not `model_info`.
        assert_eq!(
            served_ollama_quantization(&json!({
                "details": {"quantization_level": "Q8_0"}
            })),
            Some("Q8_0".into())
        );
        assert_eq!(
            served_ollama_quantization(&json!({
                "details": {"quantization_level": "oQ4e-MTP"}
            })),
            Some("oQ4e".into())
        );
        // Metadata without any quantization report stays None.
        assert_eq!(
            served_ollama_quantization(&json!({
                "model_info": {"general.architecture": "qwen4moe"}
            })),
            None
        );
    }

    #[test]
    fn serving_context_takes_priority_and_legacy_overrides_respect_the_model_limit() {
        let mut info = json!({
            "serving_context_length": 32768,
            "parameters": "temperature 0.7\nnum_ctx 1048576",
            "model_info": {"general.architecture": "qwen", "qwen.context_length": 262144}
        });
        assert_eq!(configured_ollama_context(&info), Some(32_768));
        info.as_object_mut()
            .unwrap()
            .remove("serving_context_length");
        assert_eq!(configured_ollama_context(&info), Some(262_144));
        info["parameters"] = json!("num_ctx 1.048576e+06");
        assert_eq!(configured_ollama_context(&info), Some(262_144));
        info["parameters"] = json!("num_ctx 32768.5");
        // An unparseable override is no override; training metadata alone
        // never budgets a turn.
        assert_eq!(configured_ollama_context(&info), None);
        info.as_object_mut().unwrap().remove("parameters");
        assert_eq!(configured_ollama_context(&info), None);
        info["model_info"] = json!({"general.architecture": "qwen"});
        assert_eq!(configured_ollama_context(&info), None);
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
