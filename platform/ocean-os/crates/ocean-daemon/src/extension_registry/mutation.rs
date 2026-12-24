//! Changing the registry over HTTP: install, trust, enable and disable.
//!
//! This file is what a change looks like from outside: who may ask for one, and
//! every way to be refused. `apply` does the work, with the registry writer and
//! the supervisor.
//!
//! Only a terminal on the daemon's own machine may change extensions. A request
//! has to come over loopback, under a loopback name and without the marks of a
//! proxy, and carry the operator key. That is checked before its path or body is
//! looked at, so a refused caller learns nothing about either.
//!
//! A front on this machine that forwards plain TCP, or that writes a loopback
//! `Host` and leaves no mark, looks like a local terminal. Behind one of those
//! only the operator key keeps other machines out.
//!
//! An answer states proven facts only: `null` means unproven, never "no" or 0.
//! Codes are closed and their texts are fixed, so no answer carries a path, a
//! secret, a package byte or a system error.

use std::net::SocketAddr;

use axum::{
    extract::{ConnectInfo, Request},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde_json::json;
use uuid::Uuid;

use crate::{host_guard, AppState};

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod apply;
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) use apply::{disable, enable, install, trust};
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) use unsupported::{
    refuse as disable, refuse as enable, refuse as install, refuse as trust,
};

/// Every change on a platform that has no registry writer.
#[cfg(any(test, not(any(target_os = "macos", target_os = "linux"))))]
mod unsupported {
    use axum::extract::State;

    use super::*;

    pub(crate) async fn refuse(State(state): State<AppState>, request: Request) -> Refusal {
        match authorize(&state, &request) {
            Ok(()) => Refusal::before("unsupported_platform"),
            Err(refusal) => refusal,
        }
    }
}

/// A change that was refused, or whose outcome is not known.
#[derive(Debug)]
pub(crate) struct Refusal {
    operation_id: Option<Uuid>,
    committed: Option<bool>,
    state_revision: Option<u64>,
    code: &'static str,
}

impl Refusal {
    /// Refused before anything read the registry.
    fn before(code: &'static str) -> Self {
        Self {
            operation_id: Some(Uuid::new_v4()),
            committed: Some(false),
            state_revision: None,
            code,
        }
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let (status, message) = describe(self.code);
        let proven = match self.committed {
            Some(false) => true,
            Some(true) => self.state_revision.is_some(),
            None => false,
        };
        let status = if proven { status } else { 503 };
        let mut error = json!({"code": self.code, "message": message});
        if matches!(
            self.code,
            "extension_state_busy" | "acquisition_capacity" | "reconciliation_in_progress"
        ) {
            error["retryable"] = json!(true);
        }
        (
            StatusCode::from_u16(status).expect("the table has valid statuses"),
            Json(json!({
                "ok": false,
                "mutation": {
                    "operation_id": self.operation_id,
                    "committed": self.committed,
                    "state_revision": self.state_revision,
                },
                "error": error,
            })),
        )
            .into_response()
    }
}

/// The HTTP status and the fixed text of every closed code. The last arm is for
/// the reader's `extension_state_*` codes.
fn describe(code: &str) -> (u16, &'static str) {
    match code {
        "invalid_request" => (400, "request body is malformed or has unknown fields"),
        "invalid_extension_id" => (400, "extension id is invalid"),
        "invalid_source" => (
            400,
            "install source must be an absolute lexically canonical local directory",
        ),
        "package_invalid" => (
            400,
            "package tree is unsafe, over acquisition limits, or has an invalid manifest",
        ),
        "package_identity_mismatch" => (400, "package manifest id does not match the extension"),
        "digest_mismatch" => (400, "digest does not match the installed artifact"),
        "grant_widens_manifest" => (400, "requested grant exceeds the package manifest request"),
        "declaration_policy_rejected" => (
            400,
            "network and filesystem service declarations cannot be granted or enabled in Stage A",
        ),
        "native_process_ack_required" => (
            400,
            "every native service grant requires an explicit acknowledgement",
        ),
        "invalid_secret_binding" => (400, "secret binding is invalid or not requested"),
        "unknown_service" => (400, "service is not declared by the installed package"),
        "invalid_capability_grant" => (400, "capability grant is malformed"),

        "loopback_required" => (
            403,
            "extensions can only be changed over the loopback address of the daemon's own machine",
        ),
        "operator_credential_invalid" => (403, "invalid operator credential"),
        "ambient_credential_rejected" => (403, "cookie-bearing requests cannot authorize"),
        "foreign_origin_rejected" => (403, "request origin is not allowed to authorize"),

        "extension_not_installed" => (404, "extension is not installed"),
        "extension_not_found" => (404, "extension has no registry state"),
        "project_not_found" => (404, "project is not registered"),

        "state_revision_conflict" => (
            409,
            "extension registry revision changed; inspect and retry",
        ),
        "already_installed" => (409, "extension is already installed"),
        "extension_active" => (409, "extension must be fully disabled and stopped"),
        "reconciliation_in_progress" => (
            409,
            "extension services are being reconciled; retry shortly",
        ),
        "grant_confirmation_mismatch" => {
            (409, "grant confirmation does not match the current preview")
        }
        "trust_required" => (409, "installed digest has no trust grant"),
        "service_grant_required" => (409, "a native service has no acknowledged service grant"),
        "unresolved_bindings" => (409, "a native service has unresolved grants or bindings"),
        "host_incompatible" => (409, "extension requires a newer Ocean version"),
        "unsupported_platform" => (409, "extensions cannot be changed on this platform"),

        "unsupported_media_type" => (415, "request body must be application/json"),
        "acquisition_capacity" => (429, "extension acquisition capacity is exhausted"),

        "artifact_unavailable" => (500, "installed artifact is missing or does not verify"),
        "artifact_store_conflict" => (500, "stored payload for this digest does not verify"),
        "project_registry_unavailable" => (500, "project registry is unavailable"),
        "registry_recovery_required" => (500, "extension registry recovery is required"),
        "git_connection_pinning_unavailable" => (
            501,
            "pinned public Git acquisition is not available in this daemon",
        ),
        "extension_state_busy" => (503, "extension registry is busy; retry shortly"),
        "operator_identity_unavailable" => (
            503,
            "no operator identity is configured, so extensions cannot be changed",
        ),
        "operator_credential_missing" => (503, "missing X-Ocean-Operator credential"),
        "registry_outcome_unknown" => (503, "extension registry outcome is unproven"),

        _ => (
            500,
            "daemon-owned extension state is unavailable or incoherent",
        ),
    }
}

/// Who asks, and that the body will be JSON. It reads neither path nor body.
fn authorize(state: &AppState, request: &Request) -> Result<(), Refusal> {
    let local_peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .is_some_and(|ConnectInfo(peer)| peer.ip().to_canonical().is_loopback());
    if !local_peer || !host_guard::addressed_to_loopback(request) || relayed(request.headers()) {
        return Err(Refusal::before("loopback_required"));
    }
    state
        .room_operator
        .authorize(request.headers())
        .map_err(|error| Refusal::before(error.code()))?;
    let is_json = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"));
    if !is_json {
        return Err(Refusal::before("unsupported_media_type"));
    }
    Ok(())
}

/// Whether a proxy says that it passes the request on for somebody else.
fn relayed(headers: &HeaderMap) -> bool {
    headers.keys().any(|name| {
        *name == header::FORWARDED
            || *name == header::VIA
            || name.as_str().starts_with("x-forwarded-")
    })
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod tests;
