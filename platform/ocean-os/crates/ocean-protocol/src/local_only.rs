//! The promise that a chat stays on its owner's own computers, kept at the one exit
//! of every model request.

use crate::{Error, Model, Result, StreamOptions};

/// Refuse a request that has to stay on the owner's computers and would leave them.
/// The address is the one that the provider will use. A login hub gives every request
/// to another machine, so it is refused whatever it names.
pub(crate) fn check(model: &Model, options: &StreamOptions) -> Result<()> {
    let base_url = options.base_url.as_deref().unwrap_or(&model.base_url);
    let stays = model.api != "ocean-hub"
        && ocean_providers::stays_local(&model.provider, &model.id, base_url);
    if options.local_only && !stays {
        return Err(Error::LeavesOwnComputers {
            provider: model.provider.clone(),
            model: model.id.clone(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::{io::AsyncReadExt, net::TcpListener, time::timeout};

    use super::*;
    use crate::{stream_simple, Context, Message};

    /// Whether a request of this provider reaches a server on this computer that
    /// `base_url` names, and how it ended without one.
    async fn reaches(api: &str, provider: &str, id: &str, local_only: bool) -> Result<bool> {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
        let mut model =
            Model::openai_compat(provider, id, "https://api.example.com/v1", 32_768, 1_024);
        model.api = api.into();
        let context = Context {
            messages: vec![Message::user_text("secret words")],
            ..Default::default()
        };
        let options = StreamOptions {
            local_only,
            api_key: Some("fixture-key".into()),
            // The address in force, and not the one that the model has.
            base_url: Some(base_url),
            ..Default::default()
        };
        let arrived = async {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            while !String::from_utf8_lossy(&request).contains("secret words") {
                assert!(socket.read_buf(&mut request).await.unwrap() > 0);
            }
        };
        tokio::select! {
            sent = stream_simple(&model, &context, &options) => sent.map(|_| false),
            arrived = timeout(Duration::from_secs(20), arrived) => Ok(arrived.is_ok()),
        }
    }

    #[tokio::test]
    async fn the_one_exit_refuses_what_would_leave() {
        for (api, provider, id) in [
            ("anthropic-messages", "anthropic", "claude-opus-5-5"),
            ("openai-completions", "glm", "glm-5.4"),
            ("codex-responses", "openai-codex", "gpt-6-astra"),
            ("google-generative-ai", "google", "gemini-3-pro"),
            ("native-cli", "claude-code", "claude-opus-5-5"),
            ("openai-completions", "ollama", "gpt-oss:120b-cloud"),
            // The hub is another machine, and reads what it passes on.
            ("ocean-hub", "ollama", "qwen4:35b"),
        ] {
            let refused = reaches(api, provider, id, true).await;
            let error = refused.expect_err(provider);
            assert!(
                matches!(error, Error::LeavesOwnComputers { .. }),
                "{provider}: {error}"
            );
            // No other route is tried for it.
            assert!(!error.is_retryable_availability());
        }
        for local_only in [true, false] {
            let api = "openai-completions";
            assert!(reaches(api, "ollama", "qwen4:35b", local_only)
                .await
                .unwrap());
        }
        let hosted = reaches("openai-completions", "glm", "glm-5.4", false).await;
        assert!(hosted.unwrap(), "only the mark refuses");
    }
}
