use thiserror::Error;

#[derive(Debug, Error)]
pub enum AgentError {
    /// Build it with `AgentError::from`, which tells a cancel apart.
    #[error("provider error: {0}")]
    Provider(#[source] ocean_protocol::Error),

    #[error("tool '{tool}' failed: {message}")]
    Tool { tool: String, message: String },

    #[error("agent cancelled")]
    Cancelled,

    #[error("agent reached max turns ({0})")]
    MaxTurns(u32),

    #[error("provider round exceeded its {secs}s total ceiling")]
    Timeout { secs: u32 },

    #[error("delegated native CLI turn exceeded its {secs}s ceiling; raise [provider_round_timeout_secs] or OCEAN_PROVIDER_ROUND_TIMEOUT_SECS (OCEAN_TURN_TIMEOUT_SECS alias)")]
    NativeTimeout { secs: u32 },

    #[error("provider round idle stall after {secs}s without data")]
    IdleTimeout { secs: u64 },

    #[error("{0}")]
    Other(String),
}

/// A provider reports a cancelled request as an error of its own, wherever the
/// token tripped. That is [`AgentError::Cancelled`], not a provider failure.
impl From<ocean_protocol::Error> for AgentError {
    fn from(error: ocean_protocol::Error) -> Self {
        match error {
            ocean_protocol::Error::Cancelled => Self::Cancelled,
            error => Self::Provider(error),
        }
    }
}

impl AgentError {
    /// The HTTP status behind a provider failure, when there is one.
    pub fn http_status(&self) -> Option<u16> {
        match self {
            Self::Provider(error) => error.http_status(),
            _ => None,
        }
    }
}

pub type Result<T> = std::result::Result<T, AgentError>;

#[cfg(test)]
mod tests {
    use super::AgentError;

    #[test]
    fn provider_preserves_http_status() {
        for status in [429, 500] {
            let error = AgentError::Provider(ocean_protocol::Error::ProviderError {
                status,
                body: String::new(),
            });
            assert_eq!(error.http_status(), Some(status));
        }
    }

    #[test]
    fn provider_without_http_status_returns_none() {
        let error = AgentError::Provider(ocean_protocol::Error::StreamDropped("cut".into()));
        assert_eq!(error.http_status(), None);
    }

    #[test]
    fn non_provider_errors_have_no_http_status() {
        for error in [
            AgentError::Tool {
                tool: "read".into(),
                message: "file missing".into(),
            },
            AgentError::Cancelled,
            AgentError::MaxTurns(3),
            AgentError::Timeout { secs: 5 },
            AgentError::NativeTimeout { secs: 5 },
            AgentError::IdleTimeout { secs: 5 },
            AgentError::Other("unexpected error".into()),
        ] {
            assert_eq!(error.http_status(), None, "{error:?}");
        }
    }

    #[test]
    fn max_turns_and_timeout_display_their_limits() {
        assert_eq!(
            AgentError::MaxTurns(3).to_string(),
            "agent reached max turns (3)"
        );
        assert_eq!(
            AgentError::Timeout { secs: 5 }.to_string(),
            "provider round exceeded its 5s total ceiling"
        );
    }
}
