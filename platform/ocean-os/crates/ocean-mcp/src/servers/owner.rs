//! What the owner asks of the running servers: sign in, sign out, try again.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::{ensure, Context, Result};
use ocean_oauth::PastedCallback;
use serde::{Deserialize, Serialize};
use tokio::time::{timeout, timeout_at, Instant};
use tokio_util::sync::DropGuard;

use super::{offered, reason, send, McpServers, Server, ServerStatus, Servers, State, Status};
use super::{CONNECT_TIMEOUT, STARTING_WAIT};
use crate::client::{McpClient, McpUnavailable};
use crate::config::McpServerConfig;
use crate::login::SignIn;
use crate::transport::turned_away;

/// The page where the owner agrees to a sign-in.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SignInPage {
    pub authorize_url: String,
    /// The host of that page. The tool server chose it, so show it to the owner.
    pub host: String,
}

/// How the last sign-in to a server is going.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SignInState {
    Pending,
    /// The login is saved, and the server was connected to with it, unless that
    /// takes more than 10 seconds.
    Succeeded,
    Failed {
        message: String,
    },
}

/// The last sign-in to each server since the start.
pub(super) type SignIns = Mutex<HashMap<String, Attempt>>;

/// A sign-in on a task of its own. Once this is dropped it saves no login.
pub(super) struct Attempt {
    address: String,
    pasted: PastedCallback,
    ended: Arc<OnceLock<Result<(), String>>>,
    _give_up: DropGuard,
}

impl Attempt {
    /// The address of the server that the login is for.
    pub(super) fn address(&self) -> &str {
        &self.address
    }
}

impl McpServers {
    /// Begin to sign in to the server `name` and wait for the owner in the
    /// background. A sign-in to it that still waits ends.
    pub async fn begin_sign_in(&self, name: &str) -> Result<SignInPage> {
        // First, so that its port is free by the time the new one needs it.
        self.sign_ins.lock().unwrap().remove(name);
        let sign_in = SignIn::begin(&self.usable(name)?, &self.secrets.logins)
            .await
            .with_context(|| format!("cannot sign in to the tool server `{name}`"))?;
        let page = SignInPage {
            authorize_url: sign_in.authorize_url.clone(),
            host: sign_in.host.clone(),
        };
        let given_up = sign_in.given_up.clone();
        let attempt = Attempt {
            address: sign_in.address.clone(),
            pasted: sign_in.pasted(),
            ended: Arc::default(),
            _give_up: given_up.clone().drop_guard(),
        };
        let ended = attempt.ended.clone();
        let (servers, server) = (self.servers.clone(), name.to_string());
        let signed_in = async move {
            sign_in.finish().await?;
            connect_again(&servers, &server).await;
            anyhow::Ok(())
        };
        tokio::spawn(async move {
            tokio::select! {
                _ = given_up.cancelled() => {}
                result = signed_in => {
                    let _ = ended.set(result.map_err(|error| reason(&error)));
                }
            }
        });
        let servers = self.servers.lock().unwrap();
        let server = servers.get(name);
        ensure!(
            server.is_some_and(|server| server.takes_login_for(attempt.address())),
            "the settings of this tool server have changed; try again"
        );
        self.sign_ins.lock().unwrap().insert(name.into(), attempt);
        Ok(page)
    }

    /// How the last sign-in to the server `name` is going. None if there was none.
    pub fn sign_in_state(&self, name: &str) -> Option<SignInState> {
        let sign_ins = self.sign_ins.lock().unwrap();
        Some(match sign_ins.get(name)?.ended.get() {
            None => SignInState::Pending,
            Some(Ok(())) => SignInState::Succeeded,
            Some(Err(message)) => SignInState::Failed {
                message: message.clone(),
            },
        })
    }

    /// Take the address at which the owner's browser ended, if it runs on another
    /// machine. An address that does not belong to this sign-in changes nothing.
    pub fn paste(&self, name: &str, address: &str) -> Result<()> {
        let sign_ins = self.sign_ins.lock().unwrap();
        let attempt = sign_ins.get(name);
        let attempt = attempt.context("no sign-in to this tool server is under way")?;
        attempt.pasted.accept(address)
    }

    /// Forget the login of the server `name`, end a sign-in to it and connect
    /// without one. Whether there was a login.
    pub async fn sign_out(&self, name: &str) -> Result<bool> {
        self.sign_ins.lock().unwrap().remove(name);
        let config = self.usable(name)?;
        let Some(address) = config.address() else {
            return Ok(false);
        };
        let removed = self.secrets.logins.remove(address).await?;
        if removed {
            connect_again(&self.servers, name).await;
        }
        Ok(removed)
    }

    /// The settings of the server `name`.
    fn usable(&self, name: &str) -> Result<McpServerConfig> {
        let servers = self.servers.lock().unwrap();
        let server = servers.get(name).filter(|server| server.refused.is_none());
        let server = server.context("there is no tool server of this name in use")?;
        Ok(server.config.clone())
    }

    /// Let every server that is not ready try again now, and wait up to 10
    /// seconds for that.
    pub async fn retry(&self) {
        let attempts: Vec<_> = {
            let servers = self.servers.lock().unwrap();
            servers.values().map(Server::retry).collect()
        };
        let deadline = Instant::now() + STARTING_WAIT;
        for attempt in attempts {
            let _ = timeout_at(deadline, attempt).await;
        }
    }

    /// Connect to the server `name` unless it is ready, and have it list its tools
    /// now. A server that does not is down in the answer. None if there is no
    /// server of this name.
    pub async fn test(&self, name: &str) -> Option<ServerStatus> {
        let (attempt, config, mut state) = {
            let servers = self.servers.lock().unwrap();
            let server = servers.get(name)?;
            (server.retry(), server.config.clone(), server.state.clone())
        };
        attempt.await;
        let connected = |state: &State| state.client(name).ok();
        let Some(client) = connected(&state.borrow()) else {
            return Some(ServerStatus::new(name, &state.borrow()));
        };
        let deadline = Instant::now() + CONNECT_TIMEOUT;
        let list = |client: Arc<McpClient>| async move { client.list_tools().await };
        let error = match send(&state, name, client.clone(), deadline, list).await {
            Ok(defs) => {
                let tools = offered(&config, defs);
                let known = |state: &State| state.tools.as_ref() == Some(&tools);
                let connection = connected(&state.borrow());
                if let Some(client) = connection.filter(|_| !known(&state.borrow())) {
                    // Only its task changes the tools that the chats have.
                    client.tools_changed_signal().notify_one();
                    let _ = timeout_at(deadline, state.wait_for(known)).await;
                }
                return Some(ServerStatus::new(name, &state.borrow()));
            }
            Err(error) => error,
        };
        if turned_away(&error) || error.is::<McpUnavailable>() {
            // The connection is lost. Its task finds out what that means.
            client.tools_changed_signal().notify_one();
            let found = |state: &State| {
                let same = matches!(&state.status, Status::Ready(now) if Arc::ptr_eq(now, &client));
                !same && state.is_settled()
            };
            let deadline = Instant::now() + STARTING_WAIT;
            if let Ok(Ok(state)) = timeout_at(deadline, state.wait_for(found)).await {
                return Some(ServerStatus::new(name, &state));
            }
        }
        let mut status = ServerStatus::new(name, &state.borrow());
        status.state = "down".into();
        status.reason = Some(reason(&error));
        Some(status)
    }
}

/// Have the server that is called `name` now connect with the login there is now,
/// and wait up to 10 seconds for that.
async fn connect_again(servers: &Servers, name: &str) {
    let attempt = servers.lock().unwrap().get(name).map(|server| {
        server.ask_to_connect();
        server.caught_up()
    });
    if let Some(attempt) = attempt {
        let _ = timeout(STARTING_WAIT, attempt).await;
    }
}

impl Server {
    /// Let the server try again now, unless it is ready or trying already. Ends
    /// when the attempt has.
    fn retry(&self) -> impl Future<Output = ()> + Send + 'static {
        let waits = matches!(
            self.state.borrow().status,
            Status::NeedsSignIn | Status::Down { .. }
        );
        if waits {
            self.ask_to_connect();
        }
        self.caught_up()
    }

    /// Have the task open a new connection, also if there is one.
    fn ask_to_connect(&self) {
        self.connect_again.send_modify(|count| *count += 1);
    }

    /// Ends when the state is the outcome of the last request to connect.
    fn caught_up(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut state = self.state.clone();
        let last = *self.connect_again.borrow();
        async move {
            let caught_up = |state: &State| state.attempt >= last && state.is_settled();
            let _ = state.wait_for(caught_up).await;
        }
    }
}
