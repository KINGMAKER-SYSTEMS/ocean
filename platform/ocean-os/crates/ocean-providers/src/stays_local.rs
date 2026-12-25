//! Which requests stay on the owner's own computers.

use crate::{is_local_route, own_network_url, ModelSelection};

/// Whether a request for `model` on this route is read by the owner's own computers
/// only. Stricter than [`is_local_route`], which also counts a local engine behind a
/// public address: a chat that is kept here must not go to one.
pub fn stays_local(provider: &str, model: &str, base_url: &str) -> bool {
    is_local_route(provider, base_url) && own_network_url(base_url) && !runs_in_ollamas_cloud(model)
}

/// [`stays_local`] for a selection.
pub fn selection_stays_local(selection: &ModelSelection) -> bool {
    stays_local(
        selection.provider.as_str(),
        &selection.model,
        &selection.base_url,
    )
}

/// Whether the tag says that an Ollama server passes the requests on to Ollama's own
/// servers, as in `gpt-oss:120b-cloud` or `glm-5.4:cloud`.
fn runs_in_ollamas_cloud(model: &str) -> bool {
    let model = model.split_once('@').map_or(model, |(model, _)| model);
    model
        .rsplit_once(':')
        .is_some_and(|(_, tag)| tag == "cloud" || tag.ends_with("-cloud"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_model_on_the_owners_computers_stays_local() {
        for (provider, model, base_url) in [
            ("ollama", "qwen4:35b", "http://127.0.0.1:11434/v1"),
            ("llama-cpp", "qwen4", "http://localhost:8080/v1"),
            (
                "mesh",
                "qwen4:35b",
                "http://studio.tail1234.ts.net:11434/v1",
            ),
            ("openai-compatible", "cloud", "http://192.168.1.4:8000/v1"),
        ] {
            assert!(stays_local(provider, model, base_url), "{provider} {model}");
        }
        for (provider, model, base_url) in [
            ("ollama", "gpt-oss:120b-cloud", "http://127.0.0.1:11434/v1"),
            ("ollama", "glm-5.4:cloud", "http://127.0.0.1:11434/v1"),
            ("mesh", "glm-5.4:cloud@studio", "http://studio:11434/v1"),
            ("ollama", "qwen4:35b", "https://ollama.com/v1"),
            ("openai-compatible", "qwen4", "https://api.example.com/v1"),
            // The provider says who reads it, also behind a relay on this computer.
            ("glm", "glm-5.4", "http://127.0.0.1:4795/v1"),
            ("claude-code", "claude-opus-5-5", ""),
            ("ollama", "qwen4:35b", "not an address"),
        ] {
            assert!(
                !stays_local(provider, model, base_url),
                "{provider} {model}"
            );
        }
    }
}
