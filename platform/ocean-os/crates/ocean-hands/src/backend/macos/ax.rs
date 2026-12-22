//! The bound app's controls over the Accessibility API: read them, and act on
//! them without the pointer. Everything starts at the bound process, so no other
//! app is read. A password field's text is never asked for.

use std::ffi::c_void;
use std::ptr::{NonNull, null};
use std::time::{Duration, Instant};

use objc2_application_services::{AXCopyMultipleAttributeOptions, AXError, AXUIElement, AXValue, AXValueType};
use objc2_core_foundation::{CFArray, CFBoolean, CFRetained, CFString, CFType, CGPoint, CGSize, Type};

use super::proc::{self, ProcProbe};
use super::rules;
use crate::core::backend::{Accessibility, AxAction};
use crate::core::privacy::{AxNode, ProcessProbe, TargetBinding};
use crate::core::types::AxElement;

const MAX_NODES: usize = 3000;
const MAX_DEPTH: usize = 60;
const MAX_TEXT: usize = 500;
/// How long an app may take to answer one question, and the whole walk. An app
/// that hangs gives a short list, not a stuck agent.
const ANSWER: f32 = 1.0;
const WALK: Duration = Duration::from_secs(3);
/// How long a field may take to show what was put in it.
const SETTLE: Duration = Duration::from_millis(500);

/// Read for every control in one call. `AXValue` is not here: it would be a
/// password field's text.
const ATTRIBUTES: [&str; 10] = [
    "AXRole",
    "AXSubrole",
    "AXTitle",
    "AXDescription",
    "AXPlaceholderValue",
    "AXIdentifier",
    "AXEnabled",
    "AXPosition",
    "AXSize",
    "AXChildren",
];

type Element = CFRetained<AXUIElement>;

/// One control of the last tree read, for acting on it.
struct Listed {
    role: String,
    title: Option<String>,
    label: Option<String>,
    rect: [i64; 4],
    element: Element,
}

pub struct MacAx {
    target: TargetBinding,
    app: Element,
    terminal: bool,
    attributes: CFRetained<CFArray>,
    listed: Vec<Listed>,
}

// SAFETY: an AXUIElement is a token for a control in another process: calls send
// a message to that process and hold no state of the calling thread. `MacAx` is
// used by one thread at a time (its methods take `&mut self`).
unsafe impl Send for MacAx {}

impl MacAx {
    pub fn new(target: TargetBinding) -> Self {
        // SAFETY: any pid is allowed; a dead one gives errors later.
        let app = unsafe { AXUIElement::new_application(target.pid as i32) };
        // SAFETY: `app` is valid.
        unsafe { app.set_messaging_timeout(ANSWER) };
        let names: Vec<_> = ATTRIBUTES.iter().map(|a| CFString::from_static_str(a)).collect();
        // SAFETY: only the element type is forgotten; the array holds strings.
        let attributes = unsafe { CFRetained::cast_unchecked(CFArray::from_retained_objects(&names)) };
        MacAx {
            target,
            app,
            terminal: proc::exe_name(target.pid).is_some_and(|n| rules::is_terminal(&n)),
            attributes,
            listed: Vec::new(),
        }
    }

    fn alive(&self, target: TargetBinding) -> Result<(), String> {
        let same = self.target == target && ProcProbe.start_time(target.pid) == Some(target.start_time);
        same.then_some(()).ok_or("stale_target".into())
    }
}

impl Accessibility for MacAx {
    fn tree(&mut self, target: TargetBinding, region: [f64; 4], frame: [u32; 2]) -> Result<Vec<AxNode>, String> {
        self.alive(target)?;
        self.listed.clear();
        let windows = elements(copy(&self.app, "AXWindows").map_err(|e| failed("read the app's windows", e))?);
        let mut walk = Walk {
            ax: self,
            region,
            frame,
            nodes: 0,
            until: Instant::now() + WALK,
            listed: Vec::new(),
        };
        // An open menu is in front of the windows, so it comes first.
        let mut out: Vec<AxNode> = open_menus(&walk.ax.app)
            .iter()
            .filter_map(|m| walk.node(m, 0))
            .collect();
        out.extend(windows.iter().filter_map(|w| walk.node(w, 0)));
        self.listed = walk.listed;
        self.alive(target)?;
        Ok(out)
    }

    fn act(&mut self, target: TargetBinding, element: &AxElement, action: &AxAction) -> Result<&'static str, String> {
        self.alive(target)?;
        let rect = [element.x, element.y, element.w, element.h];
        let found = self
            .listed
            .iter()
            .find(|l| l.role == element.role && l.title == element.title && l.label == element.label && l.rect == rect)
            .ok_or("stale_target")?;
        match action {
            AxAction::Press => press(&found.element).map(|()| "ax-press"),
            AxAction::Focus => {
                let on = CFBoolean::new(true);
                // Without this the control would be ready but the keys would go to another app.
                set(&self.app, "AXFrontmost", on).map_err(|e| failed("bring the app to the front", e))?;
                set(&found.element, "AXFocused", on).map_err(|e| failed("focus the control", e))?;
                Ok("ax-focus")
            }
            AxAction::Insert(text) => insert(&found.element, text),
        }
    }
}

struct Walk<'a> {
    ax: &'a MacAx,
    region: [f64; 4],
    frame: [u32; 2],
    nodes: usize,
    until: Instant,
    listed: Vec<Listed>,
}

impl Walk<'_> {
    fn node(&mut self, element: &AXUIElement, depth: usize) -> Option<AxNode> {
        if depth > MAX_DEPTH || self.nodes >= MAX_NODES || Instant::now() > self.until {
            return None;
        }
        self.nodes += 1;
        let read = copy_all(element, &self.ax.attributes)?;
        let text = |i: usize| string(read.get(i)?).filter(|s| !s.trim().is_empty());
        let role = text(0)?;
        let subrole = text(1).unwrap_or_default();
        let place = position(read.get(7)).zip(size(read.get(8)));
        // Scrolled out of the picture, with everything in it.
        if depth > 0 && place.is_some_and(|(p, s)| s.width > 0.0 && s.height > 0.0 && !self.shown(p, s)) {
            return None;
        }
        let rect = place.map_or([0; 4], |(p, s)| self.to_frame(p, s));
        let secure = rules::is_secure(&role, &subrole);
        let name = rules::role(&role, &subrole, self.ax.terminal);
        let mut node = AxNode {
            role: name.into(),
            title: text(2),
            label: text(3),
            placeholder: text(4),
            id: text(5),
            value: None,
            enabled: read
                .get(6)
                .and_then(|v| Some(v.downcast_ref::<CFBoolean>()?.as_bool()))
                .unwrap_or(true),
            secure,
            owner: Some(self.ax.target),
            rect,
            dialog: !secure && rules::is_dialog(&role, &subrole),
            children: Vec::new(),
        };
        if secure {
            return Some(node); // and nothing under it
        }
        if matches!(name, "field" | "terminal" | "text" | "combobox") {
            let value = copy(element, "AXValue").ok().flatten();
            let value = value.and_then(|v| string(&v)).filter(|s| !s.trim().is_empty());
            let value = value.map(|v| v.chars().take(MAX_TEXT).collect::<String>());
            // Plain text has no name of its own: it is its value.
            if name == "text" {
                node.title = node.title.or(value);
            } else {
                node.value = value;
            }
        }
        self.listed.push(Listed {
            role: node.role.clone(),
            title: node.title.clone(),
            label: node.label.clone(),
            rect,
            element: element.retain(),
        });
        if name != "field" {
            for child in elements(read.get(9).cloned()) {
                node.children.extend(self.node(&child, depth + 1));
            }
        }
        Some(node)
    }

    fn shown(&self, p: CGPoint, s: CGSize) -> bool {
        let [x, y, w, h] = self.region;
        p.x < x + w && p.y < y + h && p.x + s.width > x && p.y + s.height > y
    }

    fn to_frame(&self, p: CGPoint, s: CGSize) -> [i64; 4] {
        crate::backend::pixels::to_canvas([p.x, p.y, s.width, s.height], self.region, self.frame)
    }
}

/// Context menus, and the open menu of the menu bar. A closed menu is not on the
/// screen, so it is not read.
fn open_menus(app: &AXUIElement) -> Vec<Element> {
    let role = |e: &AXUIElement| copy(e, "AXRole").ok().flatten().and_then(|v| string(&v));
    let children = |e: &AXUIElement| elements(copy(e, "AXChildren").ok().flatten());
    let mut out: Vec<Element> = children(app)
        .into_iter()
        .filter(|e| role(e).as_deref() == Some("AXMenu"))
        .collect();
    let bar = elements(copy(app, "AXMenuBar").ok().flatten());
    for item in bar.iter().flat_map(|b| children(b)) {
        let open = copy(&item, "AXSelected").ok().flatten();
        if open.is_some_and(|v| v.downcast_ref::<CFBoolean>().is_some_and(|b| b.as_bool())) {
            out.extend(children(&item));
        }
    }
    out
}

fn press(element: &AXUIElement) -> Result<(), String> {
    // SAFETY: both are valid for the call.
    match unsafe { element.perform_action(&CFString::from_static_str("AXPress")) } {
        AXError::Success => Ok(()),
        // The app is still busy with it, for example inside a question it asks.
        AXError::CannotComplete => {
            Err("press_unconfirmed: the app has not answered; it may have worked, so look before pressing again".into())
        }
        e => Err(failed("press the control", e)),
    }
}

/// Put text at the caret, or at the end of a field that has none, and check that
/// it arrived. A write that cannot be checked is an error, never tried again: it
/// could go in twice.
fn insert(element: &AXUIElement, text: &str) -> Result<&'static str, String> {
    let named = |name| {
        copy(element, name)
            .ok()
            .flatten()
            .and_then(|v| string(&v))
            .unwrap_or_default()
    };
    if rules::is_secure(&named("AXRole"), &named("AXSubrole")) {
        return Err("bad_command: a password field is never filled in".into());
    }
    let before = named("AXValue");
    let whole = CFString::from_str(&format!("{before}{text}"));
    let via =
        if settable(element, "AXSelectedText") && set(element, "AXSelectedText", &CFString::from_str(text)).is_ok() {
            "ax-insert"
        } else if settable(element, "AXValue") {
            set(element, "AXValue", &whole).map_err(|e| failed("write in the field", e))?;
            "ax-value"
        } else {
            return Err("bad_command: this control takes no text".into());
        };
    let until = Instant::now() + SETTLE;
    loop {
        let now = named("AXValue");
        if arrived(text, &before, &now) {
            return Ok(via);
        }
        if Instant::now() > until {
            return Err("insert_unconfirmed: the field does not show the text; look before typing it again".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Editors tidy line ends and spaces, so those are compared loosely.
fn arrived(text: &str, before: &str, now: &str) -> bool {
    let plain = |s: &str| s.replace("\r\n", "\n").replace('\r', "\n").replace('\u{a0}', " ");
    let (text, before, now) = (plain(text), plain(before), plain(now));
    text.is_empty() || (now != before && now.contains(&text))
}

// ---------------------------------------------------------------- the C calls

fn failed(what: &str, e: AXError) -> String {
    format!("could not {what}: accessibility error {}", e.0)
}

/// One attribute; None when the control has it without a value.
fn copy(element: &AXUIElement, name: &'static str) -> Result<Option<CFRetained<CFType>>, AXError> {
    let mut value: *const CFType = null();
    // SAFETY: `value` is writable; on success it is null or an object we now own.
    let e = unsafe { element.copy_attribute_value(&CFString::from_static_str(name), NonNull::from(&mut value)) };
    // SAFETY: as above.
    let value = NonNull::new(value.cast_mut()).map(|v| unsafe { CFRetained::from_raw(v) });
    match e {
        AXError::Success | AXError::NoValue | AXError::AttributeUnsupported => Ok(value),
        e => Err(e),
    }
}

/// Every attribute in `names`, in order. One the control lacks holds an error
/// object there, which no conversion below accepts.
fn copy_all(element: &AXUIElement, names: &CFArray) -> Option<Vec<CFRetained<CFType>>> {
    let mut values: *const CFArray = null();
    // SAFETY: `values` is writable; on success it is an array we now own.
    let e = unsafe {
        element.copy_multiple_attribute_values(names, AXCopyMultipleAttributeOptions(0), NonNull::from(&mut values))
    };
    // SAFETY: as above.
    let values = NonNull::new(values.cast_mut()).map(|v| unsafe { CFRetained::from_raw(v) })?;
    if e != AXError::Success || values.len() != names.len() {
        return None;
    }
    // SAFETY: every object in it is a CoreFoundation object.
    Some(unsafe { CFRetained::cast_unchecked::<CFArray<CFType>>(values) }.to_vec())
}

fn string(v: &CFType) -> Option<String> {
    Some(v.downcast_ref::<CFString>()?.to_string())
}

/// The controls in an attribute that holds one or a list of them.
fn elements(v: Option<CFRetained<CFType>>) -> Vec<Element> {
    let Some(v) = v else { return Vec::new() };
    if let Some(one) = v.downcast_ref::<AXUIElement>() {
        return vec![one.retain()];
    }
    let Some(list) = v.downcast_ref::<CFArray>() else {
        return Vec::new();
    };
    // SAFETY: every object in it is a CoreFoundation object; each is checked below.
    let list = unsafe { CFRetained::cast_unchecked::<CFArray<CFType>>(list.retain()) };
    list.iter()
        .filter_map(|e| Some(e.downcast_ref::<AXUIElement>()?.retain()))
        .collect()
}

fn position(v: Option<&CFRetained<CFType>>) -> Option<CGPoint> {
    let mut p = CGPoint::default();
    unpack(v, AXValueType::CGPoint, (&raw mut p).cast()).then_some(p)
}

fn size(v: Option<&CFRetained<CFType>>) -> Option<CGSize> {
    let mut s = CGSize::default();
    unpack(v, AXValueType::CGSize, (&raw mut s).cast()).then_some(s)
}

/// `out` must point at a value of the type `kind` names.
fn unpack(v: Option<&CFRetained<CFType>>, kind: AXValueType, out: *mut c_void) -> bool {
    let value = v.and_then(|v| v.downcast_ref::<AXValue>());
    // SAFETY: the callers above pass the type that belongs to `kind`, and the
    // call writes only when the object holds that type.
    value.is_some_and(|v| NonNull::new(out).is_some_and(|out| unsafe { v.value(kind, out) }))
}

fn settable(element: &AXUIElement, name: &'static str) -> bool {
    let mut yes = 0;
    // SAFETY: `yes` is writable.
    let e = unsafe { element.is_attribute_settable(&CFString::from_static_str(name), NonNull::from(&mut yes)) };
    e == AXError::Success && yes != 0
}

fn set(element: &AXUIElement, name: &'static str, value: &CFType) -> Result<(), AXError> {
    // SAFETY: both are valid, and the app checks the value's type itself.
    match unsafe { element.set_attribute_value(&CFString::from_static_str(name), value) } {
        AXError::Success => Ok(()),
        e => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_insert_counts_only_when_the_field_changed() {
        assert!(arrived("cat", "the ", "the cat"));
        assert!(arrived("a b\n", "", "a\u{a0}b\r\n"));
        assert!(!arrived("cat", "cat", "cat"), "it was there before");
        assert!(!arrived("cat", "", "ca"));
        assert!(arrived("", "x", "x"));
    }
}
