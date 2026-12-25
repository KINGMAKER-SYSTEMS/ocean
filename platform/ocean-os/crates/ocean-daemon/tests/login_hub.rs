//! One real `ocean-daemon` borrows the login of another one. The provider is a fake on
//! loopback.

mod fixture_daemon;

use std::{
    net::TcpListener,
    sync::{Arc, Mutex},
};

use axum::{
    http::{
        header::{AUTHORIZATION, CONTENT_TYPE},
        HeaderMap, StatusCode,
    },
    response::IntoResponse as _,
    Router,
};
use fixture_daemon::{fixture_root, start};
use ocean_providers::HubKeys;
use serde_json::json;

/// A provider that answers everybody, and the logins that it was asked with.
async fn provider() -> (String, Arc<Mutex<Vec<String>>>) {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let log = asked.clone();
    let router = Router::new().fallback(move |headers: HeaderMap| {
        let login = headers.get(AUTHORIZATION).map(|it| it.to_str().unwrap());
        log.lock().unwrap().push(login.unwrap_or("none").into());
        let answer = json!({ "delta": { "content": "borrowed" }, "finish_reason": "stop" });
        let reply = format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({ "choices": [answer] })
        );
        std::future::ready(([(CONTENT_TYPE, "text/event-stream")], reply).into_response())
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (base, asked)
}

#[tokio::test]
async fn a_daemon_borrows_a_login_with_a_key_that_opens_the_hub_alone() {
    let (upstream, asked) = provider().await;
    let (elsewhere, never_asked) = provider().await;

    let hub_home = tempfile::tempdir().unwrap();
    let hub_root = fixture_root(&hub_home);
    let logins = json!({
        "glm": { "api_key": "login-of-the-hub" },
        "glm#2": { "api_key": "second-login" },
    });
    std::fs::write(hub_root.join("auth.json"), logins.to_string()).unwrap();
    let free = TcpListener::bind("127.0.0.1:0").unwrap();
    let second = free.local_addr().unwrap();
    drop(free);
    let hub = start(&hub_root, |command| {
        let first = command.get_envs().find(|(name, _)| *name == "OCEAN_BIND");
        let first = first.unwrap().1.unwrap().to_str().unwrap();
        // The last one is reserved for documentation, so no computer has it.
        let bind = format!("{first}, {second}, 192.0.2.1:4780");
        command
            .env("OCEAN_BIND", bind)
            // For its own turns. One turn of a borrower is many requests, and they
            // stay on one login.
            .env("OCEAN_ACCOUNT_SPREAD", "1")
            .env("OCEAN_GLM_BASE_URL", &upstream);
    })
    .await;
    let keys = HubKeys::in_config_dir(&hub_root.join("config"));
    let key = keys.add("borrower").unwrap();

    let home = tempfile::tempdir().unwrap();
    let root = fixture_root(&home);
    let borrower = start(&root, |command| {
        command
            .env("OCEAN_LOGIN_HUB_URL", format!("http://{second}"))
            .env("OCEAN_LOGIN_HUB_KEY", &key)
            // Where the hub would be sent if it asked the borrower.
            .env("OCEAN_GLM_BASE_URL", &elsewhere)
            .env("OCEAN_MODEL", "glm/glm-5.4")
            .env("OCEAN_PROVIDER_FALLBACK", "glm/glm-5.4");
    })
    .await;
    let turn = borrower.prompt(&root).await;
    assert_eq!(turn["ok"], true, "{turn}");
    assert!(
        turn["stdout"].as_str().unwrap().contains("borrowed"),
        "{turn}"
    );
    assert_eq!(borrower.prompt(&root).await["ok"], true);
    let logins = asked.lock().unwrap().split_off(0);
    assert!(logins.len() >= 2, "{logins:?}");
    assert!(
        logins
            .iter()
            .all(|login| login == "Bearer login-of-the-hub"),
        "{logins:?}"
    );

    // The operator key of the hub counts for a request that was made on the hub.
    let operator = std::fs::read_to_string(hub_root.join("config/operator.key")).unwrap();
    let ask = |relayed: bool| {
        let request = hub.client.post(format!("{}/v1/hub/model-stream", hub.base));
        let request = request.bearer_auth(operator.trim()).json(&json!({}));
        match relayed {
            true => request.header("x-forwarded-for", "192.0.2.7").send(),
            false => request.send(),
        }
    };
    assert_eq!(ask(false).await.unwrap().status(), StatusCode::BAD_REQUEST);
    assert_eq!(ask(true).await.unwrap().status(), StatusCode::UNAUTHORIZED);

    // A key that was taken back, like one from before, says what to do.
    assert!(keys.remove("borrower").unwrap());
    let turn = borrower.prompt(&root).await;
    assert_eq!(turn["ok"], false, "{turn}");
    assert!(
        turn.to_string().contains("ocean hub key new <name>"),
        "{turn}"
    );
    assert!(asked.lock().unwrap().is_empty());
    assert!(never_asked.lock().unwrap().is_empty());
}
