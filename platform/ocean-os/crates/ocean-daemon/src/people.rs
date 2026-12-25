//! Whom a turn is for when there is not enough for everybody. People get turn slots
//! of their own (`turn_limiter.rs`), go first at a login that was just rate limited,
//! and their commands do not give way
//! ([`PromptControl::with_person`](ocean_agent::PromptControl::with_person)).
//!
//! Which clients a person uses is in the one table of client names. But a name is
//! only what the sender calls itself, and so is `by_person` of an approval. So the
//! request also has to show what approvals and the owner's own routes accept as
//! proof: it came through the door for connected devices, or it has the owner's key.
//! Everybody else is served as a program. This does not stop a program that runs as
//! the owner and takes the key out of the file on purpose.

use std::convert::Infallible;

use axum::{extract::FromRequestParts, http::request::Parts};
use ocean_core::clients::client;

use crate::{devices::DeviceCaller, AppState};

/// Whether a request shows that the owner or one of their devices sent it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Proven(pub(crate) bool);

impl Proven {
    pub(crate) fn of(parts: &Parts, state: &AppState) -> Self {
        let device = parts.extensions.get::<DeviceCaller>().is_some();
        Self(device || state.room_operator.authorize(&parts.headers).is_ok())
    }

    /// Whether a person waits for what `client_type` asks with this request.
    pub(crate) fn is_person(self, client_type: Option<&str>) -> bool {
        self.0 && client(client_type).person
    }
}

impl FromRequestParts<AppState> for Proven {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Infallible> {
        Ok(Self::of(parts, state))
    }
}
