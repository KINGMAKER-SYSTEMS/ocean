//! A turn that runs once, however often it is asked for.
//!
//! An answer can get lost on the way, and then nobody here knows whether the
//! turn runs. So its request has a `message_id` of its own and goes again until
//! Ocean answers: Ocean starts one id once. How the turn ends is saved, so that
//! can be read after a restart as well. The contract is in
//! `docs/SESSION_MESSAGES.md`. The web app, the courier hub and `oceanmesh` try
//! again in the same way.

use std::{fmt, time::Duration};

use ocean_agent_sdk::{AgentTurnId, AgentTurnRequest, AgentTurnResponse};
use ocean_core::{
    PermissionStatus, SessionDetail, SessionId, SessionResponse, TokenUsage, NOBODY_CAN_APPROVE,
};
use reqwest::{Client, RequestBuilder, StatusCode};
use serde::Deserialize;
use serde_json::Value;
use tokio::time::Instant;

/// The pauses before a request goes again.
pub const PAUSES: [Duration; 4] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
    Duration::from_secs(8),
];
/// How long Ocean may take for an answer that it does not hold back.
const ANSWER_LIMIT: Duration = Duration::from_secs(15);
/// How long one request waits for news about a turn. Ocean's own limit is 55.
const HELD_SECS: u64 = 50;
/// How long a turn that runs may be out of reach.
const LONGEST_OUTAGE: Duration = Duration::from_secs(5 * 60);

/// What `/health` has to say as `session_messages`: this Ocean starts one id
/// once, and knows `on_restart` and `create_if_missing`.
const KNOWS_ON_RESTART: u64 = 3;
/// It also resumes what a person wrote. Before, only a turn without an id went on
/// after a restart when its request said nothing about restarts.
const RESUMES_A_PERSONS_TURN: u64 = 5;
/// Ocean's words when it cannot tell whether it has the turn.
const LOOKUP_FAILED: &str = "message_lookup_failed";

/// Why a turn was not started, or may not have been.
#[derive(Debug)]
pub enum SendError {
    /// It never reached Ocean.
    Unsent(String),
    /// Somebody said no, so nothing runs.
    Refused {
        status: StatusCode,
        reason: Option<String>,
    },
    /// This Ocean knows no ids, and the request cannot go without one.
    TooOld,
    /// Nobody can tell whether it runs.
    Unknown(String),
}

impl fmt::Display for SendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsent(why) => write!(f, "cannot reach Ocean: {why}"),
            Self::Refused { status, reason } => match reason {
                Some(reason) => write!(f, "Ocean refused the turn: {reason}"),
                None => write!(f, "Ocean refused the turn ({status})"),
            },
            Self::TooOld => {
                f.write_str("the Ocean that runs is too old for this; update and restart it")
            }
            Self::Unknown(why) => write!(f, "nobody can tell whether the turn runs: {why}"),
        }
    }
}

impl std::error::Error for SendError {}

enum Failure {
    Final(SendError),
    /// No answer, so the request may go again.
    Lost(String),
}

/// Start a turn. A request with a `message_id` goes again until Ocean answers.
/// `on_retry` gets the number of the next try and of the last one.
///
/// Without `on_restart` it has to be what a person wrote. An Ocean that would not
/// resume that gets it without its id, and only once: again only when no
/// connection came about. A request that sets `on_restart` never goes without its
/// id.
pub async fn send(
    http: &Client,
    base: &str,
    request: &AgentTurnRequest,
    on_retry: impl FnMut(usize, usize),
) -> Result<AgentTurnResponse, SendError> {
    let post = http.post(turns_at(base));
    send_by(http, base, post, request, on_retry).await
}

/// Where a turn goes.
pub fn turns_at(base: &str) -> String {
    format!("{base}/v1/agent/turns")
}

/// [`send`] with a POST to [`turns_at`] that the caller has begun, which can prove who
/// sends the turn.
pub async fn send_by(
    http: &Client,
    base: &str,
    post: RequestBuilder,
    request: &AgentTurnRequest,
    on_retry: impl FnMut(usize, usize),
) -> Result<AgentTurnResponse, SendError> {
    send_with_pauses(http, base, post, request, on_retry, &PAUSES).await
}

async fn send_with_pauses(
    http: &Client,
    base: &str,
    post: RequestBuilder,
    request: &AgentTurnRequest,
    mut on_retry: impl FnMut(usize, usize),
    pauses: &[Duration],
) -> Result<AgentTurnResponse, SendError> {
    let mut sent = false;
    let mut next_pause = pauses.iter().enumerate();
    loop {
        let Some(begun) = post.try_clone() else {
            // It has no body yet, so its address cannot be used.
            let why = post.build().err().map(|error| error.to_string());
            return Err(SendError::Unsent(why.unwrap_or_default()));
        };
        let why = match try_once(http, base, begun, request, &mut sent).await {
            Ok(turn) => return Ok(turn),
            Err(Failure::Final(error)) => return Err(error),
            Err(Failure::Lost(why)) => why,
        };
        let Some((pause, duration)) = next_pause.next() else {
            return Err(if sent {
                SendError::Unknown(why)
            } else {
                SendError::Unsent(why)
            });
        };
        on_retry(pause + 2, pauses.len() + 1);
        tokio::time::sleep(*duration).await;
    }
}

/// `sent` tells whether Ocean may have the request.
async fn try_once(
    http: &Client,
    base: &str,
    post: RequestBuilder,
    request: &AgentTurnRequest,
    sent: &mut bool,
) -> Result<AgentTurnResponse, Failure> {
    // A repeat is only safe with the Ocean that answers now.
    let level = level(http, base).await.map_err(Failure::Lost)?;
    let once = match request.on_restart {
        Some(_) => level >= KNOWS_ON_RESTART,
        None => level >= RESUMES_A_PERSONS_TURN,
    };
    if !once && *sent {
        let why = "an older Ocean answers now, and a repeat is not safe with it";
        return Err(Failure::Final(SendError::Unknown(why.into())));
    }
    if !once && request.on_restart.is_some() {
        return Err(Failure::Final(SendError::TooOld));
    }
    let post = if once {
        let body = serde_json::to_vec(request).expect("a turn request is JSON");
        // Even a slow connection carries 50 bytes in a millisecond.
        let limit = ANSWER_LIMIT + Duration::from_millis(body.len() as u64 / 50);
        post.header("content-type", "application/json")
            .timeout(limit)
            .body(body)
    } else {
        post.json(&AgentTurnRequest {
            message_id: None,
            ..request.clone()
        })
    };
    let mut lost = |why: String| {
        *sent = true;
        if once {
            Failure::Lost(why)
        } else {
            Failure::Final(SendError::Unknown(why))
        }
    };
    let response = match post.send().await {
        Ok(response) => response,
        Err(error) if error.is_connect() => return Err(Failure::Lost(error.to_string())),
        Err(error) => return Err(lost(error.to_string())),
    };
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    if refuses(status) {
        let reason = stated_reason(&body);
        return Err(Failure::Final(SendError::Refused { status, reason }));
    }
    match serde_json::from_str::<AgentTurnResponse>(&body) {
        Ok(turn) if !status.is_server_error() => Ok(turn),
        // Ocean's own words, so it knows that nothing runs.
        Ok(turn) if once && turn.error.as_deref() != Some(LOOKUP_FAILED) => {
            let reason = turn.error;
            Err(Failure::Final(SendError::Refused { status, reason }))
        }
        _ => Err(lost(format!("the answer was {status} without a turn"))),
    }
}

/// `session_messages` of the Ocean that answers now, 0 from one without it.
async fn level(http: &Client, base: &str) -> Result<u64, String> {
    let health = http.get(format!("{base}/health")).timeout(ANSWER_LIMIT);
    let health = health
        .send()
        .await
        .and_then(|health| health.error_for_status());
    let health: Value = match health {
        Ok(health) => health.json().await,
        Err(error) => Err(error),
    }
    .map_err(|error| error.to_string())?;
    Ok(health["session_messages"].as_u64().unwrap_or_default())
}

/// Whether this status proves that nothing runs. Ocean says 408 only about a turn
/// that has run.
fn refuses(status: StatusCode) -> bool {
    status.is_client_error() && status != StatusCode::REQUEST_TIMEOUT
}

/// The `error` of an answer.
pub fn stated_reason(body: &str) -> Option<String> {
    let answer: Value = serde_json::from_str(body).ok()?;
    let reason = answer["error"].as_str()?.trim();
    (!reason.is_empty()).then(|| reason.to_owned())
}

/// A turn as `GET /v1/messages/{id}` tells of it.
#[derive(Debug, Deserialize)]
pub struct Message {
    pub rev: String,
    pub state: String,
    pub reason: Option<String>,
    pub session_id: SessionId,
    attempt: u32,
    started_ms: Option<i64>,
    finished_ms: Option<i64>,
    pub permissions: Vec<PermissionStatus>,
    /// Null while the turn runs, and when Ocean stopped before it was saved.
    pub result: Option<TurnResult>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct TurnResult {
    pub text: String,
    pub error: Option<String>,
    pub truncated: bool,
    pub stop_reason: String,
    pub usage: TokenUsage,
    pub wall_ms: u64,
}

impl Message {
    pub fn has_ended(&self) -> bool {
        !matches!(self.state.as_str(), "queued" | "running" | "waiting")
    }

    /// Whether `result` lacks some of the text, or all of it.
    pub fn is_cut(&self) -> bool {
        self.result.as_ref().is_none_or(|result| result.truncated)
    }

    /// Whether a restart cut the turn off, and what needed an approval after that
    /// was denied without a question. Without the session nobody can rule it out.
    pub fn went_on_unapproved(&self, session: Option<&SessionDetail>) -> bool {
        let denied = |session: &SessionDetail| {
            let mut texts = session.tool_context.iter().map(|step| &step.text);
            texts.any(|text| text.contains(NOBODY_CAN_APPROVE))
        };
        self.attempt > 1 && session.is_none_or(denied)
    }

    /// All that the agent said in this turn, as its session has it.
    pub fn text_in(&self, session: &SessionDetail) -> String {
        let mut text = String::new();
        for entry in &session.transcript {
            let in_turn = entry.timestamp_ms >= self.started_ms
                && self
                    .finished_ms
                    .is_none_or(|end| entry.timestamp_ms <= Some(end));
            if entry.role == "assistant" && in_turn && !entry.text.is_empty() {
                text.push_str(&entry.text);
                if !text.ends_with('\n') {
                    text.push('\n');
                }
            }
        }
        text
    }
}

/// Wait until there is news about a turn that Ocean has: something else than
/// `after`, the `rev` of the last answer. A restart of Ocean is waited out.
pub async fn news(
    http: &Client,
    base: &str,
    id: AgentTurnId,
    after: Option<&str>,
) -> anyhow::Result<Message> {
    let mut url = format!("{base}/v1/messages/{id}?wait={HELD_SECS}");
    if let Some(rev) = after {
        url.push_str(&format!("&after={rev}"));
    }
    let limit = ANSWER_LIMIT + Duration::from_secs(HELD_SECS);
    let mut pauses = PAUSES.iter();
    let mut answered = Instant::now();
    loop {
        let why = match read(http.get(&url).timeout(limit)).await {
            Ok((StatusCode::OK, body)) => {
                let message: Message = serde_json::from_str(&body)?;
                if after != Some(&message.rev) {
                    return Ok(message);
                }
                // An Ocean that shuts down answers at once, again and again.
                (pauses, answered) = (PAUSES.iter(), Instant::now());
                String::new()
            }
            Ok((status, body)) if refuses(status) => {
                let reason = stated_reason(&body).unwrap_or_else(|| status.to_string());
                anyhow::bail!("Ocean does not tell how the turn {id} is doing: {reason}");
            }
            Ok((status, _)) => status.to_string(),
            Err(error) => error.to_string(),
        };
        anyhow::ensure!(
            answered.elapsed() < LONGEST_OUTAGE,
            "no answer from Ocean for {} minutes ({why}). The turn {id} may still run",
            LONGEST_OUTAGE.as_secs() / 60
        );
        let pause = pauses.next().or(PAUSES.last());
        tokio::time::sleep(*pause.expect("there are pauses")).await;
    }
}

async fn read(request: reqwest::RequestBuilder) -> reqwest::Result<(StatusCode, String)> {
    let response = request.send().await?;
    Ok((response.status(), response.text().await?))
}

/// The session of a turn, for what the turn's result does not hold.
pub async fn session(http: &Client, base: &str, id: SessionId) -> anyhow::Result<SessionDetail> {
    let session = http.get(format!("{base}/v1/sessions/{id}"));
    let session = session.timeout(ANSWER_LIMIT).send().await?;
    let session: SessionResponse = session.error_for_status()?.json().await?;
    session
        .session
        .ok_or_else(|| anyhow::anyhow!("the answer has no session"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
    };

    const SOON: [Duration; 2] = [Duration::from_millis(1); 2];

    /// A daemon of this level that has one answer for every turn, or none.
    async fn daemon(level: u64, turn: Option<(u16, Value)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            loop {
                let mut stream = BufReader::new(listener.accept().await.unwrap().0);
                let (mut head, mut length) = (String::new(), 0);
                while !head.ends_with("\r\n\r\n") {
                    let start = head.len();
                    stream.read_line(&mut head).await.unwrap();
                    if let Some(value) = head[start..].strip_prefix("content-length: ") {
                        length = value.trim().parse().unwrap();
                    }
                }
                stream.read_exact(&mut vec![0; length]).await.unwrap();
                let answer = if head.starts_with("GET /health ") {
                    Some((200, json!({"session_messages": level})))
                } else {
                    turn.clone()
                };
                let Some((status, answer)) = answer else {
                    continue;
                };
                let answer = answer.to_string();
                let answer = format!(
                    "HTTP/1.1 {status} \r\nConnection: close\r\nContent-Length: {}\r\n\r\n{answer}",
                    answer.len()
                );
                stream.write_all(answer.as_bytes()).await.unwrap();
            }
        });
        base
    }

    /// How a turn of a person goes there, and how often it is tried.
    async fn send_to(base: &str) -> (Result<AgentTurnResponse, SendError>, usize) {
        let request = AgentTurnRequest {
            message_id: Some(AgentTurnId::new_v4()),
            ..Default::default()
        };
        let mut tries = 1;
        let count = |_, _| tries += 1;
        let http = Client::new();
        let post = http.post(turns_at(base));
        let sent = send_with_pauses(&http, base, post, &request, count, &SOON).await;
        (sent, tries)
    }

    fn turn(ok: bool, error: Option<&str>) -> Value {
        let id = AgentTurnId::new_v4();
        json!({
            "ok": ok, "turn_id": id, "session_id": id, "status": "failed",
            "event_id_prefix": "", "error": error,
        })
    }

    #[tokio::test]
    async fn only_an_answer_of_ocean_ends_the_tries() {
        let not_saved = turn(false, Some("message_not_saved"));
        for (status, answer) in [
            (409, turn(false, Some("busy"))),
            (400, json!("somebody on the way")),
            (503, not_saved),
        ] {
            let (sent, tries) = send_to(&daemon(5, Some((status, answer))).await).await;
            assert!(matches!(sent, Err(SendError::Refused { .. })), "{status}");
            assert_eq!(tries, 1, "{status}");
        }
        for answer in [
            None,
            Some((502, json!("somebody on the way"))),
            Some((200, json!({"ok": true}))),
            Some((503, turn(false, Some(LOOKUP_FAILED)))),
        ] {
            let (sent, tries) = send_to(&daemon(5, answer.clone()).await).await;
            assert!(matches!(sent, Err(SendError::Unknown(_))), "{answer:?}");
            assert_eq!(tries, 3, "{answer:?}");
        }
        // Ocean says 408 about a turn that has run.
        let (sent, _) = send_to(&daemon(5, Some((408, turn(false, Some("timeout"))))).await).await;
        assert!(sent.is_ok());
    }

    #[tokio::test]
    async fn an_older_ocean_gets_one_try_unless_nothing_was_sent() {
        for answer in [None, Some((503, turn(false, Some("anything"))))] {
            // It starts one id once, and would not resume what a person wrote.
            let (sent, tries) = send_to(&daemon(4, answer).await).await;
            assert!(matches!(sent, Err(SendError::Unknown(_))));
            assert_eq!(tries, 1);
        }
        let (sent, tries) = send_to("http://127.0.0.1:1").await;
        assert!(matches!(sent, Err(SendError::Unsent(_))));
        assert_eq!(tries, 3);
        // An address without `http://` gets no better by waiting.
        let (sent, tries) = send_to("localhost:4780").await;
        assert!(matches!(sent, Err(SendError::Unsent(why)) if !why.is_empty()));
        assert_eq!(tries, 1);
    }
}
