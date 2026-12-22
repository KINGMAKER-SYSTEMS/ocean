//! A Linux (X11) screen, mouse and keyboard for [`crate::core`], copied from
//! Freefall's `clients/linux`.
//!
//! - [`x11`]: full screen from the root window; for one app, only that
//!   process's own window pixmaps (Composite, `_NET_WM_PID` plus the /proc
//!   start time) on a black frame. A window shows only after the Damage
//!   extension reports the app drew into it. Real input with XTest. The user's
//!   own keys and mouse from XInput2 raw events.
//! - [`atspi`], [`ax`], [`atspi_dbus`]: the app's controls over AT-SPI, only
//!   from the bound process. Background mode acts through them and never moves
//!   the pointer. Password text is never read. A full-screen session does not
//!   touch AT-SPI at all.
//!
//! Wayland is not here: its parts need a screen-share dialog and PipeWire.
//!
//! What talks to the system is behind `cfg(target_os = "linux")`; the rules
//! (pixels, ownership, paint tracking, the AT-SPI walk, key maps, event
//! mapping) are pure and tested on any OS.

pub mod atspi;
pub mod ax;
pub mod display;
pub mod input;
pub mod keysyms;
pub mod monitor;
pub mod pixels;
pub mod proc;
pub mod target;
pub mod windows;

#[cfg(target_os = "linux")]
pub mod atspi_dbus;
#[cfg(target_os = "linux")]
pub mod x11;

#[cfg(target_os = "linux")]
pub use open::{Opened, open};

#[cfg(target_os = "linux")]
mod open {
    use std::time::Duration;

    use super::atspi_dbus::DbusSource;
    use super::ax::AtspiAx;
    use super::display::{DisplayServer, detect};
    use super::input;
    use super::monitor::ChannelMonitor;
    use super::proc::{self, ProcProbe};
    use super::target::{self, Candidate};
    use super::x11::{X11, X11Capture, XTestInput, start_monitor};
    use crate::core::backend::{Accessibility, AxAction, Backends, Input};
    use crate::core::privacy::{AxNode, ProcessProbe, TargetBinding};
    use crate::core::run::UserMonitor;
    use crate::core::types::{AxElement, Mode};

    /// How long an app may take to register on the AT-SPI bus after
    /// `DbusSource::connect` turned accessibility on, and how often to look.
    const REGISTER_WAIT: Duration = Duration::from_secs(5);
    const REGISTER_POLL: Duration = Duration::from_millis(250);

    /// This computer's screen and input, for one `Hands`.
    pub struct Opened {
        pub backends: Backends,
        /// The app instance the name stood for. The caller puts it in
        /// `CaptureScope::Private`; None means the full screen.
        pub target: Option<TargetBinding>,
        /// The user's own input, for `Hands::set_user_monitor`. Always there in
        /// a mode that acts: without a way to stop it, [`open`] fails.
        pub monitor: Option<UserMonitor>,
    }

    /// Open the X11 session's screen: all of it, or one running app by name
    /// (or `pid:N`).
    pub fn open(mode: Mode, app: Option<&str>) -> Result<Opened, String> {
        match detect(&|k| std::env::var(k).ok()) {
            DisplayServer::X11 => {}
            DisplayServer::Wayland => return Err("Wayland is not supported yet; log in to an X11 session".into()),
            DisplayServer::None => return Err("no graphical session (DISPLAY is not set)".into()),
        }
        let x = X11::connect()?;
        let (target, ax): (_, Box<dyn Accessibility>) = match app {
            Some(name) => {
                let mut bus = DbusSource::connect()
                    .map_err(|err| format!("one app's screen needs the AT-SPI bus (at-spi2-core): {err}"))?;
                let target = target::resolve_waiting(name, REGISTER_WAIT, REGISTER_POLL, || {
                    let mut candidates = x.candidates(&ProcProbe);
                    candidates.extend(atspi_candidates(&mut bus));
                    candidates
                })?;
                (Some(target), Box::new(AtspiAx::new(bus, Box::new(ProcProbe))))
            }
            None => (None, Box::new(NoControls)),
        };
        let (monitor, tx) = ChannelMonitor::new();
        let monitor: Option<UserMonitor> = match start_monitor(tx) {
            Ok(()) => {
                let mut monitor = monitor;
                Some(Box::new(move || monitor.drain()))
            }
            Err(_) if mode.posts_nothing() => None,
            Err(why) => {
                return Err(format!(
                    "{} mode needs a way to stop the agent (Esc twice), and none is available: {why}",
                    mode.as_str()
                ));
            }
        };
        let input: Box<dyn Input> = if mode == Mode::Drive {
            Box::new(XTestInput::new(X11::connect()?)?)
        } else {
            Box::new(input::ElementsOnly)
        };
        Ok(Opened {
            backends: Backends {
                capture: Box::new(X11Capture::new(x, target)?),
                ax,
                input,
                probe: Box::new(ProcProbe),
            },
            target,
            monitor,
        })
    }

    fn atspi_candidates(bus: &mut DbusSource) -> Vec<Candidate> {
        bus.app_names()
            .into_iter()
            .filter_map(|(pid, name)| {
                let start_time = ProcProbe.start_time(pid)?;
                let mut names = proc::names(pid);
                names.push(name);
                Some(Candidate {
                    binding: TargetBinding { pid, start_time },
                    names,
                })
            })
            .collect()
    }

    /// A full-screen session reads no app's controls.
    struct NoControls;

    impl Accessibility for NoControls {
        fn tree(&mut self, _: TargetBinding, _: [f64; 4], _: [u32; 2]) -> Result<Vec<AxNode>, String> {
            Err("no app is bound, so no controls are read".into())
        }
        fn act(&mut self, _: TargetBinding, _: &AxElement, _: &AxAction) -> Result<&'static str, String> {
            Err("no app is bound, so no control can be used".into())
        }
    }
}
