//! A login is renewed before its token ends and once when a provider refuses it.
//! Every issuer and provider here is a stand-in on loopback.

use super::*;
use crate::account_pool::AccountPoolProvider;
use crate::oauth_refresh::{begin_all, ensure_login_fresh};
use ocean_protocol::Provider as _;
use serde_json::json;
use std::path::Path;
use std::sync::Mutex;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

pub(super) type Log = Arc<Mutex<Vec<String>>>;

/// An issuer and a Codex provider in one server. It logs each request as
/// `renew <refresh token>` or `ask <access token>`. The issuer answers with the
/// access token `new-<refresh token>`; what a provider request gets is up to `ask`,
/// and `Err` holds the status of a refusal.
pub(super) async fn codex(
    ask: impl Fn(&str) -> Result<String, u16> + Send + Sync + 'static,
    issuer: Arc<tokio::sync::Semaphore>,
) -> (String, Log) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let log = Log::default();
    let (seen, ask) = (log.clone(), Arc::new(ask));
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let (seen, ask, issuer) = (seen.clone(), ask.clone(), issuer.clone());
            tokio::spawn(async move {
                let mut reader = BufReader::new(socket);
                let (mut length, mut token, mut first) = (0, String::new(), String::new());
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).await.unwrap() == 0 {
                        return;
                    }
                    if first.is_empty() {
                        first = line.clone();
                    }
                    if line == "\r\n" {
                        break;
                    }
                    let (name, value) = line.split_once(':').unwrap_or_default();
                    match name.to_ascii_lowercase().as_str() {
                        "content-length" => length = value.trim().parse().unwrap(),
                        "authorization" => token = value.trim().replace("Bearer ", ""),
                        _ => {}
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).await.unwrap();
                let reply = if first.contains("/token") {
                    let grant: Value = serde_json::from_slice(&body).unwrap();
                    let refresh = grant["refresh_token"].as_str().unwrap();
                    seen.lock().unwrap().push(format!("renew {refresh}"));
                    issuer.acquire().await.unwrap().forget();
                    Ok(json!({
                        "access_token": format!("new-{refresh}"),
                        "refresh_token": "rotated",
                        "expires_in": 3600,
                    })
                    .to_string())
                } else {
                    seen.lock().unwrap().push(format!("ask {token}"));
                    ask(&token)
                };
                let (status, body) = match reply {
                    Ok(body) => (200, body),
                    Err(status) => (status, "{}".into()),
                };
                let reply = format!(
                    "HTTP/1.1 {status} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len(),
                );
                reader.get_mut().write_all(reply.as_bytes()).await.unwrap();
            });
        }
    });
    (url, log)
}

pub(super) fn open_issuer() -> Arc<tokio::sync::Semaphore> {
    Arc::new(tokio::sync::Semaphore::new(100))
}

pub(super) fn sse(events: &[Value]) -> String {
    let events = events.iter().map(|event| format!("data: {event}\n\n"));
    events.collect()
}

pub(super) fn text(text: &str) -> String {
    sse(&[
        json!({"type": "response.output_text.delta", "delta": text}),
        json!({"type": "response.completed", "response": {}}),
    ])
}

pub(super) fn call(tool: &str, arguments: Value) -> String {
    sse(&[
        json!({"type": "response.output_item.done", "item": {
            "type": "function_call", "id": "fc_1", "call_id": "call_1",
            "name": tool, "arguments": arguments.to_string(),
        }}),
        json!({"type": "response.completed", "response": {}}),
    ])
}

pub(super) fn login(access: &str, refresh: &str, ends_in_secs: i64) -> Value {
    json!({
        "type": "oauth", "access": access, "refresh": refresh,
        "expires": ocean_protocol::now_ms() + ends_in_secs * 1_000,
    })
}

pub(super) const FAR: i64 = 86_400;

/// A machine whose only logins are `logins`, with `url` as issuer and provider.
pub(super) fn machine(dir: &Path, url: &str, logins: Value) -> ProviderEnv {
    let auth_file = dir.join("auth.json");
    std::fs::write(&auth_file, logins.to_string()).unwrap();
    let issuer = format!("{url}/token");
    let mut env = provider_env(&[
        ("OCEAN_CONFIG_DIR", dir.to_str().unwrap()),
        ("CLAUDE_CONFIG_DIR", dir.to_str().unwrap()),
        ("OCEAN_MODEL", "openai-codex/gpt-6-astra"),
        ("OCEAN_PROVIDER_FALLBACK", "openai-codex/gpt-6-astra"),
        (ocean_providers::ENV_CODEX_BASE_URL, url),
        ("OCEAN_OAUTH_OPENAI_TOKEN_URL", &issuer),
        ("OCEAN_OAUTH_ANTHROPIC_TOKEN_URL", &issuer),
    ]);
    env.auth_file = Some(auth_file);
    env
}

fn saved(env: &ProviderEnv) -> Value {
    let file = env.auth_file.as_ref().unwrap();
    serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap()
}

pub(super) fn runtime_on(dir: &Path, env: &ProviderEnv) -> AgentRuntime {
    let initial = resolve_provider_config(env).unwrap();
    runtime_with_env(dir.to_path_buf(), initial, Some(env.clone()))
}

fn pool(env: &ProviderEnv) -> AccountPoolProvider {
    let provider = ProviderId::OpenAiCodex;
    AccountPoolProvider::for_turn(
        env.clone(),
        &provider,
        "gpt-6-astra",
        ocean_providers::provider_accounts(env, &provider),
        HealthStore::for_env(env),
        None,
        None,
    )
    .unwrap()
}

async fn ask(pool: &AccountPoolProvider, env: &ProviderEnv) -> ocean_protocol::Result<()> {
    let state = state_from_provider_config(resolve_provider_config(env).unwrap());
    let options = ocean_protocol::StreamOptions {
        base_url: Some(state.provider_config.selection.base_url.clone()),
        ..Default::default()
    };
    let context = ocean_protocol::Context {
        messages: vec![Message::user_text("hello")],
        ..Default::default()
    };
    let reply = pool.stream(&state.model, &context, &options).await;
    reply.map(drop)
}

#[tokio::test]
async fn a_token_refused_in_the_middle_of_a_turn_is_renewed_and_the_round_asked_again() {
    let dir = tempfile::tempdir().unwrap();
    let rounds = std::sync::atomic::AtomicUsize::new(0);
    // The issuer withdraws the first token after the first round.
    let (url, log) = codex(
        move |token| match (
            token,
            rounds.fetch_add(1, std::sync::atomic::Ordering::SeqCst),
        ) {
            ("first", 0) => Ok(call("bash", json!({"command": "echo ran >> ran.txt"}))),
            ("first", _) => Err(401),
            _ => Ok(text("finished")),
        },
        open_issuer(),
    )
    .await;
    let logins = json!({"openai-codex": login("first", "refresh", FAR)});
    let env = machine(dir.path(), &url, logins);
    let runtime = runtime_on(dir.path(), &env);
    let mut request = prompt_req("go on", None);
    request.cwd = dir.path().display().to_string();
    let response = runtime.prompt(request, PromptControl::yolo(true)).await;
    assert!(response.ok, "{}", response.stderr);
    assert!(response.stdout.contains("finished"), "{}", response.stdout);
    assert_eq!(
        *log.lock().unwrap(),
        ["ask first", "ask first", "renew refresh", "ask new-refresh"]
    );
    let ran = std::fs::read_to_string(dir.path().join("ran.txt")).unwrap();
    assert_eq!(ran, "ran\n", "the tool of the first round ran once");
    let saved = saved(&env);
    assert_eq!(saved["openai-codex"]["access"], "new-refresh");
    assert_eq!(saved["openai-codex"]["refresh"], "rotated");
    // The refusal was one of the old token.
    let token = SecretString::new("new-refresh").unwrap();
    let health = HealthStore::in_config_dir(dir.path()).table();
    let login = LoginKey::new(&ProviderId::OpenAiCodex, &token);
    assert!(health.login_refusal(&login).is_none());
}

#[tokio::test]
async fn a_login_refused_again_after_its_renewal_hands_over_to_the_backup() {
    let dir = tempfile::tempdir().unwrap();
    let (url, log) = codex(
        |token| match token {
            "backup" => Ok(text("backup served")),
            _ => Err(401),
        },
        open_issuer(),
    )
    .await;
    let logins = json!({
        "openai-codex": login("main", "refresh", FAR),
        "openai-codex#2": login("backup", "refresh-2", FAR),
    });
    let env = machine(dir.path(), &url, logins);
    ask(&pool(&env), &env).await.unwrap();
    assert_eq!(
        *log.lock().unwrap(),
        ["ask main", "renew refresh", "ask new-refresh", "ask backup"]
    );
}

#[tokio::test]
async fn a_token_that_another_program_replaced_is_used_without_a_renewal() {
    let dir = tempfile::tempdir().unwrap();
    let (url, log) = codex(
        |token| match token {
            "from-elsewhere" => Ok(text("served")),
            _ => Err(401),
        },
        open_issuer(),
    )
    .await;
    // The file login of the Codex CLI is not Ocean's to renew.
    let mut env = machine(dir.path(), &url, json!({}));
    let cli = dir.path().join("codex-cli.json");
    let write = |token: &str| {
        let login = json!({"tokens": {"access_token": token, "account_id": "account"}});
        std::fs::write(&cli, login.to_string()).unwrap();
    };
    write("old");
    env.codex_auth_file = Some(cli.clone());
    let pool = pool(&env);
    assert!(ask(&pool, &env).await.is_err());
    write("from-elsewhere");
    ask(&pool, &env).await.unwrap();
    assert_eq!(
        *log.lock().unwrap(),
        ["ask old", "ask old", "ask from-elsewhere"]
    );
}

#[tokio::test]
async fn a_token_that_ends_during_a_turn_is_renewed_before_the_next_round() {
    let dir = tempfile::tempdir().unwrap();
    let (url, log) = codex(|_| Ok(text("served")), open_issuer()).await;
    let logins = json!({"openai-codex": login("first", "refresh", FAR)});
    let env = machine(dir.path(), &url, logins);
    let pool = pool(&env);
    ask(&pool, &env).await.unwrap();
    // Time has passed: the token ends in four minutes.
    let logins = json!({"openai-codex": login("first", "refresh", 240)});
    std::fs::write(env.auth_file.as_ref().unwrap(), logins.to_string()).unwrap();
    ask(&pool, &env).await.unwrap();
    ask(&pool, &env).await.unwrap();
    assert_eq!(
        *log.lock().unwrap(),
        [
            "ask first",
            "renew refresh",
            "ask new-refresh",
            "ask new-refresh"
        ]
    );
}

/// Waits until the issuer has got a request.
async fn issuer_was_asked(log: &Log) {
    let asked = async {
        while log.lock().unwrap().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    };
    let limit = std::time::Duration::from_secs(10);
    tokio::time::timeout(limit, asked).await.unwrap();
}

#[tokio::test]
async fn a_turn_waits_for_the_renewal_of_its_login_and_not_for_another() {
    let dir = tempfile::tempdir().unwrap();
    let issuer = Arc::new(tokio::sync::Semaphore::new(0));
    let (url, log) = codex(|_| Ok(text("served")), issuer.clone()).await;
    let logins = json!({
        "claude-code": login("claude", "claude-refresh", -1),
        "openai-codex": login("codex", "codex-refresh", FAR),
    });
    let env = machine(dir.path(), &url, logins);
    // The first caller gives up after the issuer has taken its refresh token.
    let early = env.clone();
    let caller = tokio::spawn(async move {
        ensure_login_fresh(&early, &ProviderId::ClaudeCode).await;
    });
    issuer_was_asked(&log).await;
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());

    let runtime = runtime_on(dir.path(), &env);
    let turn = runtime.prompt(prompt_req("hello", None), PromptControl::yolo(false));
    let limit = std::time::Duration::from_secs(10);
    let response = tokio::time::timeout(limit, turn).await.unwrap();
    assert!(response.ok, "{}", response.stderr);

    let mut waiting = Box::pin(ensure_login_fresh(&env, &ProviderId::ClaudeCode));
    let short = std::time::Duration::from_millis(100);
    assert!(tokio::time::timeout(short, &mut waiting).await.is_err());
    assert_eq!(saved(&env)["claude-code"]["access"], "claude");
    issuer.add_permits(1);
    tokio::time::timeout(limit, waiting).await.unwrap();
    assert_eq!(saved(&env)["claude-code"]["access"], "new-claude-refresh");
    assert_eq!(
        *log.lock().unwrap(),
        ["renew claude-refresh", "ask codex"],
        "one renewal for all callers"
    );
}

/// The login of a stand-in is mostly renewed in the background, for turns that never
/// need it. The next renewal must not take that one for its own.
#[tokio::test]
async fn a_renewal_that_nobody_waited_for_does_not_stand_in_for_the_next_one() {
    let dir = tempfile::tempdir().unwrap();
    let (url, log) = codex(|_| Ok(text("served")), open_issuer()).await;
    let env = machine(dir.path(), &url, json!({}));
    let expire = |refresh: &str| {
        let logins = json!({"openai-codex": login("codex", refresh, -1)});
        std::fs::write(env.auth_file.as_ref().unwrap(), logins.to_string()).unwrap();
    };
    let token = || saved(&env)["openai-codex"]["access"].clone();
    expire("one");
    begin_all(&env).await;
    let limit = std::time::Duration::from_secs(10);
    let renewed = async {
        while token() != "new-one" {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(limit, renewed).await.unwrap();
    // The task that saved the token ends after it.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    expire("two");
    ensure_login_fresh(&env, &ProviderId::OpenAiCodex).await;
    assert_eq!(token(), "new-two");
    assert_eq!(*log.lock().unwrap(), ["renew one", "renew two"]);
}

#[tokio::test]
async fn an_expired_login_of_another_provider_is_renewed_when_the_turn_moves_there() {
    let dir = tempfile::tempdir().unwrap();
    let (url, log) = codex(|_| Ok(text("codex served")), open_issuer()).await;
    let logins = json!({"openai-codex": login("codex", "refresh", -1)});
    let env = machine(dir.path(), &url, logins);
    let runtime = runtime_on(dir.path(), &env);
    let mut control = PromptControl::yolo(false);
    // DeepSeek has no key here.
    control.model_id = Some("deepseek/deepseek-v4-pro".into());
    let response = runtime.prompt(prompt_req("hello", None), control).await;
    assert!(response.ok, "{}", response.stderr);
    assert!(response.stdout.contains("codex served"));
    assert_eq!(*log.lock().unwrap(), ["renew refresh", "ask new-refresh"]);
}

#[tokio::test]
async fn a_request_outside_a_turn_renews_an_expired_login_too() {
    let dir = tempfile::tempdir().unwrap();
    let (url, log) = codex(|_| Ok(text("advice")), open_issuer()).await;
    let logins = json!({"openai-codex": login("codex", "refresh", -1)});
    let env = machine(dir.path(), &url, logins);
    let runtime = runtime_on(dir.path(), &env);
    let model = "openai-codex/gpt-6-astra";
    let advisor = Asker::new(Purpose::Advisor);
    let advice = runtime.complete_once(model, "", "advise", false, advisor);
    let (advice, _) = advice.await.unwrap();
    assert_eq!(advice, "advice");

    // Compaction asks the same way, and did not get past an expired login before.
    let logins = json!({"openai-codex": login("codex", "again", -1)});
    std::fs::write(env.auth_file.as_ref().unwrap(), logins.to_string()).unwrap();
    let (id, _) = seeded_session(&runtime, (0..30).map(|_| big_user(600)).collect());
    let compacted = runtime.compact_session(id).await.unwrap();
    assert!(compacted.ok, "{}", compacted.stderr);
    assert_eq!(
        *log.lock().unwrap(),
        [
            "renew refresh",
            "ask new-refresh",
            "renew again",
            "ask new-again"
        ]
    );
}
