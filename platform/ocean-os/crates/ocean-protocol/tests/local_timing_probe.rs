//! Opt-in timing probe for a real local model server, plus a stub check of the
//! probe itself.
//!
//! The numbers it prints are for choosing `OCEAN_LOCAL_FIRST_TOKEN_SECS` (cold
//! load or long prefill before the first token), `OCEAN_PROVIDER_STALL_SECS`
//! (silence between tokens) and `OCEAN_LOCAL_PARALLEL` (does one server run
//! requests side by side, or one after another?).
//!
//! `probe_real_local_model` is `#[ignore]`d: run it by hand, only when the
//! machine is idle (see docs/OPERATIONS.md). It only talks to plain-http
//! loopback or literal-IP URLs and sends a neutral filler prompt.

use futures::StreamExt;
use ocean_protocol::retry::RetryConfig;
use ocean_protocol::{
    AssistantMessageEvent, Context, Message, Model, OpenAiProvider, Provider, StreamOptions,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

// ---------------------------------------------------------------- the probe

struct ProbeConfig {
    url: String,
    model: String,
    provider: String,
    concurrency: usize,
    prompt_tokens: usize,
}

/// One request's timings, all measured from when that request was started.
#[derive(Debug, Default)]
struct Row {
    scenario: String,
    request: usize,
    headers_ms: Option<u128>,
    first_token_ms: Option<u128>,
    total_ms: u128,
    chunks: usize,
    output_tokens: u64,
    error: Option<String>,
}

struct Report {
    rows: Vec<Row>,
    serialized: Option<bool>,
    text: String,
}

/// Plain http to a loopback host or a literal IP only. Hosted, https or
/// named-host URLs are refused so the probe can never load a paid API.
fn check_url(raw: &str) -> Result<(), String> {
    let url = url::Url::parse(raw).map_err(|e| format!("not a URL: {raw} ({e})"))?;
    if url.scheme() != "http" {
        return Err(format!(
            "refusing {raw}: only plain http to a local server (no https/hosted APIs)"
        ));
    }
    match url.host() {
        Some(url::Host::Domain(host)) if host.eq_ignore_ascii_case("localhost") => Ok(()),
        Some(url::Host::Ipv4(_)) | Some(url::Host::Ipv6(_)) => Ok(()),
        _ => Err(format!(
            "refusing {raw}: host must be loopback or a literal IP address"
        )),
    }
}

/// About `tokens` tokens of neutral words (one common word is about one token).
fn filler_prompt(tokens: usize) -> String {
    const WORDS: [&str; 8] = [
        "river", "stone", "cloud", "paper", "window", "garden", "lamp", "table",
    ];
    let filler: Vec<&str> = (0..tokens).map(|i| WORDS[i % WORDS.len()]).collect();
    format!(
        "Here is a list of words: {}.\nIgnore the list. Count from one to twenty in words.",
        filler.join(" ")
    )
}

/// Lets this process run `concurrency` requests at once against `url`, so the
/// client-side gate does not serialize the probe itself.
fn open_gate(url: &str, concurrency: usize, gate_dir: &PathBuf) {
    let entry = format!("{}={concurrency}", url.trim_end_matches('/'));
    let spec = match std::env::var("OCEAN_LOCAL_PARALLEL") {
        Ok(old) if !old.is_empty() => format!("{old},{entry}"),
        _ => entry,
    };
    std::env::set_var("OCEAN_LOCAL_PARALLEL", spec);
    std::env::set_var("OCEAN_LOCAL_GATE_DIR", gate_dir);
}

async fn one_request(
    cfg: &ProbeConfig,
    provider: &OpenAiProvider,
    scenario: &str,
    request: usize,
) -> Row {
    let model = Model::openai_compat(&cfg.provider, &cfg.model, &cfg.url, 32_768, 256);
    let options = StreamOptions {
        api_key: Some("local".into()),
        max_tokens: Some(128),
        // One attempt: a retry would hide the real first-token time.
        retry_config: Some(RetryConfig {
            max_attempts: 1,
            base_delay: Duration::from_millis(10),
            max_delay: Duration::from_millis(10),
        }),
        ..Default::default()
    };
    let context = Context {
        messages: vec![Message::user_text(filler_prompt(cfg.prompt_tokens))],
        ..Default::default()
    };
    let mut row = Row {
        scenario: scenario.into(),
        request,
        ..Default::default()
    };
    let start = Instant::now();
    // `stream` returns once the response headers are in.
    match provider.stream(&model, &context, &options).await {
        Err(e) => row.error = Some(e.to_string()),
        Ok(mut stream) => {
            row.headers_ms = Some(start.elapsed().as_millis());
            while let Some(event) = stream.next().await {
                match event {
                    Ok(AssistantMessageEvent::TextDelta { delta, .. })
                    | Ok(AssistantMessageEvent::ThinkingDelta { delta, .. })
                    | Ok(AssistantMessageEvent::ToolCallDelta { delta, .. }) => {
                        if !delta.is_empty() {
                            row.chunks += 1;
                            row.first_token_ms
                                .get_or_insert(start.elapsed().as_millis());
                        }
                    }
                    Ok(AssistantMessageEvent::Done { message, .. }) => {
                        row.output_tokens = message.usage.output;
                    }
                    Ok(AssistantMessageEvent::Error { error, .. }) => {
                        row.error = Some(
                            error
                                .error_message
                                .unwrap_or_else(|| "stream error event".into()),
                        );
                    }
                    Ok(_) => {}
                    Err(e) => row.error = Some(e.to_string()),
                }
            }
        }
    }
    row.total_ms = start.elapsed().as_millis();
    row
}

/// Cold request, warm request, then `concurrency` requests at once.
async fn run_probe(cfg: &ProbeConfig) -> Report {
    // One for all requests: the time to build it would count as waiting for the
    // server, and would start the concurrent requests one after another.
    let provider = &OpenAiProvider::new();
    let mut rows = vec![
        one_request(cfg, provider, "cold", 1).await,
        one_request(cfg, provider, "warm", 1).await,
    ];
    let concurrent = futures::future::join_all(
        (1..=cfg.concurrency).map(|i| one_request(cfg, provider, "concurrent", i)),
    )
    .await;

    // A server that runs one request at a time makes the last one wait for an
    // earlier one to finish before its own first token.
    let ok: Vec<&Row> = concurrent
        .iter()
        .filter(|r| r.error.is_none() && r.first_token_ms.is_some())
        .collect();
    let width = (ok.len() >= 2).then(|| {
        parallel_width(
            &ok.iter()
                .filter_map(|r| Some((r.first_token_ms?, r.total_ms)))
                .collect::<Vec<_>>(),
        )
    });
    let serialized = width.map(|w| w == 1);
    let ran = ok.len();
    rows.extend(concurrent);

    let fmt = |v: Option<u128>| v.map_or("-".into(), |v| v.to_string());
    let mut text = format!(
        "# ocean local timing probe\n# url\t{}\n# model\t{}\n# provider\t{}\n\
         # prompt_tokens_approx\t{}\n# concurrency\t{}\n\
         scenario\trequest\theaders_ms\tfirst_token_ms\ttotal_ms\tchunks\toutput_tokens\terror\n",
        cfg.url, cfg.model, cfg.provider, cfg.prompt_tokens, cfg.concurrency
    );
    for r in &rows {
        text.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            r.scenario,
            r.request,
            fmt(r.headers_ms),
            fmt(r.first_token_ms),
            r.total_ms,
            r.chunks,
            r.output_tokens,
            r.error.as_deref().unwrap_or("-").replace(['\t', '\n'], " ")
        ));
    }
    text.push_str(&match width {
        Some(w) => format!(
            "# ran together\t{w} of {ran} (the server's slots for this model: set OCEAN_LOCAL_PARALLEL to {w} for this URL)\n"
        ),
        None => "# ran together\tunknown (fewer than 2 concurrent requests succeeded)\n".into(),
    });
    text.push_str(&if cfg.provider == "ollama" {
        format!(
            "# after a one-off run\tollama stop {} (not for a model a standing seat keeps loaded)\n",
            cfg.model
        )
    } else {
        "# after a one-off run\tstop the model server you started, by its own PID\n".into()
    });
    Report {
        rows,
        serialized,
        text,
    }
}

fn gate_dir(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!("ocean-timing-probe-{tag}-{}", std::process::id()))
}

// ---------------------------------------------------------------- real run

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "talks to a real local model server; run by hand when the host is idle"]
async fn probe_real_local_model() {
    let url = std::env::var("OCEAN_TIMING_URL")
        .expect("set OCEAN_TIMING_URL, e.g. http://127.0.0.1:11434/v1");
    if let Err(e) = check_url(&url) {
        panic!("{e}");
    }
    let model = std::env::var("OCEAN_TIMING_MODEL").expect("set OCEAN_TIMING_MODEL");
    let num = |key: &str, default: usize| {
        std::env::var(key).map_or(default, |v| {
            v.parse()
                .unwrap_or_else(|_| panic!("{key} must be a number"))
        })
    };
    let cfg = ProbeConfig {
        url,
        model,
        provider: std::env::var("OCEAN_TIMING_PROVIDER").unwrap_or_else(|_| "ollama".into()),
        concurrency: num("OCEAN_TIMING_CONCURRENCY", 2).max(1),
        prompt_tokens: num("OCEAN_TIMING_PROMPT_TOKENS", 2000),
    };
    let dir = gate_dir("real");
    open_gate(&cfg.url, cfg.concurrency, &dir);
    let report = run_probe(&cfg).await;
    let _ = std::fs::remove_dir_all(&dir);
    println!("{}", report.text);
    if let Ok(path) = std::env::var("OCEAN_TIMING_REPORT") {
        std::fs::write(&path, &report.text).unwrap();
        println!("report written to {path}");
    }
}

// ---------------------------------------------------------------- stub check

const PREFILL: Duration = Duration::from_millis(400);

async fn read_request(socket: &mut tokio::net::TcpStream) -> bool {
    let mut request = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = match socket.read(&mut buf).await {
            Ok(0) | Err(_) => return false,
            Ok(n) => n,
        };
        request.extend_from_slice(&buf[..n]);
        if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&request[..end]).to_ascii_lowercase();
            let length = headers
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(0);
            while request.len() < end + 4 + length {
                match socket.read(&mut buf).await {
                    Ok(0) | Err(_) => return false,
                    Ok(n) => request.extend_from_slice(&buf[..n]),
                }
            }
            return true;
        }
    }
}

/// Headers at once, `PREFILL` of silence, then four tokens 60ms apart. With
/// `serial`, one request at a time (like a one-slot server).
async fn stub(listener: tokio::net::TcpListener, serial: bool) {
    let slot = Arc::new(tokio::sync::Mutex::new(()));
    loop {
        let Ok((mut socket, _)) = listener.accept().await else {
            return;
        };
        let slot = slot.clone();
        tokio::spawn(async move {
            if !read_request(&mut socket).await {
                return;
            }
            let head =
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n";
            let _ = socket.write_all(head.as_bytes()).await;
            let _held = if serial {
                Some(slot.lock().await)
            } else {
                None
            };
            tokio::time::sleep(PREFILL).await;
            let token = "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"one \"}}]}\n\n";
            for _ in 0..4 {
                let _ = socket.write_all(token.as_bytes()).await;
                tokio::time::sleep(Duration::from_millis(60)).await;
            }
            let end = "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
                       data: {\"choices\":[],\"usage\":{\"prompt_tokens\":50,\"completion_tokens\":4,\"total_tokens\":54}}\n\n\
                       data: [DONE]\n\n";
            let _ = socket.write_all(end.as_bytes()).await;
        });
    }
}

/// How many concurrent requests the server ran at once: those whose first
/// token came before the first one finished. The rest waited for a slot.
fn parallel_width(runs: &[(u128, u128)]) -> usize {
    let Some(first_done) = runs.iter().map(|&(_, total)| total).min() else {
        return 0;
    };
    runs.iter()
        .filter(|&&(first, _)| first < first_done)
        .count()
        .max(1)
}

/// Measured on the Studio's Ollama (`OLLAMA_NUM_PARALLEL=2`), 4 at once:
/// two ran together and two waited, which the old yes/no verdict called
/// "serialized".
#[test]
fn the_width_of_a_two_slot_server_is_two() {
    let studio = [(196, 6545), (1335, 4314), (4483, 9694), (6703, 10114)];
    assert_eq!(parallel_width(&studio), 2);
    assert_eq!(parallel_width(&[(10, 100), (110, 200), (210, 300)]), 1);
    assert_eq!(parallel_width(&[(10, 300), (12, 310), (15, 305)]), 3);
    assert_eq!(parallel_width(&[]), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_probe_measures_a_stub_server() {
    let dir = gate_dir("stub");
    let mut failures = Vec::new();
    let mut texts = Vec::new();
    for serial in [false, true] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let server = tokio::spawn(stub(listener, serial));
        let cfg = ProbeConfig {
            url,
            model: "neutral-fixture:1b".into(),
            provider: "ollama".into(),
            concurrency: 3,
            prompt_tokens: 50,
        };
        check_url(&cfg.url).unwrap();
        open_gate(&cfg.url, cfg.concurrency, &dir);
        let report = tokio::time::timeout(Duration::from_secs(30), run_probe(&cfg))
            .await
            .expect("probe ends within 30s");
        server.abort();

        // Round-trip the report through a file, as the real run writes it.
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("report-{serial}.tsv"));
        std::fs::write(&path, &report.text).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        texts.push(text.clone());

        let concurrent = report
            .rows
            .iter()
            .filter(|r| r.scenario == "concurrent")
            .count();
        if report.rows.len() != 5 || concurrent != 3 {
            failures.push(format!("serial={serial}: rows {}", report.rows.len()));
        }
        for r in &report.rows {
            let sane = r.error.is_none()
                && r.headers_ms <= r.first_token_ms
                && r.headers_ms.is_some()
                && r.first_token_ms.is_some_and(|f| f >= PREFILL.as_millis())
                && r.total_ms >= r.first_token_ms.unwrap_or(u128::MAX)
                && r.chunks == 4
                && r.output_tokens == 4;
            if !sane {
                failures.push(format!("serial={serial}: insane row {r:?}"));
            }
        }
        // The stub sends its headers before the prefill wait. A busy machine can read them
        // as late as the first token, but not every time.
        let headers_first =
            |r: &Row| r.headers_ms.map(|h| h + PREFILL.as_millis() / 2) < r.first_token_ms;
        if !report.rows.iter().any(headers_first) {
            failures.push(format!("serial={serial}: no headers before the token"));
        }
        if report.serialized != Some(serial) {
            failures.push(format!("serial={serial}: verdict {:?}", report.serialized));
        }
        if text
            .lines()
            .filter(|l| l.starts_with("concurrent\t"))
            .count()
            != 3
            || !text.contains("ollama stop neutral-fixture:1b")
        {
            failures.push(format!("serial={serial}: report text incomplete"));
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    let all = texts.join("\n");
    println!("{all}");
    assert!(failures.is_empty(), "{failures:?}\n{all}");
}

#[test]
fn the_probe_refuses_hosted_urls() {
    for ok in [
        "http://127.0.0.1:11434/v1",
        "http://localhost:8080/v1",
        "http://[::1]:8080/v1",
        "http://100.64.1.2:11434/v1",
    ] {
        assert!(check_url(ok).is_ok(), "{ok}");
    }
    for bad in [
        "https://127.0.0.1:11434/v1",
        "https://api.openai.com/v1",
        "http://api.example.com/v1",
        "http://studio.local:11434/v1",
        "not a url",
    ] {
        assert!(check_url(bad).is_err(), "{bad}");
    }
}
