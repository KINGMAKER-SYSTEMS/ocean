//! A machine that joins through `/connect`: what it has to show before Ocean
//! keeps it, and how its gate takes Ocean's key away again.

use std::path::Path;

use super::{
    execution::Outcome,
    registry::{Joined, RegistryError},
    ssh::Ssh,
};
use crate::room_agent_authority::ApiError;

impl Joined {
    /// Whether ssh could take these settings at all.
    pub(crate) fn is_usable(&self) -> bool {
        self.device().is_ok()
    }

    /// The machine holds the key to its gate, the gate answers `status`, and it
    /// refuses a name that it does not know.
    pub(crate) async fn check(&self, state_dir: &Path, program: &Path) -> Result<(), ApiError> {
        let device = self.device().map_err(refused_settings)?;
        let ssh = Ssh {
            program,
            state_dir,
            device: &device,
        };
        ssh.check_limits().await.map_err(told)?;
        let (exit_code, answer) = ssh.run(&words("status")).await.map_err(told)?;
        let status = device
            .action("status")
            .and_then(|status| status.read_output(&answer));
        if exit_code != Some(0) || status.is_none() {
            return Err(ApiError::conflict("no_status").saying(
                "Ocean logged in, but the gate did not answer `status` with one JSON object. \
                 Ocean's log has what it printed.",
            ));
        }
        let unknown = format!("no-{}", uuid::Uuid::new_v4().simple());
        match ssh.run(&words(&unknown)).await.map_err(told)? {
            (Some(1..), _) => Ok(()),
            (None, _) => Err(told(Outcome::CouldNotConnect("connection_lost"))),
            _ => Err(ApiError::conflict("gate_refuses_nothing").saying(
                "The gate said yes to a name that it cannot know. It has to refuse every name \
                 that is not agreed, with an exit code other than 0.",
            )),
        }
    }

    /// Ask the machine's gate to remove Ocean's key and itself. Returns whether it did.
    pub(crate) async fn leave(&self, state_dir: &Path, program: &Path) -> bool {
        let Ok(device) = self.device() else {
            return false;
        };
        let ssh = Ssh {
            program,
            state_dir,
            device: &device,
        };
        matches!(ssh.run(&words("leave")).await, Ok((Some(0), _)))
    }
}

fn words(name: &str) -> [String; 4] {
    ["ocean-gate", name, "--requester", "owner"].map(String::from)
}

fn refused_settings(error: RegistryError) -> ApiError {
    tracing::warn!(%error, "a machine that asks to be connected cannot be used");
    ApiError::bad_request("invalid_request")
}

fn told(outcome: Outcome) -> ApiError {
    let (code, message) = match outcome {
        Outcome::Refused("machine_not_limited") => (
            "machine_not_limited",
            "The machine did not refuse a test command, so Ocean's key is not limited there. Most \
             often Tailscale's own SSH answers here and skips Ocean's limits. Turn it off for this \
             machine, or use another port.",
        ),
        Outcome::CouldNotConnect("wrong_host_key") => (
            "wrong_host_key",
            "Another ssh answers over Tailscale than on the machine itself. If that is Tailscale's \
             own SSH, turn it off for this machine, or use another port.",
        ),
        Outcome::CouldNotConnect("key_refused") => (
            "key_refused",
            "ssh on the machine did not accept Ocean's key. Look whether this account may log in \
             over ssh, and whether other users can change its home folder or ~/.ssh.",
        ),
        Outcome::CouldNotConnect("connection_lost") => (
            "connection_lost",
            "The connection to the machine broke while Ocean tried it. Try again.",
        ),
        Outcome::CouldNotConnect(_) => (
            "unreachable",
            "Ocean cannot reach ssh on the machine over Tailscale. A firewall there or the access \
             rules of your Tailscale network may close the port.",
        ),
        _ => (
            "machine_not_tried",
            "Ocean could not start ssh on its own computer. Its log says why.",
        ),
    };
    ApiError::conflict(code).saying(message)
}
