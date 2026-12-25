//! Signing in to a tool server in the browser, as MCP 2025-06-18 and 2025-03-26
//! describe it: ask the server who signs people in for it (RFC 9728), ask that
//! sign-in server for its addresses (RFC 8414), introduce Ocean to it (RFC 7591)
//! unless the settings have a `client_id`, let the owner agree in the browser, and
//! exchange the code that comes back (with PKCE, RFC 7636) for a login that is
//! meant for this one server (RFC 8707).
//!
//! The tool server chooses the addresses asked here, so they have to be HTTPS,
//! and no redirect is followed. Only a server on this machine may name addresses
//! on this machine, and those may be HTTP: a server elsewhere must not make Ocean
//! call the services here.

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use ocean_oauth::{pkce, BindSpec, CallbackResult, CallbackServer, PastedCallback};
use reqwest::header::{HeaderMap, ACCEPT, WWW_AUTHENTICATE};
use reqwest::{StatusCode, Url};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use super::{answer_to, http_client, request_tokens, Answer, Client, Grant, Login, Logins};
use crate::client::PROTOCOL_VERSION;
use crate::config::McpServerConfig;
use crate::result::token;

/// How long the owner has to agree.
const CONSENT_WAIT: Duration = Duration::from_secs(300);

/// A sign-in that waits for the owner's consent.
pub struct SignIn {
    /// The page to open in the owner's browser.
    pub authorize_url: String,
    /// The host of that page. The tool server chose it, so show it to the owner.
    pub host: String,
    /// The address of the tool server, as its entry has it.
    pub(crate) address: String,
    /// Once this is cancelled, no login is saved.
    pub(crate) given_up: CancellationToken,
    callback: CallbackServer,
    verifier: String,
    /// The sign-in server names itself in the callback (RFC 9207).
    names_itself: bool,
    /// The login to save, still without its tokens.
    grant: Grant,
    login: Login,
    signed_in: Arc<Notify>,
}

impl SignIn {
    /// Ask everybody but the owner. `signed_in` is told when the login is saved.
    pub(crate) async fn begin(
        config: &McpServerConfig,
        logins: &Logins,
        signed_in: Arc<Notify>,
    ) -> Result<Self> {
        let address = config
            .address()
            .context("it is a program and takes its login from its `env`")?;
        ensure!(!config.has_login(), "its settings already hold a login");
        let server = Url::parse(address.trim()).context("its address cannot be read")?;
        let tool_server = ToolServer {
            http: http_client()?,
            address: server,
        };
        ensure!(
            tool_server.may_name(&tool_server.address),
            "a login only goes to an https:// address"
        );
        logins.check()?;
        let found = tool_server.sign_in_server().await?;
        let mut page = tool_server.named(&found.at.authorization_endpoint)?;
        let token_endpoint = tool_server.named(&found.at.token_endpoint)?;
        let state = pkce::generate_state();
        let pkce = pkce::generate();
        let callback = CallbackServer::bind(
            &BindSpec {
                callback_path: "/callback".into(),
                preferred_port: config.callback_port.map_or(0, |port| port.get()),
                // A sign-in server may know Ocean by exactly this address.
                allow_fallback: false,
                fixed_redirect_uri: None,
                redirect_host: "localhost".into(),
                label: config.name.clone(),
            },
            state.clone(),
        )
        .await?;
        let scope = if config.scopes.is_empty() {
            found.scope.clone()
        } else {
            Some(config.scopes.join(" "))
        };
        let redirect_uri = &callback.redirect_uri;
        let client = match &config.client_id {
            Some(id) => Client {
                id: id.clone(),
                secret: None,
            },
            None => {
                let register = tool_server.register(&found.at, redirect_uri, scope.as_deref());
                register.await?
            }
        };
        page.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &client.id)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("state", &state)
            .append_pair("code_challenge", &pkce.challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("resource", &found.resource)
            .extend_pairs(scope.map(|scope| ("scope", scope)));
        Ok(Self {
            host: page.host_str().unwrap_or_default().into(),
            authorize_url: page.into(),
            address: address.into(),
            given_up: CancellationToken::new(),
            callback,
            verifier: pkce.verifier,
            names_itself: found.at.authorization_response_iss_parameter_supported,
            grant: Grant {
                token_endpoint: token_endpoint.into(),
                issuer: found.at.issuer,
                resource: found.resource,
                client,
                access: String::new(),
                refresh: None,
                expires: None,
            },
            login: logins.place(&tool_server.address),
            signed_in,
        })
    }

    /// For an owner whose browser runs on another machine: it ends at an address
    /// on `localhost` that shows nothing, and this takes that address.
    pub fn pasted(&self) -> PastedCallback {
        self.callback.pasted()
    }

    /// Wait up to 5 minutes for the owner's consent, then save the login. The
    /// tool server is connected to at once.
    pub async fn finish(mut self) -> Result<()> {
        let consent = tokio::time::timeout(CONSENT_WAIT, self.callback.next_result());
        let consent = consent
            .await
            .context("nobody agreed in the browser within 5 minutes")??;
        let (code, iss) = match consent {
            CallbackResult::Ok { code, iss, .. } => (code, iss),
            CallbackResult::Err(why) => {
                let why: String = why.chars().take(200).collect();
                bail!("the sign-in page answered {why:?}");
            }
        };
        ensure!(
            iss.map_or(!self.names_itself, |iss| iss == self.grant.issuer),
            "the answer came from another sign-in server"
        );
        let form = [
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", &self.callback.redirect_uri),
            ("code_verifier", &self.verifier),
            ("resource", &self.grant.resource),
        ];
        let answer = request_tokens(&self.grant.token_endpoint, &self.grant.client, &form);
        let tokens = match answer.await? {
            Answer::Granted(tokens) => tokens,
            Answer::Refused(error) => bail!("the sign-in server refused the login: {error}"),
        };
        let grant = Grant {
            access: tokens.access,
            refresh: tokens.refresh,
            expires: tokens.expires,
            ..self.grant
        };
        self.login.save(grant, self.given_up).await?;
        self.signed_in.notify_one();
        Ok(())
    }
}

/// What a tool server says about itself (RFC 9728, 2).
#[derive(Deserialize)]
struct ProtectedResource {
    resource: String,
    #[serde(default)]
    authorization_servers: Vec<String>,
    scopes_supported: Option<Vec<String>>,
}

/// What a sign-in server says about itself (RFC 8414, 2).
#[derive(Deserialize)]
struct AuthorizationServer {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    registration_endpoint: Option<String>,
    #[serde(default)]
    code_challenge_methods_supported: Vec<String>,
    token_endpoint_auth_methods_supported: Option<Vec<String>>,
    #[serde(default)]
    authorization_response_iss_parameter_supported: bool,
}

struct Found {
    at: AuthorizationServer,
    resource: String,
    scope: Option<String>,
}

/// The tool server to sign in to, and what it may lead Ocean to.
struct ToolServer {
    http: reqwest::Client,
    address: Url,
}

impl ToolServer {
    /// Find out who signs people in for this server, and for what.
    async fn sign_in_server(&self) -> Result<Found> {
        let asked = json!({"jsonrpc": "2.0", "id": 1, "method": "ping"});
        let request = self.http.post(self.address.clone()).json(&asked);
        let refused = request
            .header(ACCEPT, "application/json, text/event-stream")
            .send()
            .await
            .map_err(reqwest::Error::without_url)
            .context("it could not be reached")?;
        let wants_login = refused.status() == StatusCode::UNAUTHORIZED;
        let named = challenge(refused.headers(), "resource_metadata");
        let scope = challenge(refused.headers(), "scope");
        let Some(described) = self.description(named.as_deref()).await? else {
            ensure!(
                wants_login && named.is_none(),
                "it does not say who signs people in for it"
            );
            // Version 2025-03-26: the server itself does, at fixed addresses if it
            // describes no others.
            let issuer = self.address.origin().ascii_serialization();
            let at = |path: &str| format!("{issuer}{path}");
            let usual = || AuthorizationServer {
                issuer: issuer.clone(),
                authorization_endpoint: at("/authorize"),
                token_endpoint: at("/token"),
                registration_endpoint: Some(at("/register")),
                code_challenge_methods_supported: Vec::new(),
                token_endpoint_auth_methods_supported: None,
                authorization_response_iss_parameter_supported: false,
            };
            return Ok(Found {
                at: self.metadata_of(&issuer).await?.unwrap_or_else(usual),
                resource: trimmed(&self.address).as_str().trim_end_matches('/').into(),
                scope,
            });
        };
        let issuer = described.authorization_servers.first();
        let issuer = issuer.context("it does not say who signs people in for it")?;
        let at = self.metadata_of(issuer).await?;
        let everything = described.scopes_supported.map(|all| all.join(" "));
        Ok(Found {
            at: at.context("its sign-in server does not describe itself")?,
            resource: described.resource,
            scope: scope.or(everything).filter(|scope| !scope.is_empty()),
        })
    }

    /// The server's description of itself, at the address it named or else at the
    /// two usual ones.
    async fn description(&self, named: Option<&str>) -> Result<Option<ProtectedResource>> {
        const NAME: &str = "oauth-protected-resource";
        let mut root = self.address.clone();
        root.set_path("/");
        root.set_query(None);
        let places = match named {
            Some(named) => vec![self.named(named)?],
            None => vec![well_known(&self.address, NAME), well_known(&root, NAME)],
        };
        for place in places {
            let Some(found) = self.metadata::<ProtectedResource>(&place).await? else {
                continue;
            };
            // Section 3.3: it has to describe the server that was asked, or else
            // what stands at exactly this address, if the server is part of that.
            // Otherwise it could ask for a login that opens another server.
            let described = Url::parse(&found.resource).is_ok_and(|resource| {
                trimmed(&resource) == trimmed(&self.address)
                    || contains(&resource, &self.address)
                        && trimmed(&well_known(&resource, NAME)) == trimmed(&place)
            });
            ensure!(described, "it asks for a login that is for another server");
            return Ok(Some(found));
        }
        Ok(None)
    }

    /// The sign-in server's description of itself. None if it has none.
    async fn metadata_of(&self, issuer: &str) -> Result<Option<AuthorizationServer>> {
        let url = self.named(issuer)?;
        ensure!(
            url.query().is_none() && url.fragment().is_none(),
            "the name of its sign-in server is not valid"
        );
        let url = trimmed(&url);
        // Section 5: sign-in servers for OpenID Connect may have it only here.
        let mut openid = url.clone();
        let path = url.path().trim_end_matches('/');
        openid.set_path(&format!("{path}/.well-known/openid-configuration"));
        for place in [well_known(&url, "oauth-authorization-server"), openid] {
            let Some(found) = self.metadata::<AuthorizationServer>(&place).await? else {
                continue;
            };
            // Section 3.3. Some name themselves with a slash at the end only here.
            ensure!(
                found.issuer.trim_end_matches('/') == issuer.trim_end_matches('/'),
                "its sign-in server says that it is another one"
            );
            ensure!(
                found
                    .code_challenge_methods_supported
                    .iter()
                    .any(|method| method == "S256"),
                "its sign-in server does not protect the code it hands out (PKCE)"
            );
            return Ok(Some(found));
        }
        Ok(None)
    }

    /// Introduce Ocean to the sign-in server (RFC 7591).
    async fn register(
        &self,
        at: &AuthorizationServer,
        redirect_uri: &str,
        scope: Option<&str>,
    ) -> Result<Client> {
        #[derive(Deserialize)]
        struct Registered {
            client_id: String,
            client_secret: Option<String>,
            token_endpoint_auth_method: Option<String>,
        }
        let endpoint = at.registration_endpoint.as_deref().context(
            "its sign-in server does not take up new programs by itself; register Ocean there \
             and put its id into `client_id`",
        )?;
        let methods = at.token_endpoint_auth_methods_supported.as_deref();
        let method = match methods {
            Some(methods) if !methods.iter().any(|method| method == "none") => "client_secret_post",
            _ => "none",
        };
        let mut ocean = json!({
            "client_name": "Ocean",
            "redirect_uris": [redirect_uri],
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": method,
        });
        if let Some(scope) = scope {
            ocean["scope"] = scope.into();
        }
        let request = self.http.post(self.named(endpoint)?).json(&ocean);
        let (status, body) = answer_to(request).await?;
        let known = serde_json::from_str::<Registered>(&body)
            .ok()
            .filter(|_| status.is_success())
            .with_context(|| format!("its sign-in server did not register Ocean ({status})"))?;
        let method = known
            .token_endpoint_auth_method
            .as_deref()
            .unwrap_or(method);
        let secret = match method {
            "none" => None,
            "client_secret_post" => Some(
                known
                    .client_secret
                    .context("its sign-in server registered Ocean without its secret")?,
            ),
            other => bail!(
                "its sign-in server wants Ocean to prove itself with `{}`",
                token(other)
            ),
        };
        Ok(Client {
            id: known.client_id,
            secret,
        })
    }

    /// One of the JSON documents that describe a server. None if there is none.
    async fn metadata<T: DeserializeOwned>(&self, place: &Url) -> Result<Option<T>> {
        let request = self.http.get(place.clone());
        let request = request.header("MCP-Protocol-Version", PROTOCOL_VERSION);
        let (status, body) = answer_to(request).await?;
        ensure!(
            !status.is_server_error(),
            "the sign-in server answered with status {status}"
        );
        // Some servers answer every address with a page.
        let found = status == StatusCode::OK;
        Ok(found.then(|| serde_json::from_str(&body).ok()).flatten())
    }

    /// An address that the tool server or its sign-in server gave.
    fn named(&self, url: &str) -> Result<Url> {
        let url = Url::parse(url).ok().filter(|url| self.may_name(url));
        url.context("it names an address for the sign-in that Ocean does not use")
    }

    fn may_name(&self, url: &Url) -> bool {
        let safe = match url.scheme() {
            "https" => !is_here(url) || is_here(&self.address),
            "http" => is_here(url) && is_here(&self.address),
            _ => false,
        };
        safe && url.username().is_empty() && url.password().is_none()
    }
}

/// Whether an address is on this machine.
fn is_here(url: &Url) -> bool {
    let host = url.host_str().unwrap_or_default().trim_end_matches('.');
    let ip = host.trim_matches(['[', ']']).parse::<IpAddr>();
    ip.map_or(host == "localhost" || host.ends_with(".localhost"), |ip| {
        ip.to_canonical().is_loopback() || ip.is_unspecified()
    })
}

/// The address that describes `url`: its path with `/.well-known/<name>` before.
fn well_known(url: &Url, name: &str) -> Url {
    let path = if url.path() == "/" { "" } else { url.path() };
    let mut place = url.clone();
    place.set_path(&format!("/.well-known/{name}{path}"));
    place
}

/// Without the slash at the end and the fragment, for which servers differ
/// between what they are called and what they call themselves.
fn trimmed(url: &Url) -> Url {
    let mut trimmed = url.clone();
    trimmed.set_path(url.path().trim_end_matches('/'));
    trimmed.set_fragment(None);
    trimmed
}

/// Whether `address` is on the same server as `whole` and at or below its path.
fn contains(whole: &Url, address: &Url) -> bool {
    let below = address
        .path()
        .strip_prefix(whole.path().trim_end_matches('/'));
    whole.origin() == address.origin()
        && whole.query().is_none()
        && below.is_some_and(|below| below.is_empty() || below.starts_with('/'))
}

/// A parameter of the challenges in `WWW-Authenticate` (RFC 9110, 11.6.1).
fn challenge(headers: &HeaderMap, name: &str) -> Option<String> {
    let challenges = headers.get_all(WWW_AUTHENTICATE).iter();
    challenges
        .filter_map(|value| value.to_str().ok())
        .find_map(|value| parameter(value, name))
}

fn parameter(mut rest: &str, name: &str) -> Option<String> {
    while let Some((before, after)) = rest.split_once('=') {
        let key = before.trim_end().rsplit([' ', '\t', ',']).next()?;
        let after = after.trim_start();
        let value;
        (value, rest) = match after.strip_prefix('"') {
            Some(quoted) => unquote(quoted),
            None => {
                let end = after.find([' ', '\t', ',']).unwrap_or(after.len());
                (after[..end].to_string(), &after[end..])
            }
        };
        if key.eq_ignore_ascii_case(name) {
            return Some(value);
        }
    }
    None
}

/// The text up to the closing quote, and what comes after that.
fn unquote(quoted: &str) -> (String, &str) {
    let mut text = String::new();
    let mut chars = quoted.char_indices();
    while let Some((at, c)) = chars.next() {
        match c {
            '"' => return (text, &quoted[at + 1..]),
            '\\' => text.extend(chars.next().map(|(_, escaped)| escaped)),
            c => text.push(c),
        }
    }
    (text, "")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    #[test]
    fn a_challenge_is_read_whatever_stands_around_it() {
        let value = r#"Negotiate abc==, Basic realm="a, resource_metadata=\"x\"", Bearer error="e",
            Resource_Metadata = "https://a.test/m?x=1", scope=read"#;
        let read = |name| parameter(value, name);
        assert_eq!(read("resource_metadata").unwrap(), "https://a.test/m?x=1");
        assert_eq!(read("scope").as_deref(), Some("read"));
        assert_eq!(read("realm").unwrap(), r#"a, resource_metadata="x""#);
        assert_eq!(read("missing"), None);
        for broken in ["", "=", "Bearer scope", "Bearer x=\"", "Bearer x=\"\\"] {
            assert_eq!(parameter(broken, "scope"), None, "{broken}");
        }
    }

    #[test]
    fn a_server_elsewhere_can_name_only_https_addresses_elsewhere() {
        let server = |address| ToolServer {
            http: http_client().unwrap(),
            address: url(address),
        };
        let (remote, local) = (
            server("https://tools.test/mcp"),
            server("http://127.0.0.1:4000/mcp"),
        );
        for (address, for_remote, for_local) in [
            ("https://login.test/token", true, true),
            ("http://login.test/token", false, false),
            ("http://127.0.0.1:4780/v1", false, true),
            ("http://localhost./", false, true),
            ("https://a.localhost/", false, true),
            ("https://[::ffff:127.0.0.1]/", false, true),
            ("https://0.0.0.0/", false, true),
            ("https://github.test@login.test/", false, false),
            ("file:///etc/passwd", false, false),
            ("javascript:alert(1)", false, false),
        ] {
            assert_eq!(remote.named(address).is_ok(), for_remote, "{address}");
            assert_eq!(local.named(address).is_ok(), for_local, "{address}");
        }
    }

    #[test]
    fn a_description_stands_where_the_standard_puts_it() {
        for (address, place) in [
            ("https://a.test", "https://a.test/.well-known/n"),
            ("https://a.test/", "https://a.test/.well-known/n"),
            ("https://a.test/mcp/", "https://a.test/.well-known/n/mcp/"),
            ("https://a.test/m?p=1", "https://a.test/.well-known/n/m?p=1"),
        ] {
            assert_eq!(well_known(&url(address), "n"), url(place));
        }
        let address = url("https://a.test/team/mcp?p=1");
        for (whole, holds) in [
            ("https://a.test", true),
            ("https://a.test/team/", true),
            ("https://a.test/team/mcp", true),
            ("https://a.test/tea", false),
            ("https://a.test/team?p=1", false),
            ("https://a.test:8443", false),
            ("https://b.test", false),
        ] {
            assert_eq!(contains(&url(whole), &address), holds, "{whole}");
        }
    }
}
