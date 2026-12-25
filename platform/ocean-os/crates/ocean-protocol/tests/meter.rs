//! Every request to a model leaves one row, however it ends, and no row holds the
//! key or the text of a request.
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::StreamExt;
use ocean_core::usage::{Asker, Login, ModelRequest, Purpose, Tokens};
use ocean_protocol::retry::RetryConfig;
use ocean_protocol::{
    limit_windows, now_ms, stream_simple, AssistantMessageEvent, Context, Message, Meter,
    MeterSink, Model, StreamOptions,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const KEY: &str = "the-key-of-this-test";
const PROMPT: &str = "the prompt of this test";
const LIMIT: Duration = Duration::from_secs(20);

type Rows = Arc<Mutex<Vec<ModelRequest>>>;

struct Route {
    model: Model,
    /// A reply without its end, and the end with what it used.
    begin: &'static str,
    end: &'static str,
    used: Tokens,
}

fn used(fresh: u64, cached: u64, written: u64, output: u64, reasoning: u64) -> Tokens {
    Tokens {
        fresh,
        cached,
        written,
        output,
        reasoning,
    }
}

/// Another Ocean that passes on what Anthropic told it. It repeats a request itself.
fn hub() -> Route {
    let model = Model::openai_compat("kimi", "kimi-k3", "", 8_192, 1_024);
    Route {
        model: Model {
            api: "ocean-hub".into(),
            ..model
        },
        begin: "{\"type\":\"text_delta\",\"content_index\":0,\"delta\":\"hi\"}\n",
        end: concat!(
            "{\"type\":\"done\",\"reason\":\"stop\",\"message\":{\"content\":[],\"api\":\"a\",",
            "\"provider\":\"p\",\"model\":\"m\",\"stop_reason\":\"stop\",\"usage\":{\"input\":10,",
            "\"cache_read\":200,\"cache_write\":30,\"output\":7,\"total_tokens\":247}}}\n"
        ),
        used: used(10, 200, 30, 7, 0),
    }
}

/// The routes that repeat a request here.
fn routes() -> Vec<Route> {
    vec![
        Route {
            model: Model::anthropic_claude_sonnet_4_6(),
            begin: concat!(
                "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m\",",
                "\"model\":\"m\",\"usage\":{\"input_tokens\":10,\"cache_read_input_tokens\":200,",
                "\"cache_creation_input_tokens\":30,\"output_tokens\":1}}}\n\n",
                "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,",
                "\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
                "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,",
                "\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\n"
            ),
            end: concat!(
                "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":",
                "{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":7}}\n\n",
                "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
            ),
            used: used(10, 200, 30, 7, 0),
        },
        Route {
            model: Model::openai_gpt_4o_mini(),
            begin: "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\n",
            end: concat!(
                "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":240,\"completion_tokens\":7,",
                "\"total_tokens\":247,\"prompt_tokens_details\":{\"cached_tokens\":200},",
                "\"completion_tokens_details\":{\"reasoning_tokens\":3}}}\n\ndata: [DONE]\n\n"
            ),
            used: used(40, 200, 0, 7, 3),
        },
        Route {
            model: Model::codex("fixture", 8_192, 1_024),
            begin: "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\n",
            end: concat!(
                "data: {\"type\":\"response.completed\",\"response\":{\"usage\":{",
                "\"input_tokens\":240,\"output_tokens\":7,\"total_tokens\":247,",
                "\"input_tokens_details\":{\"cached_tokens\":200,\"cache_write_tokens\":30},",
                "\"output_tokens_details\":{\"reasoning_tokens\":3}}}}\n\n"
            ),
            used: used(10, 200, 30, 7, 3),
        },
        Route {
            model: Model::gemini("gemini-4-hydrogen", 8_192, 1_024),
            begin: "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"hi\"}]}}]}\n\n",
            end: concat!(
                "data: {\"candidates\":[{\"content\":{\"parts\":[]},\"finishReason\":\"STOP\"}],",
                "\"usageMetadata\":{\"promptTokenCount\":240,\"cachedContentTokenCount\":200,",
                "\"candidatesTokenCount\":4,\"thoughtsTokenCount\":3,\"totalTokenCount\":247}}\n\n"
            ),
            used: used(40, 200, 0, 7, 3),
        },
    ]
}

fn options(address: &str) -> (StreamOptions, Rows) {
    let rows = Rows::default();
    let kept = rows.clone();
    let meter = Meter {
        sink: MeterSink::new(move |row| kept.lock().unwrap().push(row)),
        asker: Asker {
            session: Some("chat".into()),
            ..Asker::new(Purpose::Turn).sent_by(Some("ocean-room/lobby"))
        },
        login: Login {
            provider: "route".into(),
            key: Some("route:hash".into()),
            label: Some("work".into()),
            pays: None,
        },
    };
    let options = StreamOptions {
        api_key: Some(KEY.into()),
        base_url: Some(address.into()),
        retry_config: Some(RetryConfig {
            max_attempts: 2,
            base_delay: Duration::from_millis(1),
            max_delay: Duration::from_millis(1),
        }),
        meter: Some(meter),
        ..Default::default()
    };
    (options, rows)
}

fn context() -> Context {
    Context {
        messages: vec![Message::user_text(PROMPT)],
        ..Default::default()
    }
}

/// Take one request and read all of it.
async fn accept(listener: &TcpListener) -> TcpStream {
    let (mut socket, _) = listener.accept().await.unwrap();
    let mut request = Vec::new();
    let mut part = [0; 4_096];
    loop {
        let read = socket.read(&mut part).await.unwrap();
        assert!(read > 0, "the request ends early");
        request.extend_from_slice(&part[..read]);
        let Some(end) = request.windows(4).position(|four| four == b"\r\n\r\n") else {
            continue;
        };
        let head = String::from_utf8_lossy(&request[..end]).to_ascii_lowercase();
        let length = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length: "))
            .map_or(0, |length| length.trim().parse().unwrap());
        if request.len() >= end + 4 + length {
            return socket;
        }
    }
}

/// `head` is the status with the headers. The body ends with the connection.
async fn answer(listener: &TcpListener, head: &str, body: &str) -> TcpStream {
    let mut socket = accept(listener).await;
    let reply = format!("HTTP/1.1 {head}\r\nConnection: close\r\n\r\n{body}");
    socket.write_all(reply.as_bytes()).await.unwrap();
    socket
}

/// Read the reply to its end. Whether it was complete.
async fn read(model: &Model, options: &StreamOptions) -> bool {
    let Ok(mut stream) = stream_simple(model, &context(), options).await else {
        return false;
    };
    let mut complete = false;
    while let Some(event) = stream.next().await {
        complete = matches!(event, Ok(AssistantMessageEvent::Done { .. }));
    }
    complete
}

fn only(rows: &Rows, route: &str) -> ModelRequest {
    let rows = rows.lock().unwrap();
    assert_eq!(rows.len(), 1, "{route}: {rows:?}");
    let text = format!("{rows:?}");
    assert!(!text.contains(KEY) && !text.contains(PROMPT), "{text}");
    rows[0].clone()
}

const STREAM: &str = "200 OK\r\nContent-Type: text/event-stream\r\nx-request-id: req_2";

#[tokio::test]
async fn a_reply_leaves_one_row_with_what_it_used() {
    for route in routes().into_iter().chain([hub()]) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let (options, rows) = options(&address);
        let body = format!("{}{}", route.begin, route.end);
        let server = async {
            answer(&listener, STREAM, &body).await;
        };
        let before = now_ms();
        let both = async { tokio::join!(server, read(&route.model, &options)).1 };
        assert!(tokio::time::timeout(LIMIT, both).await.unwrap());

        let row = only(&rows, &route.model.api);
        assert_eq!(row.tokens, Some(route.used), "{}", route.model.api);
        assert_eq!((row.tries, &row.failure), (1, &None));
        assert_eq!(row.limits, None);
        let named = route.model.api != "ocean-hub";
        assert_eq!(row.request_id.as_deref(), named.then_some("req_2"));
        assert_eq!((&row.api, &row.model), (&route.model.api, &route.model.id));
        assert!(row.first_token_ms.unwrap() <= row.total_ms);
        assert!((before..=now_ms()).contains(&row.at_ms));
        assert_eq!(row.asker, options.meter.as_ref().unwrap().asker);
        assert_eq!(row.asker.client.as_deref(), Some("ocean-room"));
        assert_eq!(row.login, options.meter.unwrap().login);
    }
}

#[tokio::test]
async fn a_refusal_that_passes_is_a_try_of_the_same_row() {
    for route in routes() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let (options, rows) = options(&address);
        let body = format!("{}{}", route.begin, route.end);
        let server = async {
            answer(&listener, "503 Busy\r\nx-request-id: req_1", "{}").await;
            answer(&listener, STREAM, &body).await;
        };
        let both = async { tokio::join!(server, read(&route.model, &options)).1 };
        assert!(tokio::time::timeout(LIMIT, both).await.unwrap());

        let row = only(&rows, &route.model.api);
        assert_eq!((row.tries, &row.failure), (2, &None));
        assert_eq!(row.request_id.as_deref(), Some("req_2"));
    }
}

/// A refusal says how full the windows are, and the reply after it says less.
#[tokio::test]
async fn the_limits_that_an_answer_names_are_in_its_row() {
    const LIMITS: &str = "x-codex-primary-used-percent: 40\r\nx-codex-plan-type: pro\r\n\
        x-codex-primary-reset-at: 1798203600\r\nx-codex-primary-window-minutes: 300";
    for route in routes() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let (options, rows) = options(&address);
        let body = format!("{}{}", route.begin, route.end);
        let before = now_ms();
        let server = async {
            answer(&listener, &format!("503 Busy\r\n{LIMITS}"), "{}").await;
            answer(&listener, STREAM, &body).await;
        };
        let both = async { tokio::join!(server, read(&route.model, &options)).1 };
        assert!(tokio::time::timeout(LIMIT, both).await.unwrap());

        let limits = only(&rows, &route.model.api).limits.expect("limits");
        assert_eq!(limits.numbers.len(), 3, "{limits:?}");
        assert!((before..=now_ms()).contains(&limits.at_ms));
        let windows = limit_windows(&limits);
        let [window] = &windows[..] else {
            panic!("{windows:?}");
        };
        assert_eq!((window.name.as_str(), window.used_percent), ("5h", 40.0));
        assert_eq!(window.resets_at_ms, Some(1_798_203_600_000));
    }
}

#[tokio::test]
async fn a_spent_limit_leaves_its_reset_and_no_tokens() {
    // The message quotes the key, and a code is only kept when it is a name.
    let refusals = [
        (
            r#"{"error":{"type":"usage_limit_reached","message":"the-key-of-this-test","resets_in_seconds":3600}}"#,
            Some("usage_limit_reached"),
        ),
        (
            r#"{"error":{"type":"usage_limit_reached","code":"for the-key-of-this-test","resets_in_seconds":3600}}"#,
            None,
        ),
        (
            r#"{"error":{"type":"usage_limit_reached","code":"the-key-of-this-test","resets_in_seconds":3600}}"#,
            None,
        ),
    ];
    for route in routes() {
        for (body, code) in refusals {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = format!("http://{}", listener.local_addr().unwrap());
            let (options, rows) = options(&address);
            let head = "429 Too Many Requests\r\nrequest-id: req_1";
            let server = async {
                answer(&listener, head, body).await;
            };
            let before = now_ms();
            let both = async { tokio::join!(server, read(&route.model, &options)).1 };
            assert!(!tokio::time::timeout(LIMIT, both).await.unwrap());

            let row = only(&rows, &route.model.api);
            assert_eq!((row.tokens, row.first_token_ms, row.tries), (None, None, 1));
            assert_eq!(row.request_id.as_deref(), Some("req_1"));
            let failure = row.failure.unwrap();
            assert_eq!((failure.class, failure.status), ("quota spent", Some(429)));
            assert_eq!(failure.code.as_deref(), code, "{}", route.model.api);
            let hour = 3_600_000;
            let reset = failure.resets_at_ms.unwrap();
            assert!((before + hour..=now_ms() + hour).contains(&reset));
        }
    }
}

#[tokio::test]
async fn a_reply_that_nobody_reads_on_has_no_known_tokens() {
    for route in routes().into_iter().chain([hub()]) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let (options, rows) = options(&address);
        let cancelled = async {
            let server = answer(&listener, STREAM, route.begin);
            let context = context();
            let request = stream_simple(&route.model, &context, &options);
            let (_open, stream) = tokio::join!(server, request);
            let mut stream = stream.unwrap();
            while !matches!(
                stream.next().await.unwrap().unwrap(),
                AssistantMessageEvent::TextDelta { .. }
            ) {}
            assert!(rows.lock().unwrap().is_empty(), "the reply goes on");
            drop(stream);
        };
        tokio::time::timeout(LIMIT, cancelled).await.unwrap();

        let row = only(&rows, &route.model.api);
        assert_eq!(row.tokens, None, "unknown is not zero");
        assert!(row.first_token_ms.is_some());
        assert_eq!(row.failure.unwrap().class, "cancelled");
    }
}

#[tokio::test]
async fn a_request_that_is_dropped_before_the_answer_leaves_a_row_too() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let (options, rows) = options(&address);
    let (model, context) = (Model::openai_gpt_4o_mini(), context());
    let dropped = async {
        let mut request = Box::pin(stream_simple(&model, &context, &options));
        tokio::select! {
            _ = &mut request => panic!("nobody answered"),
            _open = accept(&listener) => {}
        }
    };
    tokio::time::timeout(LIMIT, dropped).await.unwrap();
    let row = only(&rows, "dropped");
    assert_eq!((row.tokens, row.tries), (None, 1));
    assert_eq!(row.failure.unwrap().class, "cancelled");
}

#[tokio::test]
async fn a_request_that_never_leaves_has_no_tries() {
    let (mut options, rows) = options("http://127.0.0.1:9");
    options.api_key = None;
    assert!(!read(&Model::openai_gpt_4o_mini(), &options).await);
    let row = only(&rows, "without a key");
    assert_eq!((row.tries, row.tokens), (0, None));
    assert!(row.failure.is_some());
}

/// Grok reports what each of its rounds used, and at the end the sum of them.
#[cfg(unix)]
#[tokio::test]
async fn a_program_leaves_one_row_with_its_closing_figure() {
    use std::os::unix::fs::PermissionsExt;
    const SCRIPT: &str = r#"#!/bin/sh
cat <<'EVENTS'
{"type":"usage","usage":{"input_tokens":5,"output_tokens":2}}
{"type":"text","data":"hi"}
{"type":"usage","usage":{"input_tokens":5,"output_tokens":2}}
{"type":"end","stopReason":"end_turn","usage":{"input_tokens":11,"cache_read_input_tokens":100,"output_tokens":4,"reasoning_tokens":1}}
EVENTS
"#;
    let folder = tempfile::tempdir().unwrap();
    let program = folder.path().join("grok");
    std::fs::write(&program, SCRIPT).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    let path = std::env::var("PATH").unwrap();
    // No other test of this file starts a program.
    std::env::set_var("PATH", format!("{}:{path}", folder.path().display()));

    let (mut options, rows) = options("");
    options.native_cli_authorized = true;
    options.native_cli_cwd = Some(folder.path().canonicalize().unwrap());
    let model = Model {
        api: "native-cli".into(),
        ..Model::openai_compat("grok", "grok-4.7", "", 200_000, 16_384)
    };
    let complete = tokio::time::timeout(LIMIT, read(&model, &options)).await;
    assert!(complete.unwrap());
    let row = only(&rows, "grok");
    assert_eq!(row.tokens, Some(used(11, 100, 0, 4, 1)));
    assert_eq!((row.tries, row.failure), (1, None));
    assert!(row.first_token_ms.is_some());
}
