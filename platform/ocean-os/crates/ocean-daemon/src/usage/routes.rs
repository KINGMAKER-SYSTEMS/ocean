//! `GET /v1/usage` and `GET /v1/limits`.

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::Json;
use ocean_core::usage_answers::{LoginLimits, UsageBy};
use ocean_protocol::{limit_windows, now_ms};
use ocean_store::UsageReader;
use serde::Deserialize;
use serde_json::{json, Value};

use super::{programs, FILE_NAME};
use crate::AppState;

type Answer = (StatusCode, Json<Value>);

#[derive(Deserialize)]
pub(crate) struct Question {
    #[serde(default)]
    by: UsageBy,
    /// In Unix milliseconds. Without it, everything that is known.
    #[serde(default)]
    since: i64,
    /// Only the requests of this chat.
    session: Option<String>,
}

/// `GET /v1/usage?by=&since=&session=`: a
/// [`UsageReport`](ocean_core::usage_answers::UsageReport).
pub(crate) async fn usage(
    State(state): State<AppState>,
    Query(question): Query<Question>,
) -> Answer {
    let report = read(&state, move |usage| {
        let session = question.session.as_deref();
        usage.report(question.by, question.since, session, now_ms())
    });
    match report.await {
        Ok(usage) => (StatusCode::OK, Json(json!({ "ok": true, "usage": usage }))),
        Err(refusal) => refusal,
    }
}

/// `GET /v1/limits`: the [`LoginLimits`] of each login that has an open window or a
/// problem.
pub(crate) async fn limits(State(state): State<AppState>) -> Answer {
    let env = state.provider_logins.provider_env();
    let (logins, programs) = tokio::join!(
        read(&state, |usage| usage.limits()),
        programs::limits(&env.vars)
    );
    let logins = match logins {
        Ok(logins) => logins,
        Err(refusal) => return refusal,
    };
    let logins = logins.into_iter().map(|login| LoginLimits {
        provider: login.provider,
        login: login.login,
        windows: login.readings.iter().flat_map(limit_windows).collect(),
        problem: None,
    });
    let mut limits: Vec<LoginLimits> = logins.chain(programs).collect();
    let now = now_ms();
    for login in &mut limits {
        // After its reset a window says nothing about the one that follows it.
        let open = |reset: Option<i64>| reset.is_none_or(|reset| reset > now);
        login.windows.retain(|window| open(window.resets_at_ms));
        login.windows.sort_by_key(|it| it.resets_at_ms);
    }
    limits.retain(|login| !login.windows.is_empty() || login.problem.is_some());
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "limits": limits })),
    )
}

/// Ask `usage.db` on a thread that may wait for the disk.
async fn read<T: Send + 'static>(
    state: &AppState,
    question: impl FnOnce(&UsageReader) -> anyhow::Result<T> + Send + 'static,
) -> Result<T, Answer> {
    let path = state.runtime.config_dir().join(FILE_NAME);
    let work = move || question(&UsageReader::open(&path)?);
    let result = tokio::task::spawn_blocking(work).await;
    result
        .unwrap_or_else(|error| Err(error.into()))
        .map_err(|error| {
            // The cause can hold paths of this computer.
            tracing::warn!(%error, "usage.db cannot be read");
            let error = "usage.db cannot be read; the daemon's log says why";
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "ok": false, "error": error })),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::tests::row;
    use axum::body::Body;
    use axum::http::Request;
    use http_body_util::BodyExt as _;
    use ocean_core::usage::{LimitReading, ModelRequest};
    use ocean_store::UsageDatabase;
    use std::path::Path;
    use std::sync::Arc;
    use tempfile::TempDir;
    use tower::ServiceExt as _;

    const HOUR_MS: i64 = 3_600_000;

    /// A daemon with `rows` in its `usage.db` and with the programs in `folder`.
    fn daemon(folder: &TempDir, rows: &[ModelRequest]) -> axum::Router {
        let path = folder.path().join(FILE_NAME);
        let mut database = UsageDatabase::open(&path).unwrap();
        database.save(rows, now_ms()).unwrap();
        router(folder.path(), crate::tests::fake_convene_state(folder))
    }

    fn router(programs: &Path, state: AppState) -> axum::Router {
        let logins = crate::provider_auth::ProviderLogins::with_programs_in(programs);
        crate::app_router(Default::default(), Default::default(), true).with_state(AppState {
            provider_logins: Arc::new(logins),
            ..state
        })
    }

    async fn get(app: &axum::Router, path: &str) -> (StatusCode, Value) {
        let request = Request::get(path).header("host", "127.0.0.1");
        let request = request.body(Body::empty()).unwrap();
        let answer = app.clone().oneshot(request).await.unwrap();
        let status = answer.status();
        let body = answer.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&body).unwrap_or_default())
    }

    /// A request of the chat `session` that costs `nano_usd`.
    fn spent(session: &str, nano_usd: Option<i64>) -> ModelRequest {
        let mut row = row();
        row.asker.session = Some(session.into());
        row.cost = nano_usd.map(|nano_usd| ocean_core::usage::Cost {
            nano_usd,
            price_read_on: "2026-12-25".into(),
        });
        row
    }

    #[tokio::test]
    async fn usage_is_the_sum_of_the_rows() {
        let folder = tempfile::tempdir().unwrap();
        let mut old = spent("a", Some(1_000));
        old.at_ms -= HOUR_MS;
        let rows = [
            spent("a", Some(5)),
            spent("a", None),
            spent("b", Some(2)),
            old,
        ];
        let app = daemon(&folder, &rows);
        let since = now_ms() - HOUR_MS / 2;

        let (status, answer) = get(&app, &format!("/v1/usage?by=session&since={since}")).await;
        assert_eq!((status, &answer["ok"]), (StatusCode::OK, &json!(true)));
        let tokens = |fresh| json!({ "fresh": fresh, "cached": 0, "written": 0, "output": 0, "reasoning": 0 });
        assert_eq!(
            answer["usage"],
            json!({
                "by": "session", "since_ms": since, "left_out": 0,
                "total": {
                    "requests": 3, "failed": 0, "tokens": tokens(3_000), "unknown_tokens": 0,
                    "nano_usd": 7, "unknown_cost": 1, "total_ms": 3,
                },
                "groups": [
                    {
                        "session": "a", "requests": 2, "failed": 0, "tokens": tokens(2_000),
                        "unknown_tokens": 0, "nano_usd": 5, "unknown_cost": 1, "total_ms": 2,
                    },
                    {
                        "session": "b", "requests": 1, "failed": 0, "tokens": tokens(1_000),
                        "unknown_tokens": 0, "nano_usd": 2, "unknown_cost": 0, "total_ms": 1,
                    },
                ],
            })
        );

        // By model and since ever, when nothing else is asked for.
        let (_, answer) = get(&app, "/v1/usage").await;
        let group = &answer["usage"]["groups"][0];
        assert_eq!(group["model"], "claude-opus-5-6");
        assert_eq!(group["nano_usd"], 1_007);
        let (_, answer) = get(&app, "/v1/usage?by=login&session=b").await;
        let group = &answer["usage"]["groups"][0];
        assert_eq!(
            [&group["provider"], &group["login"], &group["pays"]],
            ["anthropic", "main", "key"]
        );
        assert_eq!(answer["usage"]["total"]["nano_usd"], 2);
        let (status, _) = get(&app, "/v1/usage?by=prompt").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn a_file_that_cannot_be_read_is_said_without_its_place() {
        let folder = tempfile::tempdir().unwrap();
        std::fs::create_dir(folder.path().join(FILE_NAME)).unwrap();
        let app = router(folder.path(), crate::tests::fake_convene_state(&folder));
        for path in ["/v1/usage", "/v1/limits"] {
            let (status, answer) = get(&app, path).await;
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{path}");
            let error = "usage.db cannot be read; the daemon's log says why";
            assert_eq!(answer, json!({ "ok": false, "error": error }));
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn limits_are_the_open_windows_of_headers_and_programs() {
        use crate::usage::programs::tests::{prints, stand_in, starts, AGY};
        let folder = tempfile::tempdir().unwrap();
        stand_in(folder.path(), "agy", &prints(AGY));
        let now = now_ms();
        let hours = |hours: i64| (now + hours * HOUR_MS) as f64 / 1_000.0;
        let headers = [
            ("unified-7d-utilization", 0.75),
            ("unified-7d-reset", hours(30)),
            ("unified-5h-utilization", 0.5),
            ("unified-5h-reset", hours(1)),
            // It has started anew since.
            ("unified-1h-utilization", 0.25),
            ("unified-1h-reset", hours(-1)),
            ("unified-new-thing", 7.0),
        ];
        let numbers = headers.map(|(name, value)| (format!("anthropic-ratelimit-{name}"), value));
        let mut request = spent("a", None);
        request.limits = Some(LimitReading {
            at_ms: now,
            numbers: numbers.to_vec(),
        });
        let mut closed = spent("a", None);
        closed.login.label = Some("idle".into());
        closed.limits = Some(LimitReading {
            at_ms: now,
            numbers: numbers[4..].into(),
        });
        let app = daemon(&folder, &[request, closed]);

        let (status, answer) = get(&app, "/v1/limits").await;
        assert_eq!((status, &answer["ok"]), (StatusCode::OK, &json!(true)));
        let limits: Vec<LoginLimits> = serde_json::from_value(answer["limits"].clone()).unwrap();
        let [claude, agy] = &limits[..] else {
            panic!("{answer}");
        };
        assert_eq!(claude.provider, "anthropic");
        assert_eq!(claude.login.as_deref(), Some("main"));
        let windows = claude.windows.iter().map(|it| {
            assert_eq!(it.read_at_ms, now);
            let resets_in = it.resets_at_ms.unwrap() - now;
            (
                it.name.as_str(),
                it.used_percent,
                resets_in / 60_000,
                it.seconds,
            )
        });
        let expected = [
            ("5h", 50.0, 60, Some(18_000)),
            ("7d", 75.0, 1_800, Some(604_800)),
        ];
        assert_eq!(windows.collect::<Vec<_>>(), expected);
        assert_eq!(
            (agy.provider.as_str(), agy.windows.len()),
            ("antigravity", 2)
        );

        assert_eq!(get(&app, "/v1/limits").await.1["limits"], answer["limits"]);
        assert_eq!(starts(folder.path(), "agy"), "usage --json\n");
    }
}
