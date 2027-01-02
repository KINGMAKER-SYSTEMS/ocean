//! Which body Ocean Floor shows for an integrity state (reducer contract §7.3).
//! Pure, so it is tested without a browser.

use super::domain::IntegrityState;

pub const UNABLE_TO_CONNECT: &str = "Unable to connect to Ocean Observatory.";
const NO_DETAILS: &str = "The daemon did not answer.";
const STATUS_PREFIX: &str = "daemon answered ";
pub const DEGRADED_BANNER: &str = "Observatory data may be incomplete.";
pub const CHECK_DAEMON_STATUS: &str = "Check daemon status";
pub const REQUEST_FRESH_SNAPSHOT: &str = "Request fresh snapshot";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FloorBody {
    /// Full-view error card; no shelf, list, scene or replay controls.
    ConnectionError,
    /// The shelf, the execution list or scene, and the replay controls.
    Normal,
}

pub fn floor_body(integrity: IntegrityState) -> FloorBody {
    match integrity {
        IntegrityState::Disconnected => FloorBody::ConnectionError,
        IntegrityState::Live
        | IntegrityState::Gap
        | IntegrityState::Stale
        | IntegrityState::Historical
        | IntegrityState::ReplayUnavailable
        | IntegrityState::Unsupported => FloorBody::Normal,
    }
}

/// Whether the replay controls are disabled (reducer contract §7.2, and
/// §7.1's empty floor). Gap or Stale data may be incomplete, so a scrub would
/// rebuild an untrustworthy past, and a floor without executions has nothing
/// to scrub through. Historical and ReplayUnavailable stay scrubbable;
/// Disconnected never reaches the footer.
pub fn replay_disabled(integrity: IntegrityState, has_executions: bool) -> bool {
    !has_executions || matches!(integrity, IntegrityState::Gap | IntegrityState::Stale)
}

/// The daemon's health endpoint for the empty-floor link (reducer contract
/// §7.1): a trailing '/' is trimmed, so "http://localhost:8087/" and
/// "http://localhost:8087" both map to "http://localhost:8087/health".
pub fn daemon_health_url(daemon_url: &str) -> String {
    format!("{}/health", daemon_url.trim_end_matches('/'))
}

/// Whether the floor is empty (reducer contract §7.1): the daemon is showing
/// no executions and the initial load has finished. During that load the
/// empty-state link stays hidden.
pub fn empty_floor(has_executions: bool, loading: bool) -> bool {
    !has_executions && !loading
}

/// The details line of the error card: the `last_error` text, with the HTTP
/// status spelled out when the text carries one ("daemon answered 503: ...").
pub fn connection_details(last_error: Option<&str>) -> String {
    let text = last_error.map(str::trim).unwrap_or_default();
    if text.is_empty() {
        return NO_DETAILS.to_owned();
    }
    if let Some(rest) = text.strip_prefix(STATUS_PREFIX) {
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        if let Ok(status) = rest[..digits].parse::<u16>() {
            let message = rest[digits..].trim_start_matches(':').trim();
            return if message.is_empty() {
                format!("HTTP {status}")
            } else {
                format!("HTTP {status}: {message}")
            };
        }
    }
    text.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(integrity: IntegrityState) -> FloorBody {
        floor_body(integrity)
    }

    #[test]
    fn disconnected_shows_the_error_card() {
        assert_eq!(
            body(IntegrityState::Disconnected),
            FloorBody::ConnectionError
        );
    }

    #[test]
    fn live_shows_the_normal_floor() {
        assert_eq!(body(IntegrityState::Live), FloorBody::Normal);
    }

    #[test]
    fn gap_shows_the_normal_floor() {
        assert_eq!(body(IntegrityState::Gap), FloorBody::Normal);
    }

    #[test]
    fn stale_shows_the_normal_floor() {
        assert_eq!(body(IntegrityState::Stale), FloorBody::Normal);
    }

    #[test]
    fn historical_shows_the_normal_floor() {
        assert_eq!(body(IntegrityState::Historical), FloorBody::Normal);
    }

    #[test]
    fn replay_unavailable_shows_the_normal_floor() {
        assert_eq!(body(IntegrityState::ReplayUnavailable), FloorBody::Normal);
    }

    #[test]
    fn unsupported_keeps_its_own_state_not_the_error_card() {
        assert_eq!(body(IntegrityState::Unsupported), FloorBody::Normal);
    }

    #[test]
    fn degraded_banner_and_snapshot_button_copy_are_pinned() {
        assert_eq!(DEGRADED_BANNER, "Observatory data may be incomplete.");
        assert_eq!(REQUEST_FRESH_SNAPSHOT, "Request fresh snapshot");
    }

    #[test]
    fn replay_is_disabled_in_gap_and_stale() {
        assert!(replay_disabled(IntegrityState::Gap, true));
        assert!(replay_disabled(IntegrityState::Stale, true));
    }

    #[test]
    fn historical_and_replay_unavailable_stay_scrubbable() {
        assert!(!replay_disabled(IntegrityState::Historical, true));
        assert!(!replay_disabled(IntegrityState::ReplayUnavailable, true));
    }

    #[test]
    fn an_empty_floor_disables_replay_even_live() {
        assert!(replay_disabled(IntegrityState::Live, false));
        assert!(replay_disabled(IntegrityState::Historical, false));
    }

    #[test]
    fn health_url_appends_health_with_or_without_trailing_slash() {
        assert_eq!(
            daemon_health_url("http://localhost:8087/"),
            "http://localhost:8087/health"
        );
        assert_eq!(
            daemon_health_url("http://localhost:8087"),
            "http://localhost:8087/health"
        );
    }

    #[test]
    fn check_daemon_status_links_to_the_health_url() {
        assert_eq!(CHECK_DAEMON_STATUS, "Check daemon status");
        for (url, href) in [
            ("http://localhost:8087", "http://localhost:8087/health"),
            ("http://localhost:8087/", "http://localhost:8087/health"),
            ("", "/health"),
        ] {
            assert_eq!(daemon_health_url(url), href);
        }
    }

    #[test]
    fn empty_floor_only_without_executions_and_not_loading() {
        assert!(empty_floor(false, false));
        assert!(!empty_floor(true, false));
        assert!(!empty_floor(false, true));
        assert!(!empty_floor(true, true));
    }

    #[test]
    fn details_carry_the_http_status_when_known() {
        assert_eq!(
            connection_details(Some("daemon answered 503: busy")),
            "HTTP 503: busy"
        );
        assert_eq!(connection_details(Some("daemon answered 502:")), "HTTP 502");
    }

    #[test]
    fn details_pass_other_text_through_and_fall_back_when_empty() {
        assert_eq!(
            connection_details(Some("  Failed to fetch ")),
            "Failed to fetch"
        );
        assert_eq!(
            connection_details(Some("daemon answered soon")),
            "daemon answered soon"
        );
        assert_eq!(connection_details(Some("  ")), NO_DETAILS);
        assert_eq!(connection_details(None), NO_DETAILS);
    }
}
