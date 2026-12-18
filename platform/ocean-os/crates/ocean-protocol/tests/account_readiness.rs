use futures::StreamExt;
use ocean_protocol::{
    stream_simple, Context, Model, ReadinessObservation, ReadinessObserver, ReadinessReason,
    StreamOptions,
};
use ocean_providers::{
    account_key, ProviderId, RefusalObservation, RefusalStore, SecretString, UnreadyReason,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};

async fn turn(status: u16, body: &str, credential: &str, observer: ReadinessObserver) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let body = body.to_owned();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = tokio::io::BufReader::new(socket);
        let mut headers = String::new();
        while socket.read_line(&mut headers).await.unwrap() > 2 {}
        let length = headers
            .to_ascii_lowercase()
            .split_once("content-length: ")
            .unwrap()
            .1
            .lines()
            .next()
            .unwrap()
            .parse()
            .unwrap();
        socket.read_exact(&mut vec![0; length]).await.unwrap();
        let response = format!(
            "HTTP/1.1 {status} Fixture\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        socket
            .get_mut()
            .write_all(response.as_bytes())
            .await
            .unwrap();
    });
    let model = Model::openai_compat("deepseek", "model-a", base_url, 8_192, 1_024);
    let options = StreamOptions {
        api_key: Some(credential.into()),
        readiness_provider: Some("deepseek".into()),
        readiness_observer: Some(observer),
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

fn observer(path: std::path::PathBuf) -> ReadinessObserver {
    ReadinessObserver::new(move |credential, model, observation| {
        let credential = SecretString::new(credential).unwrap();
        let account = account_key(&ProviderId::DeepSeek, Some(&credential));
        let (scope, refusal) = match observation {
            Some(ReadinessObservation {
                reason,
                model_scoped,
                ready_again_at,
            }) => {
                let reason = match reason {
                    ReadinessReason::Unauthenticated => UnreadyReason::Unauthenticated,
                    ReadinessReason::NoBalance => UnreadyReason::NoBalance,
                    ReadinessReason::NoSubscription => UnreadyReason::NoSubscription,
                    ReadinessReason::QuotaExhausted => UnreadyReason::QuotaExhausted,
                    ReadinessReason::RateLimited => UnreadyReason::RateLimited,
                };
                (
                    model_scoped.then_some(model),
                    Some(RefusalObservation {
                        reason,
                        ready_again_at,
                    }),
                )
            }
            None => (Some(model), None),
        };
        RefusalStore::at(path.clone())
            .record(&account, scope, refusal, 1_000)
            .map_err(std::io::Error::other)
    })
}

#[tokio::test]
async fn real_turns_persist_clear_and_scope_account_refusals() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("provider-refusals.json");
    let observe = || observer(path.clone());
    let key = |credential: &str| {
        account_key(
            &ProviderId::DeepSeek,
            Some(&SecretString::new(credential).unwrap()),
        )
    };
    let available = |credential: &str, model: &str| {
        RefusalStore::at(path.clone()).availability(&key(credential), model, 1_000)
    };

    turn(
        402,
        r#"{"error":{"type":"insufficient_balance_error"}}"#,
        "first",
        observe(),
    )
    .await;
    assert_eq!(
        available("first", "model-a"),
        Some(UnreadyReason::NoBalance)
    );
    assert_eq!(
        available("first", "sibling"),
        Some(UnreadyReason::NoBalance)
    );
    assert_eq!(available("second", "model-a"), None);

    turn(200, "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n", "first", observe()).await;
    assert_eq!(available("first", "model-a"), None);

    turn(403, "model-a access denied", "first", observe()).await;
    assert_eq!(
        available("first", "model-a"),
        Some(UnreadyReason::NoSubscription)
    );
    assert_eq!(available("first", "sibling"), None);

    turn(
        429,
        r#"{"error":{"type":"insufficient_quota","resets_in_seconds":60}}"#,
        "first",
        observe(),
    )
    .await;
    assert_eq!(
        available("first", "sibling"),
        Some(UnreadyReason::QuotaExhausted)
    );
    turn(429, "rate_limit_error", "second", observe()).await;
    assert_eq!(available("second", "model-a"), None);
    turn(500, "billing backend unavailable", "second", observe()).await;
    assert_eq!(available("second", "model-a"), None);
}
