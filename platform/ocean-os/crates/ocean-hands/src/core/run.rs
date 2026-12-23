//! Look at the screen, then run the model's lines on it. From Freefall's
//! `clients/core/session.rs`, without the connection: there, a separate brain
//! checked each line and sent it over; here both halves are one call.
//!
//! For every line, in order: did the user take over, does it parse, may this
//! mode act, what do the safety rules say, did a person say yes, and only then
//! the backend. The first line that does not run ends the batch, because the
//! lines after it were written for a screen that never came.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::json;

use crate::core::backend::{AxAction, Backends, Frame};
use crate::core::consent;
use crate::core::line::{Line, for_gate, from_command};
use crate::core::plan::{self, Mapping};
use crate::core::privacy::{self, CaptureScope, FrameGuard, TargetBinding};
use crate::core::safety::{self, Decision, InputArbiter, UserEvent};
use crate::core::types::{AxElement, Mode};
use crate::gate::rules::reported_held;
use crate::gate::typed_line::TypedLine;
use crate::gate::{self, Action, Platform, Rules, Verdict};
use crate::lines::commands::{Command, Elements, Parsed, parse_line};
use crate::lines::elements::{ElementTable, parse_table};

/// Asks a person about one line: the line and why it needs a yes.
pub type Confirm = Box<dyn FnMut(&str, &str) -> bool + Send>;
/// Drains the user's own input since the last call.
pub type UserMonitor = Box<dyn FnMut() -> Vec<UserEvent> + Send>;

/// Why a line asks when no rule names it. Freefall scores the risk with a
/// model here; until Ocean has that step, a person decides every time.
pub const UNSCORED: &str = "it changes something, and nothing here can score the risk yet";
/// How often a `wait` checks whether the user took over.
const WAIT_SLICE: Duration = Duration::from_millis(50);
/// After a batch: how long the controls must stay the same to count as the
/// app's answer, and how long to wait for one.
const ANSWER_QUIET: Duration = Duration::from_millis(150);
const ANSWER_LIMIT: Duration = Duration::from_secs(1);

#[derive(Debug, Clone)]
pub struct Config {
    pub mode: Mode,
    pub scope: CaptureScope,
    pub platform: Platform,
    /// The user allowed real mouse and keyboard input (`Mode::Drive`).
    pub drive_consent: bool,
}

impl Config {
    /// Plans every line and posts nothing.
    pub fn dry_run(scope: CaptureScope, platform: Platform) -> Config {
        Config {
            mode: Mode::DryRun,
            scope,
            platform,
            drive_consent: false,
        }
    }
}

/// What one look at the screen gave.
#[derive(Debug, Clone)]
pub struct Look {
    /// Names this look; [`Hands::act`] takes it back.
    pub seq: u32,
    pub frame: Frame,
    /// The target app's controls; None for a full-screen look.
    pub elements: Option<ElementTable>,
}

/// What became of one line.
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub line: String,
    /// How it ran (`dry-run`, `noop`, or the backend's word), or why it did not.
    pub result: Result<&'static str, String>,
    /// Dry run: the events it would post. Typed text shows only its length.
    pub planned: Vec<String>,
    /// Dry run: why a person would be asked first.
    pub asks: Option<String>,
}

/// Ends the batch that runs now, from any thread. Lines written for an earlier
/// look are refused after it, so going on takes a new look.
#[derive(Debug, Clone, Default)]
pub struct Interrupt(Arc<AtomicU64>);

impl Interrupt {
    pub fn now(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
    pub(crate) fn count(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

struct Seen {
    seq: u32,
    /// The interrupts so far when the look began.
    interrupts: u64,
    map: Mapping,
    elements: Vec<AxElement>,
    table: Option<Elements>,
}

#[derive(Default)]
struct Ran {
    via: &'static str,
    planned: Vec<String>,
    asks: Option<String>,
}

pub struct Hands {
    cfg: Config,
    b: Backends,
    confirm: Confirm,
    monitor: Option<UserMonitor>,
    may_look: bool,
    seq: u32,
    seen: Option<Seen>,
    guard: FrameGuard,
    arbiter: InputArbiter,
    rules: Rules,
    typed: TypedLine,
    interrupt: Interrupt,
    /// Only saying what each line would do ([`Self::decide`]).
    deciding: bool,
}

impl Hands {
    /// Until [`Self::on_confirm`], every line that must be asked about is refused.
    pub fn new(cfg: Config, b: Backends) -> Hands {
        Hands {
            guard: FrameGuard::new(&cfg.scope),
            rules: Rules::new(cfg.platform),
            cfg,
            b,
            confirm: Box::new(|_, _| false),
            monitor: None,
            may_look: false,
            seq: 0,
            seen: None,
            arbiter: InputArbiter::new(),
            typed: TypedLine::default(),
            interrupt: Interrupt::default(),
            deciding: false,
        }
    }

    pub fn interrupt(&self) -> Interrupt {
        self.interrupt.clone()
    }

    /// The one app this session is bound to, if it is.
    pub fn app(&self) -> Option<&String> {
        match &self.cfg.scope {
            CaptureScope::Private { name, .. } => Some(name),
            _ => None,
        }
    }

    pub fn mode(&self) -> Mode {
        self.cfg.mode
    }

    pub fn on_confirm(&mut self, confirm: Confirm) {
        self.confirm = confirm;
    }

    pub fn set_user_monitor(&mut self, monitor: UserMonitor) {
        self.monitor = Some(monitor);
    }

    /// Ask the user, once per set of recipients, before the first frame.
    pub fn allow_looking(&mut self, gate: &mut consent::Gate, recipients: &[String]) -> Result<(), String> {
        self.may_look = false;
        gate.check(recipients)?;
        self.may_look = true;
        Ok(())
    }

    pub fn stopped(&self) -> bool {
        self.arbiter.kill.stopped()
    }

    /// Stop for good and let go of everything held.
    pub fn stop(&mut self, why: &str) {
        self.arbiter.kill.trigger(why);
        self.let_go();
    }

    /// Capture one frame, and the target app's controls when bound to an app.
    pub fn look(&mut self) -> Result<Look, String> {
        self.see(true)
    }

    /// [`Self::look`], but with no picture where the backend can do without: taking
    /// one is most of the time a look needs. A full-screen look always has one.
    pub fn glance(&mut self) -> Result<Look, String> {
        self.see(false)
    }

    fn see(&mut self, picture: bool) -> Result<Look, String> {
        // A failed look leaves nothing to act on.
        self.seen = None;
        let interrupts = self.interrupt.count();
        self.check_stopped()?;
        if !self.may_look {
            return Err("no screen: the user has not accepted who receives it".into());
        }
        if let Some(why) = self.guard.tripped() {
            return Err(format!("no screen: capture stopped for good ({why})"));
        }
        self.b.capture.refresh();
        let display = self.cfg.scope.display();
        let bounds = self.b.capture.display_bounds(display).ok_or("unknown display")?;
        let plan = privacy::plan_capture(&self.cfg.scope, bounds, &self.b.capture.windows())
            .map_err(|why| format!("no screen: {why:?}"))?;
        let known = match self.cfg.scope.binding() {
            Some(target) if !picture => self.b.capture.frame_size(display, &plan).map(|size| (target, size)),
            _ => None,
        };
        let frame = match known {
            Some((target, [width, height])) => Frame {
                jpeg: Vec::new(),
                width,
                height,
                owner: Some(target),
            },
            None => self.b.capture.grab(display, &plan)?,
        };
        if !self.guard.allow(frame.owner, self.b.probe.as_ref()) {
            return Err(format!("no screen: {}", self.guard.tripped().unwrap_or("guard")));
        }
        let size = [frame.width, frame.height];
        if size.contains(&0) {
            return Err("no screen: the frame is empty".into());
        }
        self.seq += 1;
        let (mut raw, mut table) = (Vec::new(), None);
        if let Some(target) = self.cfg.scope.binding() {
            let tree = self.b.ax.tree(target, plan.region, size)?;
            let (elements, truncated) = privacy::element_table(&tree, target, size);
            let wire = json!({
                "table": format!("t{}", self.seq), "frame_seq": self.seq, "frame": size,
                "elements": elements, "truncated": truncated,
            });
            table = Some(parse_table(wire.as_object().expect("an object"))?);
            raw = elements;
        }
        self.seen = Some(Seen {
            seq: self.seq,
            interrupts,
            map: Mapping {
                region: plan.region,
                frame: size,
            },
            elements: raw,
            table: table.as_ref().map(Elements::from),
        });
        Ok(Look {
            seq: self.seq,
            frame,
            elements: table,
        })
    }

    /// [`Self::glance`], but an interrupt since `interrupts` was read still counts:
    /// a new look would forgive it.
    pub(crate) fn look_on(&mut self, interrupts: u64) -> Result<Look, String> {
        let look = self.glance()?;
        if self.interrupt.count() != interrupts {
            self.seen = None;
            return Err("interrupted: look at the screen again before acting".into());
        }
        Ok(look)
    }

    /// Look again after a batch, once the app has answered: its controls changed
    /// and then stayed the same for a moment, or nothing changed for a second.
    /// Also says whether they changed since the last look. None when there is no
    /// list of controls to tell by, or nothing was really done.
    pub(crate) fn look_after(&mut self, interrupts: u64) -> Result<Option<(Look, bool)>, String> {
        let Some(before) = self.seen.as_ref().filter(|s| s.table.is_some()) else {
            return Ok(None);
        };
        if self.cfg.mode.posts_nothing() {
            return Ok(None);
        }
        let before = before.elements.clone();
        let (started, mut last, mut since) = (Instant::now(), before.clone(), Instant::now());
        loop {
            let look = self.look_on(interrupts)?;
            let now = self.seen.as_ref().map(|s| s.elements.clone()).unwrap_or_default();
            if now != last {
                (last, since) = (now, Instant::now());
            }
            let changed = last != before;
            if (changed && since.elapsed() >= ANSWER_QUIET) || started.elapsed() >= ANSWER_LIMIT {
                return Ok(Some((look, changed)));
            }
            std::thread::sleep(WAIT_SLICE);
            self.check_user(false)?;
        }
    }

    /// Run `text`, one command per line, written for the look `seq`. Prose and
    /// blank lines are left out of the answer. Blocks until the last line ran.
    pub fn act(&mut self, seq: u32, text: &str) -> Result<Vec<Outcome>, String> {
        self.check_stopped()?;
        let now = self.interrupt.count();
        let Some(seen) = self.seen.as_ref().filter(|s| s.seq == seq && s.interrupts == now) else {
            return Err("stale_look: look at the screen again before acting".into());
        };
        let [w, h] = seen.map.frame.map(i64::from);
        let windows_keys = self.cfg.platform == Platform::Windows;
        let parsed: Vec<Parsed> = (0..)
            .zip(text.lines())
            .filter_map(|(i, line)| parse_line(line, Some(w), Some(h), i, seen.table.as_ref(), windows_keys))
            .collect();
        // What the user did before this batch only matters if something is held.
        let busy = !self.b.input.held().is_empty();
        self.check_user(busy)?;

        let mut out = Vec::new();
        let mut ended = false;
        for p in parsed {
            let (line, ran) = match p {
                Parsed::Command(c) if ended => (c.raw, Err("not run: an earlier line did not run".into())),
                Parsed::Command(c) => (c.raw.clone(), self.run(&c)),
                Parsed::Rejected(r) => (r.raw, Err(format!("bad_command: {}", r.reason))),
            };
            ended |= ran.is_err();
            let (result, planned, asks) = match ran {
                Ok(r) => (Ok(r.via), r.planned, r.asks),
                Err(e) => (Err(e), Vec::new(), None),
            };
            out.push(Outcome {
                line,
                result,
                planned,
                asks,
            });
        }
        Ok(out)
    }

    /// What [`Self::act`] would do with `text`, without doing any of it: which
    /// lines are refused, which ask a person, and the input each would post.
    pub fn decide(&mut self, seq: u32, text: &str) -> Result<Vec<Outcome>, String> {
        let before = (self.rules.clone(), self.typed.clone());
        self.deciding = true;
        let out = self.act(seq, text);
        self.deciding = false;
        (self.rules, self.typed) = before;
        // The user may have taken over meanwhile, and everything was let go.
        if !self.cfg.mode.posts_nothing() && self.b.input.held().is_empty() {
            self.rules.held.clear();
        }
        out
    }

    /// Nothing is posted, only planned.
    fn dry(&self) -> bool {
        self.deciding || self.cfg.mode == Mode::DryRun
    }

    fn check_stopped(&self) -> Result<(), String> {
        match self.arbiter.kill.reason() {
            Some(why) => Err(format!("stopped: {why}")),
            None => Ok(()),
        }
    }

    /// Esc twice stops for good, in every mode. Other input from the user ends
    /// the batch while `busy`, except in the modes where they work elsewhere.
    pub(crate) fn check_user(&mut self, busy: bool) -> Result<(), String> {
        self.check_stopped()?;
        if self
            .seen
            .as_ref()
            .is_some_and(|s| s.interrupts != self.interrupt.count())
        {
            self.let_go();
            return Err("interrupted: look at the screen again before acting".into());
        }
        let busy = busy && !matches!(self.cfg.mode, Mode::Background | Mode::Guide);
        let events = self.monitor.as_mut().map(|m| m()).unwrap_or_default();
        let mut took_over = false;
        for e in events {
            took_over |= self.arbiter.observe(e, busy) != Decision::Ignore;
        }
        if took_over {
            self.let_go();
            self.check_stopped()?;
            return Err("interrupted by the user".into());
        }
        Ok(())
    }

    /// Let go of every key and button the agent holds. A held mouse button goes
    /// back to where it went down first, so nothing is dropped by accident.
    pub fn let_go(&mut self) {
        if self.cfg.mode.posts_nothing() || self.b.input.let_go().is_ok() {
            self.rules.held.clear();
        }
    }

    fn held(&self) -> Vec<String> {
        let names = self.b.input.held();
        reported_held(Some(&names), self.cfg.platform == Platform::Windows)
            .into_iter()
            .collect()
    }

    fn verdict(&self, cmd: &gate::Command, held: &[String]) -> Verdict {
        let confirm = |reason: &str| Verdict {
            action: Action::Confirm,
            reason: reason.into(),
        };
        let v = match self.rules.rule_check(cmd, held) {
            Some(v) => v,
            None if self.rules.needs_risk_check(cmd, held) => confirm(UNSCORED),
            None => Verdict {
                action: Action::Allow,
                reason: String::new(),
            },
        };
        match self.typed.check(&self.rules, cmd, held) {
            Some(line) if v.action != Action::Deny && (line.action == Action::Deny || v.action == Action::Allow) => {
                line
            }
            _ => v,
        }
    }

    fn run(&mut self, c: &Command) -> Result<Ran, String> {
        self.check_user(true)?;
        let line = from_command(c)?;
        let dry = self.dry();
        if let Line::Wait { ms } = line {
            if !dry {
                self.wait(Duration::from_millis(ms))?;
            }
            return Ok(Ran {
                via: if dry { "dry-run" } else { "noop" },
                ..Ran::default()
            });
        }
        if !line.posts_input() {
            return Ok(Ran {
                via: "noop",
                ..Ran::default()
            });
        }
        let target = self.cfg.scope.binding();
        safety::check_mode(self.cfg.mode, self.cfg.drive_consent, target.is_some())?;
        let cmd = for_gate(c);
        let v = self.verdict(&cmd, &self.held());
        if v.action == Action::Deny {
            return Err(format!("refused: {}", v.reason));
        }
        if let Line::Open { target } = &line {
            self.check_open(target)?;
        }
        if v.action == Action::Confirm && !dry {
            if !(self.confirm)(&c.raw, &v.reason) {
                return Err(format!("not confirmed: {}", v.reason));
            }
            // Answering moved the mouse; only Esc twice still counts.
            self.check_user(false)?;
        }
        let ran = self.post(&line, target);
        // Text may be typed in part when a post fails: it stays on the line.
        if ran.is_ok() || cmd.text.is_some() {
            self.rules.note_ran(&cmd);
            self.typed.note_ran(&self.rules, &cmd);
        }
        ran.map(|r| Ran {
            asks: (dry && v.action == Action::Confirm).then_some(v.reason),
            ..r
        })
    }

    pub(crate) fn wait(&mut self, time: Duration) -> Result<(), String> {
        let end = Instant::now() + time;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            std::thread::sleep(left.min(WAIT_SLICE));
            self.check_user(true)?;
        }
    }

    /// A session bound to an app opens only that app. No backend opens
    /// anything yet, so acting says so before a person is asked about it.
    fn check_open(&self, name: &str) -> Result<(), String> {
        let app = |s: &str| s.trim().to_lowercase().trim_end_matches(".exe").to_string();
        if let CaptureScope::Private { name: target, .. } = &self.cfg.scope
            && app(name) != app(target)
        {
            return Err("off_target_app".into());
        }
        if self.cfg.mode == Mode::DryRun {
            return Ok(());
        }
        Err("bad_command: apps and folders cannot be opened here yet".into())
    }

    fn post(&mut self, line: &Line, target: Option<TargetBinding>) -> Result<Ran, String> {
        let dry = self.dry();
        let planned = |planned: Vec<String>| Ran {
            via: "dry-run",
            planned,
            ..Ran::default()
        };
        let ran = |via: &'static str| Ran { via, ..Ran::default() };
        match line {
            Line::PressElement { n } => return self.element(*n, AxAction::Press, target),
            Line::FocusElement { n } => return self.element(*n, AxAction::Focus, target),
            Line::TypeElement { n, text } => return self.element(*n, AxAction::Insert(text.clone()), target),
            Line::Open { .. } => return Ok(planned(vec!["open".into()])),
            Line::Release { key } if key == "all" => {
                if dry {
                    return Ok(planned(vec!["release all".into()]));
                }
                self.b.input.release_all()?;
                return Ok(ran("hid-events"));
            }
            _ => {}
        }
        let map = self.seen.as_ref().ok_or("no_frame_mapping")?.map;
        let events = plan::plan(line, &map)?;
        if dry {
            return Ok(planned(events.iter().map(ToString::to_string).collect()));
        }
        match self.b.input.post(&events, self.cfg.mode, target) {
            Ok(via) => Ok(ran(via)),
            Err(e) => {
                self.let_go();
                Err(e)
            }
        }
    }

    fn element(&mut self, n: u32, action: AxAction, target: Option<TargetBinding>) -> Result<Ran, String> {
        let target = target.ok_or("no_target_app")?;
        let seen = self.seen.as_ref().ok_or("no_frame_mapping")?;
        let el = seen.elements.iter().find(|e| e.n == Some(n)).ok_or("stale_target")?;
        // Read again: it must still be there with the same role, name and place.
        let tree = self.b.ax.tree(target, seen.map.region, seen.map.frame)?;
        let (now, _) = privacy::element_table(&tree, target, seen.map.frame);
        let names = |e: &AxElement| {
            [
                Some(e.role.clone()),
                e.title.clone(),
                e.label.clone(),
                e.placeholder.clone(),
                e.id.clone(),
                e.dialog.clone(),
            ]
        };
        let near = |a: i64, b: i64| (a - b).abs() <= 1;
        let same = |e: &AxElement| {
            names(e) == names(el) && near(e.x, el.x) && near(e.y, el.y) && near(e.w, el.w) && near(e.h, el.h)
        };
        let current = now.into_iter().find(same).ok_or("stale_target")?;
        if current.enabled == Some(false) && action != AxAction::Focus {
            return Err("element_disabled".into());
        }
        // Focusing brings the app forward, which Background promises not to do.
        let focuses = match action {
            AxAction::Focus => true,
            AxAction::Press => ["field", "combobox", "document"].contains(&current.role.as_str()),
            AxAction::Insert(_) => false,
        };
        if self.cfg.mode == Mode::Background && focuses {
            return Err("background_focus: this would bring the app to the front; use a point on the screen".into());
        }
        if self.dry() {
            let verb = match action {
                AxAction::Press => "press",
                AxAction::Focus => "focus",
                AxAction::Insert(_) => "insert",
            };
            return Ok(Ran {
                via: "dry-run",
                planned: vec![format!("ax {verb} #{n}")],
                ..Ran::default()
            });
        }
        let via = self.b.ax.act(target, &current, &action)?;
        Ok(Ran { via, ..Ran::default() })
    }
}

/// Exit, an error or a panic: never leave a key or button down.
impl Drop for Hands {
    fn drop(&mut self) {
        self.let_go();
    }
}
