use regex::bytes::Regex;

use super::{matching_line, regex, Seen, Wait};
use crate::tools::web_fetch::fetch_as_tool;

/// Asks an address whether what a [`Wait`] is about has happened.
pub struct Page {
    url: String,
    pattern: Option<Regex>,
    last: String,
}

impl Page {
    pub fn new(wait: &Wait) -> Result<Self, String> {
        Ok(Self {
            url: wait.target.clone().unwrap_or_default(),
            pattern: wait.pattern.as_deref().map(regex).transpose()?,
            last: String::new(),
        })
    }

    /// Ask once. An address that does not answer yet is what somebody waits for, so that
    /// is no error.
    pub async fn look(&mut self) -> Option<Seen> {
        let page = match fetch_as_tool(&self.url).await {
            Ok(page) => page,
            Err(error) => {
                self.last = format!("The last try failed: {error}.");
                return None;
            }
        };
        let status = page.status;
        let line = match &self.pattern {
            // A page about an error can have the pattern too, because it names the address.
            _ if !status.is_success() => None,
            Some(pattern) => matching_line(&page.body, pattern),
            None => Some(String::new()),
        };
        self.last = format!("The last answer was {status}.");
        let how = match &self.pattern {
            Some(_) => "the page has such a line".into(),
            None => format!("the address answers with {status}"),
        };
        line.map(|line| Seen::happened(how, line))
    }

    /// Why it has not happened yet.
    pub fn last(&self) -> &str {
        &self.last
    }
}

pub(super) fn is_address(text: &str) -> bool {
    let url = reqwest::Url::parse(text);
    url.is_ok_and(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.username().is_empty()
            && url.password().is_none()
    })
}

#[cfg(test)]
mod tests;
