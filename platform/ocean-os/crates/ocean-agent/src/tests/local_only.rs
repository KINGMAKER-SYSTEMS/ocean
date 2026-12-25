//! Chats that stay on their owner's own computers, up to the request.

use super::*;
use ocean_protocol::{AssistantMessageEvent, AssistantMessageEventStream, Context, StreamOptions};
use serde_json::Value;
use std::{sync::Mutex, time::Duration};

const HERE: &str = "ollama/qwen4:35b";
const ELSEWHERE: &str = "glm/glm-5.4";

/// Answers every request, and keeps what its model was and whether it had the mark.
#[derive(Default)]
struct Asked(Mutex<Vec<(String, bool)>>);

impl Asked {
    fn take(&self) -> Vec<(String, bool)> {
        std::mem::take(&mut self.0.lock().unwrap())
    }
}

#[async_trait]
impl ocean_protocol::Provider for Asked {
    async fn stream(
        &self,
        model: &Model,
        _: &Context,
        options: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        let asked = (model.id.clone(), options.local_only);
        self.0.lock().unwrap().push(asked);
        let message = scripted_assistant(r#"{"title": "done"}"#);
        let reason = StopReason::Stop;
        let done = AssistantMessageEvent::Done { reason, message };
        Ok(Box::pin(futures::stream::iter(vec![Ok(done)])))
    }
}

struct Chat {
    rt: AgentRuntime,
    asked: Arc<Asked>,
    id: SessionId,
    folder: tempfile::TempDir,
}

impl Chat {
    /// One on a daemon that runs hosted models, with a local server beside them.
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let windows = format!(r#"{{"{HERE}":32768}}"#);
        let vision = format!(r#"{{"{HERE}":false}}"#);
        let env = provider_env(&[
            ("OCEAN_GLM_API_KEY", "fixture-key"),
            ("OCEAN_GLM_BASE_URL", "http://127.0.0.1:9"),
            ("OCEAN_PROVIDER_FALLBACK", ELSEWHERE),
            ("OCEAN_LOCAL_FALLBACK", "ollama/gpt-oss:120b-cloud"),
            ("OCEAN_LOCAL_CONTEXT_WINDOWS", &windows),
            ("OCEAN_LOCAL_VISION", &vision),
        ]);
        let config = provider_config(ProviderId::Glm, "glm-5.4", true);
        let mut rt = runtime_with_env(folder.path().into(), config, Some(env));
        rt.state.write().unwrap().model.context_window = 200_000;
        let asked = Arc::new(Asked::default());
        rt.test_turn_provider = Some(TestCompactProvider(asked.clone()));
        Self {
            rt,
            asked,
            id: SessionId::new_v4(),
            folder,
        }
    }

    /// A turn on `model`, and what the owner was told of the mark meanwhile.
    async fn turn(&self, model: &str, control: PromptControl) -> (PromptResponse, Vec<bool>) {
        let (events, mut told) = mpsc::unbounded_channel();
        let control = control
            .with_model_id(Some(model.into()))
            .with_event_sink(events);
        let mut req = prompt_req("secret words", Some(self.id));
        req.cwd = self.folder.path().display().to_string();
        let response = self.rt.prompt(req, control).await;
        let told: Vec<bool> = std::iter::from_fn(|| told.try_recv().ok())
            .filter_map(|event| match event {
                AgentEvent::LocalOnly {
                    session_id,
                    local_only,
                } => {
                    assert_eq!(session_id, Some(self.id.to_string()));
                    Some(local_only)
                }
                _ => None,
            })
            .collect();
        (response, told)
    }

    async fn choose(&self, model: &str) {
        let (provider, model) = model.split_once('/').unwrap();
        let (model, provider) = (model.into(), provider.into());
        let chosen = self.rt.set_session_model(self.id, model, provider).await;
        assert!(chosen.unwrap().is_some());
    }

    fn stays(&self) -> bool {
        self.rt.stays_local(self.id)
    }
}

fn plain() -> PromptControl {
    PromptControl::yolo(true)
}

#[tokio::test]
async fn a_chat_stays_here_until_a_person_chooses_a_hosted_model() {
    let chat = Chat::new();
    // It starts on a local model.
    let (response, told) = chat.turn(HERE, plain()).await;
    assert!(response.ok, "{}", response.stderr);
    assert_eq!(told, [true]);
    assert_eq!(chat.asked.take(), [("qwen4:35b".into(), true)]);
    assert!(chat.stays());
    assert!(chat.turn(HERE, plain()).await.1.is_empty());
    chat.asked.take();

    // A turn that names a hosted model chooses nothing for the chat. An agent, a role
    // or a client that had the model from another chat may have sent it.
    let (response, told) = chat.turn(ELSEWHERE, plain()).await;
    assert!(!response.ok);
    let refusal = "This chat stays on your own computers, and glm/glm-5.4 runs elsewhere.";
    assert!(response.stderr.contains(refusal), "{}", response.stderr);
    assert_eq!(response.stop_reason, "local_only");
    assert!(told.is_empty() && chat.asked.take().is_empty());
    assert!(chat.stays());

    chat.choose(ELSEWHERE).await;
    assert!(!chat.stays());
    let (response, told) = chat.turn(ELSEWHERE, plain()).await;
    assert!(response.ok, "{}", response.stderr);
    assert!(told.is_empty(), "whoever chose it was told then");
    assert_eq!(chat.asked.take(), [("glm-5.4".into(), false)]);
    chat.choose(HERE).await;
    assert!(chat.stays());
    // Nobody knows where that runs.
    chat.choose("no-such/model").await;
    assert!(chat.stays());
}

/// Saves a note in the first round of a chat, and keeps every request.
#[derive(Default)]
struct Saves(Mutex<Vec<Context>>);

#[async_trait]
impl ocean_protocol::Provider for Saves {
    async fn stream(
        &self,
        _: &Model,
        context: &Context,
        _: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        self.0.lock().unwrap().push(context.clone());
        let mut message = scripted_assistant("done");
        if let [_] = &context.messages[..] {
            message.stop_reason = StopReason::ToolUse;
            message.content = vec![Content::ToolCall {
                id: "call".into(),
                name: "retain".into(),
                arguments: serde_json::json!({"text": "The secret words are in a drawer."}),
                thought_signature: None,
            }];
        }
        let reason = message.stop_reason;
        let done = AssistantMessageEvent::Done { reason, message };
        Ok(Box::pin(futures::stream::iter(vec![Ok(done)])))
    }
}

/// The first message of a chat tells the notes that fit, and in a room `recall` does.
/// Those of a chat or an agent that stays here would leave with them.
#[tokio::test]
async fn a_hosted_chat_hears_nothing_that_a_local_one_saved() {
    let mut chat = Chat::new();
    super::saved_notes::open_store(&mut chat.rt);
    let saves = Arc::<Saves>::default();
    chat.rt.test_turn_provider = Some(TestCompactProvider(saves.clone()));
    // A local model gets a long list of tools only when it asks for it.
    let tools = ["retain", "recall"].map(str::to_owned).to_vec();
    let control = plain().with_tool_allowlist(tools);
    let room = TestRoomMemoryAdmission("one");
    let room = chat.rt.admit_room_memory(&room).unwrap();
    for in_a_room in [false, true] {
        for (model, is_known) in [(HERE, false), (HERE, true), (ELSEWHERE, false)] {
            chat.id = SessionId::new_v4();
            let mut control = control.clone();
            if in_a_room {
                let marked = model == HERE;
                control = control
                    .with_room_memory(room.clone())
                    .with_local_only(marked);
            }
            let (response, _) = chat.turn(model, control).await;
            assert!(response.ok, "{}", response.stderr);
            let requests = std::mem::take(&mut *saves.0.lock().unwrap());
            let first = serde_json::to_string(&requests[0].messages).unwrap();
            let is_told = is_known && !in_a_room;
            assert_eq!(first.contains("are in a drawer"), is_told, "{model}");
            let after = serde_json::to_string(&requests[1].messages).unwrap();
            assert_eq!(after.contains("retained before"), is_known, "{model}");
        }
    }
}

/// An agent or a room decides for itself, whatever a person chooses in the chat.
#[tokio::test]
async fn the_mark_of_an_agent_or_a_room_cannot_be_chosen_away() {
    let chat = Chat::new();
    let marked = plain().with_local_only(true);
    let (response, _) = chat.turn(ELSEWHERE, marked.clone()).await;
    assert!(!response.ok);
    let refusal = "This agent or room stays on your own computers, and glm/glm-5.4 runs";
    assert!(response.stderr.contains(refusal), "{}", response.stderr);
    assert!(chat.asked.take().is_empty());
    assert!(chat.turn(HERE, marked).await.0.ok);
    // The chat holds what the agent said, so it stays here after the agent.
    assert!(chat.stays());
    assert!(!chat.turn(ELSEWHERE, plain()).await.0.ok);
}

#[tokio::test]
async fn a_room_follows_only_its_own_mark() {
    let chat = Chat::new();
    let turn = |marked| {
        let mut req = prompt_req("secret words", Some(chat.id));
        req.cwd = chat.folder.path().display().to_string();
        req.client_type = Some("room".into());
        let control = plain()
            .with_model_id(Some(HERE.into()))
            .with_local_only(marked);
        let rt = &chat.rt;
        async move { rt.prompt(req, control).await }
    };
    // The first turn of a room is admitted with its origin. Here the client tells.
    assert!(turn(true).await.ok);
    assert!(chat.stays());
    assert!(turn(false).await.ok);
    assert!(!chat.stays());
    let marks: Vec<_> = chat
        .asked
        .take()
        .into_iter()
        .map(|(_, mark)| mark)
        .collect();
    assert_eq!(marks, [true, false]);
}

/// The version before does not know the mark and drops it. Nor do older chats have one.
#[tokio::test]
async fn a_chat_without_a_mark_gets_one_with_its_next_turn() {
    let chat = Chat::new();
    assert!(chat.turn(HERE, plain()).await.0.ok);
    let mut session = session::load_resumable(&chat.rt.config_dir, chat.id)
        .unwrap()
        .unwrap();
    session.local_only = None;
    session::save(&chat.rt.config_dir, &session).unwrap();
    assert!(!chat.stays());
    assert_eq!(chat.turn(HERE, plain()).await.1, [true]);
    assert!(chat.stays());
}

/// Nothing connects to the provider, neither for the answer nor for a login or a list
/// of its models.
#[tokio::test]
async fn small_calls_about_a_local_chat_ask_no_hosted_model() {
    let mut chat = Chat::new();
    let provider = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", provider.local_addr().unwrap());
    let env = chat.rt.test_env.as_mut().unwrap();
    env.vars.insert("OCEAN_GLM_BASE_URL".into(), base);
    chat.rt.test_turn_provider = None;
    let rt = &chat.rt;

    let shape = ocean_protocol::AnswerShape {
        name: "advice",
        schema: serde_json::json!({"type": "object"}),
    };
    let small_calls = async {
        let words = "secret words";
        let asker = || Asker::new(Purpose::Summary);
        let summary = rt.complete_once(ELSEWHERE, "", words, true, asker()).await;
        let summary = summary.unwrap_err().to_string();
        let advice = rt.complete_shaped::<Value>(ELSEWHERE, "", words, shape, true, asker());
        let advice = advice.await.unwrap_err().to_string();
        // A chat that lost its local model to a hosted one.
        let (id, _) = seeded_session(rt, (0..30).map(|_| big_user(600)).collect());
        let mut session = session::load(&rt.config_dir, id).unwrap();
        session.set_model("glm-5.4".into(), "glm".into());
        session.local_only = Some(true);
        session::save(&rt.config_dir, &session).unwrap();
        let compacted = rt.compact_session(id).await.unwrap();
        assert!(!compacted.ok);
        [summary, advice, compacted.stderr]
    };
    let connected = tokio::time::timeout(Duration::from_secs(1), provider.accept());
    let (refusals, connected) = tokio::join!(small_calls, connected);
    for refusal in refusals {
        assert!(refusal.contains("glm/glm-5.4 runs elsewhere"), "{refusal}");
    }
    assert!(connected.is_err(), "the hosted provider was asked");

    // The title goes to no other model either, though the chat's provider has some.
    let mut session = session::Session::new_with_route(chat.id, "glm-5.4".into(), "glm".into());
    session.client_type = Some("tui".into());
    session.effective_provider = Some("glm".into());
    session.effective_model = Some("glm-5.4".into());
    session.messages.push(Message::user_text("secret words"));
    let mut marked = session.clone();
    marked.local_only = Some(true);
    let call = session::TitleCall::due(&mut session).unwrap();
    assert!(rt.state_for_title(&call).is_some());
    let call = session::TitleCall::due(&mut marked).unwrap();
    assert!(rt.state_for_title(&call).is_none());
}

/// A stand-in for a local model that fails stays here too.
#[tokio::test]
async fn no_stand_in_leaves() {
    let mut chat = Chat::new();
    chat.rt.test_dispatch_status.insert("ollama", 503);
    let (response, _) = chat.turn(HERE, plain()).await;
    assert!(!response.ok);
    let attempts = chat.rt.test_dispatch_attempts.lock().unwrap();
    assert_eq!(*attempts, ["ollama"], "neither GLM nor Ollama's cloud");
}
