use super::*;
use crate::failover::*;

// The injected env makes `fake-ok` the configured fallback — it's ready with
// no credential and runs the no-network fake path, so this exercises the full
// selection-time failover wiring deterministically.
#[tokio::test]
async fn prompt_fails_over_degraded_primary_to_ready_alternate_and_succeeds() {
    let config_dir = temp_config_dir("failover-success");
    let env = provider_env(&[("OCEAN_PROVIDER_FALLBACK", "fake-ok")]);
    let runtime = runtime_with_env(
        config_dir.clone(),
        // Primary deepseek with NO credential → degraded at selection.
        provider_config(ProviderId::DeepSeek, "deepseek-v4-pro", false),
        Some(env),
    );

    let res = runtime
        .prompt(
            PromptRequest {
                prompt: "hello".into(),
                images: None,
                request_id: None,
                session_id: None,
                create_if_missing: true,
                max_turns: None,
                yolo: false,
                cwd: ".".into(),
                project_id: None,
                client_type: None,
                decision_token: None,
            },
            PromptControl::yolo(false),
        )
        .await;

    // Rerouted to the ready fake-ok alternate → the turn succeeds.
    assert!(
        res.ok,
        "degraded primary should fail over to the ready alternate, got stderr: {}",
        res.stderr
    );
    assert!(res.stdout.contains("OCEAN_FAKE_OK"));
    let _ = std::fs::remove_dir_all(config_dir);
}

#[tokio::test]
async fn mesh_fallback_keeps_factory_tools_and_reports_unavailable_without_an_alternate() {
    for fallback in ["cursor/auto,ollama/fixture", "cursor/auto"] {
        let dir = tempfile::tempdir().unwrap();
        let env = provider_env(&[
            ("OCEAN_MESH_PEERS", "studio=http://studio.example.test/v1"),
            ("OCEAN_LOCAL_FALLBACK", fallback),
            ("OCEAN_PROVIDER_FALLBACK", "cursor/auto"),
            (
                "OCEAN_LOCAL_CONTEXT_WINDOWS",
                r#"{"mesh/qwen4-uncensored:35b-a3b-q4km@studio":32768,"ollama/fixture":32768}"#,
            ),
        ]);
        let mut runtime = runtime_with_env(
            dir.path().to_path_buf(),
            provider_config(ProviderId::Cursor, "auto", false),
            Some(env),
        );
        runtime.test_dispatch_status.insert("mesh", 503);
        let tools = Arc::new(std::sync::Mutex::new(Vec::new()));
        runtime.test_turn_provider = Some(TestCompactProvider(Arc::new(
            StrictToolCaptureProvider(tools.clone()),
        )));

        let mut req = prompt_req("hello", None);
        req.cwd = dir.path().display().to_string();
        let response = runtime
            .prompt(
                req,
                PromptControl::yolo(false)
                    .with_model_id(Some("mesh/qwen4-uncensored:35b-a3b-q4km@studio".into()))
                    .with_strict_tool_allowlist(vec!["plugin__factory__fixture".into()])
                    .with_extra_tools(vec![tool("plugin__factory__fixture")]),
            )
            .await;

        let attempts = runtime.test_dispatch_attempts.lock().unwrap();
        if fallback.contains("ollama") {
            assert!(response.ok, "{}", response.stderr);
            assert!(response.stdout.contains("done"));
            assert!(response.terminal_error.is_none());
            assert_eq!(*attempts, ["mesh", "ollama"]);
            let seen = tools.lock().unwrap();
            assert_eq!(seen.len(), 1);
            assert!(seen[0]
                .iter()
                .any(|name| name == "plugin__factory__fixture"));
            let detail = runtime
                .session_detail(response.session_id.unwrap())
                .unwrap();
            assert_eq!(detail.provider, "mesh");
            assert_eq!(detail.effective_provider.as_deref(), Some("ollama"));
        } else {
            assert!(!response.ok);
            assert_eq!(response.code, Some(503));
            assert_eq!(
                response.terminal_error.as_deref(),
                Some("The mesh model is not answering.")
            );
            assert_eq!(*attempts, ["mesh"]);
        }
    }
}

#[tokio::test]
async fn agent_fallback_limits_selection_and_pre_stream_substitutions() {
    for primary_ready in [false, true] {
        for (manifest, allowed) in [
            ("fallback = 'none'", false),
            ("fallback = ['mesh/allowed']", false),
            ("fallback = ['ollama/allowed']", true),
            ("fallback = ['allowed']", true),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let mut vars = vec![
                (
                    "OCEAN_PROVIDER_FALLBACK",
                    "fake-ok,ollama/skipped,ollama/allowed",
                ),
                ("OCEAN_LOCAL_CONTEXT_WINDOWS", r#"{"ollama/allowed":32768}"#),
            ];
            if primary_ready {
                vars.push(("DEEPSEEK_API_KEY", "fixture"));
            }
            let mut runtime = runtime_with_env(
                dir.path().to_path_buf(),
                provider_config(ProviderId::Fake, "fake-ok", false),
                Some(provider_env(&vars)),
            );
            runtime.test_dispatch_status.insert("deepseek", 429);
            let calls = Arc::new(std::sync::Mutex::new(Vec::new()));
            runtime.test_turn_provider = Some(TestCompactProvider(Arc::new(
                StrictToolCaptureProvider(calls.clone()),
            )));
            let config: agentdir::AgentConfig = toml::from_str(manifest).unwrap();
            let response = runtime
                .prompt(
                    prompt_req("hello", None),
                    PromptControl::yolo(true)
                        .with_agent_model(Some("fake-ok".into()))
                        .with_model_id(Some("deepseek/deepseek-v4-pro".into()))
                        .with_agent_fallback(config.fallback),
                )
                .await;
            let mut expected = Vec::new();
            if primary_ready {
                expected.push("deepseek");
            }
            if allowed {
                expected.push("ollama");
                assert!(response.ok, "{}", response.stderr);
                let detail = runtime
                    .session_detail(response.session_id.unwrap())
                    .unwrap();
                assert_eq!(detail.effective_model.as_deref(), Some("allowed"));
                assert_eq!(detail.requested_model.as_deref(), Some("deepseek-v4-pro"));
            } else {
                let error = response.terminal_error.as_deref().expect("terminal error");
                assert!(error.contains("deepseek-v4-pro"), "{error}");
                let reason = if primary_ready {
                    "rate limited"
                } else {
                    "credential"
                };
                assert!(error.contains(reason), "{error}");
                assert!(
                    error.contains(if manifest.contains("none") {
                        "this agent allows no stand-in"
                    } else {
                        "no stand-in allowed by this agent is ready"
                    }),
                    "{error}"
                );
                assert!(response.tool_activity.is_empty());
            }
            assert_eq!(*runtime.test_dispatch_attempts.lock().unwrap(), expected);
            assert_eq!(calls.lock().unwrap().len(), usize::from(allowed));
        }
    }
}

#[tokio::test]
async fn restricted_agent_fallback_reports_login_refusal_and_unresolved_model() {
    let dir = tempfile::tempdir().unwrap();
    let mut runtime = runtime_with_env(
        dir.path().to_path_buf(),
        provider_config(ProviderId::Fake, "fake-ok", false),
        Some(provider_env(&[
            ("DEEPSEEK_API_KEY", "fixture"),
            ("OCEAN_PROVIDER_FALLBACK", "fake-ok"),
        ])),
    );
    runtime.test_dispatch_status.insert("deepseek", 401);
    let config: agentdir::AgentConfig = toml::from_str("fallback = 'none'").unwrap();
    let control = PromptControl::yolo(true).with_agent_fallback(config.fallback);

    let response = runtime
        .prompt(
            prompt_req("hello", None),
            control
                .clone()
                .with_agent_model(Some("missing-provider/unknown-model".into())),
        )
        .await;
    let error = response
        .terminal_error
        .as_deref()
        .expect("model resolution error");
    assert!(error.contains("missing-provider/unknown-model"), "{error}");
    assert!(runtime.test_dispatch_attempts.lock().unwrap().is_empty());

    let response = runtime
        .prompt(
            prompt_req("hello", None),
            control.with_agent_model(Some("deepseek/deepseek-v4-pro".into())),
        )
        .await;
    assert_eq!(response.code, Some(401));
    assert_eq!(
        response.terminal_error.as_deref(),
        Some("deepseek-v4-pro is not available (login rejected) and this agent allows no stand-in"),
    );
    assert_eq!(
        *runtime.test_dispatch_attempts.lock().unwrap(),
        ["deepseek"]
    );
}

#[tokio::test]
async fn agent_fallback_reports_both_failures_after_a_selection_reroute() {
    let dir = tempfile::tempdir().unwrap();
    let mut runtime = runtime_with_env(
        dir.path().to_path_buf(),
        provider_config(ProviderId::DeepSeek, "deepseek-v4-pro", false),
        Some(provider_env(&[
            ("OCEAN_PROVIDER_FALLBACK", "ollama/fixture,fake-ok"),
            ("OCEAN_LOCAL_CONTEXT_WINDOWS", r#"{"ollama/fixture":32768}"#),
        ])),
    );
    runtime.test_dispatch_status.insert("ollama", 503);
    let response = runtime
        .prompt(
            prompt_req("hello", None),
            PromptControl::yolo(true).with_agent_fallback(Some(agentdir::ModelFallback::Allow(
                vec!["ollama/fixture".into()],
            ))),
        )
        .await;
    let error = response.terminal_error.as_deref().expect("terminal error");
    assert!(
        error.contains("deepseek-v4-pro is not available"),
        "{error}"
    );
    assert!(error.contains("missing credential"), "{error}");
    assert!(
        error.ends_with("Also refused: fixture (server error)"),
        "{error}"
    );
    assert_eq!(*runtime.test_dispatch_attempts.lock().unwrap(), ["ollama"]);
}

/// `exact_model` runs the requested model or fails with the bare provider
/// error, also for an agent whose own policy allows a stand-in.
#[tokio::test]
async fn exact_model_refuses_every_fallback_and_keeps_the_provider_error() {
    for policy in [
        None,
        Some(agentdir::ModelFallback::Allow(vec!["fake-ok".into()])),
    ] {
        for (model, provider, status, error) in [
            (
                "deepseek/deepseek-v4-pro",
                "deepseek",
                Some(429),
                "provider error: ",
            ),
            (
                "deepseek/deepseek-v4-pro",
                "deepseek",
                Some(401),
                "provider error: ",
            ),
            ("mesh/fixture@studio", "mesh", Some(503), "provider error: "),
            (
                "deepseek/deepseek-v4-pro",
                "deepseek",
                None,
                "provider readiness failed for provider deepseek",
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let mut vars = vec![
                ("OCEAN_PROVIDER_FALLBACK", "fake-ok"),
                ("OCEAN_LOCAL_FALLBACK", "ollama/fixture"),
                ("OCEAN_MESH_PEERS", "studio=http://studio.example.test/v1"),
                (
                    "OCEAN_LOCAL_CONTEXT_WINDOWS",
                    r#"{"mesh/fixture@studio":32768,"ollama/fixture":32768}"#,
                ),
            ];
            if status.is_some() {
                vars.push(("DEEPSEEK_API_KEY", "fixture"));
            }
            let mut runtime = runtime_with_env(
                dir.path().to_path_buf(),
                provider_config(ProviderId::Fake, "fake-ok", false),
                Some(provider_env(&vars)),
            );
            if let Some(status) = status {
                runtime.test_dispatch_status.insert(provider, status);
            }
            let (event_tx, mut events) = mpsc::unbounded_channel();
            let response = runtime
                .prompt(
                    prompt_req("hello", None),
                    PromptControl::yolo(true)
                        .with_model_id(Some(model.into()))
                        .with_agent_fallback(policy.clone())
                        .with_exact_model(true)
                        .with_event_sink(event_tx),
                )
                .await;
            assert!(!response.ok, "{model} {status:?}");
            assert!(
                response.failure_message().starts_with(error),
                "{model} {status:?}: {}",
                response.failure_message()
            );
            assert!(!std::iter::from_fn(|| events.try_recv().ok())
                .any(|event| matches!(event, AgentEvent::ModelRerouted { .. })));
            let attempts = runtime.test_dispatch_attempts.lock().unwrap();
            assert_eq!(attempts.len(), usize::from(status.is_some()));
            assert!(attempts.iter().all(|attempt| *attempt == provider));
        }
    }

    // An agent model that no longer resolves is not replaced by the global one.
    let dir = tempfile::tempdir().unwrap();
    let runtime = runtime_with_env(
        dir.path().to_path_buf(),
        provider_config(ProviderId::Fake, "fake-ok", false),
        Some(provider_env(&[])),
    );
    let response = runtime
        .prompt(
            prompt_req("hello", None),
            PromptControl::yolo(true)
                .with_agent_model(Some("missing-provider/unknown-model".into()))
                .with_exact_model(true),
        )
        .await;
    assert!(!response.ok);
    assert!(
        response
            .failure_message()
            .contains("missing-provider/unknown-model"),
        "{}",
        response.failure_message()
    );
    assert!(runtime.test_dispatch_attempts.lock().unwrap().is_empty());
}

/// `exact_model` names a model, not a login: a limited login still hands
/// the request to the next one.
#[tokio::test]
async fn exact_model_still_uses_the_next_login_of_the_same_provider() {
    fn main_limited(
        _: &Model,
        options: &ocean_protocol::StreamOptions,
    ) -> ocean_protocol::Result<ocean_protocol::AssistantMessageEventStream> {
        if options.api_key.as_deref() == Some("exact-main") {
            return Err(ocean_protocol::Error::ProviderError {
                status: 429,
                body: "slow down".into(),
            });
        }
        Ok(Box::pin(futures::stream::iter([Ok(
            ocean_protocol::AssistantMessageEvent::Done {
                reason: ocean_protocol::StopReason::Stop,
                message: scripted_assistant("backup served"),
            },
        )])))
    }

    let dir = tempfile::tempdir().unwrap();
    let auth_file = dir.path().join("auth.json");
    std::fs::write(&auth_file, r#"{"deepseek#2":{"api_key":"exact-backup"}}"#).unwrap();
    let mut env = provider_env(&[
        ("DEEPSEEK_API_KEY", "exact-main"),
        ("OCEAN_PROVIDER_FALLBACK", "fake-ok"),
    ]);
    env.auth_file = Some(auth_file);
    let runtime = runtime_with_env(
        dir.path().to_path_buf(),
        provider_config(ProviderId::Fake, "fake-ok", false),
        Some(env),
    );
    let (event_tx, mut events) = mpsc::unbounded_channel();
    account_pool::test_stub::set(Some(main_limited));
    let response = runtime
        .prompt(
            prompt_req("hello", None),
            PromptControl::yolo(true)
                .with_model_id(Some("deepseek/deepseek-v4-pro".into()))
                .with_exact_model(true)
                .with_event_sink(event_tx),
        )
        .await;
    account_pool::test_stub::set(None);
    assert!(response.ok, "{}", response.stderr);
    assert!(response.stdout.contains("backup served"));
    assert_eq!(
        *runtime.test_dispatch_attempts.lock().unwrap(),
        ["deepseek"]
    );
    let events: Vec<_> = std::iter::from_fn(|| events.try_recv().ok()).collect();
    assert!(events.iter().any(|event| matches!(
        event,
        AgentEvent::AccountSwitched { from, to, .. } if from == "main" && to == "2"
    )));
    assert!(!events
        .iter()
        .any(|event| matches!(event, AgentEvent::ModelRerouted { .. })));
    // Whoever opens the chat later reads the same.
    assert_eq!(
        notices(&runtime, response.session_id.unwrap()),
        [
            "user",
            "deepseek login main: rate limited. The turn goes on with login 2",
            "assistant",
        ]
    );
}

/// The roles of a session's messages, and the text of each notice between them.
fn notices(runtime: &AgentRuntime, id: SessionId) -> Vec<String> {
    let window = SessionWindow {
        limit: Some(9),
        ..Default::default()
    };
    let window = runtime.session_window(id, window).unwrap().unwrap();
    let entries = window.transcript.into_iter();
    entries
        .map(|entry| match entry.role.as_str() {
            ocean_core::NOTICE_ROLE => entry.text,
            _ => entry.role,
        })
        .collect()
}

#[tokio::test]
async fn mesh_fallback_respects_agent_policy() {
    let dir = tempfile::tempdir().unwrap();
    let mut runtime = runtime_with_env(
        dir.path().to_path_buf(),
        provider_config(ProviderId::Fake, "fake-ok", false),
        Some(provider_env(&[
            ("OCEAN_MESH_PEERS", "studio=http://studio.example.test/v1"),
            ("OCEAN_LOCAL_FALLBACK", "ollama/fixture"),
            (
                "OCEAN_LOCAL_CONTEXT_WINDOWS",
                r#"{"mesh/fixture@studio":32768}"#,
            ),
        ])),
    );
    runtime.test_dispatch_status.insert("mesh", 503);
    let config: agentdir::AgentConfig = toml::from_str("fallback = 'none'").unwrap();
    let response = runtime
        .prompt(
            prompt_req("hello", None),
            PromptControl::yolo(true)
                .with_agent_model(Some("mesh/fixture@studio".into()))
                .with_agent_fallback(config.fallback),
        )
        .await;
    assert_eq!(
        response.terminal_error.as_deref(),
        Some("fixture@studio is not available (server error) and this agent allows no stand-in"),
    );
    assert_eq!(*runtime.test_dispatch_attempts.lock().unwrap(), ["mesh"]);
    assert!(response.tool_activity.is_empty());
}

// A selection-time reroute must be visible in the persisted session record,
// so a client reading `GET /v1/sessions/{id}` afterwards can see the model
// it asked for was not the model that actually ran.
#[tokio::test]
async fn selection_failover_reroute_is_recorded_in_session_detail() {
    let config_dir = temp_config_dir("failover-recorded");
    let env = provider_env(&[("OCEAN_PROVIDER_FALLBACK", "fake-ok")]);
    let runtime = runtime_with_env(
        config_dir.clone(),
        // Primary deepseek with NO credential → degraded at selection.
        provider_config(ProviderId::DeepSeek, "deepseek-v4-pro", false),
        Some(env),
    );

    let res = runtime
        .prompt(
            PromptRequest {
                prompt: "hello".into(),
                images: None,
                request_id: None,
                session_id: None,
                create_if_missing: true,
                max_turns: None,
                yolo: false,
                cwd: ".".into(),
                project_id: None,
                client_type: None,
                decision_token: None,
            },
            PromptControl::yolo(false),
        )
        .await;

    assert!(res.ok, "rerouted turn should succeed: {}", res.stderr);
    let session_id = res.session_id.expect("session id");
    let detail = runtime.session_detail(session_id).expect("session detail");

    // The session's durable selection is the REQUESTED route (a session
    // minted by a rerouted turn pins what selection would have run, not
    // the substitute), and the separate effective fields report what
    // actually ran.
    assert_eq!(detail.model, "deepseek-v4-pro");
    assert_eq!(detail.provider, "deepseek");
    assert_eq!(detail.effective_model.as_deref(), Some("fake-ok"));
    assert_eq!(detail.effective_provider.as_deref(), Some("fake"));
    // ...and also the REQUESTED model it rerouted away from, plus a reason.
    assert_eq!(detail.requested_model.as_deref(), Some("deepseek-v4-pro"));
    assert!(
        detail
            .reroute_reason
            .as_deref()
            .is_some_and(|r| r.contains("degraded")),
        "reroute reason must be persisted, got: {:?}",
        detail.reroute_reason
    );

    let _ = std::fs::remove_dir_all(config_dir);
}

// A pre-stream 429 from a credentialed primary must fail over once to a
// ready alternate, and the persisted session must record (F1) a FIXED reason
// class — never the raw provider error body — and (F3) the model that
// actually produced the response in a separate effective field, while the
// durable `model`/`provider` pin stays the requested primary.
#[tokio::test]
async fn pre_stream_reroute_records_fixed_reason_and_effective_model() {
    let config_dir = temp_config_dir("failover-prestream");
    let env = provider_env(&[("OCEAN_PROVIDER_FALLBACK", "fake-ok")]);
    let mut runtime = runtime_with_env(
        config_dir.clone(),
        // Credentialed primary → READY at selection, so the pre-stream seam
        // (not selection-time failover) is what fires.
        provider_config(ProviderId::DeepSeek, "deepseek-v4-pro", true),
        Some(env),
    );
    runtime.test_dispatch_status.insert("deepseek", 429);

    let res = runtime
        .prompt(prompt_req("hello", None), PromptControl::yolo(false))
        .await;

    assert!(
        res.ok,
        "pre-stream rerouted turn should succeed: {}",
        res.stderr
    );
    let detail = runtime
        .session_detail(res.session_id.expect("session id"))
        .expect("session detail");

    // F3: the separate effective fields report the model that actually
    // answered (fake-ok); the session's durable pin stays the primary that
    // was requested (deepseek-v4-pro) — a failover must not become durable.
    assert_eq!(detail.model, "deepseek-v4-pro");
    assert_eq!(detail.provider, "deepseek");
    assert_eq!(detail.effective_model.as_deref(), Some("fake-ok"));
    assert_eq!(detail.effective_provider.as_deref(), Some("fake"));
    // F1: a fixed reason class — never the provider error body.
    assert_eq!(detail.reroute_reason.as_deref(), Some("rate limited"));
    assert_eq!(detail.requested_model.as_deref(), Some("deepseek-v4-pro"));

    let _ = std::fs::remove_dir_all(config_dir);
}

// An ordinary later turn (no reroute) must CLEAR a previous reroute's
// requested_model/reroute_reason, not leave them sticky on the session.
#[tokio::test]
async fn ordinary_turn_clears_previous_reroute_fields() {
    let config_dir = temp_config_dir("failover-clear");

    // Turn 1: degraded deepseek reroutes to fake-ok → records a reroute.
    let runtime = runtime_with_env(
        config_dir.clone(),
        provider_config(ProviderId::DeepSeek, "deepseek-v4-pro", false),
        Some(provider_env(&[("OCEAN_PROVIDER_FALLBACK", "fake-ok")])),
    );
    let res = runtime
        .prompt(prompt_req("hello", None), PromptControl::yolo(false))
        .await;
    assert!(res.ok, "{}", res.stderr);
    let session_id = res.session_id.expect("session id");
    let detail = runtime.session_detail(session_id).expect("detail");
    assert_eq!(detail.requested_model.as_deref(), Some("deepseek-v4-pro"));

    // Turn 2: resume the SAME session on a ready fake-ok primary — an
    // ordinary turn that runs on its requested model and must not reroute.
    let runtime2 = runtime_with_env(
        config_dir.clone(),
        provider_config(ProviderId::Fake, "fake-ok", false),
        Some(provider_env(&[])),
    );
    let res2 = runtime2
        .prompt(
            prompt_req("again", Some(session_id)),
            PromptControl::yolo(false),
        )
        .await;
    assert!(res2.ok, "{}", res2.stderr);
    let detail2 = runtime2.session_detail(session_id).expect("detail");
    assert_eq!(
        detail2.requested_model, None,
        "an ordinary turn must clear the previous requested_model"
    );
    assert_eq!(
        detail2.reroute_reason, None,
        "an ordinary turn must clear the previous reroute_reason"
    );

    let _ = std::fs::remove_dir_all(config_dir);
}

// A resumed session that reroutes must KEEP its durable `model`/`provider`
// pin and record the fallback in the separate effective fields — a failover
// substitution is temporary, never a durable model change.
#[tokio::test]
async fn resumed_session_keeps_pin_and_records_effective_after_reroute() {
    let config_dir = temp_config_dir("failover-resume-resync");

    // Turn 1: explicitly pin the session to deepseek-v4-pro/deepseek with no
    // reroute (a keyless Fake echo mints it; the pin is what matters).
    let runtime = runtime_with_env(
        config_dir.clone(),
        provider_config(ProviderId::Fake, "deepseek-v4-pro", false),
        Some(provider_env(&[])),
    );
    let (session_id, _, _) = runtime
        .create_session_with_model(
            ".",
            None,
            Some(("deepseek-v4-pro".into(), "deepseek".into())),
        )
        .unwrap();

    // Turn 2: the same session, but now the primary is a degraded deepseek
    // that reroutes to fake-ok. The stored pin must survive; effective must
    // report the fallback.
    let runtime2 = runtime_with_env(
        config_dir.clone(),
        provider_config(ProviderId::DeepSeek, "deepseek-v4-pro", false),
        Some(provider_env(&[("OCEAN_PROVIDER_FALLBACK", "fake-ok")])),
    );
    let res2 = runtime2
        .prompt(
            prompt_req("again", Some(session_id)),
            PromptControl::yolo(false),
        )
        .await;
    assert!(res2.ok, "{}", res2.stderr);
    let detail2 = runtime2.session_detail(session_id).expect("detail");
    assert_eq!(
        detail2.model, "deepseek-v4-pro",
        "a resumed reroute must NOT overwrite the pinned model"
    );
    assert_eq!(detail2.provider, "deepseek");
    assert_eq!(detail2.effective_model.as_deref(), Some("fake-ok"));
    assert_eq!(detail2.effective_provider.as_deref(), Some("fake"));
    assert_eq!(
        detail2.requested_model.as_deref(),
        Some("deepseek-v4-pro"),
        "requested_model must keep the original request"
    );

    let _ = std::fs::remove_dir_all(config_dir);
}

// A second-stage (pre-stream) reroute must preserve the operator's ORIGINAL
// request: selection-time A→B, then B fails pre-stream and falls to C; the
// record must still describe A (not B→C).
#[tokio::test]
async fn second_reroute_preserves_original_requested_model() {
    let config_dir = temp_config_dir("failover-second-reroute");
    // A = deepseek (degraded, no key). B = claude-opus-4-7 (ready with an
    // OAuth bearer) which then 429s pre-stream. C = fake-ok.
    let env = provider_env(&[
        ("OCEAN_PROVIDER_FALLBACK", "claude-opus-4-7, fake-ok"),
        ("CLAUDE_CODE_ACCESS_TOKEN", "cc-bearer"),
    ]);
    let mut runtime = runtime_with_env(
        config_dir.clone(),
        provider_config(ProviderId::DeepSeek, "deepseek-v4-pro", false),
        Some(env),
    );
    runtime.test_dispatch_status.insert("claude-code", 429);

    let res = runtime
        .prompt(prompt_req("hello", None), PromptControl::yolo(false))
        .await;
    assert!(res.ok, "second reroute should succeed: {}", res.stderr);
    let detail = runtime
        .session_detail(res.session_id.expect("session id"))
        .expect("session detail");

    // The durable pin is the operator's ORIGINAL requested route (A), while
    // the separate effective fields report what actually answered (C =
    // fake-ok). The pin follows the original request across BOTH reroute
    // stages — selection-time and pre-stream.
    assert_eq!(detail.model, "deepseek-v4-pro");
    assert_eq!(detail.provider, "deepseek");
    assert_eq!(detail.effective_model.as_deref(), Some("fake-ok"));
    assert_eq!(detail.effective_provider.as_deref(), Some("fake"));
    // F4: the operator asked for deepseek, so the record must keep A — not
    // overwrite it with B (claude-opus-4-7) when B fails pre-stream.
    assert_eq!(detail.requested_model.as_deref(), Some("deepseek-v4-pro"));
    assert_eq!(detail.reroute_reason.as_deref(), Some("rate limited"));

    let _ = std::fs::remove_dir_all(config_dir);
}

// (a) REAL execution path: turn 1 is a pre-stream 429 on a credentialed
// deepseek primary (failover to fake-ok); turn 2 replays exactly what the
// daemon does next — reads the persisted pin, resolves it through
// `with_model_id`, and runs the REAL loop (`run_prompt`) with a scripted
// successful provider. The pin must still be the original deepseek, NOT
// the fallback — proving a failover never becomes the durable selection.
#[tokio::test]
async fn rerouted_real_turn_does_not_pin_the_fallback_for_the_next_turn() {
    let config_dir = temp_config_dir("real-reroute-not-durable");
    let env = provider_env(&[("OCEAN_PROVIDER_FALLBACK", "fake-ok")]);

    // Turn 1: credentialed deepseek primary is READY at selection, enters
    // the real loop, then 429s pre-stream → reroutes to fake-ok.
    let mut runtime = runtime_with_env(
        config_dir.clone(),
        provider_config(ProviderId::DeepSeek, "deepseek-v4-pro", true),
        Some(env),
    );
    runtime.test_dispatch_status.insert("deepseek", 429);
    let res = runtime
        .prompt(prompt_req("hello", None), PromptControl::yolo(false))
        .await;
    assert!(res.ok, "{}", res.stderr);
    let session_id = res.session_id.expect("session id");
    let detail = runtime.session_detail(session_id).expect("detail");
    assert_eq!(detail.model, "deepseek-v4-pro");
    assert_eq!(detail.provider, "deepseek");
    assert_eq!(detail.effective_model.as_deref(), Some("fake-ok"));
    assert_eq!(detail.requested_model.as_deref(), Some("deepseek-v4-pro"));
    assert_eq!(detail.reroute_reason.as_deref(), Some("rate limited"));

    // Turn 2: daemon-equivalent resume. The global model is now fake-ok
    // (if the pin had been lost, this is what would run); the daemon
    // instead resolves the persisted pin and passes it as the turn's
    // model override. A scripted provider completes the REAL loop without
    // network, so this exercises `run_prompt` persistence end to end.
    let mut runtime2 = runtime_with_env(
        config_dir.clone(),
        provider_config(ProviderId::Fake, "fake-ok", false),
        Some(provider_env(&[("OCEAN_DEEPSEEK_API_KEY", "test-secret")])),
    );
    let completion = scripted_assistant("done");
    runtime2.test_turn_provider = Some(TestCompactProvider(Arc::new(ScriptedTurnProvider {
        calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        rounds: vec![vec![ocean_protocol::AssistantMessageEvent::Done {
            reason: ocean_protocol::StopReason::Stop,
            message: completion,
        }]],
    })));
    let res2 = runtime2
        .prompt(
            prompt_req("again", Some(session_id)),
            PromptControl::yolo(false).with_model_id(Some("deepseek/deepseek-v4-pro".into())),
        )
        .await;
    assert!(res2.ok, "{}", res2.stderr);
    let detail2 = runtime2.session_detail(session_id).expect("detail");
    assert_eq!(
        detail2.model, "deepseek-v4-pro",
        "the next turn must still select the originally pinned model, not the fallback"
    );
    assert_eq!(detail2.provider, "deepseek");
    assert_eq!(detail2.effective_model.as_deref(), Some("deepseek-v4-pro"));
    assert_eq!(detail2.effective_provider.as_deref(), Some("deepseek"));
    assert_eq!(detail2.requested_model, None);
    assert_eq!(detail2.reroute_reason, None);

    let _ = std::fs::remove_dir_all(config_dir);
}

// (a2) REAL selection path: a SELECTION-TIME reroute CREATES the session
// (primary keyless/degraded before the turn starts). Once the primary is
// healthy again, the NEXT turn must re-select the PRIMARY model+provider,
// resolved exactly as the daemon does: `session_model_config_optional` →
// `is_session_pinned` filter → `model_spec()` override. If the creation
// pin had been minted from the fallback (fake-ok), `is_session_pinned`
// would be false and the daemon would run the global fake-ok forever.
#[tokio::test]
async fn selection_reroute_created_session_reselects_primary_next_turn() {
    let config_dir = temp_config_dir("selection-reroute-creation-reselect");

    // Turn 1: keyless deepseek primary is DEGRADED at selection → the turn
    // reroutes to fake-ok and CREATES the session on the fallback.
    let env = provider_env(&[("OCEAN_PROVIDER_FALLBACK", "fake-ok")]);
    let runtime = runtime_with_env(
        config_dir.clone(),
        provider_config(ProviderId::DeepSeek, "deepseek-v4-pro", false),
        Some(env),
    );
    let res = runtime
        .prompt(prompt_req("hello", None), PromptControl::yolo(false))
        .await;
    assert!(res.ok, "{}", res.stderr);
    let session_id = res.session_id.expect("session id");

    // The creation pin is the REQUESTED route, not the substitute that ran.
    let detail = runtime.session_detail(session_id).expect("detail");
    assert_eq!(detail.model, "deepseek-v4-pro");
    assert_eq!(detail.provider, "deepseek");
    assert_eq!(detail.effective_model.as_deref(), Some("fake-ok"));
    assert_eq!(detail.effective_provider.as_deref(), Some("fake"));

    // Turn 2: the primary is HEALTHY again (env credential); the daemon's
    // global selection is now fake-ok — exactly what would run forever if
    // the pin had been minted from the fallback. Resolve the turn's model
    // through the real daemon selection path.
    let env2 = provider_env(&[("DEEPSEEK_API_KEY", "hermetic-test-key")]);
    let mut runtime2 = runtime_with_env(
        config_dir.clone(),
        provider_config(ProviderId::Fake, "fake-ok", false),
        Some(env2),
    );
    let (_global_provider, global_model) = runtime2.current_model();
    assert_eq!(global_model, "fake-ok");
    let config = runtime2
        .session_model_config_optional(session_id)
        .expect("session config read")
        .expect("session exists");
    assert!(
        config.is_session_pinned(&global_model),
        "the requested-route creation pin must read as a pin (revision-zero \
         model-difference fallback): model={} global={}",
        config.model,
        global_model
    );
    let override_spec = config.model_spec();
    assert_eq!(override_spec, "deepseek/deepseek-v4-pro");

    // A scripted provider completes the REAL loop on the recovered primary
    // without network.
    let completion = scripted_assistant("done");
    runtime2.test_turn_provider = Some(TestCompactProvider(Arc::new(ScriptedTurnProvider {
        calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        rounds: vec![vec![ocean_protocol::AssistantMessageEvent::Done {
            reason: ocean_protocol::StopReason::Stop,
            message: completion,
        }]],
    })));
    let res2 = runtime2
        .prompt(
            prompt_req("again", Some(session_id)),
            PromptControl::yolo(false).with_model_id(Some(override_spec)),
        )
        .await;
    assert!(res2.ok, "{}", res2.stderr);
    let detail2 = runtime2.session_detail(session_id).expect("detail");
    assert_eq!(
        detail2.model, "deepseek-v4-pro",
        "the next turn must keep the requested-route pin"
    );
    assert_eq!(detail2.provider, "deepseek");
    assert_eq!(
        detail2.effective_model.as_deref(),
        Some("deepseek-v4-pro"),
        "the next turn must RUN on the recovered primary, not the global fallback"
    );
    assert_eq!(detail2.effective_provider.as_deref(), Some("deepseek"));
    assert_eq!(detail2.requested_model, None);
    assert_eq!(detail2.reroute_reason, None);

    let _ = std::fs::remove_dir_all(config_dir);
}

// (a3) REAL selection path, pre-stream site: a credentialed primary 429s
// pre-stream on the turn that CREATES the session (failover to fake-ok).
// The next turn must re-select the PRIMARY through the same daemon path
// (`is_session_pinned` → `model_spec`), proving the pre-stream reroute
// site's creation pin is also the requested route.
#[tokio::test]
async fn pre_stream_reroute_created_session_reselects_primary_next_turn() {
    let config_dir = temp_config_dir("prestream-reroute-creation-reselect");

    // Turn 1: credentialed deepseek primary is READY at selection, enters
    // the real loop, then 429s pre-stream → reroutes to fake-ok.
    let env = provider_env(&[("OCEAN_PROVIDER_FALLBACK", "fake-ok")]);
    let mut runtime = runtime_with_env(
        config_dir.clone(),
        provider_config(ProviderId::DeepSeek, "deepseek-v4-pro", true),
        Some(env),
    );
    runtime.test_dispatch_status.insert("deepseek", 429);
    let res = runtime
        .prompt(prompt_req("hello", None), PromptControl::yolo(false))
        .await;
    assert!(res.ok, "{}", res.stderr);
    let session_id = res.session_id.expect("session id");

    // The creation pin is the REQUESTED route even though the reroute was
    // decided pre-stream, after the session was first persisted.
    let detail = runtime.session_detail(session_id).expect("detail");
    assert_eq!(detail.model, "deepseek-v4-pro");
    assert_eq!(detail.provider, "deepseek");
    assert_eq!(detail.effective_model.as_deref(), Some("fake-ok"));
    assert_eq!(detail.reroute_reason.as_deref(), Some("rate limited"));

    // Turn 2: primary healthy again (env credential), global selection
    // fake-ok; resolve the override through the daemon selection path.
    let env2 = provider_env(&[("DEEPSEEK_API_KEY", "hermetic-test-key")]);
    let mut runtime2 = runtime_with_env(
        config_dir.clone(),
        provider_config(ProviderId::Fake, "fake-ok", false),
        Some(env2),
    );
    let (_global_provider, global_model) = runtime2.current_model();
    assert_eq!(global_model, "fake-ok");
    let config = runtime2
        .session_model_config_optional(session_id)
        .expect("session config read")
        .expect("session exists");
    assert!(
        config.is_session_pinned(&global_model),
        "the pre-stream reroute's creation pin must read as a pin: model={} global={}",
        config.model,
        global_model
    );
    assert_eq!(config.model_spec(), "deepseek/deepseek-v4-pro");

    let completion = scripted_assistant("done");
    runtime2.test_turn_provider = Some(TestCompactProvider(Arc::new(ScriptedTurnProvider {
        calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        rounds: vec![vec![ocean_protocol::AssistantMessageEvent::Done {
            reason: ocean_protocol::StopReason::Stop,
            message: completion,
        }]],
    })));
    let res2 = runtime2
        .prompt(
            prompt_req("again", Some(session_id)),
            PromptControl::yolo(false).with_model_id(Some(config.model_spec())),
        )
        .await;
    assert!(res2.ok, "{}", res2.stderr);
    let detail2 = runtime2.session_detail(session_id).expect("detail");
    assert_eq!(detail2.model, "deepseek-v4-pro");
    assert_eq!(detail2.provider, "deepseek");
    assert_eq!(
        detail2.effective_model.as_deref(),
        Some("deepseek-v4-pro"),
        "the next turn must RUN on the recovered primary, not the fallback"
    );
    assert_eq!(detail2.effective_provider.as_deref(), Some("deepseek"));
    assert_eq!(detail2.requested_model, None);
    assert_eq!(detail2.reroute_reason, None);

    let _ = std::fs::remove_dir_all(config_dir);
}

// (c) SELECTION-TIME reroute with the SAME model id on a DIFFERENT provider
// (claude-code/claude-opus-5-5 → anthropic/claude-opus-5-5). Model-id-only
// comparison missed this class entirely: no reroute recorded, no event, and
// the creation pin fell to the ordinary constructor (protocol provider
// "anthropic"). Detection must use the (provider, model) ROUTE pair, and
// because the event's requested/effective model strings would be identical,
// they are provider-qualified so the event still says something.
#[tokio::test]
async fn same_model_cross_provider_reroute_is_recorded_and_pins_requested_route() {
    let config_dir = temp_config_dir("same-model-cross-provider-reroute");

    // Keyless claude-code primary → DEGRADED at selection; the only fallback
    // is the SAME model id through the direct anthropic API route (ready
    // via ANTHROPIC_API_KEY). `provider/model` split aliases are valid
    // OCEAN_PROVIDER_FALLBACK entries, so this is pure configuration.
    let env = provider_env(&[
        ("OCEAN_PROVIDER_FALLBACK", "anthropic/claude-opus-5-5"),
        ("ANTHROPIC_API_KEY", "hermetic-test-key"),
    ]);
    let mut runtime = runtime_with_env(
        config_dir.clone(),
        provider_config(ProviderId::ClaudeCode, "claude-opus-5-5", false),
        Some(env),
    );

    // The fallback runs the REAL loop; a scripted provider completes it
    // without network.
    let mut completion = scripted_assistant("done");
    completion.model = "anthropic".into();
    runtime.test_turn_provider = Some(TestCompactProvider(Arc::new(ScriptedTurnProvider {
        calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        rounds: vec![vec![ocean_protocol::AssistantMessageEvent::Done {
            reason: ocean_protocol::StopReason::Stop,
            message: completion,
        }]],
    })));

    // Capture the event stream so the ModelRerouted emission is asserted,
    // not just inferred from the session record.
    let (event_tx, mut event_rx) = mpsc::unbounded_channel();
    let res = runtime
        .prompt(
            prompt_req("hello", None),
            PromptControl::yolo(false).with_event_sink(event_tx),
        )
        .await;
    assert!(
        res.ok,
        "same-model rerouted turn should succeed: {}",
        res.stderr
    );
    let session_id = res.session_id.expect("session id");
    let detail = runtime.session_detail(session_id).expect("session detail");

    // The reroute IS a reroute even though the model id is unchanged: the
    // requested route (claude-code) differs from the route that ran
    // (anthropic). The record must show requested model + fixed reason
    // class, and the creation pin must be the REQUESTED route.
    assert_eq!(
        detail.requested_model.as_deref(),
        Some("claude-opus-5-5"),
        "a same-model cross-provider reroute must record requested_model"
    );
    assert_eq!(
        detail.reroute_reason.as_deref(),
        Some("provider degraded at selection (missing credential or not ready)"),
        "the reroute reason must be the fixed selection-time class"
    );
    assert_eq!(detail.model, "claude-opus-5-5");
    assert_eq!(
        detail.provider, "claude-code",
        "the creation pin must be the REQUESTED route's provider, not the fallback's"
    );
    assert_eq!(detail.effective_model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(detail.effective_provider.as_deref(), Some("anthropic"));

    // The event must have fired, with provider-qualified strings — a bare
    // "claude-opus-5-5 → claude-opus-5-5" would read as a no-op.
    let mut reroute: Option<(String, String)> = None;
    while let Ok(event) = event_rx.try_recv() {
        if let AgentEvent::ModelRerouted {
            requested,
            effective,
            ..
        } = event
        {
            reroute = Some((requested, effective));
        }
    }
    let (requested, effective) = reroute.expect("a ModelRerouted event must be emitted");
    assert_eq!(requested, "claude-code/claude-opus-5-5");
    assert_eq!(effective, "anthropic/claude-opus-5-5");
    let reason = detail.reroute_reason.unwrap();
    let notice = ocean_agent_sdk::notices::model_rerouted(&requested, &effective, &reason);
    assert_eq!(
        notices(&runtime, session_id),
        ["user", &notice, "assistant"]
    );

    let _ = std::fs::remove_dir_all(config_dir);
}

// (d) PRE-STREAM reroute on the turn that CREATES a session whose primary
// is a claude-code OAuth route. The accepted-user checkpoint persists the
// session BEFORE the provider call, so the ordinary constructor decides the
// pin — and it used to store the wire model's PROTOCOL provider
// ("anthropic") instead of the ROUTE ("claude-code"). The next turn's
// daemon-equivalent selection must then resolve the claude-code route.
#[tokio::test]
async fn claude_code_pre_stream_failover_creates_session_with_route_pin() {
    let config_dir = temp_config_dir("claude-code-prestream-creation-route");

    // Turn 1: credentialed claude-code primary is READY at selection,
    // enters the real loop, persists the accepted-user checkpoint, then
    // 429s pre-stream → reroutes to fake-ok.
    // Claude Code routes are re-read from the turn's env, so the primary's
    // credential must be in it for the primary to be ready at selection.
    let env = provider_env(&[
        ("OCEAN_PROVIDER_FALLBACK", "fake-ok"),
        ("CLAUDE_CODE_ACCESS_TOKEN", "cc-bearer"),
    ]);
    let mut runtime = runtime_with_env(
        config_dir.clone(),
        provider_config(ProviderId::ClaudeCode, "claude-opus-5-5", true),
        Some(env),
    );
    runtime.test_dispatch_status.insert("claude-code", 429);
    let res = runtime
        .prompt(prompt_req("hello", None), PromptControl::yolo(false))
        .await;
    assert!(
        res.ok,
        "pre-stream rerouted turn should succeed: {}",
        res.stderr
    );
    let session_id = res.session_id.expect("session id");

    // The pin the checkpoint wrote is the ROUTE the operator selected
    // (claude-code), not the wire model's protocol provider (anthropic).
    let detail = runtime.session_detail(session_id).expect("detail");
    assert_eq!(detail.model, "claude-opus-5-5");
    assert_eq!(
        detail.provider, "claude-code",
        "ordinary creation must pin the selection ROUTE, not the protocol provider"
    );
    assert_eq!(detail.requested_model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(detail.reroute_reason.as_deref(), Some("rate limited"));
    assert_eq!(detail.effective_model.as_deref(), Some("fake-ok"));
    assert_eq!(detail.effective_provider.as_deref(), Some("fake"));

    // Turn 2: the claude-code credential is healthy again and the daemon's
    // global selection is fake-ok — exactly what would run forever if the
    // pin were wrong or absent. Resolve the turn's model exactly as the
    // daemon does: session_model_config_optional → is_session_pinned →
    // model_spec() override.
    let env2 = provider_env(&[("CLAUDE_CODE_ACCESS_TOKEN", "cc-bearer")]);
    let mut runtime2 = runtime_with_env(
        config_dir.clone(),
        provider_config(ProviderId::Fake, "fake-ok", false),
        Some(env2),
    );
    let (_global_provider, global_model) = runtime2.current_model();
    assert_eq!(global_model, "fake-ok");
    let config = runtime2
        .session_model_config_optional(session_id)
        .expect("session config read")
        .expect("session exists");
    assert!(
        config.is_session_pinned(&global_model),
        "the route pin must read as a pin: model={} global={}",
        config.model,
        global_model
    );
    assert_eq!(
        config.model_spec(),
        "claude-code/claude-opus-5-5",
        "the pin must resolve through the claude-code route, not anthropic"
    );

    // A scripted provider completes the REAL loop on the recovered route
    // without network.
    let mut completion = scripted_assistant("done");
    completion.model = "anthropic".into();
    runtime2.test_turn_provider = Some(TestCompactProvider(Arc::new(ScriptedTurnProvider {
        calls: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        rounds: vec![vec![ocean_protocol::AssistantMessageEvent::Done {
            reason: ocean_protocol::StopReason::Stop,
            message: completion,
        }]],
    })));
    let res2 = runtime2
        .prompt(
            prompt_req("again", Some(session_id)),
            PromptControl::yolo(false).with_model_id(Some(config.model_spec())),
        )
        .await;
    assert!(
        res2.ok,
        "next turn on the recovered route should succeed: {}",
        res2.stderr
    );
    let detail2 = runtime2.session_detail(session_id).expect("detail");
    assert_eq!(detail2.model, "claude-opus-5-5");
    assert_eq!(detail2.provider, "claude-code");
    assert_eq!(
        detail2.effective_provider.as_deref(),
        Some("claude-code"),
        "the next turn must RUN on the claude-code route the pin resolved"
    );
    assert_eq!(detail2.effective_model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(detail2.requested_model, None);
    assert_eq!(detail2.reroute_reason, None);

    let _ = std::fs::remove_dir_all(config_dir);
}

// A READY primary passes straight through selection-time failover untouched —
// failover must never perturb the happy path.
#[test]
fn selection_failover_passes_a_ready_primary_through_unchanged() {
    let ready = state_from_provider_config(provider_config(
        ProviderId::DeepSeek,
        "deepseek-v4-pro",
        true,
    ));
    let env = provider_env(&[("ANTHROPIC_API_KEY", "sk-ant")]);
    let out = AgentRuntime::resolve_turn_state_with_failover(
        ready.clone(),
        &env,
        &PromptControl::yolo(false),
        None,
    )
    .expect("ready primary must resolve");
    assert_eq!(
        out.provider_config.selection.provider,
        ProviderId::DeepSeek,
        "a ready primary must not be rerouted"
    );
    assert_eq!(out.provider_config.selection.model, "deepseek-v4-pro");
}

// A DEGRADED primary (no credential) with a ready alternate in the env routes
// the turn to that alternate. This is the core OCEAN-275 behavior at the
// agent-wiring level: degraded → routed to a ready provider, not failed.
#[test]
fn selection_failover_routes_degraded_primary_to_ready_alternate() {
    // Primary deepseek has no credential here (degraded), but a Claude Code
    // OAuth bearer is present.
    let degraded = state_from_provider_config(provider_config(
        ProviderId::DeepSeek,
        "deepseek-v4-pro",
        false,
    ));
    let env = provider_env(&[
        ("CLAUDE_CODE_ACCESS_TOKEN", "cc-bearer"),
        ("OCEAN_PROVIDER_FALLBACK", "claude-sonnet-5-6"),
    ]);
    let out = AgentRuntime::resolve_turn_state_with_failover(
        degraded,
        &env,
        &PromptControl::yolo(false),
        None,
    )
    .expect("a ready alternate must be selected");
    assert_eq!(
        out.provider_config.selection.provider,
        ProviderId::ClaudeCode,
        "degraded primary must route to the ready claude-code alternate"
    );
    assert!(
        AgentRuntime::preflight_error_for(&out).is_none(),
        "the chosen alternate must itself be ready"
    );
}

// Cursor, Grok Build and Antigravity are programs. One that does not say in time
// who is signed in may only be slow, so it is tried if nothing else can answer.
#[test]
fn a_program_that_gave_no_answer_is_tried_when_nothing_else_is_ready() {
    use ocean_providers::ProviderConfigError;

    let grok = state_from_provider_config(provider_config(ProviderId::Grok, "grok-4.7", false));
    let mut readiness = grok.provider_config.readiness();
    let any = || PromptControl::yolo(false);
    let choose = |readiness: &ProviderReadiness, control: PromptControl, vars: &[(&str, &str)]| {
        let env = provider_env(vars);
        AgentRuntime::stand_in_for(grok.clone(), readiness, &env, &control, None)
            .map(|state| state.provider_config.selection.provider)
    };
    let claude = [
        ("CLAUDE_CODE_ACCESS_TOKEN", "cc-bearer"),
        ("OCEAN_PROVIDER_FALLBACK", "claude-sonnet-5-6"),
    ];
    let provider = String::from("grok");
    readiness.ok = false;
    readiness.error = Some(ProviderConfigError::NativeCliNoAnswer { provider });
    let claude_code = Ok(ProviderId::ClaudeCode);
    assert_eq!(choose(&readiness, any(), &claude), claude_code);
    assert_eq!(choose(&readiness, any(), &[]), Ok(ProviderId::Grok));
    // Whoever asked for this model alone still gets it.
    let mut exact = any();
    exact.exact_model = true;
    assert_eq!(choose(&readiness, exact, &claude), Ok(ProviderId::Grok));

    let provider = String::from("grok");
    readiness.error = Some(ProviderConfigError::NativeCliUnavailable { provider });
    assert!(choose(&readiness, any(), &[]).is_err());
}

// A degraded primary with NO ready alternate anywhere yields a clear
// "all providers degraded" error — never a silent hang or a bare
// single-provider message.
#[test]
fn selection_failover_errors_clearly_when_all_providers_degraded() {
    let degraded = state_from_provider_config(provider_config(
        ProviderId::DeepSeek,
        "deepseek-v4-pro",
        false,
    ));
    // No credentials for any alternate.
    let env = provider_env(&[]);
    let err = AgentRuntime::resolve_turn_state_with_failover(
        degraded,
        &env,
        &PromptControl::yolo(false),
        None,
    )
    .expect_err("no ready provider anywhere must be an error");
    assert!(
        err.contains("all providers degraded"),
        "error must name the all-degraded condition, got: {err}"
    );
    // It also names the override knob so the operator knows the lever.
    assert!(err.contains(ocean_providers::ENV_PROVIDER_FALLBACK));
}

// The env override steers WHICH alternate selection-time failover picks.
#[test]
fn selection_failover_honors_env_override_order() {
    let degraded = state_from_provider_config(provider_config(
        ProviderId::Google,
        "gemini-2.0-flash",
        false,
    ));
    // Both deepseek and anthropic are credentialed; override puts deepseek
    // first, so it must win over the default anthropic-first order.
    let env = provider_env(&[
        (
            "OCEAN_PROVIDER_FALLBACK",
            "deepseek-v4-pro, claude-opus-4-7",
        ),
        ("ANTHROPIC_API_KEY", "sk-ant"),
        ("OCEAN_DEEPSEEK_API_KEY", "ds-secret"),
    ]);
    let out = AgentRuntime::resolve_turn_state_with_failover(
        degraded,
        &env,
        &PromptControl::yolo(false),
        None,
    )
    .unwrap();
    assert_eq!(out.provider_config.selection.provider, ProviderId::DeepSeek);
}

/// Rests the login `token` of `provider`, or ends the rest.
fn set_refused(config_dir: &Path, provider: &ProviderId, token: &str, refused: bool) {
    let health = HealthStore::in_config_dir(config_dir);
    let login = LoginKey::new(provider, &SecretString::new(token).unwrap());
    let now = ocean_protocol::now_ms() / 1_000;
    if refused {
        let seen = RefusalObservation {
            reason: UnreadyReason::Unauthenticated,
            ready_again_at: None,
        };
        health.refused(&login, None, seen, now).unwrap();
    } else {
        health.succeeded(&login, "any", now).unwrap();
    }
}

#[test]
fn provider_refusal_keeps_a_login_from_standing_in_but_not_from_an_explicit_turn() {
    let dir = tempfile::tempdir().unwrap();
    let select = |primary: (ProviderId, &str, bool), order: &str| {
        let env = provider_env(&[
            ("OCEAN_CONFIG_DIR", dir.path().to_str().unwrap()),
            ("OCEAN_PROVIDER_FALLBACK", order),
            ("CLAUDE_CODE_ACCESS_TOKEN", "test-secret"),
        ]);
        let (provider, model, ready) = primary;
        AgentRuntime::resolve_turn_state_with_failover(
            state_from_provider_config(provider_config(provider, model, ready)),
            &env,
            &PromptControl::yolo(false),
            None,
        )
        .map(|state| state.provider_config.selection.provider)
    };
    let degraded = || (ProviderId::DeepSeek, "deepseek-v4-pro", false);
    let order = "claude-fable-5-1, fake-ok";

    set_refused(dir.path(), &ProviderId::ClaudeCode, "test-secret", true);
    assert_eq!(select(degraded(), order), Ok(ProviderId::Fake));
    let explicit = (ProviderId::ClaudeCode, "claude-fable-5-1", true);
    assert_eq!(select(explicit, order), Ok(ProviderId::ClaudeCode));
    let error = select(degraded(), "claude-fable-5-1").unwrap_err();
    assert!(error.contains("all providers degraded"));
    assert!(error.contains(ocean_providers::ENV_PROVIDER_FALLBACK));

    set_refused(dir.path(), &ProviderId::ClaudeCode, "test-secret", false);
    assert_eq!(select(degraded(), order), Ok(ProviderId::ClaudeCode));
}

/// A native CLI can have changed files before it reports a spent account. The turn
/// moves on only when the program refused before it did anything.
#[tokio::test]
async fn a_spent_native_cli_hands_over_only_before_its_first_step() {
    #[derive(Clone, Copy, PartialEq)]
    enum Got {
        Nothing,
        Launch,
        Step,
        Tokens,
    }
    struct SpentCli {
        error: &'static str,
        got: Got,
    }
    #[async_trait]
    impl ocean_protocol::Provider for SpentCli {
        async fn stream(
            &self,
            _model: &ocean_protocol::Model,
            _ctx: &ocean_protocol::Context,
            _options: &ocean_protocol::StreamOptions,
        ) -> ocean_protocol::Result<ocean_protocol::AssistantMessageEventStream> {
            let error = ocean_protocol::Error::Other(self.error.into());
            if self.got == Got::Nothing {
                return Err(error);
            }
            let start = |id: &str| ocean_protocol::AssistantMessageEvent::NativeToolStart {
                id: id.into(),
                name: "fixture".into(),
                arguments: serde_json::json!({}),
            };
            let mut events = vec![Ok(ocean_protocol::AssistantMessageEvent::NativeRun)];
            match self.got {
                Got::Step => events.push(Ok(start("edit-1"))),
                Got::Tokens => {
                    let usage = ocean_protocol::Usage {
                        output: 5,
                        ..Default::default()
                    };
                    events.push(Ok(ocean_protocol::AssistantMessageEvent::NativeProgress {
                        usage,
                    }));
                }
                Got::Nothing | Got::Launch => {}
            }
            events.push(Err(error));
            Ok(Box::pin(futures::stream::iter(events)))
        }
    }

    for error in [
        "native CLI usage balance exhausted (status 402 Payment Required)",
        "antigravity quota exhausted; resets in 4h",
    ] {
        for (got, moves_on) in [
            (Got::Nothing, true),
            (Got::Launch, true),
            (Got::Step, false),
            (Got::Tokens, false),
        ] {
            let mut runtime = provider_refusal_runtime(
                "spent-native-cli",
                provider_env(&[("OCEAN_PROVIDER_FALLBACK", "fake-ok")]),
            );
            runtime.test_turn_provider =
                Some(TestCompactProvider(Arc::new(SpentCli { error, got })));
            let result = runtime
                .prompt(
                    provider_refusal_prompt(&runtime),
                    PromptControl::yolo(false),
                )
                .await;
            assert_eq!(result.ok, moves_on, "{}", result.stderr);
            assert_eq!(
                runtime.test_dispatch_attempts.lock().unwrap().len(),
                1 + usize::from(moves_on),
                "{error}"
            );
            std::fs::remove_dir_all(&runtime.config_dir).unwrap();
        }
    }
}

#[tokio::test]
async fn provider_refusal_primary_dispatch_is_excluded_from_later_availability_fallback() {
    let mut runtime = provider_refusal_runtime(
        "refusal-primary",
        provider_env(&[
            ("OCEAN_PROVIDER_FALLBACK", "gemini-2.0-flash, fake-ok"),
            ("GOOGLE_API_KEY", "test-secret"),
        ]),
    );
    runtime
        .test_dispatch_status
        .insert(ProviderId::Google.as_str(), 401);
    let refused = runtime
        .prompt(
            provider_refusal_prompt(&runtime),
            PromptControl::yolo(false).without_tools(),
        )
        .await;
    assert!(refused.ok, "{}", refused.stderr);
    *runtime.state.write().unwrap() = state_from_provider_config(provider_config(
        ProviderId::DeepSeek,
        "deepseek-v4-pro",
        true,
    ));
    runtime
        .test_dispatch_status
        .insert(ProviderId::DeepSeek.as_str(), 503);
    let later = runtime
        .prompt(
            provider_refusal_prompt(&runtime),
            PromptControl::yolo(false).without_tools(),
        )
        .await;
    assert!(
        later.ok,
        "unrefused fake fallback must serve: {}",
        later.stderr
    );
    assert_eq!(
        *runtime.test_dispatch_attempts.lock().unwrap(),
        ["google", "fake", "deepseek", "fake"]
    );
    assert_eq!(runtime.fallback_providers(), ["fake/fake-ok"]);
    let detail = runtime.session_detail(later.session_id.unwrap()).unwrap();
    assert_eq!(
        detail
            .transcript
            .iter()
            .filter(|entry| entry.role == "user")
            .count(),
        1
    );
    std::fs::remove_dir_all(&runtime.config_dir).unwrap();
}

#[tokio::test]
async fn provider_refusal_alternate_dispatch_is_excluded_from_the_next_turn() {
    let mut runtime = provider_refusal_runtime(
        "refusal-alternate",
        provider_env(&[
            ("OCEAN_PROVIDER_FALLBACK", "claude-fable-5-1, fake-ok"),
            ("CLAUDE_CODE_ACCESS_TOKEN", "synthetic-bearer"),
        ]),
    );
    runtime
        .test_dispatch_status
        .insert(ProviderId::Google.as_str(), 503);
    runtime
        .test_dispatch_status
        .insert(ProviderId::ClaudeCode.as_str(), 401);
    let third = runtime
        .prompt(
            provider_refusal_prompt(&runtime),
            PromptControl::yolo(false).without_tools(),
        )
        .await;
    assert!(third.ok, "the third route serves: {}", third.stderr);
    assert_eq!(
        *runtime.test_dispatch_attempts.lock().unwrap(),
        ["google", "claude-code", "fake"]
    );
    assert_eq!(runtime.fallback_providers(), ["fake/fake-ok"]);

    let served = runtime
        .prompt(
            provider_refusal_prompt(&runtime),
            PromptControl::yolo(false).without_tools(),
        )
        .await;
    assert!(
        served.ok,
        "next turn must skip the refused alternate: {}",
        served.stderr
    );
    assert_eq!(
        *runtime.test_dispatch_attempts.lock().unwrap(),
        ["google", "claude-code", "fake", "google", "fake"]
    );
    let detail = runtime.session_detail(served.session_id.unwrap()).unwrap();
    assert_eq!(
        detail
            .transcript
            .iter()
            .filter(|entry| entry.role == "user")
            .count(),
        1
    );
    std::fs::remove_dir_all(&runtime.config_dir).unwrap();
}

// `failover_eligible`: a pre-stream availability failure (nothing streamed +
// transient cause) IS eligible.
#[test]
fn failover_eligible_for_prestream_availability_error() {
    let err: anyhow::Error = TurnFailure {
        stdout: String::new(),
        stderr: String::new(),
        streamed_output: false,
        usage: TokenUsage::default(),
        model_rounds: 0,
        error: anyhow::Error::new(AgentError::Provider(ocean_protocol::Error::ProviderError {
            status: 503,
            body: "overloaded".into(),
        })),
    }
    .into();
    assert!(failover_eligible(&err));
}

// `failover_eligible`: once output streamed, the SAME availability error is
// NOT eligible — this is the mid-stream safety gate that prevents replaying
// tool side effects against a second provider.
#[test]
fn no_failover_after_output_streamed_even_on_availability_error() {
    let err: anyhow::Error = TurnFailure {
        stdout: String::new(),
        stderr: String::new(),
        streamed_output: true,
        usage: TokenUsage::default(),
        model_rounds: 0,
        error: anyhow::Error::new(AgentError::Provider(ocean_protocol::Error::ProviderError {
            status: 503,
            body: "overloaded".into(),
        })),
    }
    .into();
    assert!(
        !failover_eligible(&err),
        "a turn that already streamed must never fail over"
    );
}

// A reroute caused by a busy or silent local model reads "local model busy";
// any other 503 keeps "server error".
#[test]
fn reroute_reason_names_a_busy_local_model() {
    let failure = |status: u16, body: &str| -> anyhow::Error {
        TurnFailure {
            stdout: String::new(),
            stderr: String::new(),
            streamed_output: false,
            usage: TokenUsage::default(),
            model_rounds: 0,
            error: anyhow::Error::new(AgentError::Provider(ocean_protocol::Error::ProviderError {
                status,
                body: body.into(),
            })),
        }
        .into()
    };
    assert_eq!(
        reroute_reason_for(&failure(503, "local model unavailable: qwen is busy")),
        "local model busy"
    );
    assert_eq!(
        reroute_reason_for(&failure(503, "upstream overloaded")),
        "server error"
    );
}

// A spent account or a model outside the plan moves the turn to another
// provider, and the announced reason is a fixed word, never the body.
#[test]
fn a_spent_account_fails_over_with_a_fixed_reason() {
    for (status, body, reason) in [
        (429, "slow down", "rate limited"),
        (
            429,
            r#"{"error":{"type":"usage_limit_reached"}}"#,
            "usage limit reached",
        ),
        (402, "upstream text", "no balance"),
        (
            429,
            r#"{"error":{"type":"usage_not_included"}}"#,
            "model unavailable",
        ),
    ] {
        let err: anyhow::Error = TurnFailure {
            stdout: String::new(),
            stderr: String::new(),
            streamed_output: false,
            usage: TokenUsage::default(),
            model_rounds: 0,
            error: anyhow::Error::new(AgentError::Provider(ocean_protocol::Error::ProviderError {
                status,
                body: body.into(),
            })),
        }
        .into();
        assert!(failover_eligible(&err), "{status} {body}");
        assert_eq!(reroute_reason_for(&err), reason, "{status} {body}");
    }
}

// `failover_eligible`: a user/content error (4xx other than 429) is NOT
// eligible even pre-stream — it would fail identically on any provider.
#[test]
fn no_failover_on_user_error() {
    let err: anyhow::Error = TurnFailure {
        stdout: String::new(),
        stderr: String::new(),
        streamed_output: false,
        usage: TokenUsage::default(),
        model_rounds: 0,
        error: anyhow::Error::new(AgentError::Provider(ocean_protocol::Error::ProviderError {
            status: 400,
            body: "bad request".into(),
        })),
    }
    .into();
    assert!(!failover_eligible(&err));
}

// `failover_eligible`: a plain error that isn't a `TurnFailure` (e.g. a
// pre-stream session/config error) is conservatively NOT eligible.
#[test]
fn no_failover_for_non_turnfailure_errors() {
    let err = anyhow::anyhow!("session not found");
    assert!(!failover_eligible(&err));
}

/// The refusals that an earlier Ocean left behind count from the first turn on.
#[test]
fn a_new_runtime_takes_over_the_old_refusal_file() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("provider-refusals.json");
    let reset = ocean_protocol::now_ms() / 1_000 + 9_000;
    let refusals = serde_json::json!({
        "claude-code:0f": {
            "provider_wide": {
                "model": null,
                "reason": "quota_exhausted",
                "ready_again_at": reset
            },
            "models": {}
        }
    });
    std::fs::write(&old, refusals.to_string()).unwrap();
    persist_last_model(dir.path(), "fake/fake-ok");

    AgentRuntime::with_config_dir(dir.path().to_path_buf()).unwrap();
    assert!(!old.exists());
    let health = std::fs::read_to_string(dir.path().join("provider-health.json")).unwrap();
    assert!(health.contains(&reset.to_string()), "{health}");
}

/// The program keeps its login to itself. Its limits still count here, and no turn of
/// another provider may move to it.
#[tokio::test]
async fn a_native_cli_that_refused_for_its_quota_rests_until_the_reset() {
    let dir = tempfile::tempdir().unwrap();
    let mut model = Model::openai_compat("antigravity", "auto", "http://localhost", 10, 5);
    model.api = "native-cli".into();
    let options = ocean_protocol::StreamOptions {
        readiness_provider: Some("antigravity".into()),
        readiness_observer: Some(readiness_observer(
            dir.path(),
            ProviderId::Antigravity,
            true,
        )),
        ..Default::default()
    };
    let observe = async |event| {
        let events: ocean_protocol::AssistantMessageEventStream =
            Box::pin(futures::stream::iter([event]));
        let mut events = ocean_protocol::observe(&model, &options, Ok(events))
            .await
            .unwrap();
        futures::StreamExt::next(&mut events).await.unwrap().is_ok()
    };
    let health = HealthStore::in_config_dir(dir.path());
    let login = LoginKey::of_native_cli(&ProviderId::Antigravity);
    let now = ocean_protocol::now_ms() / 1_000;

    let spent = "antigravity quota exhausted; resets in 4h12m".to_owned();
    assert!(!observe(Err(ocean_protocol::Error::Other(spent))).await);
    let refusal = *health.table().resting(&login, "auto").expect("it rests");
    let rest = refusal.ready_again_at - now;
    assert_eq!(
        refusal.reason,
        ocean_providers::UnreadyReason::QuotaExhausted
    );
    assert!((15_120..=15_125).contains(&rest), "{rest}");

    let done = ocean_protocol::AssistantMessageEvent::Done {
        reason: ocean_protocol::StopReason::Stop,
        message: scripted_assistant("done"),
    };
    assert!(observe(Ok(done)).await);
    assert!(health.table().resting(&login, "auto").is_none());
    let file = std::fs::read_to_string(dir.path().join("provider-health.json")).unwrap();
    assert!(!file.contains("last_success"), "{file}");
}
