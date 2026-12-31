//! Which body Ocean Floor shows for an integrity state (reducer contract §7.3).
//! Pure, so it is tested without a browser.

use super::domain::IntegrityState;

pub const UNABLE_TO_CONNECT: &str = "Unable to connect to Ocean Observatory.";
const NO_DETAILS: &str = "The daemon did not answer.";
const STATUS_PREFIX: &str = "daemon answered ";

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
