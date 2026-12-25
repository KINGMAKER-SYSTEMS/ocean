//! The pause after repeated failed sign-ins, and one session per login,
//! against the PRODUCTION router with a clock the test controls.
//!
//! Wrong passwords go in over HTTP Basic where the count is what matters: it
//! shares the login form's limit and has no fixed delay.

use super::super::sign_in::state_path;
use super::*;
use axum::response::Response;
use std::sync::atomic::{AtomicU64, Ordering};

/// What a login handed out before each one had its own session.
const LOGIN_TOKEN: &str = "derived-login-token";
const DAY: u64 = 60 * 60 * 24;

/// A proxy whose sign-in state lives in `dir`, so it can be restarted.
struct Proxy {
    app: Router,
    now: Arc<AtomicU64>,
    dir: Arc<tempfile::TempDir>,
}

impl Proxy {
    fn start() -> Self {
        let now = Arc::new(AtomicU64::new(1_800_000_000));
        let dir = Arc::new(tempfile::tempdir().unwrap());
        let app = app(&dir, &now, LOGIN_TOKEN);
        Self { app, now, dir }
    }

    fn restart(&mut self, login_token: &str) {
        // The old process is gone before the new one starts.
        self.app = Router::new();
        self.app = app(&self.dir, &self.now, login_token);
    }

    /// Another proxy started with the same session secret while this one runs.
    fn second(&self, login_token: &str) -> Self {
        Self {
            app: app(&self.dir, &self.now, login_token),
            now: self.now.clone(),
            dir: self.dir.clone(),
        }
    }

    fn state_file(&self) -> PathBuf {
        state_path(&self.dir.path().join("session-secret"))
    }

    fn advance(&self, seconds: u64) {
        self.now.fetch_add(seconds, Ordering::SeqCst);
    }

    async fn send(&self, request: Request<Body>) -> Response {
        self.app.clone().oneshot(request).await.unwrap()
    }

    /// Submit the login form, with a `Cookie` header when one is given.
    async fn login(&self, password: &str, cookie: &str) -> Response {
        self.send(
            Request::builder()
                .method("POST")
                .uri("/login")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header(header::COOKIE, cookie)
                .body(Body::from(format!("username=ocean&password={password}")))
                .unwrap(),
        )
        .await
    }

    async fn logout(&self, cookie: &str) {
        let request = Request::builder()
            .method("POST")
            .uri("/logout")
            .header(header::COOKIE, cookie)
            .body(Body::empty())
            .unwrap();
        assert_eq!(self.send(request).await.status(), StatusCode::SEE_OTHER);
    }

    async fn api(&self, headers: &[(header::HeaderName, &str)]) -> Response {
        let mut request = Request::builder().uri("/api/config");
        for (name, value) in headers {
            request = request.header(name, *value);
        }
        self.send(request.body(Body::empty()).unwrap()).await
    }

    async fn with_cookie(&self, cookie: &str) -> StatusCode {
        self.api(&[(header::COOKIE, cookie)]).await.status()
    }

    async fn with_password(&self, password: &str) -> Response {
        self.api(&[(header::AUTHORIZATION, &basic(password))]).await
    }

    async fn fail(&self, times: usize) {
        for _ in 0..times {
            let status = self.with_password("wrong").await.status();
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }
    }
}

fn app(dir: &tempfile::TempDir, now: &Arc<AtomicU64>, login_token: &str) -> Router {
    let now = now.clone();
    let mut state = auth_test_state();
    Arc::get_mut(&mut state).unwrap().sign_in = SignIn::open(
        state_path(&dir.path().join("session-secret")),
        login_token,
        Box::new(move || now.load(Ordering::SeqCst)),
    );
    build_app(state, dir.path())
}

fn basic(password: &str) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(format!("ocean:{password}"));
    format!("Basic {encoded}")
}

fn retry_after(response: &Response) -> u64 {
    assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
    let value = response.headers()[header::RETRY_AFTER].to_str().unwrap();
    value.parse().unwrap()
}

/// `name=value` of a cookie the response sets.
fn cookie(response: &Response, name: &str) -> String {
    response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|value| value.to_str().unwrap())
        .find(|value| value.starts_with(&format!("{name}=")))
        .and_then(|value| value.split(';').next())
        .expect("cookie set")
        .to_owned()
}

// ── the pause ──────────────────────────────────────────────────────────────

#[tokio::test]
async fn parallel_wrong_passwords_are_checked_five_times_then_paused() {
    let proxy = Arc::new(Proxy::start());
    let attempts: Vec<_> = (0..20)
        .map(|_| {
            let proxy = proxy.clone();
            tokio::spawn(async move { proxy.login("wrong", "").await.status() })
        })
        .collect();
    let mut statuses = Vec::new();
    for attempt in attempts {
        statuses.push(attempt.await.unwrap());
    }
    let count = |want| statuses.iter().filter(|status| **status == want).count();
    assert_eq!(count(StatusCode::UNAUTHORIZED), 5);
    assert_eq!(count(StatusCode::TOO_MANY_REQUESTS), 15);
}

#[tokio::test]
async fn each_failure_after_the_fifth_doubles_the_pause_up_to_fifteen_minutes() {
    let proxy = Proxy::start();
    proxy.fail(4).await;
    for pause in [30, 60, 120, 240, 480, 900, 900, 900] {
        proxy.fail(1).await;
        assert_eq!(retry_after(&proxy.with_password("wrong").await), pause);
        proxy.advance(pause);
    }
}

#[tokio::test]
async fn attempts_during_a_pause_do_not_extend_it() {
    let proxy = Proxy::start();
    proxy.fail(5).await;
    for left in (1..=30).rev() {
        assert_eq!(retry_after(&proxy.with_password("wrong").await), left);
        proxy.advance(1);
    }
    assert_eq!(
        proxy.login("surface", "").await.status(),
        StatusCode::SEE_OTHER
    );
}

#[tokio::test]
async fn a_correct_password_waits_for_the_pause_to_end() {
    let proxy = Proxy::start();
    proxy.fail(5).await;
    let refused = proxy.login("surface", "").await;
    assert_eq!(retry_after(&refused), 30);
    assert!(refused.headers().get(header::SET_COOKIE).is_none());
    let page = to_bytes(refused.into_body(), usize::MAX).await.unwrap();
    let page = String::from_utf8_lossy(&page);
    assert!(page.contains("Sign-in is paused; try again in a minute."));
    assert_eq!(retry_after(&proxy.with_password("surface").await), 30);

    proxy.advance(30);
    let accepted = proxy.login("surface", "").await;
    assert_eq!(accepted.status(), StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn signing_in_clears_the_count() {
    let proxy = Proxy::start();
    proxy.fail(4).await;
    proxy.login("surface", "").await;
    proxy.fail(4).await;
    assert_eq!(
        proxy.with_password("surface").await.status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_script_sending_the_password_works_but_does_not_clear_the_count() {
    let proxy = Proxy::start();
    proxy.fail(4).await;
    assert_eq!(
        proxy.with_password("surface").await.status(),
        StatusCode::OK
    );
    proxy.fail(1).await;
    assert_eq!(retry_after(&proxy.with_password("wrong").await), 30);
}

#[tokio::test]
async fn a_day_without_a_failure_starts_a_new_count() {
    let proxy = Proxy::start();
    proxy.fail(4).await;
    proxy.advance(DAY - 1);
    proxy.fail(1).await;
    assert_eq!(retry_after(&proxy.with_password("wrong").await), 30);
    // Unrelated mistakes, however many, never add up to a pause.
    for _ in 0..10 {
        proxy.advance(DAY);
        proxy.fail(1).await;
        assert_eq!(
            proxy.with_password("surface").await.status(),
            StatusCode::OK
        );
    }
}

#[tokio::test]
async fn a_pause_ends_within_its_length_when_the_clock_is_set_back() {
    let proxy = Proxy::start();
    proxy.fail(5).await;
    proxy.now.fetch_sub(365 * DAY, Ordering::SeqCst);
    assert_eq!(retry_after(&proxy.with_password("surface").await), 30);
    proxy.advance(30);
    assert_eq!(
        proxy.with_password("surface").await.status(),
        StatusCode::OK
    );
}

/// The state is used directly here because the subscriber is per thread.
#[test]
fn a_pause_logs_one_line_without_what_was_tried() {
    #[derive(Clone, Default)]
    struct Log(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Log {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .finish();
    // Alone, it could miss a line that a test on another thread logs first.
    let _second = tracing::Dispatch::new(tracing_subscriber::registry());
    let sign_in = SignIn::in_memory("test-session");
    tracing::subscriber::with_default(subscriber, || {
        for _ in 0..20 {
            sign_in.attempt(Some("tried-browser"), || false);
        }
    });
    let text = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(text.contains("sign-in paused"), "{text}");
    assert!(text.contains("pause_seconds=30"), "{text}");
    assert!(!text.contains("tried-browser"), "{text}");
}

// ── who a pause does not touch ─────────────────────────────────────────────

#[tokio::test]
async fn a_signed_in_session_is_unaffected_by_a_pause() {
    let proxy = Proxy::start();
    let session = cookie(&proxy.login("surface", "").await, "ocean_session");
    // A valid session is enough: a password sent beside it is not an attempt.
    let both = [
        (header::COOKIE, session.as_str()),
        (header::AUTHORIZATION, &basic("wrong")),
    ];
    for _ in 0..5 {
        assert_eq!(proxy.api(&both).await.status(), StatusCode::OK);
    }
    assert_eq!(
        proxy.with_password("surface").await.status(),
        StatusCode::OK
    );

    proxy.fail(5).await;
    assert_eq!(retry_after(&proxy.with_password("surface").await), 30);
    assert_eq!(proxy.with_cookie(&session).await, StatusCode::OK);
    assert_eq!(proxy.api(&both).await.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_browser_that_signed_in_before_is_not_paused_by_anyone_else() {
    let proxy = Proxy::start();
    let first = proxy.login("surface", "").await;
    let browser = cookie(&first, "ocean_browser");
    proxy.logout(&cookie(&first, "ocean_session")).await;

    // Someone else keeps failing, through every pause.
    proxy.fail(5).await;
    for pause in [30, 60, 120, 240, 480, 900, 900] {
        proxy.advance(pause);
        proxy.fail(1).await;
    }
    assert_eq!(retry_after(&proxy.login("surface", "").await), 900);
    let again = proxy.login("surface", &browser).await;
    assert_eq!(again.status(), StatusCode::SEE_OTHER);
    assert_eq!(cookie(&again, "ocean_browser"), browser);
    // Its success says nothing about the others: their pause stands.
    assert_eq!(retry_after(&proxy.login("surface", "").await), 900);
}

#[tokio::test]
async fn a_browser_that_signed_in_before_has_the_same_limit_of_its_own() {
    let proxy = Proxy::start();
    let browser = cookie(&proxy.login("surface", "").await, "ocean_browser");
    let wrong = basic("wrong");
    let known = [
        (header::COOKIE, browser.as_str()),
        (header::AUTHORIZATION, wrong.as_str()),
    ];
    for _ in 0..5 {
        assert_eq!(proxy.api(&known).await.status(), StatusCode::UNAUTHORIZED);
    }
    assert_eq!(retry_after(&proxy.login("surface", &browser).await), 30);
    assert_eq!(
        proxy.with_password("surface").await.status(),
        StatusCode::OK
    );
}

/// Why a script should reuse its session instead of signing in every time.
#[tokio::test]
async fn a_browser_is_forgotten_once_sixty_four_others_sign_in_after_it() {
    let proxy = Proxy::start();
    let browser = cookie(&proxy.login("surface", "").await, "ocean_browser");
    for _ in 0..63 {
        proxy.login("surface", "").await;
    }
    proxy.fail(5).await;
    let remembered = proxy.login("surface", &browser).await;
    assert_eq!(remembered.status(), StatusCode::SEE_OTHER);

    // Signing in again made it the most recent.
    proxy.advance(30);
    for _ in 0..64 {
        proxy.login("surface", "").await;
    }
    proxy.fail(5).await;
    assert_eq!(retry_after(&proxy.login("surface", &browser).await), 30);
}

#[tokio::test]
async fn the_browser_cookie_is_scoped_to_sign_in_and_grants_no_access() {
    let proxy = Proxy::start();
    let response = proxy.login("surface", "").await;
    let set: Vec<_> = response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|value| value.to_str().unwrap())
        .filter(|value| value.starts_with("ocean_browser="))
        .collect();
    assert_eq!(set.len(), 1);
    for attribute in ["Path=/login;", "HttpOnly", "SameSite=Strict", "Secure"] {
        assert!(set[0].contains(attribute), "{attribute}: {}", set[0]);
    }
    let browser = cookie(&response, "ocean_browser");
    assert_eq!(proxy.with_cookie(&browser).await, StatusCode::UNAUTHORIZED);
    let as_session = browser.replace("ocean_browser", "ocean_session");
    assert_eq!(
        proxy.with_cookie(&as_session).await,
        StatusCode::UNAUTHORIZED
    );
}

// ── sessions ───────────────────────────────────────────────────────────────

#[tokio::test]
async fn sign_out_ends_only_its_own_session() {
    let mut proxy = Proxy::start();
    let first = cookie(&proxy.login("surface", "").await, "ocean_session");
    let second = cookie(&proxy.login("surface", "").await, "ocean_session");
    assert_ne!(first, second);
    proxy.logout(&first).await;
    assert_eq!(proxy.with_cookie(&first).await, StatusCode::UNAUTHORIZED);
    assert_eq!(proxy.with_cookie(&second).await, StatusCode::OK);
    proxy.restart(LOGIN_TOKEN);
    assert_eq!(proxy.with_cookie(&first).await, StatusCode::UNAUTHORIZED);
    assert_eq!(proxy.with_cookie(&second).await, StatusCode::OK);
}

#[tokio::test]
async fn a_session_expires_after_thirty_days() {
    let proxy = Proxy::start();
    let session = cookie(&proxy.login("surface", "").await, "ocean_session");
    proxy.advance(30 * DAY - 1);
    assert_eq!(proxy.with_cookie(&session).await, StatusCode::OK);
    proxy.advance(1);
    assert_eq!(proxy.with_cookie(&session).await, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_restart_keeps_the_count_and_the_pause() {
    let mut proxy = Proxy::start();
    proxy.fail(4).await;
    proxy.restart(LOGIN_TOKEN);
    proxy.fail(1).await;
    proxy.advance(10);
    proxy.restart(LOGIN_TOKEN);
    assert_eq!(retry_after(&proxy.login("surface", "").await), 20);
    proxy.advance(20);
    proxy.fail(1).await;
    assert_eq!(retry_after(&proxy.with_password("wrong").await), 60);
}

/// Browsers signed in by an earlier release all hold the derived token.
#[tokio::test]
async fn a_browser_signed_in_before_the_upgrade_stays_signed_in() {
    let mut proxy = Proxy::start();
    let earlier = format!("ocean_session={LOGIN_TOKEN}");
    assert_eq!(proxy.with_cookie(&earlier).await, StatusCode::OK);
    proxy.advance(30 * DAY - 1);
    proxy.restart(LOGIN_TOKEN);
    assert_eq!(proxy.with_cookie(&earlier).await, StatusCode::OK);
    // A restart does not renew it: it lasts as long as its cookie could.
    proxy.advance(1);
    assert_eq!(proxy.with_cookie(&earlier).await, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn signing_out_an_earlier_browser_lasts_across_a_restart() {
    let mut proxy = Proxy::start();
    let earlier = format!("ocean_session={LOGIN_TOKEN}");
    proxy.logout(&earlier).await;
    proxy.restart(LOGIN_TOKEN);
    assert_eq!(proxy.with_cookie(&earlier).await, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn changing_the_login_ends_every_session() {
    let mut proxy = Proxy::start();
    let session = cookie(&proxy.login("surface", "").await, "ocean_session");
    let earlier = format!("ocean_session={LOGIN_TOKEN}");
    proxy.restart("token-for-another-password");
    for old in [&session, &earlier] {
        assert_eq!(proxy.with_cookie(old).await, StatusCode::UNAUTHORIZED);
    }
    proxy.restart(LOGIN_TOKEN);
    for old in [&session, &earlier] {
        assert_eq!(proxy.with_cookie(old).await, StatusCode::UNAUTHORIZED);
    }
}

// ── one state file, one proxy ──────────────────────────────────────────────

#[tokio::test]
async fn starting_a_second_proxy_with_another_login_changes_nothing_for_the_first() {
    let mut proxy = Proxy::start();
    let session = cookie(&proxy.login("surface", "").await, "ocean_session");
    proxy.fail(4).await;

    let second = proxy.second("token-for-another-password");
    second.fail(1).await;
    drop(second);

    proxy.restart(LOGIN_TOKEN);
    let earlier = format!("ocean_session={LOGIN_TOKEN}");
    for kept in [&session, &earlier] {
        assert_eq!(proxy.with_cookie(kept).await, StatusCode::OK);
    }
    proxy.fail(1).await;
    assert_eq!(retry_after(&proxy.with_password("wrong").await), 30);
}

#[tokio::test]
async fn a_second_proxy_does_not_bring_back_a_session_the_first_ended() {
    let mut proxy = Proxy::start();
    let session = cookie(&proxy.login("surface", "").await, "ocean_session");
    let second = proxy.second(LOGIN_TOKEN);
    proxy.logout(&session).await;

    // The second proxy keeps sign-ins of its own, for as long as it runs.
    second.fail(1).await;
    let own = cookie(&second.login("surface", "").await, "ocean_session");
    assert_eq!(second.with_cookie(&own).await, StatusCode::OK);
    let earlier = format!("ocean_session={LOGIN_TOKEN}");
    for other in [&session, &earlier] {
        assert_eq!(second.with_cookie(other).await, StatusCode::UNAUTHORIZED);
    }
    drop(second);

    proxy.restart(LOGIN_TOKEN);
    for ended in [&session, &own] {
        assert_eq!(proxy.with_cookie(ended).await, StatusCode::UNAUTHORIZED);
    }
}

#[tokio::test]
async fn state_saved_without_the_time_of_the_last_failure_is_kept() {
    let mut proxy = Proxy::start();
    let session = cookie(&proxy.login("surface", "").await, "ocean_session");
    proxy.fail(5).await;
    let text = std::fs::read_to_string(proxy.state_file()).unwrap();
    let mut state: serde_json::Value = serde_json::from_str(&text).unwrap();
    let without =
        |attempts: &mut serde_json::Value| attempts.as_object_mut().unwrap().remove("last_failure");
    assert!(without(&mut state["attempts"]).is_some());
    assert!(without(&mut state["browsers"][0]["attempts"]).is_some());
    std::fs::write(proxy.state_file(), state.to_string()).unwrap();

    proxy.restart(LOGIN_TOKEN);
    assert_eq!(proxy.with_cookie(&session).await, StatusCode::OK);
    assert_eq!(retry_after(&proxy.with_password("surface").await), 30);
}

#[tokio::test]
async fn the_state_file_is_private_and_holds_no_token() {
    let proxy = Proxy::start();
    let response = proxy.login("surface", "").await;
    let text = std::fs::read_to_string(proxy.state_file()).unwrap();
    for name in ["ocean_session", "ocean_browser"] {
        let cookie = cookie(&response, name);
        let token = cookie.split_once('=').unwrap().1;
        assert!(!text.contains(token), "{name}");
    }
    assert!(!text.contains(LOGIN_TOKEN));
    #[cfg(unix)]
    assert_eq!(
        std::fs::metadata(proxy.state_file())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}

#[tokio::test]
async fn an_unreadable_state_file_signs_everyone_out_and_pauses_sooner() {
    let mut proxy = Proxy::start();
    let session = cookie(&proxy.login("surface", "").await, "ocean_session");
    std::fs::write(proxy.state_file(), "{").unwrap();
    proxy.restart(LOGIN_TOKEN);
    let earlier = format!("ocean_session={LOGIN_TOKEN}");
    for old in [&session, &earlier] {
        assert_eq!(proxy.with_cookie(old).await, StatusCode::UNAUTHORIZED);
    }
    proxy.fail(1).await;
    assert_eq!(retry_after(&proxy.with_password("wrong").await), 30);
    proxy.advance(30);
    assert_eq!(
        proxy.login("surface", "").await.status(),
        StatusCode::SEE_OTHER
    );
}
