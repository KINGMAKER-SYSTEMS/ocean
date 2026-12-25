use super::*;
use axum::{
    body::Body,
    extract::State,
    routing::{get, post},
    Router,
};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// A model the stub serves: its `/api/show` body and whether it is listed.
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
    list_requests: Arc<AtomicUsize>,
    /// Holds `/api/pull` open until set.
    release: Arc<AtomicBool>,
    omit_success: bool,
    /// So many first downloads get no further than their first bytes, while the
    /// progress lines go on.
    stalling: Arc<AtomicUsize>,
    /// What was asked of `/api/pull`, in order.
    pulls: Arc<Mutex<Vec<String>>>,
}

async fn tags(State(stub): State<Stub>) -> Json<Value> {
    let models = stub.models.lock().unwrap();
    Json(
        json!({"models": models.keys().map(|name| json!({"name": name, "digest": ""})).collect::<Vec<_>>()}),
    )
}

async fn listing(State(stub): State<Stub>) -> Json<Value> {
    stub.list_requests.fetch_add(1, Ordering::SeqCst);
    let models = stub.models.lock().unwrap();
    Json(
        json!({"object": "list", "data": models.keys().map(|id| json!({"id": id, "object": "model"})).collect::<Vec<_>>()}),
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
    if name == "http-error" {
        return (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error": "registry is offline"})),
        )
            .into_response();
    }
    stub.pulls.lock().unwrap().push(name.clone());
    let stalling = |left: usize| left.checked_sub(1);
    let order = Ordering::SeqCst;
    if stub.stalling.fetch_update(order, order, stalling).is_ok() {
        let line =
            "{\"status\":\"pulling a\",\"digest\":\"sha256:a\",\"total\":1000,\"completed\":250}\n";
        let ticks = tokio::time::interval(Duration::from_millis(5));
        let lines = tokio_stream::wrappers::IntervalStream::new(ticks);
        let lines = tokio_stream::StreamExt::map(lines, move |_| Ok::<_, std::io::Error>(line));
        return Response::new(Body::from_stream(lines));
    }
    let Some(model) = stub.registry.lock().unwrap().get(&name).cloned() else {
        // Ollama streams the failure as a line after a 200.
        let lines = "{\"status\":\"pulling manifest\"}\n{\"error\":\"pull model manifest: file does not exist\"}\n";
        return Response::new(Body::from(lines));
    };
    assert_eq!(body["stream"], true);
    let omit_success = stub.omit_success;
    let release = stub.release.clone();
    let models = stub.models.clone();
    let (lines, stream) = tokio::sync::mpsc::channel::<Result<String, std::io::Error>>(8);
    tokio::spawn(async move {
        let send = |line: String| lines.send(Ok(line));
        let _ = send("{\"status\":\"pulling manifest\"}\n".into()).await;
        let _ = send("{\"status\":\"pulling a\",\"dig".into()).await;
        let _ = send("est\":\"sha256:a\",\"total\":1000,\"completed\":250}\n".into()).await;
        let _ = send(
            "{\"status\":\"pulling b\",\"digest\":\"sha256:b\",\"total\":100,\"completed\":100}\n"
                .into(),
        )
        .await;
        while !release.load(Ordering::SeqCst) {
            tokio::select! {
                _ = lines.closed() => return,
                _ = tokio::time::sleep(Duration::from_millis(5)) => {}
            }
        }
        let _ = send("{\"status\":\"pulling a\",\"digest\":\"sha256:a\",\"total\":1000,\"completed\":1000}\n".into()).await;
        models.lock().unwrap().insert(name.clone(), model.clone());
        if !omit_success {
            let _ = send("{\"status\":\"success\"}".into()).await;
        }
    });
    let stream = tokio_stream::wrappers::ReceiverStream::new(stream);
    Response::new(Body::from_stream(stream))
}

async fn stub_ollama(stub: Stub) -> String {
    let app = Router::new()
        .route("/api/tags", get(tags))
        .route("/api/show", post(show_route))
        .route("/api/pull", post(pull_route))
        .route("/v1/models", get(listing))
        .with_state(stub);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}/v1")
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

fn discovery() -> &'static LocalModelDiscovery {
    Box::leak(Box::new(LocalModelDiscovery::new(
        Duration::from_secs(3600),
        Duration::from_secs(3600),
        Duration::from_secs(3600),
    )))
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

#[tokio::test]
async fn a_pull_reports_progress_and_refreshes_discovery() {
    let stub = Stub::default();
    stub.registry.lock().unwrap().insert(
        "qwen4-uncensored:35b-a3b-q4km".into(),
        StubModel {
            show: json!({"capabilities": ["completion", "tools"]}),
        },
    );
    let base = stub_ollama(stub.clone()).await;
    let source = endpoint("studio", &base, ProviderId::Mesh);
    let discovery = discovery();
    // The picker has already listed the peer, without the new model.
    let before = discovery
        .discovered(std::slice::from_ref(&source.source))
        .await;
    assert!(before[0].models.is_empty());
    let lists_before = stub.list_requests.load(Ordering::SeqCst);

    let jobs = PullJobs::new(KEEP_JOBS_FOR);
    let id = jobs
        .start(source, "qwen4-uncensored:35b-a3b-q4km", None, discovery)
        .unwrap();
    // Progress sums the layers while the download runs.
    let mut seen = None;
    for _ in 0..1000 {
        let view = jobs.view(&id).unwrap();
        if view.total_bytes == 1100 {
            seen = Some(view);
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let pulling = seen.expect("progress was reported");
    assert_eq!(pulling.state, JobState::Pulling);
    assert_eq!(pulling.completed_bytes, 350);
    stub.release.store(true, Ordering::SeqCst);

    let done = wait_done(&jobs, &id).await;
    assert_eq!(done.state, JobState::Done, "{done:?}");
    assert_eq!((done.completed_bytes, done.total_bytes), (1100, 1100));
    assert_eq!(done.tools, Some(true));
    assert_eq!(done.long_context_model, None);
    assert_eq!(done.warning, None);
    assert_eq!(done.error, None);
    let after = discovery
        .discovered(&[endpoint("studio", &base, ProviderId::Mesh).source])
        .await;
    assert_eq!(after[0].models, ["qwen4-uncensored:35b-a3b-q4km"]);
    assert_eq!(stub.list_requests.load(Ordering::SeqCst), lists_before + 1);
    assert!(jobs
        .start(
            endpoint("studio", &base, ProviderId::Mesh),
            "next",
            None,
            discovery
        )
        .is_ok());
}

#[tokio::test]
async fn a_failed_pull_reports_ollamas_words_and_frees_the_endpoint() {
    let stub = Stub::default();
    let base = stub_ollama(stub.clone()).await;
    let jobs = PullJobs::new(KEEP_JOBS_FOR);
    let id = jobs
        .start(
            endpoint("local", &base, ProviderId::Ollama),
            "no-such-model",
            None,
            discovery(),
        )
        .unwrap();
    let failed = wait_done(&jobs, &id).await;
    assert_eq!(failed.state, JobState::Failed);
    assert_eq!(
        failed.error.as_deref(),
        Some("pull model manifest: file does not exist")
    );
    // A finished job no longer holds the endpoint.
    assert!(jobs
        .start(
            endpoint("local", &base, ProviderId::Ollama),
            "no-such-model",
            None,
            discovery()
        )
        .is_ok());
}

/// A server that has these models to give.
async fn stub_with(names: &[&str]) -> (Stub, String) {
    let stub = Stub::default();
    let model = StubModel {
        show: json!({"capabilities": ["tools"]}),
    };
    let models = names.iter().map(|name| ((*name).into(), model.clone()));
    stub.registry.lock().unwrap().extend(models);
    let base = stub_ollama(stub.clone()).await;
    (stub, base)
}

#[tokio::test]
async fn downloads_to_one_server_run_one_after_the_other() {
    let (stub, base) = stub_with(&["qwen3:8b", "glm:flash", "never"]).await;
    let jobs = PullJobs::new(KEEP_JOBS_FOR);
    let start = |server: &str, base: &str, model| {
        let endpoint = endpoint(server, base, ProviderId::Mesh);
        jobs.start(endpoint, model, None, discovery()).unwrap()
    };
    let first = start("studio", &base, "qwen3:8b");
    let second = start("studio", &base, "glm:flash");
    // Another name for the same server has the same line.
    let third = start("alias", &base, "never");
    for waiting in [&second, &third] {
        let view = jobs.view(waiting).unwrap();
        assert_eq!(view.state, JobState::Pulling);
        assert_eq!(view.waits_behind.as_deref(), Some("qwen3:8b"));
    }
    assert_eq!(jobs.view(&first).unwrap().waits_behind, None);

    // Another server does not wait.
    let other_base = stub_ollama(Stub::default()).await;
    let independent = start("local", &other_base, "http-error");
    let failed = wait_done(&jobs, &independent).await;
    assert_eq!(failed.error.as_deref(), Some("registry is offline"));

    // One that was taken out of the line never starts.
    let cancelled = jobs.cancel(&third).await.unwrap().0;
    assert_eq!(cancelled.state, JobState::Failed);
    assert_eq!(cancelled.error.as_deref(), Some("cancelled"));
    stub.release.store(true, Ordering::SeqCst);
    for id in [&first, &second] {
        let done = wait_done(&jobs, id).await;
        assert_eq!((done.state, done.waits_behind), (JobState::Done, None));
    }
    assert_eq!(*stub.pulls.lock().unwrap(), ["qwen3:8b", "glm:flash"]);
}

#[tokio::test]
async fn the_line_of_a_server_has_an_end() {
    let (_stub, base) = stub_with(&["qwen3:8b"]).await;
    let jobs = PullJobs::new(KEEP_JOBS_FOR);
    let start = || {
        let endpoint = endpoint("studio", &base, ProviderId::Mesh);
        jobs.start(endpoint, "qwen3:8b", None, discovery())
    };
    for _ in 0..=MAX_WAITING {
        start().unwrap();
    }
    assert_eq!(start().unwrap_err().status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn a_cancelled_download_ends_and_lets_the_next_one_start() {
    let (stub, base) = stub_with(&["qwen3:8b", "glm:flash"]).await;
    let jobs = PullJobs::new(KEEP_JOBS_FOR);
    let start = |model| {
        let endpoint = endpoint("studio", &base, ProviderId::Mesh);
        jobs.start(endpoint, model, None, discovery()).unwrap()
    };
    let (first, second) = (start("qwen3:8b"), start("glm:flash"));
    let cancelled = jobs.cancel(&first).await.unwrap().0;
    assert_eq!(cancelled.error.as_deref(), Some("cancelled"));
    stub.release.store(true, Ordering::SeqCst);
    assert_eq!(wait_done(&jobs, &second).await.state, JobState::Done);
    assert!(!stub.models.lock().unwrap().contains_key("qwen3:8b"));
    // A cancel that comes too late changes nothing.
    assert_eq!(jobs.cancel(&second).await.unwrap().state, JobState::Done);
    let unknown = jobs.cancel("unknown").await.unwrap_err();
    assert_eq!(unknown.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_stalled_download_is_asked_for_again() {
    for (stalling, state) in [
        (2, JobState::Done),
        (MAX_STALLS as usize + 1, JobState::Failed),
    ] {
        let (stub, base) = stub_with(&["qwen3:8b"]).await;
        stub.stalling.store(stalling, Ordering::SeqCst);
        stub.release.store(true, Ordering::SeqCst);
        let jobs = PullJobs {
            stalled_after: Duration::from_millis(60),
            ..PullJobs::new(KEEP_JOBS_FOR)
        };
        let endpoint = endpoint("studio", &base, ProviderId::Mesh);
        let id = jobs.start(endpoint, "qwen3:8b", None, discovery()).unwrap();
        let ended = wait_done(&jobs, &id).await;
        assert_eq!(ended.state, state, "{ended:?}");
        if state == JobState::Failed {
            let error = ended.error.unwrap();
            assert_eq!(error, "the download to studio stalled");
        } else {
            assert_eq!(stub.pulls.lock().unwrap().len(), stalling + 1);
        }
    }
}

#[tokio::test]
async fn finished_jobs_are_forgotten_after_the_keep_window() {
    let stub = Stub::default();
    let base = stub_ollama(stub.clone()).await;
    let jobs = PullJobs::new(KEEP_JOBS_FOR);
    let id = jobs
        .start(
            endpoint("local", &base, ProviderId::Ollama),
            "missing",
            None,
            discovery(),
        )
        .unwrap();
    wait_done(&jobs, &id).await;
    jobs.jobs.lock().unwrap().get_mut(&id).unwrap().finished_at =
        Some(Instant::now() - Duration::from_secs(3600));
    assert_eq!(jobs.status(&id).unwrap_err().status, StatusCode::NOT_FOUND);
}

#[test]
fn validates_download_requests() {
    for invalid in [
        json!(null),
        json!({"name": "qwen3:8b"}),
        json!({"endpoint": " ", "name": "qwen3:8b"}),
        json!({"endpoint": "local"}),
        json!({"endpoint": "local", "name": ""}),
        json!({"endpoint": "local", "name": 42}),
        json!({"endpoint": "local", "name": "bad name"}),
        json!({"endpoint": "local", "name": "bad\u{0000}name"}),
    ] {
        assert_eq!(
            parse_request(&invalid).unwrap_err().status,
            StatusCode::BAD_REQUEST
        );
    }
    for context in [json!(false), json!({})] {
        let invalid = json!({"endpoint": "local", "name": "qwen3:8b", "context": context});
        let refusal = parse_request(&invalid).unwrap_err();
        assert_eq!(refusal.status, StatusCode::BAD_REQUEST);
        assert!(refusal.error.contains("context"));
    }
    let tag = json!({"endpoint": "studio", "name": "qwen3:8b"});
    assert_eq!(parse_request(&tag).unwrap().0, "studio");
    let max = json!({"endpoint": "studio", "name": "qwen3:8b", "context": "max"});
    assert_eq!(parse_request(&max).unwrap().2, Some(WantedContext::Max));
    let hf = "hf.co/unsloth/Qwen3-Coder-GGUF:Q4_K_M";
    let request = json!({"endpoint": " local ", "name": hf, "context": null});
    assert_eq!(parse_request(&request).unwrap().0, "local");
}

#[tokio::test]
async fn pull_http_acknowledges_reports_status_and_refuses_invalid_or_unknown_jobs() {
    use axum::http::{Method, Request};
    use tower::ServiceExt;

    let stub = Stub::default();
    let model = "hf.co/example/no-tools:Q4_K_M";
    stub.registry.lock().unwrap().insert(
        model.into(),
        StubModel {
            show: json!({"capabilities": ["completion"]}),
        },
    );
    let base = stub_ollama(stub.clone()).await;
    let mut env = ProviderEnv::default();
    env.vars
        .insert("OCEAN_MESH_PEERS".into(), format!("download-test={base}"));
    // Supply a fixture provider environment without changing process-wide configuration.
    let app = Router::new()
        .route(
            "/v1/models/pull",
            post(move |Json(body): Json<Value>| {
                let env = env.clone();
                async move {
                    let (endpoint, name, context) = parse_request(&body)?;
                    shared()
                        .start_request(&env, endpoint, name, context, discovery())
                        .await
                }
            }),
        )
        .route("/v1/models/pull/{id}", get(pull_status).delete(pull_cancel));
    let request = |method, path: String, body: Body| {
        Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json")
            .body(body)
            .unwrap()
    };
    let send = |method, path, body| {
        let app = app.clone();
        async move {
            let response = app.oneshot(request(method, path, body)).await.unwrap();
            let status = response.status();
            let body = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            (status, serde_json::from_slice::<Value>(&body).unwrap())
        }
    };
    let path = "/v1/models/pull".to_string();
    let body = json!({"endpoint": "download-test", "name": model, "context": null});
    let (status, response) = send(Method::POST, path.clone(), Body::from(body.to_string())).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(response["ok"], true);
    let id = response["job"].as_str().unwrap();
    let job_path = format!("{path}/{id}");
    let (status, progress) = send(Method::GET, job_path.clone(), Body::empty()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(progress["state"], "pulling");
    assert_eq!(progress["endpoint"], "download-test");
    assert_eq!(progress["model"], model);
    // The same download once more waits for this one, and can be cancelled.
    let (status, second) = send(Method::POST, path.clone(), Body::from(body.to_string())).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let second = format!("{path}/{}", second["job"].as_str().unwrap());
    let (_, waiting) = send(Method::GET, second.clone(), Body::empty()).await;
    assert_eq!(waiting["waits_behind"], model);
    let (status, cancelled) = send(Method::DELETE, second, Body::empty()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cancelled["error"], "cancelled");

    let invalid = json!({"endpoint": "download-test", "name": model, "context": "forty"});
    let response = Router::new()
        .route("/v1/models/pull", post(pull_start))
        .oneshot(request(
            Method::POST,
            path.clone(),
            Body::from(invalid.to_string()),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    stub.release.store(true, Ordering::SeqCst);
    wait_done(shared(), id).await;
    let (_, done) = send(Method::GET, job_path, Body::empty()).await;
    assert_eq!(done["state"], "done");
    assert_eq!(done["tools"], false);
    assert_eq!(
        done["warning"],
        "this model can't call tools, so Ocean won't list it"
    );
    assert!(done.get("long_context_model").unwrap().is_null());
    let (status, _) = send(Method::GET, format!("{path}/unknown"), Body::empty()).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_stream_without_terminal_success_fails() {
    let stub = Stub {
        omit_success: true,
        ..Stub::default()
    };
    stub.registry.lock().unwrap().insert(
        "incomplete".into(),
        StubModel {
            show: json!({"capabilities": ["tools"]}),
        },
    );
    stub.release.store(true, Ordering::SeqCst);
    let base = stub_ollama(stub).await;
    let jobs = PullJobs::new(KEEP_JOBS_FOR);
    let id = jobs
        .start(
            endpoint("local", &base, ProviderId::Ollama),
            "incomplete",
            None,
            discovery(),
        )
        .unwrap();
    let failed = wait_done(&jobs, &id).await;
    assert_eq!(failed.state, JobState::Failed);
    assert_eq!(
        failed.error.as_deref(),
        Some("local's Ollama ended the download without finishing it")
    );
    assert_eq!(failed.tools, None);
}

#[test]
fn ollama_errors_remove_credentials() {
    let input = "registry refused https://alice:hunter2@example.test/model?token=abc#fragment Basic dXNlcjpwYXNz";
    let clean = safe_error(input);
    assert_eq!(
        clean,
        "registry refused https://[redacted]example.test/model [redacted]"
    );
    for secret in [
        "Bearer credential",
        "token=hidden",
        "api_key=hidden",
        "secret: hidden",
        "password=hidden",
        "signature=hidden",
        "Cookie: session=hidden; preference=private",
        "abcdefghijklmnopqrstuvwxyz1234567890",
    ] {
        assert_eq!(
            safe_error(&format!("failed: {secret}"))
                .matches("[redacted]")
                .count(),
            1
        );
    }
}
