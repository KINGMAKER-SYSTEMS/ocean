//! Ask a route's own server about its model: a local server what it serves, and a
//! provider what it lists about a model that Ocean's table lacks.

use std::{
    collections::BTreeMap,
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

use ocean_providers::{is_local_route, named_model_facts, ListedModel};
use reqwest::RequestBuilder;
use serde_json::Value;

use crate::{
    local_context::{backend_serving, json_body, metadata_client, server_url, with_key},
    providers::anthropic::ANTHROPIC_VERSION,
    AuthMethod, Model,
};

/// The longest that a turn waits for a provider's list.
const LIST_TIMEOUT: Duration = Duration::from_secs(3);
/// A gateway's list of 500 models is about 1 MiB.
const MAX_LIST_BYTES: usize = 8 * 1024 * 1024;
const LISTED_FOR: Duration = Duration::from_secs(60 * 60);
const RETRY_AFTER: Duration = Duration::from_secs(60);

/// What the model's own server says about it, for [`Model::apply`]. With
/// `window_known` a local server is asked for no more than pictures. A server
/// that does not answer says nothing.
pub async fn listed_model(
    model: &Model,
    api_key: Option<&str>,
    auth: AuthMethod,
    window_known: bool,
) -> ListedModel {
    if is_local_route(&model.provider, &model.base_url) {
        return backend_serving(model, api_key, window_known).await;
    }
    provider_listing(model, api_key, auth)
        .await
        .unwrap_or_default()
}

/// When to ask again about a model, by its server and id, and what that server
/// last said.
type Answers = BTreeMap<(String, String), (Instant, Option<ListedModel>)>;

async fn provider_listing(
    model: &Model,
    api_key: Option<&str>,
    auth: AuthMethod,
) -> Option<ListedModel> {
    static ANSWERS: Mutex<Answers> = Mutex::new(BTreeMap::new());
    let answers = || ANSWERS.lock().unwrap_or_else(PoisonError::into_inner);

    if named_model_facts(&model.provider, &model.id).is_some() {
        return None;
    }
    let request = list_request(model, api_key, auth)?;
    let key = (model.base_url.clone(), model.id.clone());
    let known = answers().get(&key).copied();
    if let Some((_, listed)) = known.filter(|(ask_again, _)| Instant::now() < *ask_again) {
        return listed;
    }
    let answer = async {
        let response = request.timeout(LIST_TIMEOUT).send().await.ok()?;
        let answer = json_body(response, MAX_LIST_BYTES).await?;
        entry_of(&answer, &model.id).map(ListedModel::read)
    }
    .await;
    let (wait, listed) = to_remember(answer, known.and_then(|(_, listed)| listed));
    answers().insert(key, (Instant::now() + wait, listed));
    listed
}

/// How long to go by an answer, and what it is. A list that fails now and then
/// must not shrink the window of a long chat, so the `last` answer outlives it.
fn to_remember(
    answer: Option<ListedModel>,
    last: Option<ListedModel>,
) -> (Duration, Option<ListedModel>) {
    match answer {
        Some(listed) => (LISTED_FOR, Some(listed)),
        None => (RETRY_AFTER, last),
    }
}

/// The request for what the provider lists about the model, on the host and with
/// the credential of the route itself. `None` for a provider that has nothing to
/// ask: a Claude Code login and a login hub only call models, xAI's models all
/// have a row, and OpenAI and MiniMax list no more than ids.
fn list_request(model: &Model, api_key: Option<&str>, auth: AuthMethod) -> Option<RequestBuilder> {
    if model.api == "ocean-hub" {
        return None;
    }
    let get = |path: &[&str]| {
        let mut url = server_url(&model.base_url)?;
        url.path_segments_mut().ok()?.pop_if_empty().extend(path);
        Some(metadata_client()?.get(url))
    };
    match model.provider.as_str() {
        "anthropic" if auth == AuthMethod::ApiKey => {
            let request = get(&["v1", "models", &model.id])?.header("x-api-key", api_key?);
            Some(request.header("anthropic-version", ANTHROPIC_VERSION))
        }
        "google" => Some(get(&["v1beta", "models", &model.id])?.header("x-goog-api-key", api_key?)),
        "deepseek" | "kimi" | "openai-compatible" => Some(with_key(get(&["models"])?, api_key)),
        _ => None,
    }
}

/// The model `id` in an answer, which is a list or, from the Claude and the
/// Gemini API, that one model.
fn entry_of<'a>(answer: &'a Value, id: &str) -> Option<&'a Value> {
    match answer["data"].as_array() {
        Some(entries) => entries.iter().find(|entry| entry["id"] == id),
        None => (answer["id"].is_string() || answer["name"].is_string()).then_some(answer),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_context::tests::Fixture;
    use serde_json::json;
    use AuthMethod::{ApiKey, Bearer};

    fn asked(model: &Model, api_key: Option<&str>, auth: AuthMethod) -> Option<(String, String)> {
        let request = list_request(model, api_key, auth)?.build().unwrap();
        let credentials = request.headers().iter().filter(|(name, _)| {
            ["authorization", "x-api-key", "x-goog-api-key"].contains(&name.as_str())
        });
        let credentials =
            credentials.map(|(name, value)| format!("{name}: {}", value.to_str().unwrap()));
        Some((
            request.url().to_string(),
            credentials.collect::<Vec<_>>().join(", "),
        ))
    }

    #[test]
    fn a_provider_is_asked_on_the_address_and_with_the_key_of_the_route() {
        let model = |provider, id, base_url| Model::openai_compat(provider, id, base_url, 1, 1);
        for (model, url, credential) in [
            (
                Model::claude("claude-next", 1, 1),
                "https://api.anthropic.com/v1/models/claude-next",
                "x-api-key: secret",
            ),
            (
                Model::gemini("gemini-next", 1, 1),
                "https://generativelanguage.googleapis.com/v1beta/models/gemini-next",
                "x-goog-api-key: secret",
            ),
            (
                model("deepseek", "deepseek-next", "https://api.deepseek.com/v1/"),
                "https://api.deepseek.com/v1/models",
                "authorization: Bearer secret",
            ),
            (
                model("kimi", "kimi-next", "https://api.moonshot.ai/v1"),
                "https://api.moonshot.ai/v1/models",
                "authorization: Bearer secret",
            ),
            (
                model(
                    "openai-compatible",
                    "vendor/next",
                    "https://gateway.example/api/v1",
                ),
                "https://gateway.example/api/v1/models",
                "authorization: Bearer secret",
            ),
        ] {
            let expected = Some((url.to_owned(), credential.to_owned()));
            assert_eq!(asked(&model, Some("secret"), ApiKey), expected);
        }
    }

    #[test]
    fn nothing_is_asked_where_there_is_no_list_or_no_right_to_it() {
        let claude = Model::claude("claude-next", 1, 1);
        assert_eq!(asked(&claude, Some("login"), Bearer), None);
        assert_eq!(asked(&claude, None, ApiKey), None);
        for provider in ["openai", "minimax", "glm", "xai", "grok"] {
            let model = Model::openai_compat(provider, "next", "https://api.example/v1", 1, 1);
            assert_eq!(asked(&model, Some("secret"), ApiKey), None, "{provider}");
        }
        // The hub's address belongs to another daemon, and the key is the operator's.
        let hub = Model {
            api: "ocean-hub".into(),
            ..Model::openai_compat("deepseek", "deepseek-next", "https://hub.example", 1, 1)
        };
        assert_eq!(asked(&hub, Some("secret"), ApiKey), None);
        // An address that holds a password is not one to repeat.
        let odd = Model::openai_compat("kimi", "kimi-next", "https://u:p@api.example/v1", 1, 1);
        assert_eq!(asked(&odd, Some("secret"), ApiKey), None);
    }

    async fn deepseek_at(server: &Fixture, id: &str) -> ListedModel {
        let base_url = format!("http://{}/v1", server.address);
        let model = Model::openai_compat("deepseek", id, base_url, 1, 1);
        listed_model(&model, Some("secret"), ApiKey, false).await
    }

    fn window(tokens: u32) -> ListedModel {
        ListedModel {
            context_window: Some(tokens),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn a_model_without_a_row_is_looked_up_once() {
        let list = json!({"data": [
            {"id": "looked-up-too", "context_window": 1},
            {"id": "looked-up", "context_window": 300_000}
        ]});
        let server = Fixture::serve(vec![("GET /v1/models", list.to_string())]).await;
        for _ in 0..3 {
            assert_eq!(deepseek_at(&server, "looked-up").await, window(300_000));
        }
        assert_eq!(server.take_requests(), ["GET /v1/models"]);
        assert_eq!(server.take_credentials(), ["authorization: bearer secret"]);
        // The table answers for these.
        for id in ["deepseek-flash", "deepseek-flash-2026-12-01"] {
            assert_eq!(deepseek_at(&server, id).await, ListedModel::default());
        }
        assert!(server.take_requests().is_empty());
    }

    /// Any request to a provider that fails, or a list without the model, leaves
    /// the turn with what Ocean assumes, and is not tried again on every turn.
    #[tokio::test]
    async fn a_failed_lookup_says_nothing() {
        let elsewhere = Fixture::serve(vec![(
            "GET /v1/models",
            json!({"data": [{"id": "moved", "context_window": 300_000}]}).to_string(),
        )])
        .await;
        for (id, list) in [
            ("unlisted", json!({"data": [{"id": "other"}]}).to_string()),
            ("garbled", "{\"data\":".into()),
            ("too-long", " ".repeat(MAX_LIST_BYTES + 1)),
            // A redirect would hand the key to another server.
            ("moved", format!("http://{}/v1/models", elsewhere.address)),
        ] {
            let server = Fixture::serve(vec![("GET /v1/models", list)]).await;
            for _ in 0..2 {
                assert_eq!(
                    deepseek_at(&server, id).await,
                    ListedModel::default(),
                    "{id}"
                );
            }
            assert_eq!(server.take_requests(), ["GET /v1/models"], "{id}");
        }
        assert!(elsewhere.take_requests().is_empty());
    }

    #[test]
    fn an_answer_outlives_a_failed_refresh() {
        let listed = Some(window(300_000));
        assert_eq!(to_remember(listed, None), (LISTED_FOR, listed));
        assert_eq!(to_remember(None, listed), (RETRY_AFTER, listed));
        assert_eq!(to_remember(None, None), (RETRY_AFTER, None));
    }

    #[test]
    fn the_claude_and_the_gemini_api_answer_with_one_model() {
        for answer in [
            json!({"id": "claude-next"}),
            json!({"name": "models/gemini-next"}),
        ] {
            assert_eq!(entry_of(&answer, "any"), Some(&answer));
        }
        assert_eq!(entry_of(&json!({"error": {"message": "no"}}), "any"), None);
    }

    /// A server that asks for the route's key gets it with every question, as it
    /// does from discovery. Without it the picker knew a window that the session
    /// did not.
    #[tokio::test]
    async fn a_local_server_is_asked_with_the_key_of_the_route() {
        let list = json!({"data": [{"id": "m", "max_model_len": 65_536}]});
        let server = Fixture::serve(vec![("GET /v1/models", list.to_string())]).await;
        let base_url = format!("http://{}/v1", server.address);
        let model = Model::openai_compat("openai-compatible", "m", base_url, 1, 1);
        for (key, credential) in [(Some("secret"), "authorization: bearer secret"), (None, "")] {
            assert_eq!(
                listed_model(&model, key, ApiKey, false).await,
                window(65_536)
            );
            assert_eq!(server.take_credentials(), [credential; 3]);
        }
    }
}
