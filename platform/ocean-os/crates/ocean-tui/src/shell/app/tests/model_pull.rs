use super::*;

fn models_pull_fixture() -> App {
    let mut app = models_preload_fixture();
    app.models_pull_peers = Some(vec!["studio".into(), "mini".into()]);
    app.models_sel = app.models_entries.len();
    app
}

fn models_pull_key(app: &mut App, code: KeyCode) {
    app.on_crossterm(CrosstermEvent::Key(crossterm::event::KeyEvent::new(
        code,
        KeyModifiers::NONE,
    )));
}

#[test]
fn models_picker_add_form_defaults_edits_and_cancels() {
    let mut app = models_pull_fixture();
    let screen = render_app_to_string(&mut app, 100, 40);
    assert!(screen.contains("+ Add model…"));
    models_pull_key(&mut app, KeyCode::Enter);
    let screen = render_app_to_string(&mut app, 100, 40);
    assert!(screen.contains("Machine  studio"));
    assert!(screen.contains("Context  max"));
    models_pull_key(&mut app, KeyCode::Enter);
    assert!(render_app_to_string(&mut app, 100, 40).contains("Enter an Ollama tag"));

    app.on_crossterm(CrosstermEvent::Paste("hf.co/org/model:Q4_K_M".into()));
    models_pull_key(&mut app, KeyCode::Tab);
    models_pull_key(&mut app, KeyCode::Left);
    assert!(render_app_to_string(&mut app, 100, 40).contains("this machine"));
    models_pull_key(&mut app, KeyCode::Tab);
    for _ in 0..3 {
        models_pull_key(&mut app, KeyCode::Backspace);
    }
    app.on_crossterm(CrosstermEvent::Paste("256K".into()));
    let form = app.models_pull_form.as_ref().unwrap();
    assert_eq!(
        form.request(),
        Ok(("hf.co/org/model:Q4_K_M".into(), 262144.into()))
    );
    models_pull_key(&mut app, KeyCode::Esc);
    assert!(app.models_open);
    assert!(app.models_pull_form.is_none());
    assert!(!app.models_pull_running);
    assert!(app.actions_rx.try_recv().is_err());
}

#[tokio::test]
async fn models_picker_add_polls_and_refreshes_the_local_group() {
    let mut app = models_pull_fixture();
    let job_path = "GET /v1/models/pull/00000000000000000000000000000001 ";
    let (client, server) = models_pull_server(vec![
        ("GET /v1/models?pull_peers=true ", "200 OK", serde_json::json!({
            "current": {"model":"other"},
            "pull_peers": ["studio", "mini"],
            "picker": [
                {"group":"Local","models":[{"id":"ollama/other","provider":"ollama","label":"Old model"}]},
                {"group":"Cloud","models":[{"id":"openai/cloud","provider":"openai","label":"Cloud model"}]}
            ]
        })),
        ("POST /v1/models/pull ", "202 Accepted", serde_json::json!({"job": uuid::Uuid::from_u128(1).simple().to_string() })),
        (job_path, "200 OK", serde_json::json!({"state":"pulling","completed_bytes":12_400_000_000u64,"total_bytes":20_100_000_000u64})),
        (job_path, "200 OK", serde_json::json!({"state":"creating","context_tokens":1048576})),
        (job_path, "200 OK", serde_json::json!({"state":"done","tools":true})),
        ("GET /v1/models ", "200 OK", serde_json::json!({
            "current": {"model":"other"},
            "picker": [{"group":"Local","models":[
                {"id":"mesh/qwen5:long-context@studio","provider":"mesh","label":"qwen5:long-context",
                "local":{"loaded":false,"size_bytes":20_100_000_000u64,"context_window":1048576}}
            ]}]
        })),
    ]).await;
    app.client = client;
    app.models_pull_peers = None;
    app.dispatch(Action::OpenModels);
    let catalog = tokio::time::timeout(Duration::from_secs(6), app.actions_rx.recv())
        .await
        .unwrap()
        .unwrap();
    app.dispatch(catalog);
    models_press(&mut app, 'a');
    let screen = render_app_to_string(&mut app, 100, 40);
    let add = screen.find("+ Add model…").unwrap();
    assert!(screen.find("Old model").unwrap() < add);
    assert!(add < screen.find("Cloud model").unwrap());
    models_pull_key(&mut app, KeyCode::Down);
    assert_eq!(app.models_sel, app.models_entries.len());
    models_pull_key(&mut app, KeyCode::Enter);
    app.on_crossterm(CrosstermEvent::Paste("qwen5:32b".into()));
    models_pull_key(&mut app, KeyCode::Enter);

    let start = Instant::now();
    let named = tokio::time::timeout(Duration::from_secs(6), app.actions_rx.recv())
        .await
        .unwrap()
        .unwrap();
    app.dispatch(named);
    assert_eq!(app.models_pull_job, Some(uuid::Uuid::from_u128(1)));
    assert!(render_app_to_string(&mut app, 100, 40).contains("starting…  · x cancels"));
    for (polls, text) in [
        (1, "↓ qwen5:32b  12.4 / 20.1 GB"),
        (2, "making 1M copy…"),
        (3, "○ not loaded · 20 GB · 1M"),
    ] {
        let action = tokio::time::timeout(Duration::from_secs(6), app.actions_rx.recv())
            .await
            .unwrap()
            .unwrap();
        // From the start: after a late wake-up the gap to the next one is short.
        assert!(start.elapsed() >= polls * Duration::from_secs(2));
        app.dispatch(action);
        assert!(render_app_to_string(&mut app, 100, 40).contains(text));
    }
    assert!(!app.models_pull_running);
    assert_eq!(app.models_sel, app.models_entries.len());
    assert_eq!(app.models_entries[0].label, "qwen5:long-context");
    assert_eq!(
        server.await.unwrap(),
        serde_json::json!({"endpoint":"studio","name":"qwen5:32b","context":"max"})
    );
}

#[tokio::test]
async fn models_picker_add_reports_failures_and_no_tools_on_the_row() {
    let (cancelled, failed, no_tools) = tokio::join!(
        models_pull_outcome(serde_json::json!({"state":"failed","error":"cancelled"})),
        models_pull_outcome(serde_json::json!({"state":"failed","error":"password=untrusted"})),
        models_pull_outcome(
            serde_json::json!({"state":"done","tools":false,"warning":"untrusted"})
        ),
    );
    assert!(cancelled.contains("The download was cancelled."));
    assert!(failed.contains("Ollama could not finish downloading this model."));
    assert!(no_tools.contains("This model can't call tools, so Ocean won't list it."));
    assert!(!failed.contains("untrusted"));
    assert!(!no_tools.contains("untrusted"));
}

async fn models_pull_outcome(status: serde_json::Value) -> String {
    let (client, server) = models_pull_server(vec![
        (
            "GET /v1/models/pull/00000000000000000000000000000001 ",
            "200 OK",
            status,
        ),
        (
            "GET /v1/models ",
            "200 OK",
            serde_json::json!({"current":{"model":"other"}}),
        ),
    ])
    .await;
    let mut app = models_pull_fixture();
    let (notice, catalog) = poll_model_pull(
        &client,
        &app.actions_tx,
        uuid::Uuid::from_u128(1),
        "qwen5:32b",
    )
    .await;
    app.dispatch(Action::ModelPullFinished { notice, catalog });
    server.await.unwrap();
    render_app_to_string(&mut app, 100, 40)
}

async fn models_pull_server(
    replies: Vec<(&'static str, &'static str, serde_json::Value)>,
) -> (DaemonClient, tokio::task::JoinHandle<serde_json::Value>) {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = DaemonClient::new(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
    let server = tokio::spawn(async move {
        let mut request = serde_json::Value::Null;
        for (method_path, status, body) in replies {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = BufReader::new(socket);
            let mut line = String::new();
            socket.read_line(&mut line).await.unwrap();
            assert!(line.starts_with(method_path));
            let mut length = 0;
            loop {
                line.clear();
                socket.read_line(&mut line).await.unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
            }
            if length > 0 {
                let mut bytes = vec![0; length];
                socket.read_exact(&mut bytes).await.unwrap();
                request = serde_json::from_slice(&bytes).unwrap();
            }
            let body = body.to_string();
            socket.get_mut().write_all(format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len(),
            ).as_bytes()).await.unwrap();
        }
        request
    });
    (client, server)
}
