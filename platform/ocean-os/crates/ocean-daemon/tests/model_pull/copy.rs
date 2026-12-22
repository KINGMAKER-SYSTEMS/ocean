use super::*;
use axum::{
    body::Body,
    extract::State,
    routing::{get, post},
    Router,
};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// A model the stub serves: its `/api/show` body.
#[derive(Clone)]
struct StubModel {
    show: Value,
}

#[derive(Clone, Default)]
struct Stub {
    /// Models the stub serves, by name.
    models: Arc<Mutex<BTreeMap<String, StubModel>>>,
    /// What `/api/pull` adds, by name. Missing: "file does not exist".
    registry: Arc<Mutex<BTreeMap<String, StubModel>>>,
    /// `/api/create` bodies received.
    created: Arc<Mutex<Vec<Value>>>,
    /// Holds `/api/pull` open until set.
    release: Arc<AtomicBool>,
    /// `/api/create` answers with this status and error instead of creating.
    fail_create: Option<u16>,
}

/// Count of `/v1/models` answers the stub has given, across its instances.
/// `LocalModelDiscovery` caches per source URL, and each test stub binds a
/// fresh port, so a per-stub counter cannot be read reliably after a refresh.
static LIST_REQUESTS: AtomicUsize = AtomicUsize::new(0);

async fn listing(State(stub): State<Stub>) -> Json<Value> {
    LIST_REQUESTS.fetch_add(1, Ordering::SeqCst);
    let models = stub.models.lock().unwrap();
    Json(
        json!({"object": "list", "data": models.keys().map(|id| json!({"id": id, "object": "model"})).collect::<Vec<_>>()}),
    )
}

async fn tags(State(stub): State<Stub>) -> Json<Value> {
    let models = stub.models.lock().unwrap();
    Json(
        json!({"models": models.keys().map(|name| json!({"name": name, "digest": ""})).collect::<Vec<_>>()}),
    )
}

async fn show_route(State(stub): State<Stub>, Json(body): Json<Value>) -> Response {
    let name = body["model"].as_str().unwrap_or_default();
    match stub.models.lock().unwrap().get(name) {
        Some(model) => Json(model.show.clone()).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": format!("model '{name}' not found")})),
        )
            .into_response(),
    }
}

async fn pull_route(State(stub): State<Stub>, Json(body): Json<Value>) -> Response {
    let name = body["model"].as_str().unwrap_or_default().to_string();
    let Some(model) = stub.registry.lock().unwrap().get(&name).cloned() else {
        // Ollama streams the failure as a line after a 200.
        let lines = "{\"status\":\"pulling manifest\"}\n{\"error\":\"pull model manifest: file does not exist\"}\n";
        return Response::new(Body::from(lines));
    };
    let release = stub.release.clone();
    let models = stub.models.clone();
    let (lines, stream) = tokio::sync::mpsc::channel::<Result<String, std::io::Error>>(8);
    tokio::spawn(async move {
        let send = |line: String| lines.send(Ok(line));
        let _ = send("{\"status\":\"pulling manifest\"}\n".into()).await;
        while !release.load(Ordering::SeqCst) {
            tokio::select! {
                _ = lines.closed() => return,
                _ = tokio::time::sleep(Duration::from_millis(5)) => {}
            }
        }
        models.lock().unwrap().insert(name.clone(), model.clone());
        let _ = send("{\"status\":\"success\"}\n".into()).await;
    });
    let stream = tokio_stream::wrappers::ReceiverStream::new(stream);
    Response::new(Body::from_stream(stream))
}

async fn create_route(State(stub): State<Stub>, Json(body): Json<Value>) -> Response {
    if let Some(status) = stub.fail_create {
        let status = StatusCode::from_u16(status).unwrap();
        return (status, Json(json!({"error": "cannot make the copy"}))).into_response();
    }
    stub.created.lock().unwrap().push(body.clone());
    let from = body["from"].as_str().unwrap_or_default();
    let Some(mut model) = stub.models.lock().unwrap().get(from).cloned() else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error": "no such model"})),
        )
            .into_response();
    };
    model.show["parameters"] = json!(format!("num_ctx {}", body["parameters"]["num_ctx"]));
    stub.models
        .lock()
        .unwrap()
        .insert(body["model"].as_str().unwrap().to_string(), model);
    Json(json!({"status": "success"})).into_response()
}

async fn stub_ollama(stub: Stub) -> String {
    let app = Router::new()
        .route("/api/tags", get(tags))
        .route("/api/show", post(show_route))
        .route("/api/pull", post(pull_route))
        .route("/api/create", post(create_route))
        .route("/v1/models", get(listing))
        .with_state(stub);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}/v1")
}

fn discovery() -> &'static LocalModelDiscovery {
    Box::leak(Box::new(LocalModelDiscovery::new(
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_secs(3600),
    )))
}

fn endpoint(name: &str, base_url: &str, provider: ProviderId) -> PullEndpoint {
    PullEndpoint {
        name: name.into(),
        source: LocalModelSource {
            provider,
            base_url: base_url.into(),
            bearer: None,
        },
        root: base_url.strip_suffix("/v1").unwrap().into(),
    }
}

async fn wait_done(jobs: &PullJobs, id: &str) -> JobView {
    for _ in 0..1000 {
        let view = jobs.view(id).expect("job is kept");
        if !view.state.running() {
            return view;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("job {id} did not finish");
}

/// A model with `arch`'s trained context, tools and weights.
fn show(arch: &str, trained: u64, tools: bool, weights: &str) -> Value {
    let mut capabilities = vec!["completion"];
    if tools {
        capabilities.push("tools");
    }
    json!({
        "capabilities": capabilities,
        "model_info": {
            "general.architecture": arch,
            format!("{arch}.context_length"): trained,
        },
        "modelfile": format!("# Modelfile\nFROM {weights}\nTEMPLATE x\n"),
        "parameters": "",
    })
}

async fn pull_with_context(
    stub: Stub,
    name: &str,
    context: Option<WantedContext>,
) -> (PullJobs, JobView, Stub) {
    let base = stub_ollama(stub.clone()).await;
    let jobs = PullJobs::new(KEEP_JOBS_FOR);
    let id = jobs
        .start(
            endpoint("local", &base, ProviderId::Ollama),
            name,
            context,
            discovery(),
        )
        .unwrap();
    let done = wait_done(&jobs, &id).await;
    (jobs, done, stub)
}

#[test]
fn copy_names_follow_the_existing_convention() {
    assert_eq!(
        copy_base("qwen4-uncensored:35b-a3b-q4km"),
        "qwen4-uncensored"
    );
    assert_eq!(copy_base("Qwen3"), "qwen3");
    assert_eq!(
        copy_base("hf.co/unsloth/Qwen3-Coder-30B-A3B-Instruct-GGUF:Q4_K_M"),
        "qwen3-coder-30b-a3b-instruct-gguf"
    );
    assert_eq!(
        copy_base("huggingface.co/org/Other-Model-GGUF:Q8_0"),
        "other-model-gguf"
    );
    assert_eq!(
        copy_base("huihui_ai/qwen3-abliterated:8b"),
        "huihui_ai/qwen3-abliterated"
    );
    assert_eq!(
        copy_base("registry.local:5000/team/model"),
        "registry.local:5000/team/model"
    );
}

#[test]
fn contexts_accept_max_tokens_null_or_omission_only() {
    let ok = |context: Value| {
        parse_request(&json!({"endpoint": "local", "name": "qwen3:8b", "context": context}))
            .unwrap()
            .2
    };
    assert_eq!(ok(json!("max")), Some(WantedContext::Max));
    assert_eq!(ok(json!(131072)), Some(WantedContext::Tokens(131_072)));
    assert_eq!(ok(Value::Null), None);
    let absent_request = json!({"endpoint": "local", "name": "qwen3:8b"});
    let absent = parse_request(&absent_request).unwrap();
    assert_eq!(absent.2, None);
    for bad in [
        json!(0),
        json!(-4096),
        json!("huge"),
        json!(true),
        json!({}),
    ] {
        let refusal = parse_request(&json!({"endpoint": "local", "name": "qwen3", "context": bad}))
            .unwrap_err();
        assert_eq!(refusal.status, StatusCode::BAD_REQUEST);
        assert!(refusal.error.contains("context"));
    }
}

#[tokio::test]
async fn max_context_makes_a_copy_at_the_trained_maximum() {
    let stub = Stub::default();
    stub.release.store(true, Ordering::SeqCst);
    stub.registry.lock().unwrap().insert(
        "qwen4-uncensored:35b-a3b-q4km".into(),
        StubModel {
            show: show("qwen3moe", 262_144, true, "/blobs/sha256-qwen4"),
        },
    );
    let (_, done, stub) = pull_with_context(
        stub,
        "qwen4-uncensored:35b-a3b-q4km",
        Some(WantedContext::Max),
    )
    .await;
    assert_eq!(done.state, JobState::Done, "{done:?}");
    assert_eq!(done.tools, Some(true));
    assert_eq!(
        done.long_context_model.as_deref(),
        Some("qwen4-uncensored:long-context")
    );
    assert_eq!(done.error, None);
    assert_eq!(
        stub.created.lock().unwrap().clone(),
        vec![json!({
            "model": "qwen4-uncensored:long-context",
            "from": "qwen4-uncensored:35b-a3b-q4km",
            "parameters": {"num_ctx": 262_144},
            "stream": false,
        })]
    );
}

#[tokio::test]
async fn an_explicit_token_request_is_capped_at_the_trained_maximum() {
    let stub = Stub::default();
    stub.release.store(true, Ordering::SeqCst);
    let name = "hf.co/unsloth/Qwen3-Coder-GGUF:Q4_K_M";
    stub.registry.lock().unwrap().insert(
        name.into(),
        StubModel {
            show: show("qwen3", 131_072, true, "/blobs/sha256-coder"),
        },
    );
    let (_, done, stub) =
        pull_with_context(stub, name, Some(WantedContext::Tokens(1_000_000))).await;
    assert_eq!(done.state, JobState::Done, "{done:?}");
    assert_eq!(
        done.long_context_model.as_deref(),
        Some("qwen3-coder-gguf:long-context")
    );
    let created = stub.created.lock().unwrap().clone();
    assert_eq!(created[0]["parameters"]["num_ctx"], 131_072);
    assert_eq!(created[0]["from"], name);
}

#[tokio::test]
async fn a_name_clash_with_other_weights_gets_the_next_number() {
    let stub = Stub::default();
    stub.release.store(true, Ordering::SeqCst);
    let name = "hf.co/unsloth/Qwen3-Coder-GGUF:Q4_K_M";
    stub.registry.lock().unwrap().insert(
        name.into(),
        StubModel {
            show: show("qwen3", 131_072, true, "/blobs/sha256-coder"),
        },
    );
    // Someone else's copies already hold the first two names.
    stub.models.lock().unwrap().insert(
        "qwen3-coder-gguf:long-context".into(),
        StubModel {
            show: show("qwen3", 40_960, true, "/blobs/sha256-other"),
        },
    );
    stub.models.lock().unwrap().insert(
        "qwen3-coder-gguf-2:long-context".into(),
        StubModel {
            show: show("qwen3", 40_960, true, "/blobs/sha256-other"),
        },
    );
    let (_, done, stub) = pull_with_context(stub, name, Some(WantedContext::Tokens(131_072))).await;
    assert_eq!(done.state, JobState::Done, "{done:?}");
    assert_eq!(
        done.long_context_model.as_deref(),
        Some("qwen3-coder-gguf-3:long-context")
    );
    let created = stub.created.lock().unwrap().clone();
    assert_eq!(created[0]["model"], "qwen3-coder-gguf-3:long-context");
    // The clashing copies still hold their own weights.
    let models = stub.models.lock().unwrap();
    assert_eq!(
        models["qwen3-coder-gguf:long-context"].show["modelfile"]
            .as_str()
            .unwrap(),
        "# Modelfile\nFROM /blobs/sha256-other\nTEMPLATE x\n"
    );
}

#[tokio::test]
async fn an_existing_copy_of_the_same_weights_is_remade_in_place() {
    let stub = Stub::default();
    stub.release.store(true, Ordering::SeqCst);
    stub.registry.lock().unwrap().insert(
        "glm:flash".into(),
        StubModel {
            show: show("glm4", 131_072, true, "/blobs/sha256-glm"),
        },
    );
    stub.models.lock().unwrap().insert(
        "glm:long-context".into(),
        StubModel {
            show: show("glm4", 131_072, true, "/blobs/sha256-glm"),
        },
    );
    let (_, done, stub) = pull_with_context(stub, "glm:flash", Some(WantedContext::Max)).await;
    assert_eq!(done.state, JobState::Done, "{done:?}");
    assert_eq!(done.long_context_model.as_deref(), Some("glm:long-context"));
    assert_eq!(stub.created.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_model_already_serving_the_context_needs_no_copy() {
    let stub = Stub::default();
    stub.release.store(true, Ordering::SeqCst);
    let mut served = show("llama", 32_768, true, "/blobs/sha256-llama");
    served["parameters"] = json!("num_ctx 32768");
    stub.registry
        .lock()
        .unwrap()
        .insert("llama:8b".into(), StubModel { show: served });
    let (_, done, stub) = pull_with_context(stub, "llama:8b", Some(WantedContext::Max)).await;
    assert_eq!(done.state, JobState::Done);
    assert_eq!(done.long_context_model, None);
    assert!(stub.created.lock().unwrap().is_empty());
}

#[tokio::test]
async fn missing_trained_context_warns_and_makes_no_copy() {
    let stub = Stub::default();
    stub.release.store(true, Ordering::SeqCst);
    let mut no_info = show("qwen3", 32_768, true, "/blobs/sha256-q");
    no_info["model_info"] = json!({"general.architecture": "qwen3"});
    stub.registry
        .lock()
        .unwrap()
        .insert("mystery:7b".into(), StubModel { show: no_info });
    let (_, done, stub) = pull_with_context(stub, "mystery:7b", Some(WantedContext::Max)).await;
    assert_eq!(done.state, JobState::Done, "{done:?}");
    assert_eq!(
        done.warning.as_deref(),
        Some(
            "Ollama did not report this model's trained context, so no long-context copy was made"
        )
    );
    assert_eq!(done.long_context_model, None);
    assert!(stub.created.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_model_without_tools_skips_the_copy_with_the_tool_warning() {
    let stub = Stub::default();
    stub.release.store(true, Ordering::SeqCst);
    stub.registry.lock().unwrap().insert(
        "gemma:2b".into(),
        StubModel {
            show: show("gemma", 8_192, false, "/blobs/sha256-gemma"),
        },
    );
    let (_, done, stub) = pull_with_context(stub, "gemma:2b", Some(WantedContext::Max)).await;
    assert_eq!(done.state, JobState::Done);
    assert_eq!(done.tools, Some(false));
    assert_eq!(done.warning.as_deref(), Some(NO_TOOLS_WARNING));
    assert_eq!(done.long_context_model, None);
    assert!(stub.created.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_failed_create_reports_ollamas_error() {
    let stub = Stub {
        fail_create: Some(StatusCode::BAD_REQUEST.as_u16()),
        ..Stub::default()
    };
    stub.release.store(true, Ordering::SeqCst);
    stub.registry.lock().unwrap().insert(
        "qwen3:8b".into(),
        StubModel {
            show: show("qwen3", 40_960, true, "/blobs/sha256-q"),
        },
    );
    let (_, done, _) = pull_with_context(stub, "qwen3:8b", Some(WantedContext::Max)).await;
    assert_eq!(done.state, JobState::Failed);
    assert_eq!(done.error.as_deref(), Some("cannot make the copy"));
    assert_eq!(done.long_context_model, None);
}

#[tokio::test]
async fn the_pulled_model_and_its_copy_both_reach_discovery_with_contexts() {
    let stub = Stub::default();
    stub.release.store(true, Ordering::SeqCst);
    stub.registry.lock().unwrap().insert(
        "qwen4-uncensored:35b-a3b-q4km".into(),
        StubModel {
            show: show("qwen3moe", 262_144, true, "/blobs/sha256-qwen4"),
        },
    );
    let base = stub_ollama(stub).await;
    let source = endpoint("studio", &base, ProviderId::Mesh);
    let discovery = discovery();
    // The picker has already listed the peer, without the new model.
    let before = discovery
        .discovered(std::slice::from_ref(&source.source))
        .await;
    assert!(before[0].models.is_empty());
    let lists_before = LIST_REQUESTS.load(Ordering::SeqCst);

    let jobs = PullJobs::new(KEEP_JOBS_FOR);
    let id = jobs
        .start(
            source,
            "qwen4-uncensored:35b-a3b-q4km",
            Some(WantedContext::Max),
            discovery,
        )
        .unwrap();
    let done = wait_done(&jobs, &id).await;
    assert_eq!(done.state, JobState::Done, "{done:?}");
    assert_eq!(
        done.long_context_model.as_deref(),
        Some("qwen4-uncensored:long-context")
    );

    // Discovery was refreshed when the job ended: the next read shows both
    // tags without asking the peer again.
    for _ in 0..1000 {
        if LIST_REQUESTS.load(Ordering::SeqCst) > lists_before {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    let lists_after_refresh = LIST_REQUESTS.load(Ordering::SeqCst);
    assert!(lists_after_refresh > lists_before);
    let after = discovery
        .discovered(&[endpoint("studio", &base, ProviderId::Mesh).source])
        .await;
    assert_eq!(LIST_REQUESTS.load(Ordering::SeqCst), lists_after_refresh);
    assert!(after[0]
        .models
        .contains(&"qwen4-uncensored:35b-a3b-q4km".to_string()));
    assert!(after[0]
        .models
        .contains(&"qwen4-uncensored:long-context".to_string()));
    assert_eq!(
        after[0]
            .configured_contexts
            .get("qwen4-uncensored:long-context"),
        Some(&262_144)
    );
}

#[test]
fn trained_context_prefers_the_architectures_own_key() {
    let show = json!({"model_info": {
        "general.architecture": "qwen3",
        "clip.context_length": 77,
        "qwen3.context_length": 131_072,
    }});
    assert_eq!(trained_context(&show), Some(131_072));
}

#[test]
fn trained_context_falls_back_to_any_context_length_key() {
    let no_architecture = json!({"model_info": {"llama.context_length": 8192}});
    assert_eq!(trained_context(&no_architecture), Some(8192));
    let key_absent = json!({"model_info": {
        "general.architecture": "qwen3",
        "llama.context_length": 4096,
    }});
    assert_eq!(trained_context(&key_absent), Some(4096));
}

#[test]
fn trained_context_is_none_without_a_context_length() {
    assert_eq!(trained_context(&json!({})), None);
    let no_key = json!({"model_info": {"general.architecture": "qwen3"}});
    assert_eq!(trained_context(&no_key), None);
}

#[test]
fn modelfile_weights_reads_the_first_from_line() {
    let show = json!({
        "modelfile": "# FROM comment\n  FROM   /blobs/sha256-first  \nFROM /blobs/sha256-second\n",
    });
    assert_eq!(
        modelfile_weights(&show).as_deref(),
        Some("/blobs/sha256-first")
    );
}

#[test]
fn modelfile_weights_is_none_without_a_named_blob() {
    for show in [
        json!({"modelfile": "FROM \nTEMPLATE x\n"}),
        json!({}),
        json!({"modelfile": 7}),
    ] {
        assert_eq!(modelfile_weights(&show), None, "{show}");
    }
}
