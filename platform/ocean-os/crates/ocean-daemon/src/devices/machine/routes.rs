//! What the script on a machine asks Ocean's door for. It reads plain text: one
//! word and its value on a line, or a sentence for the person if Ocean refuses.
//!
//! A server is often signed in to Tailscale by tag, so no header says who asks.
//! Tailscale is asked instead, by the address that it wrote into the request.

use std::net::IpAddr;

use axum::{
    extract::{Request, State},
    http::{header, HeaderMap, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Router,
};
use serde::Deserialize;

use super::sentence;
use crate::{
    devices::{door::caller_address, joining::Asking, routes},
    room_agent_authority::ApiError,
    AppState,
};

/// What the script sends to show that it is the one that knocked.
const SECRET: &str = "x-ocean-machine";

/// The door as this request found it.
#[derive(Clone)]
pub(in crate::devices) struct AtTheDoor {
    pub(in crate::devices) host: String,
    /// The owner. Nobody, if this computer is signed in by tag.
    pub(in crate::devices) sign_in: Option<String>,
}

/// A refusal as the script shows it.
pub(in crate::devices) struct Said(ApiError);

impl From<ApiError> for Said {
    fn from(error: ApiError) -> Self {
        Self(error)
    }
}

impl IntoResponse for Said {
    fn into_response(self) -> Response {
        let said = sentence(&self.0);
        let (status, _) = self.0.response();
        (status, said).into_response()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Code {
    code: String,
    user: String,
    port: u16,
    host_key: String,
    own_gate: bool,
}

pub(in crate::devices) fn routes() -> Router<AppState> {
    Router::new()
        .route("/connect/machine", get(script))
        .route("/v1/devices/machine/knock", post(knock))
        .route("/v1/devices/machine/self", get(standing).delete(withdraw))
        .route("/v1/devices/machine/added", post(added))
}

/// Only the script asks here. A browser always says which page a request is from.
pub(in crate::devices) async fn from_no_page(request: Request, next: Next) -> Response {
    let headers = request.headers();
    let from_page = headers.contains_key(header::ORIGIN) || headers.contains_key("sec-fetch-site");
    if from_page && request.method() != Method::GET {
        let refused = ApiError::forbidden("not_from_a_page").saying("Only the script asks here.");
        return Said(refused).into_response();
    }
    next.run(request).await
}

/// The script with the gate inside, so that one look shows all that will be there.
pub(super) fn script_for(host: &str) -> String {
    include_str!("join.sh")
        .replace("{gate}\n", include_str!("gate.sh"))
        .replace("{host}", host)
}

async fn script(Extension(door): Extension<AtTheDoor>) -> impl IntoResponse {
    (
        [(header::CACHE_CONTROL, "no-store")],
        script_for(&door.host),
    )
}

async fn knock(
    State(state): State<AppState>,
    Extension(door): Extension<AtTheDoor>,
    headers: HeaderMap,
    body: routes::Body<Code>,
) -> Result<String, Said> {
    let address = caller_address(&headers).map_err(told)?;
    let Code {
        code,
        user,
        port,
        host_key,
        own_gate,
    } = routes::fields(body).map_err(told)?;
    let peer = state.door.who(&state.devices, address, &door).await?;
    let asking = Asking {
        address,
        user,
        port,
        host_key,
        own_gate,
    };
    let knock = state.devices.knock_machine(&code, &peer, asking);
    let knock = knock.map_err(told)?;
    Ok(format!(
        "number {}\nsecret {}\n",
        knock.number, knock.secret
    ))
}

async fn standing(State(state): State<AppState>, headers: HeaderMap) -> Result<String, Said> {
    let (secret, address) = asked_by(&headers)?;
    Ok(state.devices.machine_standing(secret, address)?)
}

async fn added(State(state): State<AppState>, headers: HeaderMap) -> Result<StatusCode, Said> {
    let (secret, address) = asked_by(&headers)?;
    state.devices.line_added(secret, address);
    Ok(StatusCode::OK)
}

async fn withdraw(State(state): State<AppState>, headers: HeaderMap) -> Result<StatusCode, Said> {
    let (secret, address) = asked_by(&headers)?;
    state.devices.withdraw(secret, address)?;
    Ok(StatusCode::OK)
}

fn asked_by(headers: &HeaderMap) -> Result<(&str, IpAddr), ApiError> {
    let secret = headers.get(SECRET).and_then(|secret| secret.to_str().ok());
    Ok((secret.unwrap_or_default(), caller_address(headers)?))
}

/// These refusals have no sentence of their own, because the Connect page has its
/// own words for them.
pub(in crate::devices) fn told(error: ApiError) -> ApiError {
    let said = match error.code() {
        "wrong_code" => {
            "That code is not right. A machine needs a code of its own: type /connect in Ocean, \
             then press m."
        }
        "too_many_tries" => "Too many wrong codes. Make a new one: /connect, then m.",
        "code_ended" => "This code has ended. Make a new one: /connect, then m.",
        "invalid_request" => {
            "Ocean cannot use this account name, port or host key. An account name may have \
             letters, digits, `.`, `_` and `-`."
        }
        _ => return error,
    };
    error.saying(said)
}
