//! Planned events to CGEvents, for the whole session (drive mode). Every one is
//! tagged as the agent's. Before a click, a scroll or a key goes out, the bound
//! app must be the one that would get it.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use objc2::runtime::Bool;
use objc2::{class, msg_send};
use objc2_application_services::{AXError, AXUIElement};
use objc2_core_foundation::{CFRetained, CFString, CFType, CGPoint};
use objc2_core_graphics::{
    CGDisplayBounds, CGEvent, CGEventField, CGEventFlags, CGEventSource, CGEventSourceStateID, CGEventTapLocation,
    CGEventType, CGMainDisplayID, CGMouseButton, CGScrollEventUnit,
};

use super::keys::{self, Key};
use super::layout::Layout;
use super::rules::{self, Clicks};
use super::screen::window_list;
use crate::core::backend::Input;
use crate::core::line::Button;
use crate::core::plan::{Held, PlannedEvent};
use crate::core::privacy::TargetBinding;
use crate::core::safety::EVENT_TAG;
use crate::core::types::Mode;

#[link(name = "AppKit", kind = "framework")]
unsafe extern "C-unwind" {
    /// Connects a program without an app of its own to the window server.
    fn NSApplicationLoad() -> Bool;
}
#[link(name = "Carbon", kind = "framework")]
unsafe extern "C-unwind" {
    fn IsSecureEventInputEnabled() -> u8;
}

const NOT_IN_FRONT: &str = "target_not_front: the shared app is not in front; keys would reach another app";
/// How long the system may take to see that the agent's own modifiers are up.
const SETTLE: Duration = Duration::from_millis(200);

/// Background and dry-run input: posts nothing. Drive mode gets a real backend.
pub struct ElementsOnly;

impl Input for ElementsOnly {
    fn name(&self) -> &'static str {
        "accessibility"
    }
    fn post(&mut self, _: &[PlannedEvent], mode: Mode, _: Option<TargetBinding>) -> Result<&'static str, String> {
        Err(match mode {
            Mode::Background => {
                "bad_command: background mode on macOS acts on elements only (press #N, type #N); pointer and keys \
                 need drive mode"
            }
            Mode::Drive => "bad_command: drive mode was not set up for this session",
            Mode::DryRun | Mode::Guide => "bad_command: this mode posts nothing",
        }
        .into())
    }
}

pub struct MacInput {
    source: CFRetained<CGEventSource>,
    held: Held,
    /// The code and extra flags each held key went down with: it goes up as the
    /// same key even if the user switches keyboard layout in between.
    strokes: HashMap<String, (u16, u64)>,
    clicks: Clicks,
    pointer: CGPoint,
    start: Instant,
}

// SAFETY: an event source is a CoreFoundation object without thread affinity,
// and `MacInput` is used by one thread at a time (`&mut self`).
unsafe impl Send for MacInput {}

impl MacInput {
    pub fn new() -> Result<Self, String> {
        // SAFETY: takes nothing and may be called more than once.
        if !unsafe { NSApplicationLoad() }.as_bool() {
            return Err("no connection to the window server".into());
        }
        let source = CGEventSource::new(CGEventSourceStateID::Private).ok_or("no event source")?;
        CGEventSource::set_user_data(Some(&source), EVENT_TAG);
        // By default the user's own mouse would freeze for a moment after each event.
        CGEventSource::set_local_events_suppression_interval(Some(&source), 0.0);
        Ok(MacInput {
            source,
            held: Held::default(),
            strokes: HashMap::new(),
            clicks: Clicks::default(),
            pointer: CGPoint::default(),
            start: Instant::now(),
        })
    }

    /// A shortcut key the person holds would change what the agent's keys mean.
    fn user_holds_modifier(&self) -> bool {
        let ours = keys::flags(self.held.keys());
        let until = Instant::now() + SETTLE;
        loop {
            let down = CGEventSource::flags_state(CGEventSourceStateID::CombinedSessionState).0;
            if down & keys::MODIFIERS & !ours == 0 {
                return false;
            }
            if Instant::now() > until {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn send(&mut self, event: &PlannedEvent, target: Option<TargetBinding>) -> Result<(), String> {
        match event {
            PlannedEvent::MouseMove { x, y } => {
                self.pointer = CGPoint::new(*x, *y);
                let names = self.held.names();
                let held = names.iter().find_map(|n| crate::core::plan::mouse_button(n));
                let kind = match held {
                    None => CGEventType::MouseMoved,
                    Some(Button::Left) => CGEventType::LeftMouseDragged,
                    Some(Button::Right) => CGEventType::RightMouseDragged,
                    Some(Button::Middle) => CGEventType::OtherMouseDragged,
                };
                self.mouse(kind, held.unwrap_or(Button::Left), None)?;
            }
            PlannedEvent::MouseDown { button } => {
                check_pointer(self.pointer, target)?;
                let t = self.start.elapsed().as_secs_f64();
                let n = self.clicks.press(*button, self.pointer.x, self.pointer.y, t);
                let kind = match button {
                    Button::Left => CGEventType::LeftMouseDown,
                    Button::Right => CGEventType::RightMouseDown,
                    Button::Middle => CGEventType::OtherMouseDown,
                };
                self.mouse(kind, *button, Some(n))?;
            }
            PlannedEvent::MouseUp { button } => {
                // Letting go counts: a drag must not end on another app. After a
                // refusal the button goes back to where it went down.
                check_pointer(self.pointer, target)?;
                let kind = match button {
                    Button::Left => CGEventType::LeftMouseUp,
                    Button::Right => CGEventType::RightMouseUp,
                    Button::Middle => CGEventType::OtherMouseUp,
                };
                self.mouse(kind, *button, Some(self.clicks.count()))?;
            }
            PlannedEvent::Scroll { dx, dy } => {
                check_pointer(self.pointer, target)?;
                let lines = |n: i64| n.clamp(-1000, 1000) as i32;
                let event = CGEvent::new_scroll_wheel_event2(
                    Some(&self.source),
                    CGScrollEventUnit::Line,
                    2,
                    lines(*dy),
                    lines(*dx),
                    0,
                );
                let event = event.ok_or("could not make a scroll event")?;
                CGEvent::set_location(Some(&event), self.pointer);
                self.deliver(&event, keys::flags(self.held.keys()));
            }
            PlannedEvent::KeyDown { key } => {
                check_keyboard(target)?;
                let stroke = match keys::key(key)? {
                    Key::Code(code) => (code, 0),
                    Key::Char(c) => self.stroke(c)?,
                };
                self.key(stroke, true, Some(key))?;
                self.strokes.insert(key.clone(), stroke);
            }
            PlannedEvent::KeyUp { key } => {
                let stroke = match (self.strokes.remove(key), keys::key(key)?) {
                    (Some(stroke), _) => stroke,
                    (None, Key::Code(code)) => (code, 0),
                    (None, Key::Char(c)) => self.stroke(c)?,
                };
                self.key(stroke, false, Some(key))?;
            }
            PlannedEvent::Unicode { text } => {
                for c in text.chars() {
                    check_keyboard(target)?;
                    match c {
                        '\n' => self.tap(36, None)?,
                        '\t' => self.tap(48, None)?,
                        c => self.tap(0, Some(c))?,
                    }
                }
            }
            PlannedEvent::Sleep { ms } => std::thread::sleep(Duration::from_millis(*ms)),
        }
        self.held.apply(event);
        Ok(())
    }

    fn mouse(&self, kind: CGEventType, button: Button, clicks: Option<i64>) -> Result<(), String> {
        let button = match button {
            Button::Left => CGMouseButton::Left,
            Button::Right => CGMouseButton::Right,
            Button::Middle => CGMouseButton::Center,
        };
        let event = CGEvent::new_mouse_event(Some(&self.source), kind, self.pointer, button);
        let event = event.ok_or("could not make a mouse event")?;
        if let Some(n) = clicks {
            CGEvent::set_integer_value_field(Some(&event), CGEventField::MouseEventClickState, n);
        }
        self.deliver(&event, keys::flags(self.held.keys()));
        Ok(())
    }

    /// `name`: the key's own name, so that a modifier's flag is on while it goes
    /// down and off when it goes up.
    fn key(&self, (code, extra): (u16, u64), down: bool, name: Option<&str>) -> Result<(), String> {
        let event = CGEvent::new_keyboard_event(Some(&self.source), code, down).ok_or("could not make a key event")?;
        // The arrow and function keys say so in flags of their own.
        let own = CGEvent::flags(Some(&event)).0 & (CGEventFlags::MaskSecondaryFn.0 | CGEventFlags::MaskNumericPad.0);
        let own = if name.is_some_and(|n| keys::flag(n) != 0) {
            0
        } else {
            own
        };
        let mut held = self.held.keys().to_vec();
        match name {
            Some(n) if down => held.push(n.into()),
            Some(n) => held.retain(|k| k != n),
            None => {}
        }
        self.deliver(&event, own | extra | keys::flags(&held));
        Ok(())
    }

    /// One typed character, or a key by its code.
    fn tap(&self, code: u16, c: Option<char>) -> Result<(), String> {
        for down in [true, false] {
            let event = CGEvent::new_keyboard_event(Some(&self.source), code, down);
            let event = event.ok_or("could not make a key event")?;
            if let Some(c) = c {
                let mut units = [0u16; 2];
                let units = c.encode_utf16(&mut units);
                // SAFETY: `units` is readable for the length given, and is copied.
                unsafe { CGEvent::keyboard_set_unicode_string(Some(&event), units.len() as _, units.as_ptr()) };
            }
            self.deliver(&event, keys::flags(self.held.keys()));
        }
        Ok(())
    }

    fn deliver(&self, event: &CGEvent, flags: u64) {
        CGEvent::set_flags(Some(event), CGEventFlags(flags));
        CGEvent::set_integer_value_field(Some(event), CGEventField::EventSourceUserData, EVENT_TAG);
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(event));
    }

    /// The key that types `c` on the keyboard layout in use now.
    fn stroke(&self, c: char) -> Result<(u16, u64), String> {
        let layout = Layout::current().ok_or("bad_command: the system names no keyboard layout")?;
        let cmd = keys::flags(self.held.keys()) & keys::CMD != 0;
        if let Some(code) = layout.code(c, cmd) {
            return Ok((code, 0));
        }
        // cmd and + makes text bigger; most keyboards have + above =.
        if c == '+'
            && let Some(code) = layout.code('=', cmd)
        {
            return Ok((code, keys::SHIFT));
        }
        Err(format!("bad_command: no key types \"{c}\" on this keyboard layout"))
    }

    fn release(&mut self, events: &[PlannedEvent]) -> Result<Vec<String>, String> {
        let names = self.held.names();
        let mut first_error = None;
        for event in events {
            // Nothing may stay down: an error with one key does not keep the next.
            if let Err(why) = self.send(event, None) {
                first_error.get_or_insert(why);
            }
        }
        match first_error {
            Some(why) => Err(why),
            None => {
                self.held.clear();
                self.strokes.clear();
                Ok(names)
            }
        }
    }
}

impl Input for MacInput {
    fn name(&self) -> &'static str {
        "cgevent"
    }

    fn post(
        &mut self,
        events: &[PlannedEvent],
        mode: Mode,
        target: Option<TargetBinding>,
    ) -> Result<&'static str, String> {
        if mode != Mode::Drive {
            return ElementsOnly.post(events, mode, target);
        }
        // SAFETY: takes nothing and answers yes or no.
        if unsafe { IsSecureEventInputEnabled() } != 0 {
            // The system hides every key from the monitor then: Esc would not stop the agent.
            return Err("secure_input: a password field or another app has locked the keyboard".into());
        }
        if self.user_holds_modifier() {
            return Err("bad_command: the user holds a modifier key".into());
        }
        rules::check(events, self.held.keys(), target.is_some())?;
        if self.held.is_empty() {
            self.pointer = CGEvent::location(CGEvent::new(None).as_deref());
        }
        if let Err(why) = events.iter().try_for_each(|event| self.send(event, target)) {
            let _ = self.let_go();
            return Err(why);
        }
        Ok("hid-events")
    }

    fn held(&self) -> Vec<String> {
        self.held.names()
    }

    fn release_all(&mut self) -> Result<Vec<String>, String> {
        let events = self.held.release_events();
        self.release(&events)
    }

    fn let_go(&mut self) -> Result<Vec<String>, String> {
        let events = self.held.let_go_events();
        self.release(&events)
    }
}

/// The window the system would give a click at this point must be the bound app's.
///
/// The window list alone cannot say: the Dock and Notification Center cover the
/// whole screen with windows that let clicks through.
fn check_pointer(at: CGPoint, target: Option<TargetBinding>) -> Result<(), String> {
    let Some(target) = target else { return Ok(()) };
    // Cocoa counts up from the bottom of the main display.
    let flipped = CGPoint::new(at.x, CGDisplayBounds(CGMainDisplayID()).size.height - at.y);
    // SAFETY: a class method of NSWindow with exactly these types, which asks the
    // window server; `MacInput::new` connected to it.
    let number: isize =
        unsafe { msg_send![class!(NSWindow), windowNumberAtPoint: flipped, belowWindowWithWindowNumber: 0isize] };
    match window_list().iter().find(|w| w.number == number as i64) {
        Some(w) if w.pid == target.pid => Ok(()),
        Some(_) => Err("off_target_window: blocked by another app's window".into()),
        None => Err("off_target_window: that point is not on a visible part of the app's windows".into()),
    }
}

/// The app and the control that get the keys must both be the bound app's. A
/// search box over the app, such as Spotlight, has the control but not the app.
fn check_keyboard(target: Option<TargetBinding>) -> Result<(), String> {
    let Some(target) = target else { return Ok(()) };
    // SAFETY: takes nothing.
    let system = unsafe { AXUIElement::new_system_wide() };
    let pid = |name: &'static str| -> Option<i32> {
        let mut value: *const CFType = std::ptr::null();
        let name = CFString::from_static_str(name);
        // SAFETY: `value` is writable; on success it is an object we now own.
        let e = unsafe { system.copy_attribute_value(&name, std::ptr::NonNull::from(&mut value)) };
        let value = std::ptr::NonNull::new(value.cast_mut()).filter(|_| e == AXError::Success)?;
        // SAFETY: as above.
        let value = unsafe { CFRetained::from_raw(value) };
        let mut pid = 0;
        // SAFETY: `pid` is writable.
        let e = unsafe {
            value
                .downcast_ref::<AXUIElement>()?
                .pid(std::ptr::NonNull::from(&mut pid))
        };
        (e == AXError::Success).then_some(pid)
    };
    let ours = |p: i32| p as u32 == target.pid;
    // A window with nothing to type in has no focused control.
    let front = pid("AXFocusedApplication").is_some_and(ours) && pid("AXFocusedUIElement").is_none_or(ours);
    front.then_some(()).ok_or(NOT_IN_FRONT.into())
}
