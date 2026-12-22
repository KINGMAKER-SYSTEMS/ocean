//! A macOS screen, mouse and keyboard for [`crate::core`]. The method and the
//! refusals are from Freefall's Swift app; the code is new.
//!
//! - [`screen`]: one frame at a time with ScreenCaptureKit. For one app, only
//!   that app's own windows are drawn, on a frame that is black elsewhere.
//! - [`ax`]: the app's controls over the Accessibility API, only from the bound
//!   process. Password fields are never read. Background mode acts through
//!   them and never moves the pointer.
//! - [`input`]: real input with CGEvent, tagged as the agent's.
//! - [`stop`]: the user's own keys and mouse, from a listen-only event tap.
//! - [`rules`], [`keys`], [`windows`]: the rules those follow. Pure, so they
//!   are tested on any OS.
//!
//! The person must have allowed the program Screen Recording and Accessibility
//! in System Settings. [`open`] says which one is missing; it never asks.

pub mod keys;
pub mod layout;
pub mod rules;
pub mod windows;

#[cfg(target_os = "macos")]
pub mod ax;
#[cfg(target_os = "macos")]
pub mod input;
#[cfg(target_os = "macos")]
pub mod proc;
#[cfg(target_os = "macos")]
pub mod screen;
#[cfg(target_os = "macos")]
pub mod stop;

#[cfg(target_os = "macos")]
pub use open::open;

#[cfg(target_os = "macos")]
mod open {
    use objc2_application_services::AXIsProcessTrusted;
    use objc2_core_graphics::{
        CGPreflightListenEventAccess, CGPreflightPostEventAccess, CGPreflightScreenCaptureAccess,
    };

    use super::ax::MacAx;
    use super::input::{ElementsOnly, MacInput};
    use super::proc::{self, ProcProbe};
    use super::screen::{MacCapture, window_list};
    use super::{stop, windows};
    use crate::backend::monitor::ChannelMonitor;
    use crate::backend::target::{self, Candidate};
    use crate::backend::{NoControls, Opened};
    use crate::core::backend::{Accessibility, Backends, Input};
    use crate::core::privacy::{ProcessProbe, TargetBinding};
    use crate::core::run::UserMonitor;
    use crate::core::types::Mode;

    /// Open the screen: all of it, or one running app by name (or `pid:N`).
    /// Needs macOS 14 or later.
    pub fn open(mode: Mode, app: Option<&str>) -> Result<Opened, String> {
        if !CGPreflightScreenCaptureAccess() {
            return Err(missing("Screen & System Audio Recording"));
        }
        // SAFETY: takes nothing and only answers whether the program is allowed.
        let trusted = unsafe { AXIsProcessTrusted() };
        let acts = !mode.posts_nothing();
        if (acts || app.is_some()) && !trusted || acts && !CGPreflightPostEventAccess() {
            return Err(missing("Accessibility"));
        }
        let target = match app {
            Some(name) => Some(target::resolve(name, &candidates())?),
            None => None,
        };
        let ax: Box<dyn Accessibility> = match target {
            Some(target) => Box::new(MacAx::new(target)),
            None => Box::new(NoControls),
        };
        let (mut monitor, tx) = ChannelMonitor::new();
        let watching = if CGPreflightListenEventAccess() {
            stop::start_monitor(tx)
        } else {
            Err(missing("Input Monitoring"))
        };
        let monitor: Option<UserMonitor> = match watching {
            Ok(()) => Some(Box::new(move || monitor.drain())),
            Err(_) if !acts => None,
            Err(why) => {
                return Err(format!(
                    "{} mode needs a way to stop the agent (Esc twice), and none is available: {why}",
                    mode.as_str()
                ));
            }
        };
        let input: Box<dyn Input> = if mode == Mode::Drive {
            Box::new(MacInput::new()?)
        } else {
            Box::new(ElementsOnly)
        };
        Ok(Opened {
            backends: Backends {
                capture: Box::new(MacCapture::new(target)),
                ax,
                input,
                probe: Box::new(ProcProbe),
            },
            target,
            monitor,
        })
    }

    fn missing(permission: &str) -> String {
        format!("not allowed yet: System Settings > Privacy & Security > {permission}")
    }

    /// Every app with a normal window on the screen, front to back.
    fn candidates() -> Vec<Candidate> {
        let mut out: Vec<Candidate> = Vec::new();
        for w in window_list() {
            if w.layer != windows::NORMAL_LAYER || w.pid == std::process::id() {
                continue;
            }
            let Some(start_time) = ProcProbe.start_time(w.pid) else {
                continue;
            };
            let binding = TargetBinding { pid: w.pid, start_time };
            if out.iter().any(|c| c.binding == binding) {
                continue;
            }
            let names = [Some(w.app), proc::exe_name(w.pid)].into_iter().flatten().collect();
            out.push(Candidate { binding, names });
        }
        out
    }
}
