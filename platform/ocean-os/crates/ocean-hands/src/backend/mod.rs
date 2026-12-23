//! Real screens, each behind its own feature. Without one, `core::fakes` is the
//! only screen this crate has. What the systems share is here: turning pixels
//! into a frame, picking the one app a name stands for, and the thread that
//! watches the user's own input.

#[cfg(feature = "linux")]
pub mod linux;
#[cfg(feature = "macos")]
pub mod macos;
pub mod monitor;
pub mod pixels;
pub mod target;

use crate::core::backend::{Accessibility, AxAction, Backends};
use crate::core::privacy::{AxNode, TargetBinding};
use crate::core::run::UserMonitor;
use crate::core::types::AxElement;

/// This computer's screen and input, for one `Hands`.
pub struct Opened {
    pub backends: Backends,
    /// The app instance the name stood for. The caller puts it in
    /// `CaptureScope::Private`; None means the full screen.
    pub target: Option<TargetBinding>,
    /// The user's own input, for `Hands::set_user_monitor`. Always there in
    /// a mode that acts: without a way to stop it, `open` fails.
    pub monitor: Option<UserMonitor>,
}

/// A full-screen session reads no app's controls.
pub struct NoControls;

impl Accessibility for NoControls {
    fn tree(&mut self, _: TargetBinding, _: [f64; 4], _: [u32; 2]) -> Result<Vec<AxNode>, String> {
        Err("no app is bound, so no controls are read".into())
    }
    fn act(&mut self, _: TargetBinding, _: &AxElement, _: &AxAction) -> Result<&'static str, String> {
        Err("no app is bound, so no control can be used".into())
    }
}
