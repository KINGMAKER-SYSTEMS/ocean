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
use crate::perception::{call_js, click_decision, AREA_FN, FIND_ONE_FN, READ_DOCUMENT_FN};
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
/// Waits until a page was drawn twice, or no longer when nothing is drawn.
const DRAWN: &str = "new Promise((done) => {
  requestAnimationFrame(() => requestAnimationFrame(done));
  setTimeout(done, 250);
})";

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
    fn around(corners: [Point; 4]) -> Self {
        let [xs, ys] = [
            corners.map(|corner| corner.x),
            corners.map(|corner| corner.y),
        ];
        Self {
            left: xs.into_iter().fold(f64::INFINITY, f64::min),
            top: ys.into_iter().fold(f64::INFINITY, f64::min),
            right: xs.into_iter().fold(f64::NEG_INFINITY, f64::max),
            bottom: ys.into_iter().fold(f64::NEG_INFINITY, f64::max),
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

/// The corners of a DevTools quad: from the upper left one on, clockwise.
fn corners(quad: &Value) -> Option<[Point; 4]> {
    let numbers: Vec<f64> = quad.as_array()?.iter().filter_map(Value::as_f64).collect();
    let corners = numbers
        .chunks_exact(2)
        .map(|corner| Point::new(corner[0], corner[1]));
    corners.collect::<Vec<_>>().try_into().ok()
}

/// How the positions in a frame become those around it, or in the window. The
/// page around a frame may have moved, scaled and turned it.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Map {
    /// Where the frame's own corner is.
    origin: Point,
    /// What one CSS pixel to the right and one down are.
    right: Point,
    down: Point,
}

impl Map {
    const SAME: Self = Self {
        origin: Point { x: 0.0, y: 0.0 },
        right: Point { x: 1.0, y: 0.0 },
        down: Point { x: 0.0, y: 1.0 },
    };

    /// That of a frame which is shown in the content of a DevTools box model.
    fn of(model: &Value) -> Option<Self> {
        let [content, border] = [corners(&model["content"])?, corners(&model["border"])?];
        // The model has the size of the border's box before it was scaled.
        let step = |to: usize, size: &Value| {
            let [from, to, before, after] = [content[0], content[to], border[0], border[to]];
            let shown = (after.x - before.x).hypot(after.y - before.y);
            let inner = (to.x - from.x).hypot(to.y - from.y);
            let size = inner / shown * size.as_f64()?;
            let step = Point::new((to.x - from.x) / size, (to.y - from.y) / size);
            (step.x.is_finite() && step.y.is_finite()).then_some(step)
        };
        Some(Self {
            origin: content[0],
            right: step(1, &model["width"])?,
            down: step(3, &model["height"])?,
        })
    }

    fn point(&self, at: Point) -> Point {
        Point::new(
            self.origin.x + at.x * self.right.x + at.y * self.down.x,
            self.origin.y + at.x * self.right.y + at.y * self.down.y,
        )
    }

    fn area(&self, area: Area) -> Area {
        let Area {
            left,
            top,
            right,
            bottom,
        } = area;
        let corners = [(left, top), (right, top), (right, bottom), (left, bottom)];
        Area::around(corners.map(|(x, y)| self.point(Point::new(x, y))))
    }

    /// This one for what `inner` leads to.
    fn after(&self, inner: Self) -> Self {
        let origin = self.point(inner.origin);
        let step = |step: Point| {
            let to = self.point(Point::new(inner.origin.x + step.x, inner.origin.y + step.y));
            Point::new(to.x - origin.x, to.y - origin.y)
        };
        Self {
            origin,
            right: step(inner.right),
            down: step(inner.down),
        }
    }

    /// The way back; `None` when nothing is left of the frame.
    fn back(&self) -> Option<Self> {
        let Self {
            origin,
            right,
            down,
        } = *self;
        let size = right.x * down.y - right.y * down.x;
        let back = |x: f64, y: f64| {
            Point::new(
                (x * down.y - y * down.x) / size,
                (y * right.x - x * right.y) / size,
            )
        };
        (size != 0.0).then(|| Self {
            origin: back(-origin.x, -origin.y),
            right: back(1.0, 0.0),
            down: back(0.0, 1.0),
        })
    }
}

#[derive(Debug, Clone, Copy)]
enum Place {
    /// How the frame's positions become those in the window, and what the window
    /// shows of it.
    Shown {
        map: Map,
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
                map: Map::SAME,
                visible: area,
            }
        });
        let mut places = vec![window];
        let inner: Vec<usize> = (1..self.frames.len()).collect();
        for (n, shown) in (1..).zip(self.shown(&inner).await) {
            let place = match (self.frames[n].around, shown) {
                (Some((around, holder)), Ok((area, map))) if area.is_visible() => {
                    match (places[self.sessions[holder].root], places[around]) {
                        (Place::Shown { map: root, .. }, Place::Shown { visible, .. }) => {
                            Place::Shown {
                                map: root.after(map),
                                visible: root.area(area).within(visible),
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
    /// and how the frame's positions become those there: in the root of the
    /// session that holds the element. Chrome refuses when the page does not show
    /// that element.
    async fn shown(&mut self, frames: &[usize]) -> Vec<Result<(Area, Map), Failure>> {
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
        let shown = owners.into_iter().zip(boxes).map(|(owner, model)| {
            let model = &owner.and(model)?["model"];
            let area = corners(&model["content"]).map(Area::around);
            area.zip(Map::of(model))
                .ok_or_else(|| Failure::Refused("the frame has no area".into()))
        });
        shown.collect()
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
            let area = json!({
                "objectId": found["objectId"],
                "functionDeclaration": AREA_FN,
                "returnByValue": true,
            });
            let area = self
                .call(Some(session), "Runtime.callFunctionOn", area)
                .await;
            let area = area.and_then(evaluated)?["value"].take();
            let [left, top, right, bottom] = serde_json::from_value(area)
                .map_err(|_| BrowserError::Cdp("the element is not visible".into()))?;
            let area = self.map_of(n).await?.area(Area {
                left,
                top,
                right,
                bottom,
            });
            if last == Some(area) || Instant::now() > still_by {
                return Ok(Point::new(
                    (area.left + area.right) / 2.0,
                    (area.top + area.bottom) / 2.0,
                ));
            }
            last = Some(area);
            self.drawn(session).await;
        }
    }

    /// Wait until a session and those around it have drawn what they scrolled to.
    /// One process hears of the other's scrolling late, and a click goes to what
    /// was drawn last.
    async fn drawn(&mut self, mut session: usize) {
        let drawn = json!({ "expression": DRAWN, "awaitPromise": true });
        let mut calls = vec![(Some(session), "Runtime.evaluate", drawn.clone())];
        while let Some((_, holder)) = self.frames[self.sessions[session].root].around {
            calls.push((Some(holder), "Runtime.evaluate", drawn.clone()));
            session = holder;
        }
        self.all(calls).await;
    }

    /// How the positions in a frame become those in the window.
    async fn map_of(&mut self, mut frame: usize) -> Result<Map, Failure> {
        let mut whole = Map::SAME;
        while let Some((_, holder)) = self.frames[frame].around {
            let (_, map) = self.shown(&[frame]).await.remove(0)?;
            whole = map.after(whole);
            // That was within the session that holds the frame's element.
            frame = self.sessions[holder].root;
        }
        Ok(whole)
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

/// What the window shows of a frame, in the frame's own positions.
fn view(place: Place) -> [f64; 4] {
    let back = match place {
        Place::Shown { map, visible } => map.back().map(|back| (back, visible)),
        Place::Hidden | Place::Unknown => None,
    };
    let Some((back, visible)) = back.filter(|(_, visible)| visible.is_visible()) else {
        // It would start behind everything.
        return [1e9, 1e9, 0.0, 0.0];
    };
    let view = back.area(visible);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions_in_a_scaled_and_turned_frame_lead_to_the_window_and_back() {
        // 100 by 50 with a border of 10, at half the size, turned to the right.
        let model = json!({
            "border": [200, 100, 200, 160, 165, 160, 165, 100],
            "content": [195, 105, 195, 155, 170, 155, 170, 105],
            "width": 120,
            "height": 70,
        });
        let map = Map::of(&model).unwrap();
        assert_eq!(map.point(Point::new(0.0, 0.0)), Point::new(195.0, 105.0));
        assert_eq!(map.point(Point::new(100.0, 50.0)), Point::new(170.0, 155.0));
        assert_eq!(map.point(Point::new(20.0, 10.0)), Point::new(190.0, 115.0));

        let moved = Map {
            origin: Point::new(-5.0, 7.0),
            ..Map::SAME
        };
        let both = moved.after(map);
        assert_eq!(both.point(Point::new(20.0, 10.0)), Point::new(185.0, 122.0));
        let there = Area {
            left: 20.0,
            top: 10.0,
            right: 60.0,
            bottom: 30.0,
        };
        assert_eq!(both.back().unwrap().area(both.area(there)), there);

        let nothing = json!({ "border": [0, 0, 0, 0, 0, 0, 0, 0], "content": [0, 0, 0, 0, 0, 0, 0, 0], "width": 0, "height": 0 });
        assert_eq!(Map::of(&nothing), None);
    }
}
