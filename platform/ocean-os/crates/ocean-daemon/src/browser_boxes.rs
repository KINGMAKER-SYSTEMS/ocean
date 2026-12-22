//! Operator watch and take-over of the agents' leased browser computers.
//!
//! With the remote browser backend every session that uses a browser tool
//! leases its own computer from the browser pool. These routes let a surface
//! show all of them and let the operator take one over.
//!
//! | Route | Answers |
//! |---|---|
//! | `GET /v1/browser/boxes` | `{"boxes":[{"id","kind","session_id","vnc_view_url","expires_at","operator_control","operator_control_expires_at"}]}` — one entry per live lease, empty for the local backend |
//! | `POST /v1/browser/boxes/{id}/takeover` | `{"id","kind","session_id","operator_control":true,"expires_at","vnc_url"}` |
//! | `DELETE /v1/browser/boxes/{id}/takeover` | `{"id","kind","session_id","operator_control":false}` |
//!
//! A session can hold two boxes: its desktop computer and, once a `phone_*`
//! tool has run, a phone. `kind` is `"desktop"` or `"phone"`. A box's `id` is
//! what the takeover routes take: the session id for the desktop (as before
//! phones existed) and `phone:<session_id>` for the phone. A pool session id
//! never contains `:`, so the two cannot collide. Each box has its own
//! takeover, with the same rules (refresh form, `409 takeover_lapsed`, expiry):
//! taking the phone leaves the agent free to use the desktop. Under a
//! takeover the `desktop_*` or `phone_*` tools that change that box refuse
//! (`desktop_operator_control:` / `phone_operator_control:`); tools that only
//! look still answer.
//!
//! A takeover is a short lease of its own. A plain `POST` starts it (or
//! restarts the clock of one already running): it ends `takeover_ttl_secs`
//! (default 120) after the last `POST`. A client keeps it alive with the
//! refresh form, `POST` with body `{"refresh": true}`, which only extends a
//! takeover that is still running and answers `409 takeover_lapsed` when it
//! has run out or was handed back. So a heartbeat that arrives late (a laptop
//! waking from sleep) can never pause an agent that has already resumed, and
//! an operator whose tab crashed never leaves the agent paused forever.
//!
//! What a takeover guarantees: a `browser_*` tool call that starts while it
//! runs, and one that was still waiting to get the browser, fails with
//! `browser_operator_control:` without acting. An action already running
//! inside the browser when the takeover begins (a page load in flight)
//! finishes; nothing interrupts it. The pool lease keeps being renewed and
//! the browser is not closed for idleness, so the computer does not expire
//! under the operator.
//!
//! A lapsed takeover is dropped lazily, the next time the session calls a
//! browser tool or the boxes are listed. No timer exists for it.
//!
//! Auth: the listing is readable like the session listing (`GET
//! /v1/sessions`), so it carries only the watch link (`vnc_view_url`). The
//! control link (`vnc_url`) is returned by the operator-gated `POST` alone.
//! Both takeover calls are operator mutations and use the same fail-closed
//! principal as room authority mutations ([`crate::room_operator`]): the
//! `X-Ocean-Operator` header, no Cookie, and an allowlisted Origin when one is
//! sent. An unknown session is `404 browser_box_not_found`.

use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use ocean_runtime::tools::browser::{BoxKind, BrowserProvider, TakeoverRefused};
use serde_json::{json, Value};

use crate::room_agent_authority::ApiError;
use crate::room_operator::OperatorIdentity;
use crate::AppState;

type RouteResult = Result<(StatusCode, Json<Value>), (StatusCode, Json<Value>)>;

fn authorize(operator: &OperatorIdentity, headers: &HeaderMap) -> Result<(), ApiError> {
    operator
        .authorize(headers)
        .map(|_| ())
        .map_err(ApiError::from)
}

fn not_found() -> (StatusCode, Json<Value>) {
    ApiError::not_found("browser_box_not_found").response()
}

const PHONE_ID_PREFIX: &str = "phone:";

/// The id the takeover routes take for a session's box of `kind`.
fn box_id(kind: BoxKind, session_id: &str) -> String {
    match kind {
        BoxKind::Desktop => session_id.to_string(),
        BoxKind::Phone => format!("{PHONE_ID_PREFIX}{session_id}"),
    }
}

/// Which box a takeover path names.
fn parse_box_id(id: &str) -> (BoxKind, &str) {
    match id.strip_prefix(PHONE_ID_PREFIX) {
        Some(session_id) => (BoxKind::Phone, session_id),
        None => (BoxKind::Desktop, id),
    }
}

pub(crate) fn list_inner(browser: Option<&BrowserProvider>) -> Json<Value> {
    // Built field by field: the control link (`vnc_url`) must never appear in
    // this unauthenticated listing, whatever a box gains later.
    let boxes: Vec<Value> = browser
        .map(BrowserProvider::boxes)
        .unwrap_or_default()
        .into_iter()
        .map(|leased| {
            json!({
                "id": box_id(leased.kind, &leased.session_id),
                "kind": leased.kind,
                "session_id": leased.session_id,
                "vnc_view_url": leased.vnc_view_url,
                "expires_at": leased.expires_at,
                "operator_control": leased.operator_control,
                "operator_control_expires_at": leased.operator_control_expires_at,
            })
        })
        .collect();
    Json(json!({ "boxes": boxes }))
}

pub(crate) fn takeover_inner(
    operator: &OperatorIdentity,
    browser: Option<&BrowserProvider>,
    headers: &HeaderMap,
    id: &str,
    body: &[u8],
) -> RouteResult {
    authorize(operator, headers).map_err(ApiError::response)?;
    let refresh_only = refresh_only(body).map_err(ApiError::response)?;
    let (kind, session_id) = parse_box_id(id);
    let takeover = browser
        .ok_or(TakeoverRefused::NoLease)
        .and_then(|browser| match kind {
            // The desktop box shares the browser tools' takeover.
            BoxKind::Desktop => browser.take_over(session_id, refresh_only),
            BoxKind::Phone => browser
                .remote_pool()
                .ok_or(TakeoverRefused::NoLease)?
                .take_over_box(kind, session_id, refresh_only),
        })
        .map_err(|refused| match refused {
            TakeoverRefused::NoLease => not_found(),
            TakeoverRefused::Lapsed => ApiError::conflict("takeover_lapsed").response(),
        })?;
    Ok((
        StatusCode::OK,
        Json(json!({
            "id": id,
            "kind": kind,
            "session_id": session_id,
            "operator_control": true,
            "expires_at": takeover.expires_at,
            "vnc_url": takeover.vnc_url,
        })),
    ))
}

/// Reads the optional takeover body. Empty means a plain takeover; otherwise
/// it must be a JSON object whose only key is a boolean `refresh`.
fn refresh_only(body: &[u8]) -> Result<bool, ApiError> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct TakeoverBody {
        #[serde(default)]
        refresh: bool,
    }
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(false);
    }
    // serde would also accept a JSON array for a struct; only an object is valid here.
    serde_json::from_slice::<Value>(body)
        .ok()
        .filter(Value::is_object)
        .and_then(|value| serde_json::from_value::<TakeoverBody>(value).ok())
        .map(|body| body.refresh)
        .ok_or_else(|| ApiError::bad_request("invalid_takeover_body"))
}

pub(crate) fn release_inner(
    operator: &OperatorIdentity,
    browser: Option<&BrowserProvider>,
    headers: &HeaderMap,
    id: &str,
) -> RouteResult {
    authorize(operator, headers).map_err(ApiError::response)?;
    let (kind, session_id) = parse_box_id(id);
    let released = browser.is_some_and(|browser| match kind {
        BoxKind::Desktop => browser.release_takeover(session_id),
        BoxKind::Phone => browser
            .remote_pool()
            .is_some_and(|remote| remote.release_takeover_box(kind, session_id)),
    });
    if !released {
        return Err(not_found());
    }
    Ok((
        StatusCode::OK,
        Json(json!({
            "id": id,
            "kind": kind,
            "session_id": session_id,
            "operator_control": false,
        })),
    ))
}

fn flatten(result: RouteResult) -> (StatusCode, Json<Value>) {
    result.unwrap_or_else(|error| error)
}

/// `GET /v1/browser/boxes`.
pub(crate) async fn list(State(state): State<AppState>) -> Json<Value> {
    list_inner(state.runtime.browser().as_deref())
}

/// `POST /v1/browser/boxes/{session_id}/takeover`.
pub(crate) async fn takeover(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> (StatusCode, Json<Value>) {
    flatten(takeover_inner(
        &state.room_operator,
        state.runtime.browser().as_deref(),
        &headers,
        &session_id,
        &body,
    ))
}

/// `DELETE /v1/browser/boxes/{session_id}/takeover`.
pub(crate) async fn release(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    headers: HeaderMap,
) -> (StatusCode, Json<Value>) {
    flatten(release_inner(
        &state.room_operator,
        state.runtime.browser().as_deref(),
        &headers,
        &session_id,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;
    use ocean_runtime::tools::browser::{BrowserProviderConfig, RemoteBrowserConfig};
    use std::sync::Arc;
    use std::time::Duration;

    const KEY: &str = "test-operator-key";

    fn operator() -> OperatorIdentity {
        OperatorIdentity::for_test(Some(KEY), vec!["http://127.0.0.1:8790".into()])
    }

    fn authed() -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            crate::room_operator::OPERATOR_HEADER,
            HeaderValue::from_static(KEY),
        );
        headers
    }

    fn body(result: RouteResult) -> (StatusCode, Value) {
        let (status, Json(value)) = flatten(result);
        (status, value)
    }

    /// A stand-in browser pool that leases to anyone. No browser is involved.
    async fn mock_pool() -> String {
        let lease = || {
            (
                StatusCode::CREATED,
                Json(json!({
                    "cdp_ws_url": "ws://127.0.0.1:1/b/s/cap/cdp/devtools/browser/x",
                    "vnc_url": "http://pool.test/vnc/1",
                    "vnc_view_url": "http://pool.test/view/1",
                    "expires_at": "2099-01-01T00:00:00Z",
                })),
            )
        };
        let app = axum::Router::new()
            .route(
                "/sessions",
                axum::routing::post(move |Json(body): Json<Value>| async move {
                    if body["kind"] == "phone" {
                        (
                            StatusCode::CREATED,
                            Json(json!({
                                "kind": "phone",
                                "vnc_url": "http://pool.test/phone-vnc/1",
                                "vnc_view_url": "http://pool.test/phone-view/1",
                                "expires_at": "2099-01-01T00:00:00Z",
                            })),
                        )
                    } else {
                        lease()
                    }
                }),
            )
            .route(
                "/sessions/{id}/phone",
                axum::routing::post(|| async { Json(json!({ "result": null })) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        url
    }

    /// A provider on the remote backend holding one lease, for `session-1`.
    async fn provider_with_box(takeover_ttl: Duration) -> BrowserProvider {
        let provider = BrowserProvider::with_config(BrowserProviderConfig {
            remote: Some(RemoteBrowserConfig {
                pool_url: mock_pool().await,
                token: Arc::new(|| Some("test-pool-token".to_string())),
                fallback_local: false,
                seed_profile: None,
                takeover_ttl,
            }),
            ..BrowserProviderConfig::default()
        });
        provider
            .remote_pool()
            .expect("remote backend")
            .lease("session-1")
            .await
            .expect("mock pool leases");
        provider
    }

    #[tokio::test]
    async fn local_backend_lists_no_boxes_and_has_nothing_to_take_over() {
        let local = BrowserProvider::with_config(BrowserProviderConfig::default());
        for browser in [None, Some(&local)] {
            assert_eq!(list_inner(browser).0, json!({ "boxes": [] }));
            let (status, value) = body(takeover_inner(&operator(), browser, &authed(), "s", b""));
            assert_eq!(status, StatusCode::NOT_FOUND);
            assert_eq!(value["error"], "browser_box_not_found");
            let (status, _) = body(release_inner(&operator(), browser, &authed(), "s"));
            assert_eq!(status, StatusCode::NOT_FOUND);
        }
    }

    #[tokio::test]
    async fn takeover_and_hand_back_show_in_the_listing() {
        let provider = provider_with_box(Duration::from_secs(120)).await;
        let browser = Some(&provider);
        assert_eq!(
            list_inner(browser).0,
            json!({ "boxes": [{
                "id": "session-1",
                "kind": "desktop",
                "session_id": "session-1",
                "vnc_view_url": "http://pool.test/view/1",
                "expires_at": "2099-01-01T00:00:00Z",
                "operator_control": false,
                "operator_control_expires_at": null,
            }] })
        );

        let (status, first) = body(takeover_inner(
            &operator(),
            browser,
            &authed(),
            "session-1",
            b"",
        ));
        assert_eq!(status, StatusCode::OK);
        assert_eq!(first["session_id"], "session-1");
        assert_eq!(first["operator_control"], true);
        assert_eq!(first["vnc_url"], "http://pool.test/vnc/1");
        let expires_at = first["expires_at"]
            .as_str()
            .expect("expires_at")
            .to_string();
        assert!(chrono::DateTime::parse_from_rfc3339(&expires_at).is_ok());
        assert!(expires_at.ends_with('Z'), "{expires_at}");

        // Calling again is the heartbeat: still 200, never an error.
        let (status, again) = body(takeover_inner(
            &operator(),
            browser,
            &authed(),
            "session-1",
            b"",
        ));
        assert_eq!(status, StatusCode::OK);
        assert!(again["expires_at"].as_str().unwrap() >= expires_at.as_str());
        assert_eq!(again["vnc_url"], "http://pool.test/vnc/1", "heartbeat too");

        let listed = list_inner(browser).0;
        assert!(
            !listed.to_string().contains("vnc_url") && !listed.to_string().contains("/vnc/"),
            "the control link never appears in the listing: {listed}"
        );
        assert_eq!(listed["boxes"][0]["operator_control"], true);
        assert_eq!(
            listed["boxes"][0]["operator_control_expires_at"],
            again["expires_at"]
        );

        let (status, released) = body(release_inner(&operator(), browser, &authed(), "session-1"));
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            released,
            json!({
                "id": "session-1",
                "kind": "desktop",
                "session_id": "session-1",
                "operator_control": false,
            })
        );
        let listed = list_inner(browser).0;
        assert_eq!(listed["boxes"][0]["operator_control"], false);
        assert_eq!(
            listed["boxes"][0]["operator_control_expires_at"],
            Value::Null
        );

        // The refresh form extends a running takeover...
        let refresh = br#"{"refresh": true}"#;
        body(takeover_inner(
            &operator(),
            browser,
            &authed(),
            "session-1",
            b"",
        ));
        let (status, refreshed) = body(takeover_inner(
            &operator(),
            browser,
            &authed(),
            "session-1",
            refresh,
        ));
        assert_eq!(status, StatusCode::OK);
        assert_eq!(refreshed["operator_control"], true);
        assert_eq!(refreshed["vnc_url"], "http://pool.test/vnc/1");
        // ...and never starts one after a hand back.
        body(release_inner(&operator(), browser, &authed(), "session-1"));
        let (status, lapsed) = body(takeover_inner(
            &operator(),
            browser,
            &authed(),
            "session-1",
            refresh,
        ));
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(lapsed, json!({ "ok": false, "error": "takeover_lapsed" }));
        assert_eq!(list_inner(browser).0["boxes"][0]["operator_control"], false);
        let (status, _) = body(takeover_inner(
            &operator(),
            browser,
            &authed(),
            "other",
            refresh,
        ));
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "unknown session wins over lapsed"
        );

        for bad in [
            &b"[]"[..],
            br#"{"refresh":"yes"}"#,
            br#"{"force":true}"#,
            b"nope",
        ] {
            let (status, value) = body(takeover_inner(
                &operator(),
                browser,
                &authed(),
                "session-1",
                bad,
            ));
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(value["error"], "invalid_takeover_body");
        }
        let (status, _) = body(takeover_inner(
            &operator(),
            browser,
            &authed(),
            "session-1",
            br#"{"refresh": false}"#,
        ));
        assert_eq!(status, StatusCode::OK, "refresh:false is a plain takeover");
        body(release_inner(&operator(), browser, &authed(), "session-1"));

        let (status, value) = body(takeover_inner(
            &operator(),
            browser,
            &authed(),
            "other",
            b"",
        ));
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(value["error"], "browser_box_not_found");
    }

    #[tokio::test]
    async fn a_sessions_phone_is_listed_and_taken_over_on_its_own() {
        let provider = provider_with_box(Duration::from_millis(150)).await;
        let browser = Some(&provider);
        let remote = provider.remote_pool().unwrap();
        let phone = "phone:session-1";
        let take = |body: &[u8]| takeover_inner(&operator(), browser, &authed(), phone, body);
        let refresh: &[u8] = br#"{"refresh":true}"#;
        // No phone yet: its id is unknown, and the desktop id is unaffected.
        assert_eq!(body(take(b"")).0, StatusCode::NOT_FOUND);

        // The agent's first phone tool leases the phone.
        let home = json!({"key": "home"});
        remote
            .device_action(BoxKind::Phone, "session-1", "key", &home, true)
            .await
            .expect("mock pool leases a phone");
        let listed = list_inner(browser).0;
        let boxes = listed["boxes"].as_array().unwrap();
        assert_eq!(boxes.len(), 2, "{listed}");
        assert_eq!(
            (&boxes[0]["id"], &boxes[0]["kind"]),
            (&json!("session-1"), &json!("desktop"))
        );
        assert_eq!(
            boxes[1],
            json!({
                "id": "phone:session-1",
                "kind": "phone",
                "session_id": "session-1",
                "vnc_view_url": "http://pool.test/phone-view/1",
                "expires_at": "2099-01-01T00:00:00Z",
                "operator_control": false,
                "operator_control_expires_at": null,
            })
        );
        assert!(!listed.to_string().contains("phone-vnc"), "{listed}");

        // A heartbeat never starts a takeover.
        let (status, value) = body(take(refresh));
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(value["error"], "takeover_lapsed");
        assert!(!value.to_string().contains("pool.test"), "{value}");

        let (status, taken) = body(take(b""));
        assert_eq!(status, StatusCode::OK);
        assert_eq!(taken["id"], "phone:session-1");
        assert_eq!(taken["kind"], "phone");
        assert_eq!(taken["session_id"], "session-1");
        assert_eq!(taken["vnc_url"], "http://pool.test/phone-vnc/1");
        let (status, kept) = body(take(refresh));
        assert_eq!(status, StatusCode::OK, "a heartbeat keeps a running one");
        assert_eq!(kept["vnc_url"], "http://pool.test/phone-vnc/1");
        let listed = list_inner(browser).0;
        assert_eq!(listed["boxes"][0]["operator_control"], false, "desktop");
        assert_eq!(listed["boxes"][1]["operator_control"], true, "phone");
        assert_eq!(
            listed["boxes"][1]["operator_control_expires_at"],
            kept["expires_at"]
        );
        assert!(!listed.to_string().contains("phone-vnc"), "{listed}");
        // The agent's phone tools refuse; nothing reaches the phone.
        let refused = remote
            .device_action(BoxKind::Phone, "session-1", "key", &home, true)
            .await
            .unwrap_err();
        assert!(refused.starts_with("phone_operator_control:"), "{refused}");

        // Without authority the phone is not handed out either.
        let (status, value) = body(takeover_inner(
            &operator(),
            browser,
            &HeaderMap::new(),
            phone,
            b"",
        ));
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(!value.to_string().contains("pool.test"), "{value}");

        // Not refreshed, the takeover ends by itself; a late heartbeat is
        // refused and the agent keeps its phone.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let (status, value) = body(take(refresh));
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(value["error"], "takeover_lapsed");
        assert_eq!(list_inner(browser).0["boxes"][1]["operator_control"], false);
        remote
            .device_action(BoxKind::Phone, "session-1", "key", &home, true)
            .await
            .expect("the agent has its phone back");

        assert_eq!(body(take(b"")).0, StatusCode::OK);
        let (status, released) = body(release_inner(&operator(), browser, &authed(), phone));
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            released,
            json!({
                "id": "phone:session-1",
                "kind": "phone",
                "session_id": "session-1",
                "operator_control": false,
            })
        );
        assert_eq!(list_inner(browser).0["boxes"][1]["operator_control"], false);
        let (status, _) = body(release_inner(
            &operator(),
            browser,
            &authed(),
            "phone:other",
        ));
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn takeover_that_is_not_refreshed_ends_by_itself() {
        let provider = provider_with_box(Duration::from_millis(40)).await;
        let browser = Some(&provider);
        let (status, _) = body(takeover_inner(
            &operator(),
            browser,
            &authed(),
            "session-1",
            b"",
        ));
        assert_eq!(status, StatusCode::OK);
        assert_eq!(list_inner(browser).0["boxes"][0]["operator_control"], true);

        tokio::time::sleep(Duration::from_millis(80)).await;
        let listed = list_inner(browser).0;
        assert_eq!(listed["boxes"][0]["operator_control"], false);
        assert_eq!(
            listed["boxes"][0]["operator_control_expires_at"],
            Value::Null
        );
        assert_eq!(listed["boxes"][0]["session_id"], "session-1", "lease kept");

        // The late heartbeat: refused, and the agent stays unpaused.
        let (status, value) = body(takeover_inner(
            &operator(),
            browser,
            &authed(),
            "session-1",
            br#"{"refresh":true}"#,
        ));
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(value["error"], "takeover_lapsed");
        assert_eq!(list_inner(browser).0["boxes"][0]["operator_control"], false);
    }

    #[tokio::test]
    async fn takeover_calls_fail_closed_without_operator_authority() {
        let provider = provider_with_box(Duration::from_secs(120)).await;
        let browser = Some(&provider);
        let operator = operator();

        let (status, value) = body(takeover_inner(
            &operator,
            browser,
            &HeaderMap::new(),
            "session-1",
            b"",
        ));
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(value["error"], "operator_credential_missing");

        let mut wrong = HeaderMap::new();
        wrong.insert(
            crate::room_operator::OPERATOR_HEADER,
            HeaderValue::from_static("nope"),
        );
        let (status, _) = body(release_inner(&operator, browser, &wrong, "session-1"));
        assert_eq!(status, StatusCode::FORBIDDEN);

        // A browser's ambient cookie is refused on shape, even with the key.
        let mut cookie = authed();
        cookie.insert(axum::http::header::COOKIE, HeaderValue::from_static("a=b"));
        let (status, value) = body(takeover_inner(
            &operator,
            browser,
            &cookie,
            "session-1",
            b"",
        ));
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(value["error"], "ambient_credential_rejected");

        let unconfigured = OperatorIdentity::for_test(None, Vec::new());
        let (status, _) = body(takeover_inner(
            &unconfigured,
            browser,
            &authed(),
            "session-1",
            b"",
        ));
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);

        // A refused call never hands out the control link.
        assert!(!value.to_string().contains("pool.test"), "{value}");

        // None of the refused calls took the browser.
        assert_eq!(list_inner(browser).0["boxes"][0]["operator_control"], false);
    }
}
