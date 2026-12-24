//! Browser errors split into retryable (transient CDP/page faults the agent can
//! retry) and fatal (Chrome missing / failed to launch) so callers map them
//! onto tool errors vs hard failures.

use thiserror::Error;

#[derive(Debug, Error)]
pub enum BrowserError {
    #[error("chrome could not be launched: {0}")]
    Launch(String),
    #[error("this browser was closed; try again to open a new one")]
    Closed,
    #[error("no active page/tab")]
    NoPage,
    #[error("navigation failed: {0}")]
    Navigation(String),
    #[error("cdp call failed: {0}")]
    Cdp(String),
    #[error("{0}")]
    InvalidKey(String),
    #[error("element not found: {0}")]
    ElementNotFound(String),
    #[error("page changed since it was read; call browser_read_page again and use the new ref")]
    StaleRef,
    #[error("ref matches {1} elements: {0}; call browser_read_page again and use one of its refs")]
    AmbiguousRef(String, usize),
    #[error("this ref is from tab {0}; pass it as `tab`")]
    RefOfTab(String),
    #[error("no tab {0}; browser_list_tabs names those that are open")]
    NoTab(String),
    #[error("`from` names no reading that is still kept, as each tab keeps its last one; call browser_read_page without it")]
    ReadingOver,
    #[error("invalid `find`: {0}")]
    InvalidFind(String),
    #[error("screenshot too large to send ({0} bytes after shrinking); try full_page=false or read the page as text")]
    ScreenshotTooLarge(usize),
    #[error("cannot put downloads there: {0}")]
    DownloadDir(String),
    #[error("nothing is captured; call browser_capture_network first")]
    NoCapture,
    #[error("no body: {0}")]
    NoBody(String),
    #[error("timeout: {0}")]
    Timeout(String),
}

impl BrowserError {
    /// Whether the agent should be told it may retry. Launch failures are fatal;
    /// everything else is a transient page-state issue.
    pub fn retryable(&self) -> bool {
        !matches!(self, BrowserError::Launch(_))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_is_fatal() {
        assert!(!BrowserError::Launch("chrome missing".into()).retryable());
    }

    #[test]
    fn transient_variants_are_retryable() {
        assert!(BrowserError::Closed.retryable());
        assert!(BrowserError::NoPage.retryable());
        assert!(BrowserError::Navigation("net error".into()).retryable());
        assert!(BrowserError::Cdp("target closed".into()).retryable());
        assert!(BrowserError::ElementNotFound("button".into()).retryable());
        assert!(BrowserError::Timeout("30s elapsed".into()).retryable());
    }

    #[test]
    fn display_strings() {
        assert_eq!(
            BrowserError::Launch("no binary".into()).to_string(),
            "chrome could not be launched: no binary"
        );
        assert_eq!(BrowserError::NoPage.to_string(), "no active page/tab");
    }
}
