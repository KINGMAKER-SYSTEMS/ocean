//! The owner's routes for connected devices and their door. Each one needs the
//! owner key, so neither a web page nor a connected device can use them.

use axum::{
    extract::{rejection::JsonRejection, Path, State},
    http::HeaderMap,
    Json,
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{json, Value};
use uuid::Uuid;

use super::{list::Device, Overview};
use crate::{
    room_agent_authority::{operator, ApiError, MapOnly},
    AppState,
};

pub(crate) type Body<T> = Result<Json<MapOnly<T>>, JsonRejection>;
pub(super) type Reply = Result<Json<Value>, ApiError>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Access {
    on: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewCode {
    open: Option<Uuid>,
}

/// The code that the window made or shows. Another window's stays open.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OwnCode {
    ends_at: DateTime<Utc>,
}

/// Either `{number, send, name}` or `{refuse: true}`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Decision {
    number: Option<u8>,
    send: Option<bool>,
    name: Option<String>,
    #[serde(default)]
    refuse: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Update {
    send: Option<bool>,
    name: Option<String>,
}

pub(crate) async fn list(State(state): State<AppState>, headers: HeaderMap) -> Reply {
    operator(&state, &headers)?;
    let Overview {
        devices,
        waiting,
        code_ends_at,
    } = state.devices.overview()?;
    Ok(Json(json!({
        "ok": true,
        "access": state.door.shown(),
        "devices": devices.iter().map(shown).collect::<Vec<_>>(),
        "waiting": waiting.map(|request| json!({
            "id": request.id,
            "sign_in": request.sign_in,
            "label": request.label,
        })),
        "code_ends_at": code_ends_at,
    })))
}

/// Under which name devices would find this computer, or why they cannot. It
/// changes nothing, so a person can see the name before they say yes.
pub(crate) async fn look(State(state): State<AppState>, headers: HeaderMap) -> Reply {
    operator(&state, &headers)?;
    let mut answer = state.door.look().await?;
    answer["ok"] = true.into();
    Ok(Json(answer))
}

/// Open the door for connected devices, or close it.
pub(crate) async fn access(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Body<Access>,
) -> Reply {
    operator(&state, &headers)?;
    let on = fields(body)?.on;
    let door = state.door.clone();
    // In a task of its own: if the one who asked hangs up, it goes on.
    let change = tokio::spawn(async move {
        if on {
            state.door.turn_on(&state).await
        } else {
            state.door.turn_off().await
        }
    });
    change
        .await
        .map_err(|_| ApiError::internal("access_not_changed"))??;
    let mut answer = door.shown();
    answer["ok"] = true.into();
    Ok(Json(answer))
}

pub(crate) async fn make_code(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Body<NewCode>,
) -> Reply {
    operator(&state, &headers)?;
    let (code, ends_at) = state.devices.make_code(fields(body)?.open)?;
    Ok(Json(
        json!({ "ok": true, "code": code, "ends_at": ends_at }),
    ))
}

pub(crate) async fn cancel_code(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Body<OwnCode>,
) -> Reply {
    operator(&state, &headers)?;
    state.devices.cancel_code(fields(body)?.ends_at);
    Ok(Json(json!({ "ok": true })))
}

pub(crate) async fn decide(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Body<Decision>,
) -> Reply {
    operator(&state, &headers)?;
    match fields(body)? {
        Decision {
            number: Some(number),
            send: Some(send),
            name: Some(name),
            refuse: false,
        } => {
            let device = state.devices.connect(&id, number, &name, send)?;
            Ok(Json(json!({ "ok": true, "device": shown(&device) })))
        }
        Decision {
            number: None,
            send: None,
            name: None,
            refuse: true,
        } => {
            state.devices.refuse(&id)?;
            Ok(Json(json!({ "ok": true })))
        }
        _ => Err(ApiError::bad_request("invalid_request")),
    }
}

pub(crate) async fn update(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Body<Update>,
) -> Reply {
    operator(&state, &headers)?;
    let Update { send, name } = fields(body)?;
    let device = state.devices.update(&id, name.as_deref(), send)?;
    Ok(Json(json!({ "ok": true, "device": shown(&device) })))
}

pub(crate) async fn remove(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Reply {
    operator(&state, &headers)?;
    state.devices.remove(&id)?;
    Ok(Json(json!({ "ok": true })))
}

pub(crate) fn fields<T>(body: Body<T>) -> Result<T, ApiError> {
    match body {
        Ok(Json(body)) => Ok(body.into_inner()),
        Err(_) => Err(ApiError::bad_request("invalid_request")),
    }
}

/// Everything about a device but the hash of its secret and where its alerts go.
fn shown(device: &Device) -> Value {
    json!({
        "id": device.id,
        "name": device.name,
        "kind": device.kind,
        "send": device.send,
        "sign_in": device.sign_in,
        "created_at": device.created_at,
        "last_seen_at": device.last_seen_at,
        "ends_at": device.ends_at,
    })
}
