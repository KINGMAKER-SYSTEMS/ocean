//! Typed resource URIs behind the existing `read`/`write`/`edit` tools (RS01).
//!
//! A resource URI (`artifact://<id>`, `skill://<name>`, and in future
//! `session://`, `worker://`, `pr://`) is parsed here into a [`ResourceUri`]
//! **before** any tool performs I/O with it. Resolution then goes through a
//! [`ResourceResolver`] chosen by the declared resource type, so a tool never
//! decides by string prefix what a path means.
//!
//! This is a routing contract, **not a filesystem sandbox**. URI syntax decides
//! *which authority* owns a reference; it never grants access to anything. The
//! artifact resolver still consults the session-scoped store, and an
//! unregistered scheme is an error rather than a fall-through to disk or a
//! shell: a `read` of `skill://x` or `https://host/etc/passwd` must not quietly
//! become a relative file read against the session cwd.
//!
//! Adapted from the typed-URL routing model (`InternalUrlRouter`,
//! `internal-urls/parse.ts`, `internal-urls/types.ts`) of the MIT-licensed
//! `can1357/oh-my-pi` at `b883264655a1e9594fbefa44dedfa4a58db876fb`
//! (`packages/coding-agent/src/internal-urls/`). Only the bounded parser and the
//! resolver-registration shape are ported; OMP's process-global handler
//! registry, MCP resource fallback, selector peeling and write policies are not.
//! The implementation is Ocean-authored Rust. See `NOTICE.md` (Oh My Pi).

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

/// Resource types Ocean's tools can address by URI. A scheme maps to exactly
/// one type, and the type — not the spelling — decides who resolves it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ResourceKind {
    /// A spilled tool output held in the session artifact store.
    Artifact,
    /// A persisted agent session transcript.
    Session,
    /// An extension-owned worker handle.
    Worker,
    /// A discovered skill document.
    Skill,
    /// A pull request on a forge.
    PullRequest,
}

impl ResourceKind {
    /// Canonical lowercase scheme, without `://`.
    pub fn scheme(self) -> &'static str {
        match self {
            ResourceKind::Artifact => "artifact",
            ResourceKind::Session => "session",
            ResourceKind::Worker => "worker",
            ResourceKind::Skill => "skill",
            ResourceKind::PullRequest => "pr",
        }
    }
}

impl fmt::Display for ResourceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.scheme())
    }
}

/// How a tool may use a resolved resource. Support is declared per resource
/// type at registration and is explicit: nothing is writable by default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResourceAccess {
    pub read: bool,
    pub write: bool,
}

impl ResourceAccess {
    pub const READ_ONLY: ResourceAccess = ResourceAccess {
        read: true,
        write: false,
    };
    pub const READ_WRITE: ResourceAccess = ResourceAccess {
        read: true,
        write: true,
    };
}

/// Which operation a tool is attempting on a resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceOp {
    Read,
    Write,
}

impl fmt::Display for ResourceOp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ResourceOp::Read => "read",
            ResourceOp::Write => "write",
        })
    }
}

/// Longest accepted URI, in bytes. Every supported resource type addresses an
/// opaque token; anything longer is malformed, not a slow path.
const MAX_URI_BYTES: usize = 512;

/// Longest accepted opaque id segment.
const MAX_ID_BYTES: usize = 128;

/// A parsed resource URI: a declared resource type plus validated segments.
///
/// The authority segment is an opaque id and never interpreted as a path:
/// `..`, `/`, `%2e`, or a Windows drive are rejected at parse time so a
/// reference can never be mistaken for, or rewritten into, a filesystem path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceUri {
    pub kind: ResourceKind,
    /// The opaque authority token (an artifact id, a session id, …).
    pub id: String,
    /// Remaining `/`-separated segments after the id, each individually
    /// validated (for example a `pr://` sub-document such as `diff`).
    pub path: Vec<String>,
}

impl fmt::Display for ResourceUri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}://{}", self.kind, self.id)?;
        for segment in &self.path {
            write!(f, "/{segment}")?;
        }
        Ok(())
    }
}

/// Why a reference did not parse as a typed resource URI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UriError {
    /// The reference carries a `scheme://` shape but no resource type claims
    /// that scheme. Never falls through to a path or shell.
    UnknownScheme(String),
    /// Empty authority (`scheme://`), a missing id, or a `/` where the id
    /// should be.
    MissingId,
    /// Percent-encoding anywhere in the URI. Ids are opaque ASCII tokens; an
    /// escape is an attempt to smuggle a reserved character.
    Encoded,
    /// `.` or `..` path segments, or a segment containing a path separator.
    Traversal,
    /// A character outside the accepted id/segment alphabet.
    InvalidCharacter(char),
    /// More than [`MAX_ID_BYTES`] bytes in the id or one segment.
    IdTooLong,
    /// More than [`MAX_URI_BYTES`] bytes overall.
    UriTooLong,
    /// More path segments after the id than the resource type accepts.
    TooDeep,
    /// A trailing `/` or `//`, which would name an empty segment.
    EmptySegment,
}

impl fmt::Display for UriError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            UriError::UnknownScheme(scheme) => write!(
                f,
                "unknown resource scheme {scheme}:// (supported: {})",
                supported_schemes()
            ),
            UriError::MissingId => f.write_str("resource URI has no id"),
            UriError::Encoded => f.write_str("resource URIs must not be percent-encoded"),
            UriError::Traversal => f.write_str("resource URIs must not contain path traversal"),
            UriError::InvalidCharacter(c) => {
                write!(f, "resource URIs must not contain {c:?}")
            }
            UriError::IdTooLong => write!(f, "resource URI id exceeds {MAX_ID_BYTES} bytes"),
            UriError::UriTooLong => write!(f, "resource URI exceeds {MAX_URI_BYTES} bytes"),
            UriError::TooDeep => f.write_str("resource URI has too many path segments"),
            UriError::EmptySegment => f.write_str("resource URI has an empty path segment"),
        }
    }
}

impl std::error::Error for UriError {}

/// Opaque-token alphabet: ASCII letters, digits, `-`, `_`, and `.`. A leading
/// digit is allowed (artifact ids are `a<nonce>-<seq>`; a session id may be
/// numeric). `.` is allowed only inside a token, never as a whole segment.
fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')
}

fn supported_schemes() -> &'static str {
    "artifact://, session://, worker://, skill://, pr://"
}

/// The maximum number of path segments a resource type accepts after its id.
/// Artifact, session and worker resources name exactly one opaque token; a
/// skill may name a document inside the skill; a PR may name one sub-document.
fn max_path_segments(kind: ResourceKind) -> usize {
    match kind {
        ResourceKind::Artifact | ResourceKind::Session | ResourceKind::Worker => 0,
        ResourceKind::Skill => 8,
        ResourceKind::PullRequest => 2,
    }
}

/// Outcome of classifying a model-supplied reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reference {
    /// A typed resource URI of a registered resource type.
    Resource(ResourceUri),
    /// Not resource-shaped; an ordinary filesystem path for the tool's normal
    /// path handling.
    Path,
    /// Resource-shaped but unusable. Carries the original text so the error
    /// names exactly what the model supplied.
    Invalid { raw: String, reason: UriError },
}

/// Split a hierarchical `scheme://rest` reference into its lowercased scheme
/// and the remainder, or `None` when the reference is not hierarchical.
fn split_scheme(raw: &str) -> Option<(&str, &str)> {
    let (scheme, rest) = raw.split_once("://")?;
    let mut chars = scheme.chars();
    let first = chars.next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) {
        return None;
    }
    Some((scheme, rest))
}

fn kind_for_scheme(scheme: &str) -> Option<ResourceKind> {
    const KINDS: [ResourceKind; 5] = [
        ResourceKind::Artifact,
        ResourceKind::Session,
        ResourceKind::Worker,
        ResourceKind::Skill,
        ResourceKind::PullRequest,
    ];
    KINDS
        .into_iter()
        .find(|k| k.scheme().eq_ignore_ascii_case(scheme))
}

/// Classify a model-supplied reference.
///
/// - No `scheme://` prefix → [`Reference::Path`].
/// - A `scheme://` prefix whose scheme is not a declared resource type →
///   [`Reference::Invalid`] with [`UriError::UnknownScheme`]. This is the
///   load-bearing arm: an unknown scheme must be reported, never treated as a
///   relative path. A single-letter scheme is a Windows drive (`C://x`) and
///   stays a path.
/// - A declared scheme → validated [`ResourceUri`], or [`Reference::Invalid`]
///   naming the first defect.
pub fn classify(raw: &str) -> Reference {
    let Some((scheme, _)) = split_scheme(raw) else {
        return Reference::Path;
    };
    let Some(kind) = kind_for_scheme(scheme) else {
        // A Windows drive spelled with `//` is a path, not a resource.
        if scheme.len() == 1 && scheme.as_bytes()[0].is_ascii_alphabetic() {
            return Reference::Path;
        }
        return Reference::Invalid {
            raw: raw.to_string(),
            reason: UriError::UnknownScheme(scheme.to_ascii_lowercase()),
        };
    };
    match parse(raw, kind) {
        Ok(uri) => Reference::Resource(uri),
        Err(reason) => Reference::Invalid {
            raw: raw.to_string(),
            reason,
        },
    }
}

/// Parse a reference already known to carry `kind`'s scheme.
fn parse(raw: &str, kind: ResourceKind) -> Result<ResourceUri, UriError> {
    if raw.len() > MAX_URI_BYTES {
        return Err(UriError::UriTooLong);
    }
    let (_, rest) = split_scheme(raw).ok_or(UriError::MissingId)?;
    if rest.contains('%') {
        return Err(UriError::Encoded);
    }
    // A `?query` or `#fragment` is selector syntax Ocean does not accept.
    if let Some(c) = rest.chars().find(|c| matches!(c, '?' | '#')) {
        return Err(UriError::InvalidCharacter(c));
    }
    let mut segments = rest.split('/');
    let id = segments.next().ok_or(UriError::MissingId)?;
    if id.is_empty() {
        return Err(UriError::MissingId);
    }
    validate_token(id, true)?;
    let mut path = Vec::new();
    for segment in segments {
        validate_token(segment, false)?;
        path.push(segment.to_string());
    }
    let max = max_path_segments(kind);
    if path.len() > max {
        return Err(UriError::TooDeep);
    }
    Ok(ResourceUri {
        kind,
        id: id.to_string(),
        path,
    })
}

/// Validate one `/`-delimited token. `is_id` permits a leading digit and a
/// leading `.` only when more follows; a path segment may not be `.` or `..`.
fn validate_token(token: &str, is_id: bool) -> Result<(), UriError> {
    if token.is_empty() {
        return Err(UriError::EmptySegment);
    }
    if token.len() > MAX_ID_BYTES {
        return Err(UriError::IdTooLong);
    }
    if let Some(c) = token.chars().find(|c| !is_token_char(*c)) {
        return Err(UriError::InvalidCharacter(c));
    }
    match token {
        "." | ".." => return Err(UriError::Traversal),
        _ => {}
    }
    if token.starts_with('.') && !is_id {
        return Err(UriError::Traversal);
    }
    if token.ends_with('.') {
        return Err(UriError::InvalidCharacter('.'));
    }
    Ok(())
}

/// Guard for a mutating tool (`write`, `edit`) that has been handed a
/// resource-shaped path. Every resource type Ocean declares is read-only
/// today, and an unregistered or malformed scheme is certainly not a file, so
/// any `scheme://` reference is refused with an error — never written as a
/// literal relative filename (`./artifact://x`) against the session cwd.
pub fn refuse_mutation(raw: &str, tool: &str) -> Result<(), String> {
    match classify(raw) {
        Reference::Path => Ok(()),
        Reference::Invalid { reason, .. } => Err(reason.to_string()),
        Reference::Resource(uri) => Err(format!(
            "{tool} does not accept {uri}: {kind}:// resources are read-only",
            uri = uri,
            kind = uri.kind
        )),
    }
}

/// A resource reference resolved to bytes by a resource-type authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedResource {
    /// Canonical URI that was resolved.
    pub uri: ResourceUri,
    /// Resolved text.
    pub content: String,
    /// Exact original bytes when they differ from `content` (an artifact
    /// recovered from durable state may hold bytes that are not valid UTF-8).
    /// `None` means `content` is byte-identical to the stored resource.
    pub bytes: Option<Vec<u8>>,
}

impl ResolvedResource {
    /// Build a resolved resource whose text is its exact bytes.
    pub fn text(uri: ResourceUri, content: String) -> Self {
        Self {
            uri,
            content,
            bytes: None,
        }
    }

    /// Preserve exact bytes, using the text representation only for valid UTF-8.
    pub fn from_bytes(uri: ResourceUri, bytes: Vec<u8>) -> Self {
        match String::from_utf8(bytes) {
            Ok(content) => Self::text(uri, content),
            Err(error) => Self {
                uri,
                content: String::new(),
                bytes: Some(error.into_bytes()),
            },
        }
    }

    /// The exact stored bytes of this resource.
    pub fn exact_bytes(&self) -> &[u8] {
        self.bytes.as_deref().unwrap_or(self.content.as_bytes())
    }
}

/// Error returned by a [`ResourceResolver`] when a well-formed reference does
/// not name a resource the authority can serve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolveError {
    /// The id is well-formed but names nothing the authority holds.
    NotFound,
    /// The resource existed but is past its retention horizon.
    Expired,
    /// The resolver's backing store is unavailable for this session.
    Unavailable(String),
    /// The resolver failed for another reason; the string is model-facing.
    Other(String),
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ResolveError::NotFound => f.write_str("not found"),
            ResolveError::Expired => f.write_str("expired"),
            ResolveError::Unavailable(reason) => write!(f, "unavailable: {reason}"),
            ResolveError::Other(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for ResolveError {}

/// Authority for one resource type. Implementations resolve a reference that
/// has already been parsed and access-checked; they receive a typed
/// [`ResourceUri`], never a raw string, so they cannot be handed a path that
/// skipped classification.
pub trait ResourceResolver: Send + Sync {
    fn kind(&self) -> ResourceKind;
    /// Whether this type supports each operation. Read-only unless stated.
    fn access(&self) -> ResourceAccess;
    /// Resolve a reference to its content. Called only for `ResourceOp::Read`
    /// after `access().read` has been confirmed by the registry.
    fn resolve(&self, uri: &ResourceUri) -> Result<ResolvedResource, ResolveError>;
}

/// A [`ResourceResolver`] paired with its declared access.
type Entry = (Arc<dyn ResourceResolver>, ResourceAccess);

/// Session-scoped registry of resource resolvers. One resolver per resource
/// type: the artifact store, and what the turn brings in
/// [`SessionContext::resources`](crate::capability::SessionContext::resources).
///
/// The registry is the single place a tool asks "is this a resource, who owns
/// it, and may this tool touch it?" Resolution precedes I/O: a tool that
/// receives an [`Reference::Invalid`] or a denied op must return the error
/// without touching the filesystem.
#[derive(Clone, Default)]
pub struct ResourceRegistry {
    entries: BTreeMap<ResourceKind, Entry>,
}

impl fmt::Debug for ResourceRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResourceRegistry")
            .field("kinds", &self.kinds())
            .finish()
    }
}

impl ResourceRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register the resolver for its resource type, replacing any earlier one.
    pub fn register(&mut self, resolver: Arc<dyn ResourceResolver>) {
        let access = resolver.access();
        self.entries.insert(resolver.kind(), (resolver, access));
    }

    /// Builder form of [`register`](Self::register).
    pub fn with(mut self, resolver: Arc<dyn ResourceResolver>) -> Self {
        self.register(resolver);
        self
    }

    /// Take over every resolver of `other`.
    pub fn extend(&mut self, other: &Self) {
        self.entries.extend(other.entries.clone());
    }

    /// The resolver for a resource type, when registered.
    pub fn get(&self, kind: ResourceKind) -> Option<&Arc<dyn ResourceResolver>> {
        self.entries.get(&kind).map(|(resolver, _)| resolver)
    }

    /// Whether a resource type is registered.
    pub fn has(&self, kind: ResourceKind) -> bool {
        self.entries.contains_key(&kind)
    }

    /// Resource types with a registered resolver.
    pub fn kinds(&self) -> Vec<ResourceKind> {
        self.entries.keys().copied().collect()
    }

    /// Resolve a parsed URI for `op`, enforcing declared access first.
    /// A write to a read-only type is refused before the resolver runs. Only
    /// reads resolve to content today; a registered writable type still has
    /// no write dispatch in this registry, so writes are refused explicitly
    /// rather than silently no-op.
    pub fn resolve(
        &self,
        uri: &ResourceUri,
        op: ResourceOp,
    ) -> Result<ResolvedResource, ResourceFailure> {
        let Some((resolver, access)) = self.entries.get(&uri.kind) else {
            return Err(ResourceFailure::Unregistered(uri.kind));
        };
        let allowed = match op {
            ResourceOp::Read => access.read,
            ResourceOp::Write => access.write,
        };
        if !allowed {
            return Err(ResourceFailure::Unsupported { kind: uri.kind, op });
        }
        match op {
            ResourceOp::Read => resolver
                .resolve(uri)
                .map_err(|e| ResourceFailure::Resolver(uri.clone(), e)),
            ResourceOp::Write => Err(ResourceFailure::Unsupported { kind: uri.kind, op }),
        }
    }
}

/// Why a typed resource reference could not be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResourceFailure {
    /// The scheme is declared but no resolver is registered for it this session.
    Unregistered(ResourceKind),
    /// The resource type does not support the operation.
    Unsupported { kind: ResourceKind, op: ResourceOp },
    /// The resolver declined; carries the URI so the message can echo it.
    Invalid(UriError),
    /// The resolver ran and failed.
    Resolver(ResourceUri, ResolveError),
}

impl fmt::Display for ResourceFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ResourceFailure::Unregistered(kind) => {
                write!(f, "{kind}:// resources are not enabled for this session")
            }
            ResourceFailure::Unsupported { kind, op } => {
                write!(
                    f,
                    "{kind}:// resources are read-only; {op} is not supported"
                )
            }
            ResourceFailure::Invalid(reason) => write!(f, "{reason}"),
            ResourceFailure::Resolver(uri, ResolveError::NotFound) => {
                write!(f, "resource not found: {uri}")
            }
            ResourceFailure::Resolver(uri, reason) => write!(f, "{uri}: {reason}"),
        }
    }
}

impl std::error::Error for ResourceFailure {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_bytes_stores_valid_utf8_as_text() {
        let uri = parse("artifact://a1", ResourceKind::Artifact).unwrap();
        let resource = ResolvedResource::from_bytes(uri.clone(), b"hello".to_vec());

        assert_eq!(resource.content, "hello");
        assert_eq!(resource.bytes, None);
        assert_eq!(resource.exact_bytes(), b"hello");
        assert_eq!(resource, ResolvedResource::text(uri, "hello".to_string()));
    }

    #[test]
    fn from_bytes_preserves_invalid_utf8_verbatim() {
        let uri = parse("artifact://a1", ResourceKind::Artifact).unwrap();
        let bytes = vec![0xff, 0xfe, b'a'];
        let resource = ResolvedResource::from_bytes(uri, bytes.clone());

        assert_eq!(resource.content, "");
        assert_eq!(resource.bytes.as_ref(), Some(&bytes));
        assert_eq!(resource.exact_bytes(), bytes.as_slice());
    }

    #[test]
    fn from_bytes_treats_empty_input_as_text() {
        let uri = parse("artifact://a1", ResourceKind::Artifact).unwrap();
        let resource = ResolvedResource::from_bytes(uri, Vec::new());

        assert_eq!(resource.content, "");
        assert_eq!(resource.bytes, None);
        assert_eq!(resource.exact_bytes(), b"");
    }

    #[test]
    fn split_scheme_requires_a_letter_and_allows_scheme_punctuation() {
        for raw in ["1abc://x", "://x", "artifact:x"] {
            assert_eq!(split_scheme(raw), None, "{raw}");
        }
        for scheme in ["a+b", "a-b", "a.b"] {
            assert_eq!(split_scheme(&format!("{scheme}://x")), Some((scheme, "x")));
        }
    }

    #[test]
    fn kind_for_scheme_matches_known_names_case_insensitively() {
        assert_eq!(kind_for_scheme("ARTIFACT"), Some(ResourceKind::Artifact));
        assert_eq!(kind_for_scheme("unknown"), None);
    }

    #[test]
    fn validate_token_checks_byte_limits_and_reports_invalid_characters() {
        for is_id in [true, false] {
            assert_eq!(validate_token(&"a".repeat(MAX_ID_BYTES), is_id), Ok(()));
            assert_eq!(
                validate_token(&"a".repeat(MAX_ID_BYTES + 1), is_id),
                Err(UriError::IdTooLong)
            );
            for (token, error) in [
                ("", UriError::EmptySegment),
                (".", UriError::Traversal),
                ("..", UriError::Traversal),
                ("a/b", UriError::InvalidCharacter('/')),
                ("a b", UriError::InvalidCharacter(' ')),
                ("café", UriError::InvalidCharacter('é')),
            ] {
                assert_eq!(validate_token(token, is_id), Err(error), "{token:?}");
            }
        }
    }

    #[test]
    fn is_token_char_accepts_letters_digits_and_token_punctuation_only() {
        for c in 'a'..='z' {
            assert!(is_token_char(c), "{c}");
        }
        for c in 'A'..='Z' {
            assert!(is_token_char(c), "{c}");
        }
        for c in '0'..='9' {
            assert!(is_token_char(c), "{c}");
        }
        for c in ['-', '_', '.'] {
            assert!(is_token_char(c), "{c:?}");
        }
        for c in ['/', ':', ' ', '%', '?', '#', 'é'] {
            assert!(!is_token_char(c), "{c:?}");
        }
    }

    #[test]
    fn max_path_segments_limits_each_resource_kind() {
        assert_eq!(max_path_segments(ResourceKind::Artifact), 0);
        assert_eq!(max_path_segments(ResourceKind::Session), 0);
        assert_eq!(max_path_segments(ResourceKind::Worker), 0);
        assert_eq!(max_path_segments(ResourceKind::Skill), 8);
        assert_eq!(max_path_segments(ResourceKind::PullRequest), 2);
    }

    #[test]
    fn plain_paths_are_not_resources() {
        assert_eq!(classify("src/lib.rs"), Reference::Path);
        assert_eq!(classify("/etc/passwd"), Reference::Path);
        assert_eq!(classify("../secrets"), Reference::Path);
        assert_eq!(classify("a/b:c"), Reference::Path);
        assert_eq!(classify(""), Reference::Path);
        // Single-letter schemes are Windows drives, not resources.
        assert_eq!(classify("C://Users/x"), Reference::Path);
        assert_eq!(classify("c://x"), Reference::Path);
    }

    #[test]
    fn artifact_id_parses_with_no_path() {
        let Reference::Resource(uri) = classify("artifact://a7d9beb8be4614c658d7a4392fa518bc5-122")
        else {
            panic!("expected resource");
        };
        assert_eq!(uri.kind, ResourceKind::Artifact);
        assert_eq!(uri.id, "a7d9beb8be4614c658d7a4392fa518bc5-122");
        assert!(uri.path.is_empty());
        assert_eq!(
            uri.to_string(),
            "artifact://a7d9beb8be4614c658d7a4392fa518bc5-122"
        );
        // Scheme is case-insensitive and normalizes to the canonical kind.
        let Reference::Resource(upper) = classify("ARTIFACT://a1-3") else {
            panic!("expected resource");
        };
        assert_eq!(upper.kind, ResourceKind::Artifact);
        assert_eq!(upper.to_string(), "artifact://a1-3");
    }

    #[test]
    fn every_declared_scheme_maps_to_its_kind() {
        for raw in ["session://abc", "worker://abc", "skill://abc", "pr://abc"] {
            let Reference::Resource(uri) = classify(raw) else {
                panic!("{raw} should parse");
            };
            assert_eq!(uri.to_string(), raw);
        }
    }

    #[test]
    fn path_depth_is_bounded_per_kind() {
        // Artifact ids are a single opaque token: a slash is a deep selector.
        assert_eq!(
            classify("artifact://a1/diff"),
            invalid("artifact://a1/diff", UriError::TooDeep)
        );
        // PR and skill may name a bounded sub-document.
        assert!(matches!(
            classify("pr://426/diff/2"),
            Reference::Resource(_)
        ));
        assert!(matches!(
            classify("skill://review/checklist"),
            Reference::Resource(_)
        ));
        // ...but not beyond the bound.
        assert_eq!(
            classify("pr://426/diff/2/3"),
            invalid("pr://426/diff/2/3", UriError::TooDeep)
        );
    }

    #[test]
    fn traversal_and_separator_injection_are_rejected() {
        for raw in [
            "artifact://../a1",
            "artifact://a1/..",
            "artifact://a1/.",
            "artifact://a1/./x",
            "artifact://./a1",
            "pr://426/../diff",
        ] {
            assert_eq!(
                classify(raw),
                invalid(raw, UriError::Traversal),
                "{raw} must be rejected as traversal"
            );
        }
        // A backslash is not a token character, so Windows-style traversal
        // never slips through as part of the id.
        assert_eq!(
            classify("artifact://..\\a1"),
            invalid("artifact://..\\a1", UriError::InvalidCharacter('\\'))
        );
    }

    #[test]
    fn encoding_is_rejected_rather_than_decoded() {
        for raw in [
            "artifact://%2e%2e%2fa1",
            "artifact://a1%2Fdiff",
            "artifact://a%31",
            "pr://426%2fdiff",
        ] {
            assert_eq!(
                classify(raw),
                invalid(raw, UriError::Encoded),
                "{raw} must be rejected without decoding"
            );
        }
    }

    #[test]
    fn malformed_uris_are_rejected() {
        assert_eq!(
            classify("artifact://"),
            invalid("artifact://", UriError::MissingId)
        );
        assert_eq!(
            classify("artifact:///a1"),
            invalid("artifact:///a1", UriError::MissingId)
        );
        assert_eq!(
            classify("artifact://a1/"),
            invalid("artifact://a1/", UriError::EmptySegment)
        );
        assert_eq!(
            classify("pr://426//diff"),
            invalid("pr://426//diff", UriError::EmptySegment)
        );
        // Selector syntax OMP peels is not accepted here.
        assert_eq!(
            classify("artifact://a1:1-50"),
            invalid("artifact://a1:1-50", UriError::InvalidCharacter(':'))
        );
        assert_eq!(
            classify("artifact://a1?raw"),
            invalid("artifact://a1?raw", UriError::InvalidCharacter('?'))
        );
        assert_eq!(
            classify("artifact://a1#frag"),
            invalid("artifact://a1#frag", UriError::InvalidCharacter('#'))
        );
        // Whitespace and control characters.
        assert_eq!(
            classify("artifact://a1 x"),
            invalid("artifact://a1 x", UriError::InvalidCharacter(' '))
        );
        assert_eq!(
            classify("artifact://a1\n"),
            invalid("artifact://a1\n", UriError::InvalidCharacter('\n'))
        );
        // Non-ASCII.
        assert_eq!(
            classify("artifact://aé"),
            invalid("artifact://aé", UriError::InvalidCharacter('é'))
        );
    }

    #[test]
    fn oversized_ids_and_uris_are_rejected() {
        let long_id = "a".repeat(MAX_ID_BYTES + 1);
        assert_eq!(
            classify(&format!("artifact://{long_id}")),
            invalid(&format!("artifact://{long_id}"), UriError::IdTooLong)
        );
        // Two legal-length segments under a PR trip the total URI cap.
        let segment = "s".repeat(MAX_ID_BYTES);
        let raw = format!("pr://{segment}/{segment}/{segment}/{segment}/{segment}");
        assert_eq!(classify(&raw), invalid(&raw, UriError::UriTooLong));
        // At the limit exactly is fine.
        let ok = "a".repeat(MAX_ID_BYTES);
        assert!(matches!(
            classify(&format!("artifact://{ok}")),
            Reference::Resource(_)
        ));
    }

    #[test]
    fn unknown_schemes_never_fall_through_to_paths() {
        for raw in [
            "skill2://x",
            "https://host/etc/passwd",
            "http://localhost/secret",
            "file:///etc/passwd",
            "ssh://host/path",
            "rule://name",
            "local://7.log",
        ] {
            let Reference::Invalid { reason, .. } = classify(raw) else {
                panic!("{raw} must not be treated as a path");
            };
            assert!(
                matches!(reason, UriError::UnknownScheme(ref s) if raw.starts_with(&format!("{s}://"))),
                "{raw} → {reason:?}"
            );
        }
    }

    #[test]
    fn registry_resolves_registered_kind_and_refuses_write() {
        let registry = ResourceRegistry::new();
        assert!(!registry.has(ResourceKind::Artifact));
        assert_eq!(
            registry.resolve(
                &parse("artifact://a1", ResourceKind::Artifact).unwrap(),
                ResourceOp::Read
            ),
            Err(ResourceFailure::Unregistered(ResourceKind::Artifact))
        );

        let registry = registry.with(Arc::new(Fixed("spilled bytes")));
        assert_eq!(registry.kinds(), vec![ResourceKind::Artifact]);
        let uri = parse("artifact://a1", ResourceKind::Artifact).unwrap();
        let resolved = registry.resolve(&uri, ResourceOp::Read).unwrap();
        assert_eq!(resolved.content, "spilled bytes");
        assert_eq!(resolved.uri, uri);
        // Declared read-only: a write is refused before the resolver runs.
        assert_eq!(
            registry.resolve(&uri, ResourceOp::Write),
            Err(ResourceFailure::Unsupported {
                kind: ResourceKind::Artifact,
                op: ResourceOp::Write
            })
        );
        assert_eq!(
            ResourceFailure::Unsupported {
                kind: ResourceKind::Artifact,
                op: ResourceOp::Write
            }
            .to_string(),
            "artifact:// resources are read-only; write is not supported"
        );
        assert_eq!(
            ResourceFailure::Unregistered(ResourceKind::Skill).to_string(),
            "skill:// resources are not enabled for this session"
        );
    }

    #[test]
    fn register_replaces_an_earlier_resolver_of_the_same_kind() {
        let mut registry = ResourceRegistry::new();
        assert!(!registry.has(ResourceKind::Artifact));
        assert!(registry.get(ResourceKind::Artifact).is_none());
        // Unregistered kinds stay absent even once another kind is registered.
        assert!(!registry.has(ResourceKind::Skill));
        assert!(registry.get(ResourceKind::Skill).is_none());

        registry.register(Arc::new(Fixed("first")));
        assert!(registry.has(ResourceKind::Artifact));
        assert_eq!(registry.kinds(), vec![ResourceKind::Artifact]);
        let uri = parse("artifact://a1", ResourceKind::Artifact).unwrap();
        assert_eq!(
            registry.resolve(&uri, ResourceOp::Read).unwrap().content,
            "first"
        );

        // Registering the same kind again replaces the first resolver.
        registry.register(Arc::new(Fixed("second")));
        assert_eq!(registry.kinds(), vec![ResourceKind::Artifact]);
        assert!(!registry.has(ResourceKind::Skill));
        assert_eq!(
            registry.resolve(&uri, ResourceOp::Read).unwrap().content,
            "second"
        );
        let registered = registry.get(ResourceKind::Artifact).expect("registered");
        assert_eq!(
            registered.resolve(&uri).unwrap().content,
            "second",
            "get must hand back the replacement resolver"
        );
    }

    #[test]
    fn registry_surfaces_resolver_not_found() {
        struct Missing;
        impl ResourceResolver for Missing {
            fn kind(&self) -> ResourceKind {
                ResourceKind::PullRequest
            }
            fn access(&self) -> ResourceAccess {
                ResourceAccess::READ_ONLY
            }
            fn resolve(&self, _uri: &ResourceUri) -> Result<ResolvedResource, ResolveError> {
                Err(ResolveError::NotFound)
            }
        }
        let registry = ResourceRegistry::new().with(Arc::new(Missing));
        let uri = parse("pr://426/diff/2", ResourceKind::PullRequest).unwrap();
        assert_eq!(
            registry.resolve(&uri, ResourceOp::Read),
            Err(ResourceFailure::Resolver(
                uri.clone(),
                ResolveError::NotFound
            ))
        );
        assert_eq!(
            ResourceFailure::Resolver(uri, ResolveError::NotFound).to_string(),
            "resource not found: pr://426/diff/2"
        );
    }

    struct Fixed(&'static str);
    impl ResourceResolver for Fixed {
        fn kind(&self) -> ResourceKind {
            ResourceKind::Artifact
        }
        fn access(&self) -> ResourceAccess {
            ResourceAccess::READ_ONLY
        }
        fn resolve(&self, uri: &ResourceUri) -> Result<ResolvedResource, ResolveError> {
            Ok(ResolvedResource::text(uri.clone(), self.0.to_string()))
        }
    }

    fn invalid(raw: &str, reason: UriError) -> Reference {
        Reference::Invalid {
            raw: raw.to_string(),
            reason,
        }
    }

    #[test]
    fn mutating_tools_refuse_every_resource_shaped_path() {
        assert_eq!(refuse_mutation("src/lib.rs", "write"), Ok(()));
        assert_eq!(refuse_mutation("/tmp/out.txt", "edit"), Ok(()));
        let err = refuse_mutation("artifact://a1", "write").unwrap_err();
        assert_eq!(
            err,
            "write does not accept artifact://a1: artifact:// resources are read-only"
        );
        // Unregistered and unknown schemes are refused too — never a filename.
        assert_eq!(
            refuse_mutation("skill://review", "edit").unwrap_err(),
            "edit does not accept skill://review: skill:// resources are read-only"
        );
        assert!(refuse_mutation("https://h/x", "write")
            .unwrap_err()
            .starts_with("unknown resource scheme https://"));
        assert!(refuse_mutation("artifact://../a1", "write")
            .unwrap_err()
            .contains("traversal"));
    }
}
