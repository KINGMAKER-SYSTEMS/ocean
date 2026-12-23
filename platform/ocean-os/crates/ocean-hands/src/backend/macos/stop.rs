//! The user's own input, watched without holding it up: a listen-only event tap
//! on its own thread. The agent's events carry `EVENT_TAG`.

use std::cell::OnceCell;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::mpsc::{Sender, sync_channel};
use std::time::Instant;

use objc2_core_foundation::{CFMachPort, CFRetained, CFRunLoop, kCFRunLoopCommonModes};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement, CGEventTapProxy, CGEventType,
};

use super::keys;
use crate::core::safety::{UserEvent, UserEventKind};

struct Watch {
    tx: Sender<UserEvent>,
    start: Instant,
    tap: OnceCell<CFRetained<CFMachPort>>,
}

const WATCHED: [CGEventType; 14] = [
    CGEventType::KeyDown,
    CGEventType::KeyUp,
    CGEventType::FlagsChanged,
    CGEventType::LeftMouseDown,
    CGEventType::RightMouseDown,
    CGEventType::OtherMouseDown,
    CGEventType::LeftMouseUp,
    CGEventType::RightMouseUp,
    CGEventType::OtherMouseUp,
    CGEventType::MouseMoved,
    CGEventType::LeftMouseDragged,
    CGEventType::RightMouseDragged,
    CGEventType::OtherMouseDragged,
    CGEventType::ScrollWheel,
];

/// Start watching. The thread ends when the receiver is gone; if it ends for any
/// other reason, `ChannelMonitor` reports that as a stop.
pub fn start_monitor(tx: Sender<UserEvent>) -> Result<(), String> {
    let (ready, started) = sync_channel(1);
    std::thread::Builder::new()
        .name("ocean-hands-monitor".into())
        .spawn(move || {
            let watch = Watch {
                tx,
                start: Instant::now(),
                tap: OnceCell::new(),
            };
            match listen(&watch) {
                Ok(()) => {
                    let _ = ready.send(Ok(()));
                    CFRunLoop::run();
                    // No callback can run after this: the tap goes before `watch`.
                    if let Some(tap) = watch.tap.get() {
                        tap.invalidate();
                    }
                }
                Err(why) => {
                    let _ = ready.send(Err(why));
                }
            }
        })
        .map_err(|e| format!("monitor thread: {e}"))?;
    started.recv().map_err(|_| "the monitor thread did not start")?
}

fn listen(watch: &Watch) -> Result<(), String> {
    let mask = WATCHED.iter().fold(0u64, |m, t| m | 1 << t.0);
    // SAFETY: `on_event` has the callback's signature. `watch` outlives the tap:
    // it lives in the thread whose run loop is the only one to call back, and
    // the tap is invalidated before `watch` is dropped.
    let tap = unsafe {
        CGEvent::tap_create(
            CGEventTapLocation::SessionEventTap,
            CGEventTapPlacement::HeadInsertEventTap,
            CGEventTapOptions::ListenOnly,
            mask,
            Some(on_event),
            (&raw const *watch).cast_mut().cast(),
        )
    }
    .ok_or("the system refused to show the user's keys and mouse")?;
    let run_loop = CFRunLoop::current().ok_or("no run loop")?;
    let source = CFMachPort::new_run_loop_source(None, Some(&tap), 0).ok_or("no run loop source")?;
    // SAFETY: a constant the system sets before any code runs.
    run_loop.add_source(Some(&source), unsafe { kCFRunLoopCommonModes });
    CGEvent::tap_enable(&tap, true);
    let _ = watch.tap.set(tap);
    Ok(())
}

unsafe extern "C-unwind" fn on_event(
    _: CGEventTapProxy,
    kind: CGEventType,
    event: NonNull<CGEvent>,
    watch: *mut c_void,
) -> *mut CGEvent {
    // SAFETY: `watch` is the pointer `listen` passed, alive while the tap is.
    let watch = unsafe { &*watch.cast::<Watch>() };
    // SAFETY: the system passes a valid event for the length of the call.
    let cg = unsafe { event.as_ref() };
    if kind == CGEventType::TapDisabledByTimeout || kind == CGEventType::TapDisabledByUserInput {
        // The system switched the tap off. Without it Esc would not stop anything.
        if let Some(tap) = watch.tap.get() {
            CGEvent::tap_enable(tap, true);
        }
        return event.as_ptr();
    }
    if let Some(kind) = kind_of(kind, cg) {
        let sent = watch.tx.send(UserEvent {
            kind,
            tag: CGEvent::integer_value_field(Some(cg), CGEventField::EventSourceUserData),
            t: watch.start.elapsed().as_secs_f64(),
        });
        if sent.is_err()
            && let Some(run_loop) = CFRunLoop::current()
        {
            run_loop.stop();
        }
    }
    event.as_ptr()
}

fn kind_of(kind: CGEventType, event: &CGEvent) -> Option<UserEventKind> {
    Some(match kind {
        CGEventType::KeyDown => UserEventKind::KeyDown {
            escape: CGEvent::integer_value_field(Some(event), CGEventField::KeyboardEventKeycode) == keys::ESCAPE,
        },
        CGEventType::KeyUp => UserEventKind::KeyUp,
        CGEventType::FlagsChanged if CGEvent::flags(Some(event)).0 & keys::MODIFIERS != 0 => {
            UserEventKind::KeyDown { escape: false }
        }
        CGEventType::FlagsChanged => UserEventKind::KeyUp,
        CGEventType::LeftMouseDown | CGEventType::RightMouseDown | CGEventType::OtherMouseDown => {
            UserEventKind::MouseDown
        }
        CGEventType::LeftMouseUp | CGEventType::RightMouseUp | CGEventType::OtherMouseUp => UserEventKind::MouseUp,
        CGEventType::MouseMoved
        | CGEventType::LeftMouseDragged
        | CGEventType::RightMouseDragged
        | CGEventType::OtherMouseDragged => UserEventKind::MouseMove,
        CGEventType::ScrollWheel => UserEventKind::Scroll,
        _ => return None,
    })
}
