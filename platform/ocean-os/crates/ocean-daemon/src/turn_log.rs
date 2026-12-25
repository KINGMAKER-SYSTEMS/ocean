//! The one line that a finished turn leaves in the daemon's log.

use ocean_core::{PromptResponse, RequestId, RequestState};

/// Logs the end of a turn. One that failed also gets the fixed code
/// `agent_turn_failed`. `settled` is the state the request registry gave the
/// turn, which differs from its result when a cancellation came first.
///
/// The line holds ids, counts and fixed words only: the prompt, the answer and
/// a provider's error text can hold private content.
pub(crate) fn finished(turn: RequestId, result: &PromptResponse, settled: Option<RequestState>) {
    let state = settled.unwrap_or(if result.ok {
        RequestState::Completed
    } else {
        RequestState::Errored
    });
    macro_rules! line {
        ($level:ident, $($end:tt)+) => {
            tracing::$level!(
                turn_id = %turn,
                request_id = %turn,
                session_id = result.session_id.map(tracing::field::display),
                ?state,
                stop_reason = result.stop_reason,
                model_rounds = result.model_rounds,
                wall_ms = result.wall_ms,
                input_tokens = result.usage.input,
                output_tokens = result.usage.output,
                cache_read = result.usage.cache_read,
                cache_write = result.usage.cache_write,
                $($end)+
            )
        };
    }
    if state == RequestState::Errored {
        line!(error, error_code = "agent_turn_failed", "agent turn failed");
    } else {
        line!(info, "agent turn finished");
    }
}

/// What `work` writes to the log.
#[cfg(test)]
pub(crate) fn logged_by(work: impl FnOnce()) -> String {
    use std::{
        io::{self, Write},
        sync::{Arc, Mutex},
    };

    #[derive(Clone, Default)]
    struct Lines(Arc<Mutex<Vec<u8>>>);
    impl Write for Lines {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().write(bytes)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let lines = Lines::default();
    let writer = lines.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    // Alone, it could miss a line that a test on another thread logs first.
    let _second = tracing::Dispatch::new(tracing_subscriber::registry());
    tracing::subscriber::with_default(subscriber, work);
    let bytes = lines.0.lock().unwrap().clone();
    String::from_utf8(bytes).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocean_core::TokenUsage;
    use uuid::Uuid;

    fn result(ok: bool) -> PromptResponse {
        PromptResponse {
            ok,
            request_id: None,
            session_id: Some(Uuid::from_u128(2)),
            code: None,
            stop_reason: "stop".into(),
            model_rounds: 3,
            wall_ms: 1200,
            stdout: "a private answer".into(),
            stderr: "a private transcript".into(),
            terminal_error: Some("a private provider error".into()),
            cwd: "/private/project".into(),
            usage: TokenUsage {
                input: 40,
                output: 5,
                cache_read: 30,
                ..TokenUsage::default()
            },
            tool_activity: "a private command".into(),
        }
    }

    fn line(ok: bool, settled: Option<RequestState>) -> String {
        let log = logged_by(|| finished(Uuid::from_u128(1), &result(ok), settled));
        assert_eq!(log.lines().count(), 1, "{log}");
        assert!(!log.contains("private"), "{log}");
        assert!(
            log.contains(&format!("turn_id={}", Uuid::from_u128(1))),
            "{log}"
        );
        assert!(
            log.contains(&format!("session_id={}", Uuid::from_u128(2))),
            "{log}"
        );
        log
    }

    #[test]
    fn a_finished_turn_leaves_one_line_without_private_content() {
        let log = line(true, None);
        assert!(log.contains("INFO"), "{log}");
        for part in [
            "state=Completed",
            "model_rounds=3",
            "wall_ms=1200",
            "input_tokens=40",
        ] {
            assert!(log.contains(part), "{part}: {log}");
        }
    }

    #[test]
    fn only_a_failed_turn_carries_the_failure_code() {
        let failed = line(false, None);
        assert!(failed.contains("ERROR"), "{failed}");
        assert!(
            failed.contains(r#"error_code="agent_turn_failed""#),
            "{failed}"
        );
        let cancelled = line(false, Some(RequestState::Cancelled));
        assert!(cancelled.contains("state=Cancelled"), "{cancelled}");
        assert!(!cancelled.contains("agent_turn_failed"), "{cancelled}");
    }
}
