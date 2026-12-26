//! Network **capture**: every request of every tab, and the text or JSON that it
//! brought back.
//!
//! A capture has a DevTools connection of its own for as long as it runs. Chrome
//! holds each new tab and frame until that connection listens to it, so nothing
//! is missed, and a body is fetched the moment it is complete, before the page
//! can move on and Chrome forgets it. What is kept is bounded, and the list says
//! what is missing. Request headers, request bodies and cookies are never kept.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use base64::Engine;
use chromiumoxide::types::{CallId, Message};
use chromiumoxide::Connection;
use futures::StreamExt;
use serde::Serialize;
use serde_json::{json, Value};

use crate::frames::Event;
use crate::launch::Task;
use crate::perception::cut;
use crate::shell::{is_chrome_internal, TabId};
use crate::{reading, BrowserError, BrowserHandle, Result, MAX_URL_CHARS};

/// How many requests one capture may be asked to keep.
const MAX_REQUESTS: usize = 1_000;
/// The largest body that is kept, in bytes.
const MAX_BODY: usize = 1_000_000;
/// How many bytes of bodies are kept in all.
const MAX_BODIES: usize = 20_000_000;
/// How long the tabs may take to report that they are listened to.
const START_TIME: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestState {
    Loading,
    Finished,
    Failed,
}

/// What became of the body of an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Body {
    Kept,
    TooLarge,
    NotText,
    Failed,
}

/// One request and what came back.
#[derive(Clone, Debug, Serialize)]
pub struct CapturedRequest {
    /// Names it for [`BrowserHandle::response_body`]; no other capture uses it.
    pub request_id: String,
    pub tab: TabId,
    pub method: String,
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<i64>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub mime_type: String,
    /// The size of the body, unpacked.
    pub bytes: usize,
    pub state: RequestState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// `None` while it loads and when there is none, as with a redirect.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<Body>,
}

/// What a capture has seen, in the order the requests were sent.
#[derive(Clone, Debug, Serialize)]
pub struct CapturedRequests {
    /// How many older requests were let go to stay within the limits.
    pub dropped: usize,
    /// Tabs that had a page before the capture started and have not loaded
    /// another one since: what that page had requested is missing.
    pub started_after_load: Vec<TabId>,
    /// The capture lost its connection, so nothing newer is here.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub stopped: bool,
    pub requests: Vec<CapturedRequest>,
}

struct Entry {
    /// Chrome's id. The hops of a redirect share it, so only the last one is open.
    id: String,
    /// The DevTools session that reported it, and the frame and document that sent it.
    session: String,
    frame: String,
    document: String,
    seen: CapturedRequest,
    /// It asked for a document, and the frame shows that now.
    arrived: bool,
    /// Its body was asked for, so Chrome still answers.
    asked: bool,
    text: String,
}

impl Entry {
    fn answered(&mut self, response: &Value) {
        self.seen.status = response["status"].as_i64();
        self.seen.mime_type = string(&response["mimeType"]);
    }

    /// Whether this asks for a document that the frame does not show yet. Chrome
    /// names a document after its request.
    fn is_next_page_of(&self, frame: &str) -> bool {
        self.id == self.document && !self.arrived && self.frame == frame
    }

    fn finish(&mut self, body: Option<Body>) {
        self.seen.state = RequestState::Finished;
        self.seen.body = body;
    }

    fn fail(&mut self, error: impl Into<String>) {
        self.seen.state = RequestState::Failed;
        self.seen.error = Some(error.into());
    }
}

/// What is kept of a capture. Pure: it only takes DevTools events.
struct Log {
    id: String,
    limit: usize,
    count: usize,
    dropped: usize,
    /// Bytes of all kept bodies.
    kept: usize,
    started_after_load: Vec<TabId>,
    /// Tabs that show a page of Chrome's or Ocean's own, like the new tab page.
    /// What they request is nobody's business and would push out the rest.
    internal: HashSet<TabId>,
    stopped: bool,
    entries: VecDeque<Entry>,
}

impl Log {
    fn new(limit: usize) -> Self {
        Self {
            id: reading::new_id(),
            limit: limit.clamp(1, MAX_REQUESTS),
            count: 0,
            dropped: 0,
            kept: 0,
            started_after_load: Vec::new(),
            internal: HashSet::new(),
            stopped: false,
            entries: VecDeque::new(),
        }
    }

    fn open(&mut self, id: &Value) -> Option<&mut Entry> {
        let mut newest_first = self.entries.iter_mut().rev();
        newest_first.find(|entry| entry.seen.state == RequestState::Loading && *id == entry.id)
    }

    /// Take an event of the `Network` or `Page` domain. True when the body of its
    /// request is complete and should be fetched now.
    fn event(&mut self, session: &str, part: &Part, method: &str, params: &Value) -> bool {
        match method {
            "Network.requestWillBeSent" => self.sent(session, &part.tab, params),
            "Page.frameNavigated" => self.moved_on(session, part, &params["frame"]),
            "Page.frameDetached" if params["reason"] == "remove" => {
                self.fail_open("its page is gone", |entry| {
                    !entry.asked && params["frameId"] == entry.frame
                });
            }
            _ => return self.loading(method, params),
        }
        false
    }

    /// Take what happened to a request that was sent. True as in [`Self::event`].
    fn loading(&mut self, method: &str, params: &Value) -> bool {
        let Some(entry) = self.open(&params["requestId"]) else {
            return false;
        };
        match method {
            "Network.responseReceived" => entry.answered(&params["response"]),
            "Network.dataReceived" => {
                let size = params["dataLength"].as_u64().unwrap_or(0);
                entry.seen.bytes += usize::try_from(size).unwrap_or(usize::MAX / 2);
            }
            "Network.loadingFailed" => entry.fail(string(&params["errorText"])),
            "Network.loadingFinished" if !is_text(&entry.seen.mime_type) => {
                if entry.seen.bytes == 0 {
                    // Chrome did not unpack it, so this is what came in.
                    let size = params["encodedDataLength"].as_f64().unwrap_or(0.0);
                    entry.seen.bytes = size as usize;
                }
                entry.finish(Some(Body::NotText));
            }
            "Network.loadingFinished" if entry.seen.bytes > MAX_BODY => {
                entry.finish(Some(Body::TooLarge));
            }
            "Network.loadingFinished" => {
                entry.asked = true;
                return true;
            }
            _ => {}
        }
        false
    }

    fn fail_open(&mut self, error: &str, gone: impl Fn(&Entry) -> bool) {
        let open = self.entries.iter_mut();
        for entry in open.filter(|entry| entry.seen.state == RequestState::Loading) {
            if gone(entry) {
                entry.fail(error);
            }
        }
    }

    /// A frame shows a new document. Chrome says nothing more about what the one
    /// before it had still running, nor about the frames that were in it.
    fn moved_on(&mut self, session: &str, part: &Part, frame: &Value) {
        let (id, document) = (string(&frame["id"]), string(&frame["loaderId"]));
        if let Some(entry) = self.open(&frame["loaderId"]) {
            entry.arrived = true;
        }
        self.fail_open("the page moved on", |entry| {
            let within = entry.frame == id || (part.root == id && entry.session == session);
            within && entry.document != document && !entry.asked && !entry.is_next_page_of(&id)
        });
    }

    /// The process of a frame is no longer there. Its next page may be another
    /// process's by now.
    fn part_closed(&mut self, session: &str, part: &Part) {
        self.fail_open("its page is gone", |entry| {
            entry.session == session && !entry.is_next_page_of(&part.root)
        });
    }

    fn sent(&mut self, session: &str, tab: &TabId, params: &Value) {
        let (id, url) = (&params["requestId"], string(&params["request"]["url"]));
        let redirect = &params["redirectResponse"];
        if let Some(entry) = self.open(id) {
            if redirect.is_null() {
                // Two processes report the page of a frame that changes over.
                entry.session = session.to_string();
                return;
            }
            entry.answered(redirect);
            entry.finish(None);
        }
        let internal = is_chrome_internal(params["documentURL"].as_str().unwrap_or_default());
        // The page of a tab: its main frame has the tab's id.
        if params["type"] == "Document" && params["frameId"] == tab.0.as_str() {
            self.started_after_load.retain(|loaded| loaded != tab);
            match internal {
                true => self.internal.insert(tab.clone()),
                false => self.internal.remove(tab),
            };
        }
        // Data that is in the address was in the page already.
        if internal || self.internal.contains(tab) || url.starts_with("data:") {
            return;
        }
        self.count += 1;
        self.entries.push_back(Entry {
            id: string(id),
            session: session.to_string(),
            frame: string(&params["frameId"]),
            document: string(&params["loaderId"]),
            seen: CapturedRequest {
                request_id: format!("{}-{}", self.id, self.count),
                tab: tab.clone(),
                method: string(&params["request"]["method"]),
                url: cut(&url, MAX_URL_CHARS),
                status: None,
                mime_type: String::new(),
                bytes: 0,
                state: RequestState::Loading,
                error: None,
                body: None,
            },
            arrived: false,
            asked: false,
            text: String::new(),
        });
        self.let_go();
    }

    /// Take the answer to `Network.getResponseBody`, `None` if Chrome had none.
    fn body(&mut self, id: &str, answer: Option<&Value>) {
        let Some(entry) = self.open(&id.into()) else {
            return;
        };
        let body = match answer.map(decoded) {
            Some(Some(text)) if text.len() > MAX_BODY => {
                entry.seen.bytes = text.len();
                Some(Body::TooLarge)
            }
            Some(Some(text)) => {
                entry.seen.bytes = text.len();
                entry.text = text;
                Some(Body::Kept)
            }
            Some(None) => Some(Body::NotText),
            // An answer that says "nothing here" has no body to fetch.
            None if entry.seen.bytes == 0 => None,
            None => Some(Body::Failed),
        };
        entry.finish(body);
        let size = entry.text.len();
        self.kept += size;
        self.let_go();
    }

    /// Drop the oldest until the rest is within the limits.
    fn let_go(&mut self) {
        while self.entries.len() > self.limit || self.kept > MAX_BODIES {
            let Some(oldest) = self.entries.pop_front() else {
                return;
            };
            self.kept -= oldest.text.len();
            self.dropped += 1;
        }
    }

    fn tab_closed(&mut self, tab: &TabId) {
        self.started_after_load.retain(|loaded| loaded != tab);
        self.internal.remove(tab);
        self.fail_open("the tab was closed", |entry| entry.seen.tab == *tab);
    }

    fn text_of(&self, request_id: &str) -> std::result::Result<String, String> {
        let entry = self
            .entries
            .iter()
            .find(|entry| entry.seen.request_id == request_id);
        let entry = entry.ok_or("this capture does not have that request (any more)")?;
        Err(match (entry.seen.state, entry.seen.body) {
            (_, Some(Body::Kept)) => return Ok(entry.text.clone()),
            (RequestState::Loading, _) if entry.seen.status.is_some() && !entry.asked => {
                "its answer has not come to the end yet; try again, but not for long: \
                 it stays so when the page never reads it"
                    .into()
            }
            (RequestState::Loading, _) => "it is still loading; try again".into(),
            (RequestState::Failed, _) => format!(
                "the request failed: {}",
                entry.seen.error.as_deref().unwrap_or_default()
            ),
            (_, Some(Body::TooLarge)) => format!(
                "it has {} bytes, and at most {MAX_BODY} are kept",
                entry.seen.bytes
            ),
            (_, Some(Body::NotText)) => {
                format!("it is no text but {}", entry.seen.mime_type)
            }
            (_, Some(Body::Failed)) => "the browser did not hand it out".into(),
            (_, None) => "the answer had none".into(),
        })
    }
}

fn string(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

fn is_text(mime_type: &str) -> bool {
    const TEXT: [&str; 9] = [
        "text/",
        "json",
        "xml",
        "javascript",
        "ecmascript",
        "yaml",
        "graphql",
        "mpegurl",
        "x-www-form-urlencoded",
    ];
    mime_type.is_empty() || TEXT.iter().any(|text| mime_type.contains(text))
}

/// The text in the answer to `Network.getResponseBody`, if it is text.
fn decoded(answer: &Value) -> Option<String> {
    let body = string(&answer["body"]);
    if answer["base64Encoded"] != true {
        return Some(body);
    }
    let bytes = base64::engine::general_purpose::STANDARD.decode(body);
    String::from_utf8(bytes.ok()?).ok()
}

/// What a DevTools session listens to: a tab, or a frame of it that runs in a
/// process of its own.
struct Part {
    tab: TabId,
    /// The frame that it starts with.
    root: String,
}

/// Feeds a [`Log`] from a DevTools connection.
struct Watcher {
    connection: Connection<Event>,
    log: Arc<Mutex<Log>>,
    /// By session.
    parts: HashMap<String, Part>,
    /// The bodies that were asked for, by request.
    bodies: HashMap<CallId, String>,
    /// Commands without which a tab is not listened to yet.
    starting: HashSet<CallId>,
}

impl Watcher {
    fn send(&mut self, session: Option<&str>, method: &'static str, params: Value) -> CallId {
        let session = session.map(|session| session.to_string().into());
        self.connection
            .submit_command(method.into(), session, params)
            .expect("queueing a command does not fail")
    }

    /// Listen to all targets of this type within a session, or in the browser,
    /// also to those that come later. Chrome holds these until they are released.
    fn follow(&mut self, session: Option<&str>, target: &str) {
        let attach = json!({
            "autoAttach": true,
            "waitForDebuggerOnStart": true,
            "flatten": true,
            "filter": [{ "type": target }],
        });
        let call = self.send(session, "Target.setAutoAttach", attach);
        self.starting.insert(call);
    }

    fn attached(&mut self, event: &Event) {
        let (session, target) = (
            string(&event.params["sessionId"]),
            &event.params["targetInfo"],
        );
        let around = event.session.as_ref();
        let root = string(&target["targetId"]);
        let tab = match around.and_then(|around| self.parts.get(around)) {
            Some(part) => part.tab.clone(),
            None => TabId(root.clone()),
        };
        if around.is_none() {
            let url = target["url"].as_str().unwrap_or_default();
            if is_chrome_internal(url) {
                self.log().internal.insert(tab.clone());
            } else if event.params["waitingForDebugger"] == false
                && !matches!(url, "" | "about:blank")
            {
                self.log().started_after_load.push(tab.clone());
            }
        }
        self.parts.insert(session.clone(), Part { tab, root });
        for listen in ["Network.enable", "Page.enable"] {
            let call = self.send(Some(&session), listen, json!({}));
            self.starting.insert(call);
        }
        self.follow(Some(&session), "iframe");
        self.send(Some(&session), "Runtime.runIfWaitingForDebugger", json!({}));
    }

    fn detached(&mut self, event: &Event) {
        let session = string(&event.params["sessionId"]);
        let Some(part) = self.parts.remove(&session) else {
            return;
        };
        match event.session {
            None => self.log().tab_closed(&part.tab),
            Some(_) => self.log().part_closed(&session, &part),
        }
    }

    fn log(&self) -> MutexGuard<'_, Log> {
        self.log.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn take(&mut self, message: Message<Event>) {
        match message {
            Message::Response(response) => {
                self.starting.remove(&response.id);
                if let Some(request) = self.bodies.remove(&response.id) {
                    self.log().body(&request, response.result.as_ref());
                }
            }
            Message::Event(event) => match event.method.as_ref() {
                "Target.attachedToTarget" => self.attached(&event),
                "Target.detachedFromTarget" => self.detached(&event),
                method => {
                    let session = event.session.as_deref().unwrap_or_default();
                    let Some(part) = self.parts.get(session) else {
                        return;
                    };
                    if self.log().event(session, part, method, &event.params) {
                        let request = json!({ "requestId": event.params["requestId"] });
                        let call = self.send(Some(session), "Network.getResponseBody", request);
                        let request = string(&event.params["requestId"]);
                        self.bodies.insert(call, request);
                    }
                }
            },
        }
    }

    /// Take the next message. False when there will be none.
    async fn next(&mut self) -> bool {
        match self.connection.next().await {
            Some(Ok(message)) => self.take(message),
            Some(Err(chromiumoxide::error::CdpError::Ws(_))) | None => return false,
            Some(Err(error)) => {
                tracing::debug!(%error, "a DevTools message could not be read");
            }
        }
        true
    }
}

pub(crate) struct Capture {
    log: Arc<Mutex<Log>>,
    _task: Task,
}

impl Capture {
    /// Listen to all tabs of the browser at `devtools_url` from now on.
    async fn start(devtools_url: &str, limit: usize) -> Result<Self> {
        let log = Arc::new(Mutex::new(Log::new(limit)));
        let start = async {
            let connection = Connection::connect(devtools_url).await;
            let mut watcher = Watcher {
                connection: connection.map_err(|error| BrowserError::Cdp(error.to_string()))?,
                log: log.clone(),
                parts: HashMap::new(),
                bodies: HashMap::new(),
                starting: HashSet::new(),
            };
            watcher.follow(None, "page");
            Ok::<_, BrowserError>(watcher)
        };
        let late = |_| BrowserError::Timeout("the browser did not answer".into());
        let mut watcher = tokio::time::timeout(START_TIME, start)
            .await
            .map_err(late)??;
        // A tab that hangs does not answer, and must not hold up the others.
        let ready = tokio::time::timeout(START_TIME, async {
            while !watcher.starting.is_empty() {
                if !watcher.next().await {
                    return false;
                }
            }
            true
        });
        if let Ok(false) = ready.await {
            return Err(BrowserError::Cdp("the connection ended".into()));
        }
        let task = tokio::spawn(async move {
            while watcher.next().await {}
            watcher.log().stopped = true;
        });
        Ok(Self {
            log,
            _task: Task(task),
        })
    }

    fn log(&self) -> MutexGuard<'_, Log> {
        self.log.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A capture that was started, for whoever stops it later.
#[derive(Debug, Default)]
pub struct StartedCapture {
    netcap: Weak<tokio::sync::Mutex<Option<Capture>>>,
    log: Weak<Mutex<Log>>,
}

impl StartedCapture {
    /// Does nothing when another capture has begun since, or the browser is gone.
    pub async fn stop(&self) {
        let Some(netcap) = self.netcap.upgrade() else {
            return;
        };
        let mut current = netcap.lock().await;
        let is_own = |capture: &mut Capture| self.log.as_ptr() == Arc::as_ptr(&capture.log);
        current.take_if(is_own);
    }
}

impl BrowserHandle {
    /// Start capturing the requests of all tabs, also of those opened later, and
    /// keep the last `limit`. Ends an earlier capture.
    pub async fn start_netcap(&self, limit: usize) -> Result<StartedCapture> {
        // Held to the end, so that a capture never starts on a closed browser.
        let mut current = self.netcap.lock().await;
        self.chrome.browser()?;
        let capture = Capture::start(self.websocket_address(), limit).await?;
        let started = StartedCapture {
            netcap: Arc::downgrade(&self.netcap),
            log: Arc::downgrade(&capture.log),
        };
        *current = Some(capture);
        Ok(started)
    }

    /// What was captured so far, without the bodies.
    pub async fn captured_requests(&self) -> Result<CapturedRequests> {
        let current = self.netcap.lock().await;
        let log = current.as_ref().ok_or(BrowserError::NoCapture)?.log();
        Ok(CapturedRequests {
            dropped: log.dropped,
            started_after_load: log.started_after_load.clone(),
            stopped: log.stopped,
            requests: log.entries.iter().map(|entry| entry.seen.clone()).collect(),
        })
    }

    /// The body that a captured request brought back, wherever its tab is now.
    pub async fn response_body(&self, request_id: &str) -> Result<String> {
        let current = self.netcap.lock().await;
        let log = current.as_ref().ok_or(BrowserError::NoCapture)?.log();
        log.text_of(request_id).map_err(BrowserError::NoBody)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab() -> TabId {
        TabId("TAB".into())
    }

    /// Send an event of the tab's own session, or of a frame in another process.
    fn event(log: &mut Log, session: &str, method: &str, params: &Value) -> bool {
        let root = if session.is_empty() { "TAB" } else { session };
        let part = Part {
            tab: tab(),
            root: root.into(),
        };
        log.event(session, &part, method, params)
    }

    fn sent(log: &mut Log, id: &str, url: &str, more: Value) {
        let mut params = json!({
            "requestId": id,
            "documentURL": "https://site.test/",
            "request": {
                "url": url,
                "method": "POST",
                "headers": { "Cookie": "secret-cookie", "Authorization": "secret-token" },
                "postData": "secret-form",
            },
            "type": "Fetch",
            "frameId": "FRAME",
        });
        params
            .as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        assert!(!event(log, "", "Network.requestWillBeSent", &params));
    }

    /// An answer with this type and size arrives; returns whether its body is wanted.
    fn answered(log: &mut Log, id: &str, mime_type: &str, bytes: usize) -> bool {
        let response = json!({
            "status": 200,
            "mimeType": mime_type,
            "headers": { "Set-Cookie": "secret-cookie" },
        });
        for (method, params) in [
            ("responseReceived", json!({ "response": response })),
            ("dataReceived", json!({ "dataLength": bytes })),
        ] {
            let mut params = params;
            params["requestId"] = id.into();
            event(log, "", &format!("Network.{method}"), &params);
        }
        event(
            log,
            "",
            "Network.loadingFinished",
            &json!({ "requestId": id }),
        )
    }

    fn list(log: &Log) -> Vec<Value> {
        let entries = log.entries.iter();
        entries
            .map(|entry| serde_json::to_value(&entry.seen).unwrap())
            .collect()
    }

    #[test]
    fn every_request_is_listed_with_what_became_of_its_body() {
        let mut log = Log::new(10);
        for id in ["json", "packed", "image", "large", "gone", "empty", "slow"] {
            sent(&mut log, id, &format!("https://site.test/{id}"), json!({}));
        }
        assert!(answered(&mut log, "json", "application/ld+json", 7));
        // Chrome is being asked for the body now.
        let coming = log.text_of(&format!("{}-1", log.id)).unwrap_err();
        assert_eq!(coming, "it is still loading; try again");
        log.body(
            "json",
            Some(&json!({ "body": "{\"a\":1}", "base64Encoded": false })),
        );
        assert!(answered(&mut log, "packed", "text/plain", 3));
        log.body(
            "packed",
            Some(&json!({ "body": "Y2Fm", "base64Encoded": true })),
        );
        assert!(!answered(&mut log, "image", "image/png", 5));
        assert!(!answered(&mut log, "large", "text/html", MAX_BODY + 1));
        assert!(answered(&mut log, "gone", "text/html", 9));
        log.body("gone", None);
        assert!(answered(&mut log, "empty", "", 0));
        log.body("empty", None);

        let rows = list(&log);
        let bodies: Vec<_> = rows.iter().map(|row| row["body"].as_str()).collect();
        assert_eq!(
            bodies,
            [
                Some("kept"),
                Some("kept"),
                Some("not_text"),
                Some("too_large"),
                Some("failed"),
                None,
                None
            ]
        );
        assert_eq!(rows[6]["state"], "loading");
        assert_eq!(
            rows[0],
            json!({
                "request_id": format!("{}-1", log.id),
                "tab": "TAB",
                "method": "POST",
                "url": "https://site.test/json",
                "status": 200,
                "mime_type": "application/ld+json",
                "bytes": 7,
                "state": "finished",
                "body": "kept",
            })
        );
        let text = |n: usize| log.text_of(&format!("{}-{n}", log.id));
        assert_eq!(text(1).unwrap(), "{\"a\":1}");
        assert_eq!(text(2).unwrap(), "caf");
        for (n, reason) in [
            (3, "image/png"),
            (4, "1000001 bytes"),
            (5, "did not hand it out"),
            (6, "had none"),
            (7, "still loading"),
            (8, "does not have"),
        ] {
            assert!(text(n).unwrap_err().contains(reason), "{:?}", text(n));
        }

        let answer = json!({ "requestId": "slow", "response": { "status": 200 } });
        event(&mut log, "", "Network.responseReceived", &answer);
        let unread = log.text_of(&format!("{}-7", log.id)).unwrap_err();
        assert!(unread.contains("never reads it"), "{unread}");
    }

    #[test]
    fn a_redirect_and_a_failure_are_requests_of_their_own() {
        let mut log = Log::new(10);
        sent(&mut log, "1", "https://site.test/old", json!({}));
        let hop = json!({ "redirectResponse": { "status": 302, "mimeType": "" } });
        sent(&mut log, "1", "https://site.test/new", hop);
        // The second process of a frame reports the same request again.
        sent(&mut log, "1", "https://site.test/new", json!({}));
        let failed = json!({ "requestId": "1", "errorText": "net::ERR_FAILED" });
        event(&mut log, "", "Network.loadingFailed", &failed);
        sent(&mut log, "2", "https://site.test/open", json!({}));
        log.tab_closed(&tab());

        let rows: Vec<_> = list(&log)
            .iter()
            .map(|row| {
                (
                    row["url"]
                        .as_str()
                        .unwrap()
                        .rsplit('/')
                        .next()
                        .unwrap()
                        .to_string(),
                    row["status"].as_i64(),
                    row["state"].as_str().unwrap().to_string(),
                    row["error"].as_str().map(str::to_string),
                )
            })
            .collect();
        let row = |url: &str, status, state: &str, error: Option<&str>| {
            (
                url.to_string(),
                status,
                state.to_string(),
                error.map(str::to_string),
            )
        };
        assert_eq!(
            rows,
            [
                row("old", Some(302), "finished", None),
                row("new", None, "failed", Some("net::ERR_FAILED")),
                row("open", None, "failed", Some("the tab was closed")),
            ]
        );
    }

    #[test]
    fn a_new_document_ends_what_the_one_before_it_had_running() {
        let mut log = Log::new(20);
        let mut send = |id: &str, frame: &str, document: &str| {
            let from = json!({ "frameId": frame, "loaderId": document });
            sent(&mut log, id, &format!("https://site.test/{id}"), from);
        };
        send("of the page", "TAB", "OLD");
        send("of a frame", "INNER", "INNER-1");
        send("complete", "TAB", "OLD");
        send("NEW", "TAB", "NEW");
        send("meanwhile", "TAB", "OLD");
        send("LATER", "TAB", "LATER");
        assert!(answered(&mut log, "complete", "text/plain", 2));
        let navigated =
            |frame: &str, document: &str| json!({ "frame": { "id": frame, "loaderId": document } });
        let method = "Page.frameNavigated";
        event(&mut log, "", method, &navigated("TAB", "NEW"));
        let running = |log: &Log| {
            let entries = log.entries.iter();
            let open = entries.filter(|entry| entry.seen.state == RequestState::Loading);
            open.map(|entry| entry.id.clone()).collect::<Vec<_>>()
        };
        assert_eq!(running(&log), ["complete", "NEW", "LATER"]);
        log.body("complete", Some(&json!({ "body": "ok" })));
        assert_eq!(log.entries[2].seen.body, Some(Body::Kept));

        // A frame moves on, and one goes away.
        for (id, frame) in [("1", "A"), ("2", "B"), ("3", "C")] {
            let from = json!({ "frameId": frame, "loaderId": "FRAME-1" });
            sent(&mut log, id, "https://site.test/", from);
        }
        event(&mut log, "", method, &navigated("A", "FRAME-2"));
        for (frame, reason) in [("B", "remove"), ("C", "swap")] {
            let detached = json!({ "frameId": frame, "reason": reason });
            event(&mut log, "", "Page.frameDetached", &detached);
        }
        assert_eq!(running(&log), ["NEW", "LATER", "3"]);
    }

    #[test]
    fn nothing_secret_and_nothing_of_ocean_s_own_pages_is_kept() {
        let mut log = Log::new(10);
        sent(&mut log, "1", "https://site.test/form", json!({}));
        assert!(answered(&mut log, "1", "text/html", 2));
        log.body("1", Some(&json!({ "body": "ok" })));
        let own = json!({ "documentURL": "chrome-extension://ocean/panel.html" });
        sent(&mut log, "2", "http://127.0.0.1:1/v1/session", own);
        sent(&mut log, "3", "data:text/plain,hello", json!({}));
        // The frames of a new tab page come from the web.
        log.internal.insert(tab());
        sent(&mut log, "4", "https://ads.test/", json!({}));
        let rows = list(&log);
        assert_eq!(rows.len(), 1);
        assert!(!format!("{rows:?}").contains("secret"), "{rows:?}");
        let page = json!({ "type": "Document", "frameId": "TAB" });
        sent(&mut log, "5", "https://site.test/page", page);
        assert_eq!(list(&log).len(), 2);
    }

    #[test]
    fn the_oldest_requests_go_first_and_are_counted() {
        let mut log = Log::new(3);
        for id in ["1", "2", "3", "4"] {
            sent(&mut log, id, "https://site.test/", json!({}));
        }
        assert_eq!((log.dropped, log.entries.len()), (1, 3));
        assert_eq!(log.entries[0].id, "2");

        let mut log = Log::new(100);
        let body = "x".repeat(MAX_BODY);
        for n in 0..25 {
            let id = n.to_string();
            sent(&mut log, &id, "https://site.test/", json!({}));
            assert!(answered(&mut log, &id, "text/plain", body.len()));
            log.body(&id, Some(&json!({ "body": body })));
        }
        assert_eq!((log.dropped, log.entries.len()), (5, 20));
        assert_eq!(log.kept, MAX_BODIES);
    }

    #[test]
    fn a_tab_with_an_older_page_is_named_until_it_loads_another() {
        let mut log = Log::new(10);
        log.started_after_load = vec![tab(), TabId("OTHER".into())];
        let frame = json!({ "type": "Document" });
        sent(&mut log, "1", "https://site.test/frame", frame);
        assert_eq!(log.started_after_load.len(), 2);
        let page = json!({ "type": "Document", "frameId": "TAB" });
        sent(&mut log, "2", "https://site.test/page", page);
        assert_eq!(log.started_after_load, [TabId("OTHER".into())]);
    }
}
