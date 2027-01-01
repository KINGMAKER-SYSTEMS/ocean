//! What a runtime does about the titles of its chats.
use super::session_goal::turn;
use super::*;
use ocean_protocol::{AssistantMessageEvent, AssistantMessageEventStream, Context, StreamOptions};
use std::{collections::VecDeque, sync::Mutex, time::Duration};
use tokio::sync::Semaphore;

/// Answers every turn, and every title call with the next of `titles`.
struct Provider {
    titles: Mutex<VecDeque<&'static str>>,
    /// The model and the request of each title call.
    asked: Mutex<Vec<(String, Context, StreamOptions)>>,
    /// A title call waits for a permit.
    may_answer: Semaphore,
}

impl Provider {
    fn new(titles: &[&'static str], free: usize) -> Arc<Self> {
        Arc::new(Self {
            titles: Mutex::new(titles.iter().copied().collect()),
            asked: Mutex::default(),
            may_answer: Semaphore::new(free),
        })
    }

    fn calls(&self) -> usize {
        self.asked.lock().unwrap().len()
    }
}

#[async_trait]
impl ocean_protocol::Provider for Provider {
    async fn stream(
        &self,
        model: &Model,
        context: &Context,
        options: &StreamOptions,
    ) -> ocean_protocol::Result<AssistantMessageEventStream> {
        let system = context.system_prompt.as_deref().unwrap_or_default();
        let reply = if system.starts_with("You write titles") {
            let asked = (model.id.clone(), context.clone(), options.clone());
            self.asked.lock().unwrap().push(asked);
            self.may_answer.acquire().await.unwrap().forget();
            let title = self.titles.lock().unwrap().pop_front();
            let title = title.ok_or(ocean_protocol::Error::InvalidResponse(
                "private words".into(),
            ))?;
            serde_json::json!({ "title": title }).to_string()
        } else {
            "the lighthouse is painted".into()
        };
        Ok(Box::pin(futures::stream::iter(vec![Ok(
            AssistantMessageEvent::Done {
                reason: StopReason::Stop,
                message: scripted_assistant(&reply),
            },
        )])))
    }
}

fn chat_runtime(folder: &Path, provider: &Arc<Provider>) -> AgentRuntime {
    let mut rt = runtime_with_env(
        folder.to_owned(),
        provider_config(ProviderId::Glm, "glm-5.4", true),
        Some(provider_env(&[("OCEAN_GLM_API_KEY", "fixture-key")])),
    )
    .with_meter(ocean_protocol::MeterSink::new(|_| ()));
    rt.state.write().unwrap().model.context_window = 200_000;
    rt.test_turn_provider = Some(TestCompactProvider(provider.clone()));
    rt
}

fn title(rt: &AgentRuntime, id: SessionId) -> (Option<String>, Option<TitleSource>) {
    let session = session::load_resumable(&rt.config_dir, id)
        .unwrap()
        .unwrap();
    (session.title, session.title_source)
}

fn listed(rt: &AgentRuntime) -> Vec<String> {
    let sessions = rt.session_index.list(None, None).unwrap();
    sessions.into_iter().map(|session| session.title).collect()
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..400 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("never: {what}");
}

/// Long enough for a call that must not come.
async fn a_while() {
    tokio::time::sleep(Duration::from_millis(300)).await;
}

/// Nobody wrote anything in that turn, so the next message of the person has the call.
#[tokio::test]
async fn the_answer_to_a_wake_costs_no_title() {
    let folder = tempfile::tempdir().unwrap();
    let provider = Provider::new(&[], 2);
    let rt = chat_runtime(folder.path(), &provider);
    let id = SessionId::new_v4();
    turn(&rt, id, "can you please look at this", "tui").await;
    until("the call that fails", || provider.calls() == 1).await;
    let lease = rt.session_operation(id).await;
    let mut never_asked = session::load(&rt.config_dir, id).unwrap();
    never_asked.title_calls = 0;
    session::save(&rt.config_dir, &never_asked).unwrap();

    let prompt = format!("{} Job 1 has ended.\n\nGo on.", ocean_core::wake::MARKER);
    let mut request = prompt_req(&prompt, Some(id));
    let turn_id = RequestId::new_v4();
    request.request_id = Some(turn_id);
    request.client_type = Some("ocean-wake".into());
    let provenance = TurnProvenance {
        origin: Some(TURN_ORIGIN_WAKE.into()),
        ..Default::default()
    };
    rt.record_provenanced_turn_started_with_lease(&lease, turn_id, &prompt, None, provenance)
        .unwrap();
    let control = PromptControl::yolo(true).as_wake(true);
    let answer = rt.prompt_with_lease(request, control, &lease).await;
    assert!(answer.ok, "{}", answer.stderr);
    drop(lease);
    a_while().await;
    assert_eq!(provider.calls(), 1);
    turn(&rt, id, "and what is left?", "tui").await;
    until("the call of the next message", || provider.calls() == 2).await;
}

#[tokio::test]
async fn a_chat_gets_a_title_and_later_a_better_one() {
    let folder = tempfile::tempdir().unwrap();
    let provider = Provider::new(&["Paint the lighthouse", "Lighthouse repair plan"], 2);
    let rt = chat_runtime(folder.path(), &provider);
    let told = Arc::new(Mutex::new(Vec::new()));
    let hears = told.clone();
    rt.on_title(move |id, title| hears.lock().unwrap().push((id, title.to_owned())));

    let id = SessionId::new_v4();
    turn(&rt, id, "can you please look at this", "tui").await;
    until("the first title", || told.lock().unwrap().len() == 1).await;
    let written = Some("Paint the lighthouse".to_owned());
    assert_eq!(title(&rt, id), (written, Some(TitleSource::Auto)));
    assert_eq!(listed(&rt), ["Paint the lighthouse"], "the index follows");
    for n in 2..=8 {
        turn(&rt, id, &format!("message {n}"), "tui").await;
        // The lane is free, and nothing of the title was lost to a turn.
        if n == 6 {
            until("the second title", || told.lock().unwrap().len() == 2).await;
        }
    }
    a_while().await;
    assert_eq!(listed(&rt), ["Lighthouse repair plan"]);
    let told = std::mem::take(&mut *told.lock().unwrap());
    assert_eq!(
        told,
        ["Paint the lighthouse", "Lighthouse repair plan"].map(|title| (id, title.to_owned()))
    );

    // Two small calls, to the cheapest model of the chat's own provider.
    let asked = provider.asked.lock().unwrap();
    assert_eq!(asked.len(), 2);
    let (model, request, options) = &asked[0];
    assert_eq!(model, "glm-5.3-flash");
    assert!(request.tools.is_empty());
    let text = session_goal::latest_user_text(request);
    assert!(text.contains("User: can you please look at this"), "{text}");
    assert!(text.contains("Assistant: the lighthouse is painted"));
    assert!(options.max_tokens.unwrap() <= 2_048);
    assert!(options.answer_shape.is_some() && !options.local_only);
    assert_eq!(options.effective_retry_config().max_attempts, 1);
    let asker = &options.meter.as_ref().unwrap().asker;
    assert_eq!(asker.purpose, Purpose::Title);
    assert_eq!(asker.session, Some(id.to_string()));
    assert_eq!(asker.client.as_deref(), Some("tui"));
}

#[tokio::test]
async fn a_failed_call_is_not_repeated_and_leaves_the_first_words() {
    let folder = tempfile::tempdir().unwrap();
    let provider = Provider::new(&[], 9);
    let rt = chat_runtime(folder.path(), &provider);
    let id = SessionId::new_v4();
    for prompt in ["paint it", "again", "and again"] {
        turn(&rt, id, prompt, "tui").await;
        until("the call", || provider.calls() == 1).await;
    }
    a_while().await;
    assert_eq!(provider.calls(), 1);
    assert_eq!(listed(&rt), ["paint it"]);
}

#[tokio::test]
async fn a_name_that_a_person_gives_meanwhile_stays() {
    let folder = tempfile::tempdir().unwrap();
    let provider = Provider::new(&["Paint the lighthouse"], 0);
    let rt = chat_runtime(folder.path(), &provider);
    let id = SessionId::new_v4();
    turn(&rt, id, "paint it", "tui").await;
    until("the call", || provider.calls() == 1).await;
    let lease = rt.session_operation(id).await;
    assert!(rt.set_session_title_with_lease(&lease, "Mine").unwrap());
    drop(lease);
    provider.may_answer.add_permits(1);
    until("the answer", || provider.titles.lock().unwrap().is_empty()).await;
    a_while().await;
    let mine = (Some("Mine".to_owned()), Some(TitleSource::User));
    assert_eq!(title(&rt, id), mine);

    // Nor does the title of an issue replace it.
    let lease = rt.session_operation(id).await;
    let given = rt.give_session_title_with_lease(&lease, "Issue 7").unwrap();
    assert_eq!(given, None);
    assert_eq!(title(&rt, id), mine);
}

#[tokio::test]
async fn the_title_of_an_issue_replaces_first_words_and_costs_nothing() {
    let folder = tempfile::tempdir().unwrap();
    let provider = Provider::new(&["Never asked"], 9);
    let rt = chat_runtime(folder.path(), &provider);
    let (id, ..) = rt
        .create_session(folder.path().to_str().unwrap(), Some("tui".into()))
        .unwrap();
    let lease = rt.session_operation(id).await;
    assert_eq!(rt.give_session_title_with_lease(&lease, " ").unwrap(), None);
    let given = rt
        .give_session_title_with_lease(&lease, " Issue  7 ")
        .unwrap();
    assert_eq!(given.as_deref(), Some("Issue 7"));
    drop(lease);
    turn(&rt, id, "do it", "tui").await;
    a_while().await;
    assert_eq!(provider.calls(), 0);
    let issue = (Some("Issue 7".to_owned()), Some(TitleSource::User));
    assert_eq!(title(&rt, id), issue);
}

#[tokio::test]
async fn a_title_waits_for_the_turn_that_runs_and_never_for_its_place_in_line() {
    let folder = tempfile::tempdir().unwrap();
    let provider = Provider::new(&["Paint the lighthouse"], 0);
    let rt = chat_runtime(folder.path(), &provider);
    let id = SessionId::new_v4();
    turn(&rt, id, "paint it", "tui").await;
    until("the call", || provider.calls() == 1).await;
    let next_turn = rt.session_operation_soon(id).await.unwrap();
    provider.may_answer.add_permits(1);
    until("the answer", || provider.titles.lock().unwrap().is_empty()).await;
    a_while().await;
    assert_eq!(listed(&rt), ["paint it"]);
    assert!(rt.session_operation_soon(id).await.is_err(), "a turn runs");
    drop(next_turn);
    // The title did not take the lane that became free.
    drop(rt.try_session_operation(id).unwrap());
    until("the title", || {
        title(&rt, id).0.as_deref() == Some("Paint the lighthouse")
    })
    .await;
}

#[tokio::test]
async fn a_message_waits_out_a_save_of_a_moment() {
    let folder = tempfile::tempdir().unwrap();
    let rt = chat_runtime(folder.path(), &Provider::new(&[], 0));
    let id = SessionId::new_v4();
    let saving = rt.try_session_operation(id).unwrap();
    let release = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        drop(saving);
    };
    let (message, ()) = tokio::join!(rt.session_operation_soon(id), release);
    assert!(message.is_ok());
}

#[tokio::test]
async fn nothing_is_asked_without_a_reason_to() {
    // Switched off, or written wrongly.
    for settings in [
        "automatic = false",
        "automatic = 'no'",
        "automatically = true",
    ] {
        let folder = tempfile::tempdir().unwrap();
        let text = format!("[titles]\n{settings}\n");
        std::fs::write(folder.path().join("ocean.toml"), text).unwrap();
        let provider = Provider::new(&["Never asked"], 9);
        let rt = chat_runtime(folder.path(), &provider);
        turn(&rt, SessionId::new_v4(), "paint it", "tui").await;
        a_while().await;
        assert_eq!(provider.calls(), 0, "{settings}");
    }
    let folder = tempfile::tempdir().unwrap();
    let provider = Provider::new(&["Never asked"], 9);
    let rt = chat_runtime(folder.path(), &provider);
    for client in ["factory", "ocean-subagent", "headless", "room"] {
        turn(&rt, SessionId::new_v4(), "paint it", client).await;
    }
    a_while().await;
    assert_eq!(provider.calls(), 0);
}

/// The words of a chat go to no provider but its own, ready or not.
#[tokio::test]
async fn a_provider_that_the_chat_did_not_use_never_sees_it() {
    let folder = tempfile::tempdir().unwrap();
    for (key, answered_by, model, asked) in [
        // Its own provider lost its key, and another one is ready.
        ("OCEAN_DEEPSEEK_API_KEY", "glm", "glm-5.4", None),
        ("OCEAN_GLM_API_KEY", "glm", "glm-5.4", Some("glm-5.3-flash")),
        // A local model that is loaded, and no hosted one beside it.
        ("OCEAN_GLM_API_KEY", "ollama", "llama3", Some("llama3")),
        // Whole agents, and the canned model of tests.
        ("OCEAN_GLM_API_KEY", "grok", "grok-4.7", None),
        ("OCEAN_GLM_API_KEY", "fake", "fake-ok", None),
        ("OCEAN_GLM_API_KEY", "no-such-provider", "glm-5.4", None),
    ] {
        let mut rt = chat_runtime(folder.path(), &Provider::new(&[], 0));
        rt.test_env = Some(provider_env(&[(key, "fixture-key")]));
        let mut session =
            session::Session::new_with_route(SessionId::new_v4(), model.into(), answered_by.into());
        session.client_type = Some("tui".into());
        session.effective_provider = Some(answered_by.into());
        session.effective_model = Some(model.into());
        session.messages.push(Message::user_text("paint it"));
        let call = session::TitleCall::due(&mut session).unwrap();
        let state = rt.state_for_title(&call);
        let state = state.map(|state| state.provider_config.selection);
        assert_eq!(
            state.map(|selection| (selection.provider.as_str().to_owned(), selection.model)),
            asked.map(|asked| (answered_by.to_owned(), asked.to_owned())),
            "{key} {answered_by}"
        );
    }
}

/// A runtime of a folder whose `ocean.toml` is `settings`, with a key for two providers.
fn tiny_runtime(folder: &Path, settings: &str) -> AgentRuntime {
    std::fs::write(folder.join("ocean.toml"), settings).unwrap();
    let mut rt = chat_runtime(folder, &Provider::new(&[], 0));
    let keys = [("OCEAN_GLM_API_KEY", "a"), ("OCEAN_DEEPSEEK_API_KEY", "b")];
    rt.test_env = Some(provider_env(&keys));
    rt
}

/// The model that would write the title of a chat of `glm`.
fn model_for_title(rt: &AgentRuntime, local_only: bool) -> Option<String> {
    let mut session =
        session::Session::new_with_route(SessionId::new_v4(), "glm-5.4".into(), "glm".into());
    session.client_type = Some("tui".into());
    session.effective_provider = Some("glm".into());
    session.effective_model = Some("glm-5.4".into());
    session.local_only = local_only.then_some(true);
    session.messages.push(Message::user_text("paint it"));
    let call = session::TitleCall::due(&mut session).unwrap();
    let state = rt.state_for_title(&call)?;
    Some(state.provider_config.selection.model)
}

#[tokio::test]
async fn the_tiny_role_writes_the_title_when_it_can() {
    let folder = tempfile::tempdir().unwrap();
    let rt = tiny_runtime(folder.path(), "[roles]\ntiny = 'glm/glm-5.2'\n");
    assert_eq!(model_for_title(&rt, false).as_deref(), Some("glm-5.2"));

    // The call that a turn makes asks that model.
    let provider = Provider::new(&["Paint the lighthouse"], 2);
    let mut rt = chat_runtime(folder.path(), &provider);
    rt.test_env = Some(provider_env(&[("OCEAN_GLM_API_KEY", "a")]));
    let id = SessionId::new_v4();
    turn(&rt, id, "can you please look at this", "tui").await;
    until("the title", || title(&rt, id).0.is_some()).await;
    assert_eq!(provider.asked.lock().unwrap()[0].0, "glm-5.2");
}

#[tokio::test]
async fn a_tiny_model_of_another_provider_is_not_asked() {
    let without = tempfile::tempdir().unwrap();
    let today = model_for_title(&tiny_runtime(without.path(), ""), false);
    assert_eq!(today.as_deref(), Some("glm-5.3-flash"));
    for tiny in ["deepseek/deepseek-flash", "  ", ""] {
        let folder = tempfile::tempdir().unwrap();
        let rt = tiny_runtime(folder.path(), &format!("[roles]\ntiny = '{tiny}'\n"));
        assert_eq!(model_for_title(&rt, false), today, "{tiny:?}");
    }
}

#[tokio::test]
async fn the_tiny_role_may_end_in_a_level_and_name_another_role() {
    for settings in [
        "[roles]\ntiny = 'glm/glm-5.2:low'\n",
        "[roles]\ntiny = 'cheap'\ncheap = 'glm/glm-5.2'\n",
        "[roles]\ntiny = 'cheap:high'\ncheap = 'glm/glm-5.2'\n",
    ] {
        let folder = tempfile::tempdir().unwrap();
        let rt = tiny_runtime(folder.path(), settings);
        assert_eq!(
            model_for_title(&rt, false).as_deref(),
            Some("glm-5.2"),
            "{settings}"
        );
    }
}

#[tokio::test]
async fn an_unusable_tiny_model_leaves_the_order_as_it_was() {
    // A provider that does not exist, a whole agent, and a model of another provider.
    for tiny in [
        "no-such-provider/x",
        "grok/grok-4.7",
        "deepseek/deepseek-flash",
    ] {
        let folder = tempfile::tempdir().unwrap();
        let rt = tiny_runtime(folder.path(), &format!("[roles]\ntiny = '{tiny}'\n"));
        assert_eq!(
            model_for_title(&rt, false).as_deref(),
            Some("glm-5.3-flash"),
            "{tiny}"
        );
    }
    // A chat that stays local gets no hosted model, tiny or not.
    let folder = tempfile::tempdir().unwrap();
    let rt = tiny_runtime(folder.path(), "[roles]\ntiny = 'glm/glm-5.2'\n");
    assert_eq!(model_for_title(&rt, true), None);
}
