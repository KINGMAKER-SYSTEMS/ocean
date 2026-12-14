use super::*;
use axum::{routing::get, Router};

#[tokio::test]
async fn only_ollama_endpoints_are_accepted() {
    let app = Router::new()
        .route(
            "/ollama/api/tags",
            get(|| async { Json(json!({"models": []})) }),
        )
        .route(
            "/gateway/api/tags",
            get(|| async { Json(json!({"models": {}})) }),
        )
        .route(
            "/compatible/api/tags",
            get(|| async { StatusCode::NOT_FOUND }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let root = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let mut env = ProviderEnv::default();
    let base = format!("{root}/ollama/v1");
    env.vars.insert(
        "OCEAN_MESH_PEERS".into(),
        format!("studio={base},gateway={root}/gateway/v1,mini={base},compatible={root}/compatible/v1,wrong-base={root}/ollama"),
    );
    env.vars
        .insert("OCEAN_OLLAMA_BASE_URL".into(), format!("{base}/"));

    assert_eq!(pull_peers(&env).await, ["studio", "mini"]);

    let studio = resolve_endpoint(&client, &env, "studio").await.unwrap();
    assert_eq!(studio.name, "studio");
    assert_eq!(studio.source.provider, ProviderId::Mesh);
    assert_eq!(studio.source.base_url, base);
    assert!(studio.source.bearer.is_none());
    assert_eq!(studio.root, format!("{root}/ollama"));

    let local = resolve_endpoint(&client, &env, "local").await.unwrap();
    assert_eq!(local.name, "local");
    assert_eq!(local.source.provider, ProviderId::Ollama);
    assert_eq!(local.source.base_url, format!("{base}/"));
    assert_eq!(local.root, studio.root);

    for name in ["gateway", "compatible", "wrong-base"] {
        let refusal = resolve_endpoint(&client, &env, name).await.unwrap_err();
        assert_eq!(
            refusal.error,
            "pulling is only supported for Ollama endpoints"
        );
        assert_eq!(refusal.into_response().status(), StatusCode::BAD_REQUEST);
    }

    for name in ["attic", &base] {
        let refusal = resolve_endpoint(&client, &env, name).await.unwrap_err();
        assert_eq!(refusal.status, StatusCode::NOT_FOUND);
    }

    let no_local = resolve_endpoint(&client, &ProviderEnv::default(), "local")
        .await
        .unwrap_err();
    assert_eq!(no_local.status, StatusCode::BAD_REQUEST);
    assert!(no_local.error.contains("OCEAN_OLLAMA_BASE_URL"));
    server.abort();
}
