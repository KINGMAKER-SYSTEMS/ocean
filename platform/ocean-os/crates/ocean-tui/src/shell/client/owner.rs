//! What only the owner may ask of the daemon. These requests carry the owner's
//! key, which leaves this terminal only for an Ocean on the same computer.

use std::{fmt, time::Duration};

use chrono::{DateTime, Utc};
use ocean_agent_sdk::AgentSessionId;
use ocean_core::UntrustedSkills;
use reqwest::{Method, StatusCode};
use serde::{de::DeserializeOwned, Deserialize};
use serde_json::{json, Value};

use super::{DaemonClient, TURN_LIMIT};

pub(super) const LIMIT: Duration = Duration::from_secs(20);
/// The daemon runs `tailscale` up to four times, for at most 20 seconds each.
const ACCESS_LIMIT: Duration = Duration::from_secs(90);
/// The daemon asks a machine to clean itself up, which may be off.
const REMOVE_LIMIT: Duration = Duration::from_secs(60);

/// Why an owner's request came to nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnerError {
    /// The daemon runs on another computer. It did not get the key.
    Elsewhere,
    /// This account has no key, or not the one of this daemon.
    NoKey,
    /// The daemon does not know the request.
    TooOld,
    NoAnswer,
    /// The daemon's code and what it says about it.
    Refused {
        code: String,
        message: String,
    },
}

impl OwnerError {
    /// Whether the same request can work a moment later.
    pub fn may_pass(&self) -> bool {
        matches!(self, Self::NoAnswer | Self::Refused { .. })
    }

    pub fn is(&self, wanted: &str) -> bool {
        matches!(self, Self::Refused { code, .. } if code == wanted)
    }
}

impl fmt::Display for OwnerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Elsewhere => {
                "This terminal talks to Ocean on another computer. Run this command on the computer \
                 Ocean runs on."
            }
            Self::NoKey => {
                "Ocean did not accept the owner's key of this account. Run this command on the \
                 computer Ocean runs on, as the user who started it."
            }
            Self::TooOld => {
                "This Ocean is too old for that. Update it with ocean-update, or with \
                 ops/install-ocean-daemon.sh if you built it yourself."
            }
            Self::NoAnswer => "Ocean does not answer.",
            Self::Refused { message, .. } => message,
        })
    }
}

/// Whether devices can come in, and under which name.
#[derive(Debug, Clone, Deserialize)]
pub struct Access {
    pub on: bool,
    pub address: Option<String>,
    /// None if this computer is signed in to Tailscale by tag.
    pub sign_in: Option<String>,
    /// Whether the door has the web app. None while it is closed.
    #[serde(default)]
    pub web_app: Option<bool>,
    #[serde(default)]
    pub problem: Option<AccessProblem>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AccessProblem {
    pub message: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub send: bool,
    pub sign_in: String,
    pub last_seen_at: DateTime<Utc>,
    pub ends_at: DateTime<Utc>,
}

/// A machine that Ocean may ask for something.
#[derive(Debug, Clone, Deserialize)]
pub struct Machine {
    pub id: String,
    pub name: String,
    /// Ocean's account there.
    pub user: String,
    pub sign_in: String,
    pub last_seen_at: DateTime<Utc>,
}

/// A machine that the owner has said yes to, until it is in the list.
#[derive(Debug, Clone, Deserialize)]
pub struct Joining {
    pub id: String,
    pub name: String,
    pub state: JoiningState,
    /// Why it failed.
    pub message: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JoiningState {
    /// The person there has to agree.
    Adding,
    Checking,
    Connected,
    Failed,
}

/// The account that a machine offers, and the name that it could have.
#[derive(Debug, Clone, Deserialize)]
pub struct AskingMachine {
    pub name: String,
    pub user: String,
}

/// A device that sent the code in and shows its number.
#[derive(Debug, Clone, Deserialize)]
pub struct Asking {
    pub id: String,
    pub sign_in: String,
    pub label: String,
    /// None for a phone or laptop.
    #[serde(default)]
    pub machine: Option<AskingMachine>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Devices {
    pub access: Access,
    pub devices: Vec<Device>,
    #[serde(default)]
    pub machines: Vec<Machine>,
    #[serde(default)]
    pub joining: Option<Joining>,
    pub waiting: Option<Asking>,
    /// Of the open code. It is a different one for each code.
    pub code_ends_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Code {
    pub code: String,
    pub ends_at: DateTime<Utc>,
}

impl DaemonClient {
    /// Send a request with the owner's key, past every proxy and redirect.
    pub(super) async fn owner(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        limit: Duration,
    ) -> Result<reqwest::Response, OwnerError> {
        let url = reqwest::Url::parse(&format!("{}{path}", self.base));
        let url = url.map_err(|_| OwnerError::Elsewhere)?;
        if !ocean_providers::is_loopback_url(&url) {
            return Err(OwnerError::Elsewhere);
        }
        let file = self.owner_key.clone();
        let key = tokio::task::spawn_blocking(move || ocean_providers::read_operator_key(&file));
        let key = key.await.ok().and_then(Result::ok);
        let mut request = self
            .direct
            .request(method, url)
            .header("x-ocean-operator", key.ok_or(OwnerError::NoKey)?)
            .timeout(limit);
        if let Some(body) = body {
            request = request.json(body);
        }
        request.send().await.map_err(|_| OwnerError::NoAnswer)
    }

    /// A POST of what the person at this terminal asks for. The owner's key proves
    /// that to an Ocean on this computer, which then does not let it wait behind the
    /// jobs of programs. Without a key the request is as good, but has no such place.
    pub(super) async fn post_for_person(&self, url: &str) -> reqwest::RequestBuilder {
        let (to, file) = (url.to_owned(), self.owner_key.clone());
        let key = move || ocean_providers::operator_key_for(&to, &file);
        match tokio::task::spawn_blocking(key).await {
            Ok(Some(key)) => {
                let request = self.direct.post(url).header("x-ocean-operator", key);
                request.timeout(TURN_LIMIT)
            }
            _ => self.turn_http.post(url),
        }
    }

    pub(super) async fn ask_owner<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        limit: Duration,
    ) -> Result<T, OwnerError> {
        let response = self.owner(method, path, body.as_ref(), limit).await?;
        let status = response.status();
        let body = response.bytes().await.map_err(|_| OwnerError::NoAnswer)?;
        let answer: Value = serde_json::from_slice(&body).unwrap_or_default();
        let unclear = |what: String| OwnerError::Refused {
            code: String::new(),
            message: format!("Ocean gave an answer that this terminal does not know ({what})."),
        };
        if status.is_success() {
            return serde_json::from_value(answer).map_err(|error| unclear(error.to_string()));
        }
        let code = answer["error"].as_str().unwrap_or_default();
        Err(match (status, code, answer["message"].as_str()) {
            // This terminal asks for something that the daemon does not know yet.
            (StatusCode::BAD_REQUEST, "invalid_request", None) => OwnerError::TooOld,
            (StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED, "", _) => OwnerError::TooOld,
            (_, code, _) if code.starts_with("operator_") => OwnerError::NoKey,
            (_, code, Some(message)) => OwnerError::Refused {
                code: code.to_string(),
                message: message.to_string(),
            },
            (status, "", None) => unclear(status.to_string()),
            (_, code, None) => unclear(code.to_string()),
        })
    }

    /// Let Ocean use the skills of a project.
    pub async fn trust_project(&self, skills: &UntrustedSkills) -> Result<(), OwnerError> {
        let body = Some(json!({ "root": skills.root, "sources": skills.sources }));
        let path = "/v1/agent/rules/trust";
        self.ask_owner::<Value>(Method::POST, path, body, LIMIT)
            .await
            .map(drop)
    }

    pub async fn devices(&self) -> Result<Devices, OwnerError> {
        self.ask_owner(Method::GET, "/v1/devices", None, LIMIT)
            .await
    }

    /// Under which name devices would find this computer. It changes nothing.
    pub async fn look_at_access(&self) -> Result<Access, OwnerError> {
        self.ask_owner(Method::GET, "/v1/devices/access", None, ACCESS_LIMIT)
            .await
    }

    pub async fn set_access(&self, on: bool) -> Result<Access, OwnerError> {
        let body = Some(json!({ "on": on }));
        self.ask_owner(Method::POST, "/v1/devices/access", body, ACCESS_LIMIT)
            .await
    }

    /// Open a page as a device would, but without any key. Whatever it answers,
    /// the certificate is there then, and no device has to wait for it.
    pub async fn visit(&self, page: &str, limit: Duration) -> bool {
        let answer = self.direct.get(page).timeout(limit).send().await;
        answer.is_ok()
    }

    /// Make a code. The device that uses it opens the chat `open` first.
    pub async fn make_device_code(&self, open: Option<AgentSessionId>) -> Result<Code, OwnerError> {
        let body = Some(json!({ "open": open.map(|id| id.0) }));
        self.ask_owner(Method::POST, "/v1/devices/codes", body, LIMIT)
            .await
    }

    /// Make a code that only a machine can use.
    pub async fn make_machine_code(&self) -> Result<Code, OwnerError> {
        let body = Some(json!({ "machine": true }));
        self.ask_owner(Method::POST, "/v1/devices/codes", body, LIMIT)
            .await
    }

    /// End the code that ends at `ends_at`, or the request of the device that used it.
    pub async fn cancel_device_code(&self, ends_at: DateTime<Utc>) -> Result<(), OwnerError> {
        let body = Some(json!({ "ends_at": ends_at }));
        self.ask_owner::<Value>(Method::DELETE, "/v1/devices/codes", body, LIMIT)
            .await
            .map(drop)
    }

    /// Let the device in that shows `number`. Returns the name it got.
    pub async fn connect_device(
        &self,
        id: &str,
        number: u8,
        send: bool,
        name: &str,
    ) -> Result<String, OwnerError> {
        #[derive(Deserialize)]
        struct Answer {
            device: Device,
        }
        let path = format!("/v1/devices/{id}/decision");
        let body = Some(json!({ "number": number, "send": send, "name": name }));
        let answer: Answer = self.ask_owner(Method::POST, &path, body, LIMIT).await?;
        Ok(answer.device.name)
    }

    /// Say yes to the machine that shows `number`. The person there answers next.
    pub async fn connect_machine(
        &self,
        id: &str,
        number: u8,
        name: &str,
    ) -> Result<(), OwnerError> {
        let path = format!("/v1/devices/{id}/decision");
        let body = Some(json!({ "number": number, "name": name }));
        self.ask_owner::<Value>(Method::POST, &path, body, LIMIT)
            .await
            .map(drop)
    }

    pub async fn refuse_device(&self, id: &str) -> Result<(), OwnerError> {
        let path = format!("/v1/devices/{id}/decision");
        let body = Some(json!({ "refuse": true }));
        self.ask_owner::<Value>(Method::POST, &path, body, LIMIT)
            .await
            .map(drop)
    }

    pub async fn let_device_send(&self, id: &str, send: bool) -> Result<(), OwnerError> {
        let path = format!("/v1/devices/{id}");
        let body = Some(json!({ "send": send }));
        self.ask_owner::<Value>(Method::PATCH, &path, body, LIMIT)
            .await
            .map(drop)
    }

    /// Returns what the person still has to do.
    pub async fn remove_device(&self, id: &str) -> Result<Option<String>, OwnerError> {
        let path = format!("/v1/devices/{id}");
        let answer: Value = self
            .ask_owner(Method::DELETE, &path, None, REMOVE_LIMIT)
            .await?;
        Ok(answer["message"].as_str().map(String::from))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::shell::client::tests::read_http_request;

    async fn answering(status: &str, body: &str) -> (DaemonClient, tokio::task::JoinHandle<bool>) {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let client = DaemonClient::new(&format!("http://{address}")).unwrap();
        let reply = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            read_http_request(&mut socket).await;
            socket.write_all(reply.as_bytes()).await.is_ok()
        });
        (client, server)
    }

    fn key() -> tempfile::NamedTempFile {
        let key = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(key.path(), "test-operator-key").unwrap();
        key
    }

    #[tokio::test]
    async fn the_key_goes_to_no_other_computer() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let key = key();
        for address in [
            format!("http://192.0.2.1:{port}"),
            format!("http://studio.example.ts.net:{port}"),
            format!("http://localhost.example.com:{port}"),
            format!("http://127.0.0.1.example.com:{port}"),
            format!("http://0.0.0.0:{port}"),
            format!("http://127.0.0.1@studio.example.ts.net:{port}"),
        ] {
            let mut client = DaemonClient::new(&address).unwrap();
            client.owner_key = key.path().to_owned();
            // Each name leads to the listener, so a request would arrive there.
            let mut direct = reqwest::Client::builder().no_proxy();
            for name in [
                "studio.example.ts.net",
                "localhost.example.com",
                "127.0.0.1.example.com",
            ] {
                direct = direct.resolve(name, listener.local_addr().unwrap());
            }
            client.direct = direct.build().unwrap();
            let refused = client.devices().await.unwrap_err();
            assert_eq!(refused, OwnerError::Elsewhere, "{address}");
            let turn = client.post_for_person(&address).await.build().unwrap();
            assert!(!turn.headers().contains_key("x-ocean-operator"));
        }
        let arrived = tokio::time::timeout(Duration::from_millis(200), listener.accept());
        assert!(arrived.await.is_err());
    }

    #[tokio::test]
    async fn what_a_person_asks_for_proves_it_with_the_key() {
        let key = key();
        let mut client = DaemonClient::new("http://127.0.0.1:1").unwrap();
        let asked = async |client: &DaemonClient| {
            let request = client.post_for_person(client.base_url()).await;
            let request = request.build().unwrap();
            assert_eq!(request.method(), Method::POST);
            request.headers().get("x-ocean-operator").cloned()
        };
        assert_eq!(asked(&client).await, None, "without a key it is sent too");
        client.owner_key = key.path().to_owned();
        let expected = ocean_providers::read_operator_key(key.path()).unwrap();
        assert_eq!(asked(&client).await.unwrap(), expected.as_str());
    }

    #[tokio::test]
    async fn every_refusal_says_what_to_do() {
        let key = key();
        for (status, body, expected) in [
            (
                "404 Not Found",
                "",
                "Update it with ocean-update, or with ops/",
            ),
            (
                "405 Method Not Allowed",
                "",
                "This Ocean is too old for that.",
            ),
            (
                "403 Forbidden",
                r#"{"error":"operator_credential_invalid"}"#,
                "as the user who started it.",
            ),
            (
                "409 Conflict",
                r#"{"error":"signed_out","message":"Open Tailscale."}"#,
                "Open Tailscale.",
            ),
            ("500 Internal Server Error", "", "(500 Internal"),
            ("400 Bad Request", r#"{"error":"odd"}"#, "(odd)"),
            (
                "400 Bad Request",
                r#"{"error":"invalid_request"}"#,
                "This Ocean is too old for that.",
            ),
            ("200 OK", "[]", "does not know"),
        ] {
            let (mut client, server) = answering(status, body).await;
            client.owner_key = key.path().to_owned();
            let told = client.devices().await.unwrap_err().to_string();
            assert!(told.contains(expected), "{status}: {told}");
            assert!(server.await.unwrap());
        }
        let mut client = DaemonClient::new("http://127.0.0.1:1").unwrap();
        client.owner_key = key.path().to_owned();
        assert_eq!(client.devices().await.unwrap_err(), OwnerError::NoAnswer);
        client.owner_key = key.path().with_extension("missing");
        assert_eq!(client.devices().await.unwrap_err(), OwnerError::NoKey);
    }

    #[tokio::test]
    async fn any_answer_is_a_visit() {
        let (client, server) = answering("403 Forbidden", "").await;
        assert!(client.visit(client.base_url(), LIMIT).await);
        assert!(server.await.unwrap());
        let nobody = DaemonClient::new("http://127.0.0.1:1").unwrap();
        assert!(!nobody.visit(nobody.base_url(), LIMIT).await);
    }
}
