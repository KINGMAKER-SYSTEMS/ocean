//! Every request of this runtime leaves a row with whoever keeps them.

use ocean_core::usage::{Asker, Purpose};
use ocean_protocol::{Meter, MeterSink};

use crate::{AgentRuntime, RuntimeState};

impl AgentRuntime {
    /// Measure every request to a model and hand its row to `sink`. Call it before
    /// [`Self::with_extensions`], so that the councils are measured too.
    pub fn with_meter(mut self, sink: MeterSink) -> Self {
        self.meter = Some(sink);
        self
    }

    /// Where the rows go, for requests that do not pass this runtime.
    pub fn meter_sink(&self) -> Option<&MeterSink> {
        self.meter.as_ref()
    }

    pub(crate) fn meter_for(&self, state: &RuntimeState, asker: Asker) -> Option<Meter> {
        Some(Meter {
            sink: self.meter.clone()?,
            asker,
            login: state.provider_config.login(),
        })
    }
}

/// A request about the chat `session`, which `client` leads.
pub(crate) fn about_chat(
    purpose: Purpose,
    session: ocean_core::SessionId,
    client: Option<&str>,
) -> Asker {
    Asker {
        session: Some(session.to_string()),
        ..Asker::new(purpose).sent_by(client)
    }
}
