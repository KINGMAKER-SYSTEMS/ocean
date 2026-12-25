//! No wall. A blocking one refuses the start.

use std::ffi::OsString;

use super::Wall;

pub(super) fn can_record(_: &Wall) -> bool {
    false
}

pub(super) fn sandbox(_: &Wall) -> Vec<OsString> {
    vec![super::NO_SANDBOX.into()]
}
