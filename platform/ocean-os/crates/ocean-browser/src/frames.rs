//! A tab with all of its frames, over a DevTools connection of its own.
//!
//! chromiumoxide sends no commands to a frame that runs in another process, as
//! every frame of another site does. So a page read and a click by ref open a
//! second connection for as long as they take. It drives all frames the same way,
//! those of the page's own process too, and with it goes everything it set up.

use std::time::Duration;

use chromiumoxide::layout::Point;
use chromiumoxide::types::{EventMessage, Message, Method, MethodId};
use chromiumoxide::Connection;
use futures::StreamExt;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::time::{timeout_at, Instant};

use crate::error::BrowserError;
use crate::perception::{call_js, click_decision, FIND_ONE_FN, READ_DOCUMENT_FN};
use crate::reading::{
    Content, Document, Frame, Reading, MAX_ELEMENTS, MAX_ELEMENT_CHARS, MAX_FRAMES, MAX_TEXT_CHARS,
};

/// How long Chrome may take for one round of commands. A frame whose scripts
/// never stop must not hold up the others.
const ROUND_TIME: Duration = Duration::from_secs(5);
/// How long all of a read or a click may take.
const TOTAL_TIME: Duration = Duration::from_secs(20);
/// How many documents are read at once.
const READ_TOGETHER: usize = 16;
/// How long to wait for an element to stop moving after scrolling to it.
const STILL_TIME: Duration = Duration::from_secs(2);
const STILL_POLL: Duration = Duration::from_millis(50);

/// Any DevTools event, unparsed.
#[derive(Debug, Deserialize)]
pub(crate) struct Event {
    pub(crate) method: MethodId,
    #[serde(rename = "sessionId")]
    pub(crate) session: Option<String>,
    pub(crate) params: Value,
}

impl Method for Event {
    fn identifier(&self) -> MethodId {
        self.method.clone()
    }
}

impl EventMessage for Event {
    fn session_id(&self) -> Option<&str> {
        self.session.as_deref()
    }
}

/// Why a command has no result.
#[derive(Debug, Clone)]
enum Failure {
    /// Chrome said no, for this reason.
    Refused(String),
    NoAnswer,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(reason) => f.write_str(reason),
            Self::NoAnswer => f.write_str("it did not answer in time"),
        }
    }
}

impl From<Failure> for BrowserError {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Refused(reason) => Self::Cdp(reason),
            Failure::NoAnswer => Self::Timeout("the page did not answer".into()),
        }
    }
}

type Answer = Result<Value, Failure>;

/// A process that holds a part of the tab: the page's own, or that of a frame.
struct Session {
    id: String,
    /// The frame that this part starts with. Chrome counts positions from there.
    root: usize,
    /// It left a command without an answer, so it is not asked again.
    silent: bool,
}

struct TabFrame {
    id: String,
    url: String,
    /// The session that runs this frame.
    session: usize,
    /// The frame around it, and the session that holds the element it is shown in.
    around: Option<(usize, usize)>,
}

/// A rectangle in the window's CSS pixels.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Area {
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
}

impl Area {
    /// The area around the corners of a DevTools quad.
    fn of(quad: &Value) -> Option<Self> {
        let corners: Vec<f64> = quad.as_array()?.iter().filter_map(Value::as_f64).collect();
        let first = corners.chunks_exact(2).next()?;
        let mut area = Self {
            left: first[0],
            top: first[1],
            right: first[0],
            bottom: first[1],
        };
        for corner in corners.chunks_exact(2) {
            area.left = area.left.min(corner[0]);
            area.top = area.top.min(corner[1]);
            area.right = area.right.max(corner[0]);
            area.bottom = area.bottom.max(corner[1]);
        }
        Some(area)
    }

    fn moved(self, x: f64, y: f64) -> Self {
        Self {
            left: self.left + x,
            top: self.top + y,
            right: self.right + x,
            bottom: self.bottom + y,
        }
    }

    fn within(self, other: Self) -> Self {
        Self {
            left: self.left.max(other.left),
            top: self.top.max(other.top),
            right: self.right.min(other.right),
            bottom: self.bottom.min(other.bottom),
        }
    }

    /// Whether anybody can see something of this size. Many sites have frames of
    /// one pixel or none, which only count visits.
    fn is_visible(&self) -> bool {
        self.right - self.left > 1.0 && self.bottom - self.top > 1.0
    }
}

#[derive(Debug, Clone, Copy)]
enum Place {
    /// Where the frame is, and what the window shows of it.
    Shown {
        area: Area,
        visible: Area,
    },
    Hidden,
    Unknown,
}

pub(crate) struct Tab {
    connection: Connection<Event>,
    deadline: Instant,
    sessions: Vec<Session>,
    /// The page itself, then its frames; a frame comes after the one around it.
    frames: Vec<TabFrame>,
    attached: Vec<Event>,
}

impl Tab {
    /// Open the tab `target` of the browser at `devtools_url`. Only the page and
    /// the frames in its own process are known at first, see [`Self::discover`].
    pub(crate) async fn open(devtools_url: &str, target: &str) -> Result<Self, BrowserError> {
        let deadline = Instant::now() + TOTAL_TIME;
        let connection = timeout_at(deadline, Connection::connect(devtools_url))
            .await
            .map_err(|_| Failure::NoAnswer)?
            .map_err(|error| BrowserError::Cdp(error.to_string()))?;
        let mut tab = Self {
            connection,
            deadline,
            sessions: Vec::new(),
            frames: Vec::new(),
            attached: Vec::new(),
        };
        let attach = json!({ "targetId": target, "flatten": true });
        let attached = tab.call(None, "Target.attachToTarget", attach).await?;
        tab.sessions.push(Session {
            id: string(&attached["sessionId"]),
            root: 0,
            silent: false,
        });
        let tree = tab.call(Some(0), "Page.getFrameTree", json!({})).await?;
        let tree = &tree["frameTree"];
        tab.add(&tree["frame"]["id"], &tree["frame"]["url"], 0, None);
        tab.add_children(0, tree);
        Ok(tab)
    }

    fn add(&mut self, id: &Value, url: &Value, session: usize, around: Option<(usize, usize)>) {
        self.frames.push(TabFrame {
            id: string(id),
            url: string(url),
            session,
            around,
        });
    }

    /// Add the frames that run in the same process as the frame around them.
    fn add_children(&mut self, around: usize, tree: &Value) {
        let session = self.frames[around].session;
        for child in tree["childFrames"].as_array().into_iter().flatten() {
            let (frame, n) = (&child["frame"], self.frames.len());
            self.add(
                &frame["id"],
                &frame["url"],
                session,
                Some((around, session)),
            );
            self.add_children(n, child);
        }
    }

    /// Find the frames that run in processes of their own, and those within them.
    async fn discover(&mut self) {
        let mut known = 0;
        while known < self.sessions.len() {
            let attach = json!({
                "autoAttach": true,
                "waitForDebuggerOnStart": false,
                "flatten": true,
                "filter": [{ "type": "iframe" }],
            });
            let calls = (known..self.sessions.len())
                .map(|session| (Some(session), "Target.setAutoAttach", attach.clone()))
                .collect();
            known = self.sessions.len();
            // Chrome names the frames that are there before it answers.
            self.all(calls).await;
            for event in std::mem::take(&mut self.attached) {
                let mut sessions = self.sessions.iter();
                let Some(holder) = sessions.position(|at| Some(&at.id) == event.session.as_ref())
                else {
                    continue;
                };
                let (target, around) = (&event.params["targetInfo"], self.sessions[holder].root);
                let session = self.sessions.len();
                self.sessions.push(Session {
                    id: string(&event.params["sessionId"]),
                    root: self.frames.len(),
                    silent: false,
                });
                let around = Some((around, holder));
                self.add(&target["targetId"], &target["url"], session, around);
            }
            let calls = (known..self.sessions.len())
                .map(|session| (Some(session), "Page.getFrameTree", json!({})))
                .collect();
            let trees = self.all(calls).await;
            for (session, tree) in (known..).zip(trees) {
                // A frame that says nothing is reported when it is to be read.
                if let Ok(tree) = tree {
                    self.add_children(self.sessions[session].root, &tree["frameTree"]);
                }
            }
        }
    }

    /// Read the page and its frames. `mark` puts refs of that reading on the
    /// elements; without it nothing on the page changes.
    pub(crate) async fn read(
        mut self,
        tab: &str,
        mark: Option<&str>,
    ) -> Result<Reading, BrowserError> {
        self.discover().await;
        let total = self.frames.len();
        self.frames.truncate(MAX_FRAMES + 1);
        let places = self.places().await;
        let calls = self.frames.iter().map(|frame| self.new_world(frame));
        let worlds = self.all(calls.collect()).await;

        let mut contents: Vec<_> = places
            .iter()
            .zip(&worlds)
            .map(|(place, world)| match (place, world) {
                (Place::Hidden, _) => Content::Hidden,
                (_, Err(failure)) => Content::Failed(failure.to_string()),
                (_, Ok(_)) => Content::Failed("the reading is full".into()),
            })
            .collect();
        let (mut text_room, mut element_room) = (MAX_TEXT_CHARS, MAX_ELEMENTS);
        // The page itself first, so that its frames never take its room.
        let rest: Vec<usize> = (1..self.frames.len())
            .filter(|&n| worlds[n].is_ok() && !matches!(places[n], Place::Hidden))
            .collect();
        for together in std::iter::once(&[0][..]).chain(rest.chunks(READ_TOGETHER)) {
            if text_room == 0 {
                break;
            }
            let calls = together.iter().map(|&n| {
                let options = json!({
                    "mark": mark,
                    "frame": n,
                    "view": view(places[n]),
                    "maxText": text_room,
                    "maxElements": element_room,
                    "maxElementText": MAX_ELEMENT_CHARS,
                });
                let script = call_js(READ_DOCUMENT_FN, &options);
                let world = worlds[n].as_ref().unwrap_or(&Value::Null);
                self.evaluation(n, world, script, true)
            });
            let answers = self.all(calls.collect()).await;
            for (&n, answer) in together.iter().zip(answers) {
                let document = answer.and_then(evaluated).and_then(|found| {
                    serde_json::from_value::<Document>(found["value"].clone())
                        .map_err(|error| Failure::Refused(error.to_string()))
                });
                contents[n] = match document {
                    Ok(mut document) => {
                        fit(&mut document, text_room, element_room);
                        text_room -= document.text.chars().count();
                        element_room -= document.elements.len();
                        Content::Read(document)
                    }
                    Err(failure) if n == 0 => return Err(failure.into()),
                    Err(failure) => Content::Failed(failure.to_string()),
                };
            }
        }
        let frames = self.frames.into_iter().zip(contents);
        let frames = frames.map(|(frame, content)| Frame {
            id: frame.id,
            url: frame.url,
            content,
        });
        let id = mark.unwrap_or_default().to_string();
        Ok(Reading::new(id, tab.to_string(), frames.collect(), total))
    }

    /// Where every frame is in the window.
    async fn places(&mut self) -> Vec<Place> {
        let window = self.call(Some(0), "Page.getLayoutMetrics", json!({})).await;
        let window = window.map_or(Place::Unknown, |metrics| {
            let size = &metrics["cssLayoutViewport"];
            let area = Area {
                right: size["clientWidth"].as_f64().unwrap_or_default(),
                bottom: size["clientHeight"].as_f64().unwrap_or_default(),
                ..Area::default()
            };
            Place::Shown {
                area,
                visible: area,
            }
        });
        let mut places = vec![window];
        let inner: Vec<usize> = (1..self.frames.len()).collect();
        for (n, area) in (1..).zip(self.areas(&inner).await) {
            let place = match (self.frames[n].around, area) {
                (Some((around, holder)), Ok(area)) if area.is_visible() => {
                    match (places[self.sessions[holder].root], places[around]) {
                        (Place::Shown { area: root, .. }, Place::Shown { visible, .. }) => {
                            let area = area.moved(root.left, root.top);
                            Place::Shown {
                                area,
                                visible: area.within(visible),
                            }
                        }
                        (Place::Hidden, _) | (_, Place::Hidden) => Place::Hidden,
                        _ => Place::Unknown,
                    }
                }
                (_, Err(Failure::NoAnswer)) => Place::Unknown,
                _ => Place::Hidden,
            };
            places.push(place);
        }
        places
    }

    /// The area of the element each of these frames is shown in, without borders,
    /// counted from the root of the session that holds the element. Chrome
    /// refuses when the page does not show that element.
    async fn areas(&mut self, frames: &[usize]) -> Vec<Result<Area, Failure>> {
        let holder = |tab: &Self, n: usize| tab.frames[n].around.map(|(_, holder)| holder);
        let calls = frames.iter().map(|&n| {
            let frame = json!({ "frameId": self.frames[n].id });
            (holder(self, n), "DOM.getFrameOwner", frame)
        });
        let owners = self.all(calls.collect()).await;
        let calls = frames.iter().zip(&owners).map(|(&n, owner)| {
            let node = owner.as_ref().map(|owner| owner["backendNodeId"].clone());
            let node = json!({ "backendNodeId": node.unwrap_or_default() });
            (holder(self, n), "DOM.getBoxModel", node)
        });
        let boxes = self.all(calls.collect()).await;
        let areas = owners.into_iter().zip(boxes).map(|(owner, model)| {
            let model = owner.and(model)?;
            Area::of(&model["model"]["content"])
                .ok_or_else(|| Failure::Refused("the frame has no area".into()))
        });
        areas.collect()
    }

    /// Scroll to the one element that `selector` matches in a frame (the page
    /// itself without `frame_id`) and say where to click it.
    pub(crate) async fn locate(
        mut self,
        frame_id: Option<&str>,
        selector: &str,
    ) -> Result<Point, BrowserError> {
        let find = |tab: &Self, id| tab.frames.iter().position(|frame| frame.id == id);
        let n = match frame_id {
            None => 0,
            Some(id) => match find(&self, id) {
                Some(n) => n,
                None => {
                    self.discover().await;
                    find(&self, id).ok_or(BrowserError::StaleRef)?
                }
            },
        };
        let world = self.new_world(&self.frames[n]);
        let world = self.all(vec![world]).await.remove(0)?;
        let script = call_js(FIND_ONE_FN, &selector.into());
        let find = self.evaluation(n, &world, script, false);
        let found = self.all(vec![find]).await.remove(0).and_then(evaluated)?;
        let matches = match found["objectId"].is_string() {
            true => 1,
            false => found["value"].as_i64().unwrap_or(-1),
        };
        click_decision(selector, matches)?;

        let session = self.frames[n].session;
        let element = json!({ "objectId": found["objectId"] });
        self.call(Some(session), "DOM.scrollIntoViewIfNeeded", element.clone())
            .await?;
        let still_by = Instant::now() + STILL_TIME;
        let mut last = None;
        loop {
            let quads = self
                .call(Some(session), "DOM.getContentQuads", element.clone())
                .await?;
            let quads = quads["quads"].as_array().into_iter().flatten();
            let area = quads
                .filter_map(Area::of)
                .find(Area::is_visible)
                .ok_or_else(|| BrowserError::Cdp("the element is not visible".into()))?;
            let (x, y) = self.offset(session).await?;
            let area = area.moved(x, y);
            if last == Some(area) || Instant::now() > still_by {
                return Ok(Point::new(
                    (area.left + area.right) / 2.0,
                    (area.top + area.bottom) / 2.0,
                ));
            }
            last = Some(area);
            tokio::time::sleep(STILL_POLL).await;
        }
    }

    /// Where the positions of a session start in the window.
    async fn offset(&mut self, mut session: usize) -> Result<(f64, f64), Failure> {
        let (mut x, mut y) = (0.0, 0.0);
        loop {
            let root = self.sessions[session].root;
            let Some((_, holder)) = self.frames[root].around else {
                return Ok((x, y));
            };
            let area = self.areas(&[root]).await.remove(0)?;
            (x, y) = (x + area.left, y + area.top);
            session = holder;
        }
    }

    /// The command that makes a script world of our own in a frame. The page's
    /// scripts cannot see it or change what is built in there.
    fn new_world(&self, frame: &TabFrame) -> Call {
        let world = json!({ "frameId": frame.id, "worldName": "ocean" });
        (Some(frame.session), "Page.createIsolatedWorld", world)
    }

    fn evaluation(&self, frame: usize, world: &Value, script: String, by_value: bool) -> Call {
        let script = json!({
            "expression": script,
            "contextId": world["executionContextId"],
            "returnByValue": by_value,
        });
        (Some(self.frames[frame].session), "Runtime.evaluate", script)
    }

    async fn call(
        &mut self,
        session: Option<usize>,
        method: &'static str,
        params: Value,
    ) -> Answer {
        self.all(vec![(session, method, params)]).await.remove(0)
    }

    /// Send commands together and wait for all of their answers.
    async fn all(&mut self, calls: Vec<Call>) -> Vec<Answer> {
        let mut answers = vec![Err(Failure::NoAnswer); calls.len()];
        let (mut asked, mut waiting) = (Vec::new(), Vec::new());
        for (n, (session, method, params)) in calls.into_iter().enumerate() {
            asked.push(session);
            if session.is_some_and(|session| self.sessions[session].silent) {
                continue;
            }
            let session = session.map(|session| self.sessions[session].id.clone().into());
            match self
                .connection
                .submit_command(method.into(), session, params)
            {
                Ok(id) => waiting.push((id, n)),
                Err(error) => answers[n] = Err(Failure::Refused(error.to_string())),
            }
        }
        let until = self.deadline.min(Instant::now() + ROUND_TIME);
        while !waiting.is_empty() {
            let Ok(Some(message)) = timeout_at(until, self.connection.next()).await else {
                break;
            };
            match message {
                Ok(Message::Response(response)) => {
                    let Some(at) = waiting.iter().position(|(id, _)| *id == response.id) else {
                        continue;
                    };
                    let (_, n) = waiting.swap_remove(at);
                    answers[n] = match response.error {
                        Some(error) => Err(Failure::Refused(error.message)),
                        None => Ok(response.result.unwrap_or_default()),
                    };
                }
                Ok(Message::Event(event)) if event.method == "Target.attachedToTarget" => {
                    self.attached.push(event);
                }
                Ok(Message::Event(_)) => {}
                Err(error) => {
                    tracing::debug!(%error, "a DevTools message could not be read");
                }
            }
        }
        for (_, n) in waiting {
            if let Some(session) = asked[n] {
                self.sessions[session].silent = true;
            }
        }
        answers
    }
}

/// The session that gets a command, the command and its parameters.
type Call = (Option<usize>, &'static str, Value);

fn string(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

/// What the window shows of a frame, counted from the frame's own corner.
fn view(place: Place) -> [f64; 4] {
    let Place::Shown { area, visible } = place else {
        return [0.0; 4];
    };
    let view = visible.moved(-area.left, -area.top);
    [view.left, view.top, view.right, view.bottom]
}

/// The result of `Runtime.evaluate`, or the error the script threw.
fn evaluated(answer: Value) -> Answer {
    let thrown = &answer["exceptionDetails"];
    if thrown.is_null() {
        return Ok(answer["result"].clone());
    }
    let reason = thrown["exception"]["description"].as_str();
    Err(Failure::Refused(
        reason.unwrap_or("its script failed").to_string(),
    ))
}

/// Cut a document to the room that is left: those read together each had all of it.
fn fit(document: &mut Document, text_room: usize, element_room: usize) {
    if let Some((end, _)) = document.text.char_indices().nth(text_room) {
        document.text.truncate(end);
        document.text_cut = true;
    }
    document.elements.truncate(element_room);
}
