//! Reads GitHub with the login of its command-line program `gh`, so that the
//! views also show private repositories while Ocean holds no token.

use std::{path::Path, process::Stdio};

use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use ocean_spawn::{Group, Purpose};
use reqwest::Url;
use tokio::io::AsyncReadExt;

use super::{ApiError, ACCEPT, API_VERSION, GITHUB_ORIGIN, MAX_UPSTREAM_BYTES};

/// Far more than the header lines of an answer have.
const MAX_HEADER_BYTES: usize = 64 * 1024;

/// One GET. The caller sets the time limit: dropping this ends the program.
pub(super) async fn get(
    program: &Path,
    path: &str,
    query: &[(&str, String)],
) -> Result<(StatusCode, HeaderMap, Vec<u8>), ApiError> {
    let mut url =
        Url::parse(&format!("{GITHUB_ORIGIN}{path}")).map_err(|_| ApiError::internal())?;
    let mut target = path.to_owned();
    if !query.is_empty() {
        url.query_pairs_mut().extend_pairs(query);
        target = format!("{path}?{}", url.query().unwrap_or_default());
    }
    let mut command = tokio::process::Command::from(ocean_spawn::command(program, Purpose::Probe));
    command
        .args(["api", "--method", "GET", "--hostname", "github.com"])
        .args(["--include", "--header", &format!("Accept: {ACCEPT}")])
        .args(["--header", &format!("X-GitHub-Api-Version: {API_VERSION}")])
        .arg(target)
        // Only the login that the owner gave to `gh`, and an answer without colors.
        .env_remove("GH_TOKEN")
        .env_remove("GITHUB_TOKEN")
        .env_remove("GH_DEBUG")
        .env_remove("GH_FORCE_TTY")
        .env_remove("CLICOLOR_FORCE")
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let (mut child, mut group) = Group::start(&mut command).map_err(|_| no_answer())?;
    let limit = MAX_HEADER_BYTES + MAX_UPSTREAM_BYTES + 1;
    let stdout = child.stdout.take().ok_or_else(no_answer)?;
    let mut stdout = stdout.take(limit as u64);
    let mut bytes = Vec::new();
    if stdout
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| no_answer())?
        == limit
    {
        return Err(ApiError::response_too_large());
    }
    // It also ends badly when GitHub refuses, and the answer says that better.
    child.wait().await.map_err(|_| no_answer())?;
    group.disarm();
    let (status, headers, body) = answer(&bytes).ok_or_else(no_answer)?;
    if body.len() > MAX_UPSTREAM_BYTES {
        return Err(ApiError::response_too_large());
    }
    Ok((status, headers, body.to_vec()))
}

/// What `gh api --include` prints: a status line, the headers, an empty line and
/// the body.
fn answer(printed: &[u8]) -> Option<(StatusCode, HeaderMap, &[u8])> {
    let mut rest = printed;
    let mut next_line = || {
        let end = rest.iter().position(|byte| *byte == b'\n')?;
        let line = std::str::from_utf8(&rest[..end]).ok()?.trim_end();
        rest = &rest[end + 1..];
        Some(line)
    };
    let status = next_line()?.strip_prefix("HTTP/")?.split(' ').nth(1)?;
    let status = StatusCode::from_bytes(status.as_bytes()).ok()?;
    let mut headers = HeaderMap::new();
    loop {
        let line = next_line()?;
        if line.is_empty() {
            break;
        }
        let (name, value) = line.split_once(':')?;
        if let (Ok(name), Ok(value)) = (
            HeaderName::try_from(name),
            HeaderValue::from_str(value.trim()),
        ) {
            headers.append(name, value);
        }
    }
    Some((status, headers, rest))
}

fn no_answer() -> ApiError {
    ApiError::local(
        StatusCode::BAD_GATEWAY,
        "github_error",
        "The GitHub CLI gave no answer; is `gh` installed and logged in?",
    )
}

#[cfg(all(test, unix))]
mod tests;
