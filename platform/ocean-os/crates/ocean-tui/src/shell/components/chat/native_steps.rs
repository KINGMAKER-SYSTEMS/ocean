//! How far the native CLI of the running turn has come, for the status row. Nothing
//! stops it at a count in a person's chat, so the row says what the count is.

/// Counts only a turn that it saw begin: of any other one, the steps before are unknown.
#[derive(Debug, Default)]
pub(super) struct NativeSteps {
    count: Option<usize>,
    line: Option<String>,
}

impl NativeSteps {
    pub(super) fn of_new_turn() -> Self {
        Self {
            count: Some(0),
            line: None,
        }
    }

    /// `tool` has started. Ocean names those of a CLI `native_<provider>::<tool>`.
    pub(super) fn add(&mut self, tool: &str) {
        let Some(count) = self.count.as_mut().filter(|_| tool.starts_with("native_")) else {
            return;
        };
        *count += 1;
        let plural = if *count == 1 { "" } else { "s" };
        self.line = Some(format!("{count} step{plural} so far"));
    }

    pub(super) fn line(&self) -> Option<&str> {
        self.line.as_deref()
    }
}
