//! Real loopback turns, isolated from installed credentials, CLIs and catalogs.
use futures::StreamExt;
use ocean_protocol::{stream_simple, Context, Model, StreamOptions};
use ocean_providers::{
    refusals::{UnreadyReason::*, *},
    *,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
async fn turn(status: u16, body: &str) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let body = body.to_owned();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = tokio::io::BufReader::new(socket);
        let mut headers = String::new();
        while socket.read_line(&mut headers).await.unwrap() > 2 {}
        let headers = headers.to_ascii_lowercase();
        let length = headers.split_once("content-length: ").unwrap().1;
        let length = length.lines().next().unwrap().parse().unwrap();
        socket.read_exact(&mut vec![0; length]).await.unwrap();
        socket.get_mut().write_all(format!("HTTP/1.1 {status} Fixture\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await.unwrap();
    });
    let model = Model::openai_compat("deepseek", "deepseek-v4-pro", base, 8192, 1024);
    let options = StreamOptions {
        api_key: Some("fixture-secret".into()),
        readiness_provider: Some("deepseek".into()),
        readiness_observer: Some(observe),
        ..Default::default()
    };
    match stream_simple(&model, &Context::default(), &options).await {
        Ok(mut stream) => {
            while let Some(event) = stream.next().await {
                event.unwrap();
            }
        }
        Err(error) => assert_ne!(status, 200, "{error}"),
    }
    server.await.unwrap();
}
fn check(env: &ProviderEnv, expected: impl Fn(&ReadyModel) -> bool) {
    assert!(known_models_with_readiness(env)
        .iter()
        .filter(|m| m.model.provider == "deepseek")
        .all(expected));
}
#[tokio::test]
async fn real_turn_refusals_drive_catalog_and_fallback() {
    if std::env::var_os("READINESS_FIXTURE").is_none() {
        let home = tempfile::tempdir().unwrap();
        assert!(std::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg("real_turn_refusals_drive_catalog_and_fallback")
            .arg("--nocapture")
            .env_clear()
            .env("HOME", home.path())
            .env("OCEAN_CONFIG_DIR", home.path())
            .env("OCEAN_DEEPSEEK_API_KEY", "fixture-secret")
            .env("XAI_API_KEY", "xai-fixture")
            .env("OCEAN_MODEL", "deepseek-v4-pro")
            .env("PATH", "")
            .env("READINESS_FIXTURE", "1")
            .status()
            .unwrap()
            .success());
        return;
    }
    let mut env = ProviderEnv::from_process();
    env.vars
        .insert("OCEAN_PROVIDER_FALLBACK".into(), "deepseek".into());
    turn(402, r#"{"error":{"type":"insufficient_balance_error"}}"#).await;
    check(&env, |m| {
        !m.ready && m.availability.unready_reason == Some(NoBalance)
    });
    assert!(model_routes_with_readiness(&env)
        .iter()
        .filter(|r| r.provider == "deepseek")
        .all(|r| !r.ready));
    assert!(resolve_provider_config(&env).unwrap().readiness().ok);
    let store = RefusalStore::current().unwrap(); // Reopened after the turn.
    let key = account_key("deepseek", "fixture-secret");
    let saved = store.availability(&key, "other-model", now_secs());
    assert_eq!(saved.unready_reason, Some(NoBalance));
    assert!(fallback_candidates(&env, &ProviderId::Google).is_empty());
    let mut rotated = env.clone();
    rotated
        .vars
        .insert("OCEAN_DEEPSEEK_API_KEY".into(), "new-secret".into());
    check(&rotated, |m| m.ready);
    turn(200, "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n").await;
    check(&env, |m| {
        m.ready && m.availability == Availability::default()
    });
    assert!(!fallback_candidates(&env, &ProviderId::Google).is_empty());
    for body in ["model_not_supported", "deepseek-v4-pro is not available"] {
        turn(403, body).await;
        check(&env, |m| m.ready == (m.model.id != "deepseek-v4-pro"));
    }
    let x = account_key("xai", "xai-fixture");
    let now = now_secs();
    for (scoped, clear) in [(false, false), (true, false), (false, true)] {
        let refusal = Some((NoSubscription, scoped, None));
        store.record(&x, "grok-4.7", refusal, now).unwrap();
        let mut models = known_models_with_readiness_baseline(&env);
        let mut routes = model_routes_with_readiness_baseline(&env);
        if clear {
            store.record(&x, "grok-4.7", None, now).unwrap();
        }
        apply_catalog_readiness(&env, &mut models, &mut routes);
        let models = models
            .iter()
            .map(|m| (&m.model.provider, &m.model.id, m.ready, &m.availability));
        let routes = routes
            .iter()
            .map(|r| (&r.provider, &r.model_id, r.ready, &r.availability));
        for (_, id, ready, availability) in models.chain(routes).filter(|r| r.0 == "xai") {
            let expected = clear || (scoped && !id.ends_with("grok-4.7"));
            assert_eq!(ready, expected);
            assert_eq!(availability.unready_reason.is_none(), expected);
        }
        store.record(&x, "grok-4.7", None, now).unwrap();
    }
    let path = default_config_dir().unwrap().join("provider-refusals.json");
    let persisted = std::fs::read_to_string(path).unwrap();
    assert!(!persisted.contains("fixture-secret") && !persisted.contains("permission_error"));
}
