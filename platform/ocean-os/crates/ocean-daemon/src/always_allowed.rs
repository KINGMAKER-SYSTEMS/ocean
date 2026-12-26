//! What "always allow" covers: one tool, or one kind of its calls if the tool tells
//! them apart, until the run ends or until the connected device that said it is
//! removed.
//!
//! The runtime could remember the answer too, but nobody can take it back from
//! there. So the permission policy of a run keeps it here and gives the runtime
//! a plain Allow each time.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
};

use crate::devices::Devices;

pub(crate) struct AlwaysAllowed {
    devices: Arc<Devices>,
    /// Each tool with the id of the device that allowed it; none for a screen
    /// on this computer.
    tools: Mutex<HashMap<String, Option<String>>>,
}

impl AlwaysAllowed {
    pub(crate) fn new(devices: Arc<Devices>) -> Self {
        Self {
            devices,
            tools: Mutex::default(),
        }
    }

    pub(crate) fn add(&self, tool: &str, device: Option<&str>) {
        self.tools()
            .insert(tool.to_string(), device.map(str::to_string));
    }

    /// The device is looked up each time, so removing it needs no word to the
    /// runs that it answered in.
    pub(crate) fn covers(&self, tool: &str) -> bool {
        match self.tools().get(tool) {
            None => false,
            Some(None) => true,
            Some(Some(device)) => self.devices.is_connected(device),
        }
    }

    fn tools(&self) -> MutexGuard<'_, HashMap<String, Option<String>>> {
        self.tools
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }
}
