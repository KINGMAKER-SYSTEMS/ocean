//! Bounded, typed byte search over memory or trusted filesystem roots.
//!
//! Runtime grep may use this crate behind OCEAN_SEARCH_ENGINE. It must be no less strict than the
//! grep it replaces. Path authorization for all file tools is separate work: this is a path-based
//! engine for a root that its caller trusts, not a sandbox.
//!
//! Path search preserves exact native path identity and uses lossy normalized strings only for
//! display and glob matching.
//!
//! Cancellation is cooperative. Heartbeats surround traversal, open, bounded read chunks, the
//! search of each such chunk or longer line, matching callbacks, ordered commit, and successful
//! return, but cannot interrupt a blocking filesystem syscall or a matcher call already in progress.
//! A multiline search is one such call from match to match.

use grep_regex::{ErrorKind, RegexMatcher, RegexMatcherBuilder};
use grep_searcher::{Searcher, SearcherBuilder, Sink, SinkContext, SinkContextKind, SinkMatch};
use ocean_walker::{
    CompiledWalkGlob, DirectoryErrorMode, FileType, FollowLinks, SizeHintPolicy, WalkDetail,
    WalkError, WalkFilter, WalkOrder, WalkRequest,
};
use std::{
    borrow::Cow,
    error::Error,
    ffi::OsString,
    fmt,
    fs::{File, OpenOptions},
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Mutex,
};

pub use ocean_walker::IgnoreRules;

const READ_CHUNK_BYTES: usize = 64 * 1024;
const REGEX_PROGRAM_BYTES: usize = 8 * 1024 * 1024;
const REGEX_DFA_BYTES_PER_THREAD: usize = 2 * 1024 * 1024;
const REGEX_NEST_LIMIT: u32 = 250;
const ABSOLUTE_PATTERN_BYTES: usize = 1024 * 1024;
const ABSOLUTE_GLOB_BYTES: usize = 256 * 1024;
const ABSOLUTE_GLOB_COUNT: usize = 4096;
const ABSOLUTE_FILE_BYTES: usize = 64 * 1024 * 1024;
const ABSOLUTE_MATCHES: u64 = 10_000_000;
const ABSOLUTE_ITEMS: usize = 1_000_000;
const ABSOLUTE_CONTEXT_LINES: usize = 10_000;
const ABSOLUTE_LINE_BYTES: usize = 4 * 1024 * 1024;
const ABSOLUTE_RESULT_TEXT_BYTES: usize = 256 * 1024 * 1024;
const ABSOLUTE_WINDOW: usize = 1024;
const ABSOLUTE_STAGED_TEXT_LINES: usize = 1_000_000;

/// How the supplied pattern is interpreted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PatternMode {
    /// Compile as a Rust linear-time regular expression and report compilation errors.
    Regex,
    /// Escape all regular-expression syntax and match literally.
    Literal,
    /// Try a regular expression, then fall back to a literal on compilation failure.
    RegexOrLiteral,
}

/// Actual interpretation used by a compiled pattern.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PatternInterpretation {
    /// The pattern compiled as a regular expression.
    Regex,
    /// Literal mode was explicitly requested.
    Literal,
    /// Regex compilation failed and `RegexOrLiteral` used a literal expression.
    LiteralFallback,
}

/// Which lines a search tests and returns.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LineRule {
    /// A line ends before its newline. The pattern sees the carriage return of
    /// a Windows line ending; returned text drops it.
    #[default]
    Newline,
    /// The lines of [`str::lines`]: a Windows line ending is no part of the
    /// line, any other carriage return is. A pattern that contains a line break
    /// is tested against one line at a time.
    RustLines,
}

/// Typed output shape. Count and file modes never manufacture content rows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OutputMode {
    Content,
    Count,
    FilesWithMatches,
}

/// Validated, finite resource limits. `Default` is suitable for interactive trusted-root use.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SearchLimits {
    pub max_pattern_bytes: usize,
    pub max_glob_bytes: usize,
    pub max_globs: usize,
    pub max_file_bytes: usize,
    pub max_global_matches: u64,
    pub max_global_items: usize,
    /// The most files that a folder search accepts, from 1 to 1,000,000. When unset,
    /// `max_global_items` is that limit too.
    pub max_candidates: Option<usize>,
    pub max_matches_per_file: usize,
    pub max_reported_files: usize,
    pub max_context_lines: usize,
    pub max_line_bytes: usize,
    pub max_result_text_bytes: usize,
    /// Number of path-ordered candidates admitted and completed before ordered commit.
    pub path_window: usize,
}

impl Default for SearchLimits {
    fn default() -> Self {
        Self {
            max_pattern_bytes: 64 * 1024,
            max_glob_bytes: 16 * 1024,
            max_globs: 128,
            max_file_bytes: 4 * 1024 * 1024,
            max_global_matches: 100_000,
            max_global_items: 10_000,
            max_candidates: None,
            max_matches_per_file: 1_000,
            max_reported_files: 10_000,
            max_context_lines: 100,
            max_line_bytes: 64 * 1024,
            max_result_text_bytes: 8 * 1024 * 1024,
            path_window: 64,
        }
    }
}

impl SearchLimits {
    fn validate(&self) -> Result<(), SearchError> {
        let invalid = self.max_pattern_bytes == 0
            || self.max_pattern_bytes > ABSOLUTE_PATTERN_BYTES
            || self.max_glob_bytes == 0
            || self.max_glob_bytes > ABSOLUTE_GLOB_BYTES
            || self.max_globs > ABSOLUTE_GLOB_COUNT
            || self.max_file_bytes == 0
            || self.max_file_bytes > ABSOLUTE_FILE_BYTES
            || self.max_global_matches > ABSOLUTE_MATCHES
            || self.max_global_items > ABSOLUTE_ITEMS
            || self
                .max_candidates
                .is_some_and(|max| max == 0 || max > ABSOLUTE_ITEMS)
            || self.max_matches_per_file > ABSOLUTE_ITEMS
            || self.max_reported_files > ABSOLUTE_ITEMS
            || self.max_context_lines > ABSOLUTE_CONTEXT_LINES
            || self.max_line_bytes == 0
            || self.max_line_bytes > ABSOLUTE_LINE_BYTES
            || self.max_result_text_bytes > ABSOLUTE_RESULT_TEXT_BYTES
            || self.path_window == 0
            || self.path_window > ABSOLUTE_WINDOW;
        if invalid {
            return Err(SearchError::InvalidLimits(
                "one or more limits are zero where prohibited or exceed the finite engine ceiling"
                    .to_string(),
            ));
        }
        Ok(())
    }
}

/// Pattern and result-selection options shared by memory and filesystem search.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SearchOptions {
    pub pattern: String,
    pub pattern_mode: PatternMode,
    pub output_mode: OutputMode,
    pub ignore_case: bool,
    /// Cross-line matching is opt-in; it is never inferred from pattern syntax.
    pub multiline: bool,
    /// [`LineRule::RustLines`] cannot be combined with `multiline`.
    pub line_rule: LineRule,
    pub context_before: usize,
    pub context_after: usize,
    /// Global unit offset: grep-searcher matching records for content/count, matched files for
    /// files mode. A line with several regex occurrences is one record; a multiline record may
    /// span several lines.
    pub offset: u64,
    /// Finite global matching-record/file limit after offset.
    pub limit: u64,
    pub limits: SearchLimits,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            pattern: String::new(),
            pattern_mode: PatternMode::Regex,
            output_mode: OutputMode::Content,
            ignore_case: false,
            multiline: false,
            line_rule: LineRule::Newline,
            context_before: 0,
            context_after: 0,
            offset: 0,
            limit: 10_000,
            limits: SearchLimits::default(),
        }
    }
}

impl SearchOptions {
    fn validate(&self) -> Result<(), SearchError> {
        self.limits.validate()?;
        if self.pattern.len() > self.limits.max_pattern_bytes {
            return Err(SearchError::InvalidRequest(
                "pattern byte limit exceeded".into(),
            ));
        }
        if self.multiline && self.line_rule == LineRule::RustLines {
            return Err(SearchError::InvalidRequest(
                "multiline needs the newline line rule".into(),
            ));
        }
        if self.context_before > self.limits.max_context_lines
            || self.context_after > self.limits.max_context_lines
            || self
                .context_before
                .checked_add(self.context_after)
                .is_none_or(|sum| sum > self.limits.max_context_lines)
        {
            return Err(SearchError::InvalidRequest(
                "context line limit exceeded".into(),
            ));
        }
        if self.limit > self.limits.max_global_matches
            || usize::try_from(self.limit).map_or(true, |v| v > self.limits.max_global_items)
        {
            return Err(SearchError::InvalidRequest(
                "global result limit exceeded".into(),
            ));
        }
        let selected_end = self
            .offset
            .checked_add(self.limit)
            .ok_or_else(|| SearchError::InvalidRequest("offset plus limit overflow".into()))?;
        if selected_end > self.limits.max_global_matches {
            return Err(SearchError::InvalidRequest(
                "offset plus limit exceeds the global matching-record bound".into(),
            ));
        }
        if self.output_mode == OutputMode::Content {
            let lines_per_match = self
                .context_before
                .checked_add(self.context_after)
                .and_then(|lines| lines.checked_add(1))
                .ok_or_else(|| SearchError::InvalidRequest("staged line count overflow".into()))?;
            let staged_lines = self
                .limits
                .path_window
                .checked_mul(self.limits.max_matches_per_file)
                .and_then(|matches| matches.checked_mul(lines_per_match))
                .ok_or_else(|| SearchError::InvalidRequest("staged line count overflow".into()))?;
            if staged_lines > ABSOLUTE_STAGED_TEXT_LINES {
                return Err(SearchError::InvalidRequest(
                    "content limits can stage too many text-line records in one path window".into(),
                ));
            }
        }
        Ok(())
    }

    fn path_stage_budget_per_candidate(&self) -> usize {
        self.limits
            .max_result_text_bytes
            .checked_div(self.limits.path_window)
            .unwrap_or(0)
    }
}

/// Owned native extension/basename filter. Matching is exact and platform-native.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct NativeTypeFilter {
    pub extensions: Vec<OsString>,
    pub basenames: Vec<OsString>,
}

impl NativeTypeFilter {
    pub fn new(
        extensions: impl IntoIterator<Item = OsString>,
        basenames: impl IntoIterator<Item = OsString>,
    ) -> Self {
        Self {
            extensions: extensions.into_iter().collect(),
            basenames: basenames.into_iter().collect(),
        }
    }

    fn matches(&self, relative: &Path) -> bool {
        relative
            .file_name()
            .is_some_and(|name| self.basenames.iter().any(|candidate| candidate == name))
            || relative
                .extension()
                .is_some_and(|ext| self.extensions.iter().any(|candidate| candidate == ext))
    }

    fn validate(&self, limits: &SearchLimits) -> Result<(), SearchError> {
        let count = self
            .extensions
            .len()
            .checked_add(self.basenames.len())
            .ok_or_else(|| SearchError::InvalidRequest("type-filter count overflow".into()))?;
        if count > limits.max_globs {
            return Err(SearchError::InvalidRequest(
                "type-filter count limit exceeded".into(),
            ));
        }
        let bytes = self
            .extensions
            .iter()
            .chain(self.basenames.iter())
            .try_fold(0usize, |total, value| {
                total
                    .checked_add(value.as_encoded_bytes().len())
                    .ok_or_else(|| {
                        SearchError::InvalidRequest("type-filter byte count overflow".into())
                    })
            })?;
        if bytes > limits.max_glob_bytes {
            return Err(SearchError::InvalidRequest(
                "type-filter byte limit exceeded".into(),
            ));
        }
        Ok(())
    }
}

/// Filesystem-specific policy. Glob patterns are strict and OR-composed.
///
/// `root` itself is explicit. Hidden/ignore/`.git`/`node_modules` policy applies to
/// descendants of a directory root, not to an explicit file root.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PathOptions {
    pub root: PathBuf,
    pub search: SearchOptions,
    pub globs: Vec<String>,
    pub type_filter: Option<NativeTypeFilter>,
    pub include_hidden: bool,
    pub use_gitignore: bool,
    /// The rules that `use_gitignore` turns on. [`IgnoreRules::Git`] needs a
    /// resolved root, so set `resolve_root` with it.
    pub ignore_rules: IgnoreRules,
    /// Skip `node_modules` folders unless a glob names them. When false, only
    /// the ignore rules decide.
    pub skip_node_modules: bool,
    /// Resolve `root` once, before the walk. A linked root is then searched,
    /// and the ignore rules of the real folder apply. Results are relative to
    /// the real folder; a file root keeps the name it was given. Links below
    /// the root are still never followed.
    pub resolve_root: bool,
}

impl PathOptions {
    pub fn new(root: impl Into<PathBuf>, search: SearchOptions) -> Self {
        Self {
            root: root.into(),
            search,
            globs: Vec::new(),
            type_filter: None,
            include_hidden: true,
            use_gitignore: true,
            ignore_rules: IgnoreRules::Donor,
            skip_node_modules: true,
            resolve_root: false,
        }
    }
}

/// A cooperative interruption with a caller-controlled diagnostic.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Interruption(pub String);

impl fmt::Display for Interruption {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl Error for Interruption {}

/// Typed search failures. Skippable candidate failures are represented in `SearchSummary`.
#[derive(Debug)]
pub enum SearchError {
    InvalidLimits(String),
    InvalidRequest(String),
    Regex { pattern: String, message: String },
    Glob { pattern: String, message: String },
    Root { path: PathBuf, message: String },
    Walk(String),
    Interrupted(Interruption),
}

impl fmt::Display for SearchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLimits(message) => write!(f, "invalid search limits: {message}"),
            Self::InvalidRequest(message) => write!(f, "invalid search request: {message}"),
            Self::Regex { message, .. } => write!(f, "regex error: {message}"),
            Self::Glob { pattern, message } => write!(f, "glob error in '{pattern}': {message}"),
            Self::Root { path, message } => write!(f, "root {}: {message}", path.display()),
            Self::Walk(message) => write!(f, "walk error: {message}"),
            Self::Interrupted(interruption) => interruption.fmt(f),
        }
    }
}

impl Error for SearchError {}

/// Describes explicit byte truncation of returned lossy UTF-8 text.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Truncation {
    pub original_bytes: usize,
    pub returned_bytes: usize,
}

/// One bounded returned line.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TextLine {
    pub line_number: u64,
    pub text: String,
    pub truncation: Option<Truncation>,
}

/// A content match with optional line context.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContentMatch {
    pub line: TextLine,
    pub context_before: Vec<TextLine>,
    pub context_after: Vec<TextLine>,
    /// Byte position supplied by the matcher, used for deterministic tie-breaking.
    /// With [`LineRule::RustLines`] it counts each Windows line ending as one byte.
    pub match_position: u64,
}

/// Exact operational path identity plus a display-only projection.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileIdentity {
    pub absolute: PathBuf,
    pub native_relative: PathBuf,
    pub display_relative: String,
}

/// Content output associated with a file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileContentMatch {
    pub file: FileIdentity,
    pub matched: ContentMatch,
}

/// Count output associated with a file.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileCount {
    pub file: FileIdentity,
    pub count: u64,
}

/// Matched-file output, without content sentinel fields.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MatchedFile {
    pub file: FileIdentity,
}

/// In-memory typed output.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum MemoryOutput {
    Content(Vec<ContentMatch>),
    Count(u64),
    FilesWithMatches(bool),
}

/// Filesystem typed output.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PathOutput {
    Content(Vec<FileContentMatch>),
    Count(Vec<FileCount>),
    FilesWithMatches(Vec<MatchedFile>),
}

/// Explicit skip counters; wide integers avoid wraparound.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SkipCounters {
    pub binary: u64,
    pub oversized: u64,
    /// Files that were gone when their turn came. Nothing is missing without them.
    pub vanished: u64,
    pub open_errors: u64,
    pub read_errors: u64,
    pub not_regular: u64,
    pub symlinks: u64,
    pub special: u64,
    pub search_errors: u64,
    pub filtered: u64,
    /// Folders that could not be read. The search goes on without them. The
    /// root counts only if it is gone or closed to the reader; any other error
    /// on it is a [`SearchError::Walk`].
    pub directory_errors: u64,
    /// Links to regular files that the hidden, ignore and name filters accept.
    pub linked_files: u64,
}

impl SkipCounters {
    fn add_assign(&mut self, other: Self) {
        self.binary = self.binary.saturating_add(other.binary);
        self.oversized = self.oversized.saturating_add(other.oversized);
        self.vanished = self.vanished.saturating_add(other.vanished);
        self.open_errors = self.open_errors.saturating_add(other.open_errors);
        self.read_errors = self.read_errors.saturating_add(other.read_errors);
        self.not_regular = self.not_regular.saturating_add(other.not_regular);
        self.symlinks = self.symlinks.saturating_add(other.symlinks);
        self.special = self.special.saturating_add(other.special);
        self.search_errors = self.search_errors.saturating_add(other.search_errors);
        self.filtered = self.filtered.saturating_add(other.filtered);
        self.directory_errors = self.directory_errors.saturating_add(other.directory_errors);
        self.linked_files = self.linked_files.saturating_add(other.linked_files);
    }
}

/// Search accounting. Parallel scheduling may change `overscanned_matches`, never output order.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SearchSummary {
    pub candidates: u64,
    pub files_searched: u64,
    pub files_with_matches: u64,
    /// Observed grep-searcher matching records. This is a lower bound when any collection,
    /// staging, or output limit stops a search early; it is not a regex-occurrence count.
    pub matches_seen: u64,
    pub units_returned: u64,
    pub reported_files: u64,
    pub result_text_bytes: u64,
    pub overscanned_matches: u64,
    pub limit_reached: bool,
    pub skipped: SkipCounters,
}

impl SearchSummary {
    fn add_file(&mut self, work: &FileWork) {
        self.limit_reached |= work.limited;
        self.skipped.add_assign(work.skipped);
        if work.searched {
            self.files_searched = self.files_searched.saturating_add(1);
        }
        if work.match_count > 0 {
            self.files_with_matches = self.files_with_matches.saturating_add(1);
        }
        self.matches_seen = self.matches_seen.saturating_add(work.match_count);
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MemorySearchResult {
    pub interpretation: PatternInterpretation,
    pub output: MemoryOutput,
    pub summary: SearchSummary,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PathSearchResult {
    pub interpretation: PatternInterpretation,
    pub output: PathOutput,
    pub summary: SearchSummary,
}

/// What [`visit_path_matches`] delivers, file by file in path order.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PathEvent<'a> {
    /// The next match of a file, in content mode only.
    Match {
        file: &'a FileIdentity,
        matched: ContentMatch,
    },
    /// The end of a file that has a match. `matches` is exact in content and count modes. In files
    /// mode it is 1 and means at least one.
    FileDone {
        file: &'a FileIdentity,
        matches: u64,
    },
}

/// What a visitor wants from the files after the one that just ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Wanted {
    /// The events of the requested output mode.
    AsRequested,
    /// Only [`PathEvent::FileDone`] with the exact number of matches, to the end of the search. It
    /// takes much less time than to deliver very many matches.
    Counts,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PathVisitResult {
    pub interpretation: PatternInterpretation,
    pub summary: SearchSummary,
}

/// Search bytes with no cancellation source.
pub fn search_bytes(
    content: &[u8],
    options: &SearchOptions,
) -> Result<MemorySearchResult, SearchError> {
    search_bytes_with_heartbeat(content, options, &|| Ok(()))
}

/// Search bytes with cooperative cancellation.
pub fn search_bytes_with_heartbeat<H>(
    content: &[u8],
    options: &SearchOptions,
    heartbeat: &H,
) -> Result<MemorySearchResult, SearchError>
where
    H: Fn() -> Result<(), Interruption> + Sync,
{
    beat(heartbeat)?;
    options.validate()?;
    if content.len() > options.limits.max_file_bytes {
        return Err(SearchError::InvalidRequest(
            "in-memory content exceeds max_file_bytes".into(),
        ));
    }
    let (matcher, interpretation) = compile_matcher(options)?;
    let mut summary = SearchSummary {
        candidates: 1,
        ..SearchSummary::default()
    };
    let file = search_loaded(
        content,
        options,
        &matcher,
        options.limits.max_result_text_bytes,
        None,
        heartbeat,
    )?;
    summary.skipped.add_assign(file.skipped);
    summary.limit_reached = file.limited;
    if file.searched {
        summary.files_searched = 1;
    }
    if file.match_count > 0 {
        summary.files_with_matches = 1;
    }
    summary.matches_seen = file.match_count;
    let output = commit_memory(file, options, &mut summary, heartbeat)?;
    beat(heartbeat)?;
    Ok(MemorySearchResult {
        interpretation,
        output,
        summary,
    })
}

/// Search a file or directory with no cancellation source.
pub fn search_path(options: &PathOptions) -> Result<PathSearchResult, SearchError> {
    search_path_with_heartbeat(options, &|| Ok(()))
}

/// Search one trusted file or directory. Candidates are ordered by display projection, then exact
/// native relative path, searched in fixed windows by a few threads of this search alone, and
/// committed by candidate ordinal.
pub fn search_path_with_heartbeat<H>(
    options: &PathOptions,
    heartbeat: &H,
) -> Result<PathSearchResult, SearchError>
where
    H: Fn() -> Result<(), Interruption> + Sync,
{
    let mut output = empty_path_output(options.search.output_mode);
    let (interpretation, summary) = search_windows(
        options,
        false,
        heartbeat,
        |candidate, work, _search, _matcher, summary| {
            commit_file(
                &candidate.identity,
                work,
                &options.search,
                &mut output,
                summary,
                heartbeat,
            )
        },
    )?;
    Ok(PathSearchResult {
        interpretation,
        output,
        summary,
    })
}

/// Search like [`search_path_with_heartbeat`], but pass every match to `visit` instead of
/// collecting them. `visit` runs on the calling thread.
///
/// The offset, the limit and the limits on global matches, reported files and result text do not
/// end the search. A file with more matches or text than one window may keep for it is read again
/// when its turn comes, and its matches are passed on as they are found. Everything reported about
/// such a file comes from that second read.
///
/// The return value of `visit` takes effect after a [`PathEvent::FileDone`]. After a match it is
/// ignored.
///
/// A file is read whole before it is searched, so one that cannot be read delivers no match and is
/// only counted in [`SkipCounters`].
///
/// [`SearchError::Root`] and [`SearchError::Walk`] come before the first event. After any other
/// error, the events delivered so far are not a complete result.
pub fn visit_path_matches<H>(
    options: &PathOptions,
    heartbeat: &H,
    mut visit: impl FnMut(PathEvent<'_>) -> Wanted,
) -> Result<PathVisitResult, SearchError>
where
    H: Fn() -> Result<(), Interruption> + Sync,
{
    // An ignored offset or limit must not make the request invalid either.
    let mut options = options.clone();
    options.search.offset = 0;
    options.search.limit = 0;
    let (interpretation, summary) = search_windows(
        &options,
        true,
        heartbeat,
        |candidate, work, search, matcher, summary| {
            visit_file(
                candidate, work, search, matcher, summary, heartbeat, &mut visit,
            )
        },
    )?;
    Ok(PathVisitResult {
        interpretation,
        summary,
    })
}

/// Search all candidates window by window and pass each file's work to `commit` in path order.
/// With `every_match`, no output limit ends the search, and work over the limits of one file is
/// passed on as `limited` and without its rows. `commit` may change how the files after it are
/// searched.
fn search_windows<H>(
    options: &PathOptions,
    every_match: bool,
    heartbeat: &H,
    mut commit: impl FnMut(
        &Candidate,
        FileWork,
        &mut SearchOptions,
        &RegexMatcher,
        &mut SearchSummary,
    ) -> Result<(), SearchError>,
) -> Result<(PatternInterpretation, SearchSummary), SearchError>
where
    H: Fn() -> Result<(), Interruption> + Sync,
{
    beat(heartbeat)?;
    options.search.validate()?;
    if let Some(filter) = &options.type_filter {
        filter.validate(&options.search.limits)?;
    }
    let compiled_globs = compile_globs(options)?;
    let (matcher, interpretation) = compile_matcher(&options.search)?;
    let root = if options.resolve_root {
        // On macOS, `canonicalize` alone resolves `file/` and `file/..`, which
        // do not exist.
        std::fs::metadata(&options.root)
            .and_then(|_| std::fs::canonicalize(&options.root))
            .map_err(|error| SearchError::Root {
                path: options.root.clone(),
                message: error.to_string(),
            })?
    } else {
        absolute_path(&options.root)?
    };
    let mut summary = SearchSummary::default();
    let mut candidates = collect_candidates(
        options,
        every_match,
        &root,
        compiled_globs.as_ref(),
        heartbeat,
        &mut summary,
    )?;
    candidates.sort_by(|left, right| {
        left.identity
            .display_relative
            .cmp(&right.identity.display_relative)
            .then_with(|| {
                left.identity
                    .native_relative
                    .cmp(&right.identity.native_relative)
            })
    });
    summary.candidates = u64::try_from(candidates.len()).unwrap_or(u64::MAX);

    let mut search = options.search.clone();
    let window_size = search.limits.path_window;
    let stage_budget = search.path_stage_budget_per_candidate();
    for (window_index, window) in candidates.chunks(window_size).enumerate() {
        beat(heartbeat)?;
        let slots = Mutex::new(Vec::<(usize, FileWork)>::with_capacity(window.len()));
        let ordinals = (0..window.len()).collect::<Vec<_>>();
        ocean_walker::parallel_for_each(&ordinals, |&ordinal| {
            let mut work = search_candidate(
                &window[ordinal],
                &search,
                &matcher,
                stage_budget,
                None,
                heartbeat,
            )?;
            if every_match && (work.limited || work.cut) {
                work = FileWork {
                    limited: true,
                    ..FileWork::default()
                };
            }
            slots
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push((ordinal, work));
            Ok::<(), SearchError>(())
        })?;
        let mut completed = slots
            .into_inner()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        completed.sort_by_key(|(ordinal, _)| *ordinal);
        for (ordinal, work) in completed {
            beat(heartbeat)?;
            commit(&window[ordinal], work, &mut search, &matcher, &mut summary)?;
        }
        let admitted = window_index
            .saturating_add(1)
            .saturating_mul(window_size)
            .min(candidates.len());
        if !every_match && path_output_saturated(&search, &summary) && admitted < candidates.len() {
            summary.limit_reached = true;
            break;
        }
    }
    beat(heartbeat)?;
    Ok((interpretation, summary))
}

fn beat<H>(heartbeat: &H) -> Result<(), SearchError>
where
    H: Fn() -> Result<(), Interruption> + Sync,
{
    heartbeat().map_err(SearchError::Interrupted)
}

fn compile_matcher(
    options: &SearchOptions,
) -> Result<(RegexMatcher, PatternInterpretation), SearchError> {
    let build_with = |pattern: &str, line_terminator| {
        let mut builder = RegexMatcherBuilder::new();
        builder
            .case_insensitive(options.ignore_case)
            .multi_line(options.multiline)
            .size_limit(REGEX_PROGRAM_BYTES)
            .dfa_size_limit(REGEX_DFA_BYTES_PER_THREAD)
            .nest_limit(REGEX_NEST_LIMIT)
            .line_terminator(line_terminator);
        builder.build(pattern)
    };
    let build_for_lines = |pattern: &str| {
        let rust_lines = options.line_rule == LineRule::RustLines;
        // With the flags `m` and `R`, `$` takes a carriage return that belongs
        // to the line for a part of the line ending.
        let own_line_ends = ["(?", "m", "R"].iter().all(|part| pattern.contains(part));
        let line_terminator =
            (!options.multiline && !(rust_lines && own_line_ends)).then_some(b'\n');
        match build_with(pattern, line_terminator) {
            // Without a line terminator the searcher strips each line and tests
            // it alone, so a line break in the pattern matches nothing.
            Err(error) if rust_lines && matches!(error.kind(), ErrorKind::NotAllowed(_)) => {
                build_with(pattern, None)
            }
            result => result,
        }
    };
    let build = |pattern: &str| match build_for_lines(pattern) {
        Err(_) if ends_in_comment(pattern) => build_for_lines(&format!("{pattern}\n")),
        result => result,
    };
    match options.pattern_mode {
        PatternMode::Literal => build(&regex::escape(&options.pattern))
            .map(|matcher| (matcher, PatternInterpretation::Literal))
            .map_err(|error| SearchError::Regex {
                pattern: options.pattern.clone(),
                message: error.to_string(),
            }),
        PatternMode::Regex => build(&options.pattern)
            .map(|matcher| (matcher, PatternInterpretation::Regex))
            .map_err(|error| SearchError::Regex {
                pattern: options.pattern.clone(),
                message: error.to_string(),
            }),
        PatternMode::RegexOrLiteral => match build(&options.pattern) {
            Ok(matcher) => Ok((matcher, PatternInterpretation::Regex)),
            Err(_) => build(&regex::escape(&options.pattern))
                .map(|matcher| (matcher, PatternInterpretation::LiteralFallback))
                .map_err(|error| SearchError::Regex {
                    pattern: options.pattern.clone(),
                    message: error.to_string(),
                }),
        },
    }
}

/// The regex library puts a pattern in a group, whose end a comment of the flag
/// `x` at the end of the pattern would swallow.
fn ends_in_comment(pattern: &str) -> bool {
    let valid = |pattern: &str| regex::bytes::Regex::new(pattern).is_ok();
    valid(pattern) && !valid(&format!("(?:{pattern})"))
}

fn compile_globs(options: &PathOptions) -> Result<Option<CompiledWalkGlob>, SearchError> {
    if options.globs.len() > options.search.limits.max_globs {
        return Err(SearchError::InvalidRequest(
            "glob count limit exceeded".into(),
        ));
    }
    let total = options.globs.iter().try_fold(0usize, |sum, glob| {
        sum.checked_add(glob.len())
            .ok_or_else(|| SearchError::InvalidRequest("glob byte count overflow".into()))
    })?;
    if total > options.search.limits.max_glob_bytes {
        return Err(SearchError::InvalidRequest(
            "glob byte limit exceeded".into(),
        ));
    }
    if options.globs.is_empty() {
        return Ok(None);
    }
    let normalized: Vec<String> = options
        .globs
        .iter()
        .map(|glob| {
            let glob = with_slashes(glob);
            if glob.contains('/') {
                glob
            } else {
                format!("**/{glob}")
            }
        })
        .collect();
    CompiledWalkGlob::new(normalized)
        .map(Some)
        .map_err(|error| SearchError::Glob {
            pattern: options.globs.join(","),
            message: error.kind().to_string(),
        })
}

fn absolute_path(path: &Path) -> Result<PathBuf, SearchError> {
    if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .map_err(|error| SearchError::Root {
                path: path.to_path_buf(),
                message: error.to_string(),
            })
    }
}

#[derive(Clone)]
struct Candidate {
    identity: FileIdentity,
}

fn collect_candidates<H>(
    options: &PathOptions,
    every_match: bool,
    root: &Path,
    globs: Option<&CompiledWalkGlob>,
    heartbeat: &H,
    summary: &mut SearchSummary,
) -> Result<Vec<Candidate>, SearchError>
where
    H: Fn() -> Result<(), Interruption> + Sync,
{
    beat(heartbeat)?;
    let metadata = std::fs::symlink_metadata(root).map_err(|error| SearchError::Root {
        path: root.to_path_buf(),
        message: error.to_string(),
    })?;
    if metadata.file_type().is_symlink() {
        summary.skipped.symlinks = 1;
        return Ok(Vec::new());
    }
    if !metadata.is_file() && !metadata.is_dir() {
        summary.skipped.special = 1;
        return Ok(Vec::new());
    }
    let limits = &options.search.limits;
    if !every_match && (options.search.limit == 0 || limits.max_global_items == 0) {
        beat(heartbeat)?;
        return Ok(Vec::new());
    }
    if metadata.is_file() {
        let native_relative = options
            .root
            .file_name()
            .map(PathBuf::from)
            .unwrap_or_default();
        let display_relative = display_path(&native_relative);
        let glob_allowed = globs.is_none_or(|compiled| compiled.is_match(&display_relative));
        let type_allowed = options
            .type_filter
            .as_ref()
            .is_none_or(|filter| filter.matches(&native_relative));
        if glob_allowed && type_allowed {
            return Ok(vec![Candidate {
                identity: FileIdentity {
                    absolute: root.to_path_buf(),
                    native_relative,
                    display_relative,
                },
            }]);
        }
        summary.skipped.filtered = 1;
        return Ok(Vec::new());
    }
    // Links are listed too, so that those to files can be counted.
    let mut filter = WalkFilter::all().node_modules_unless_mentioned(
        !options.skip_node_modules || mentions_node_modules(&options.globs),
    );
    if let Some(glob) = globs {
        filter = filter.glob(glob.clone());
    }
    let request = WalkRequest::new(root)
        .hidden(options.include_hidden)
        .gitignore(options.use_gitignore)
        .ignore_rules(options.ignore_rules)
        .skip_git(true)
        .skip_node_modules(false)
        .follow_links(FollowLinks::Never)
        .detail(WalkDetail::Minimal)
        .size_hints(SizeHintPolicy::Never)
        .order(WalkOrder::Path)
        .emit_root(false)
        .depth(1, usize::MAX)
        .directory_errors(DirectoryErrorMode::Visit)
        .cache(false)
        .filter(filter);
    let mut candidates = Vec::new();
    let mut exceeded = false;
    request
        .for_each_entry_with_heartbeat(
            || beat(heartbeat),
            |entry| {
                let absolute = entry.absolute_path.into_owned();
                let native_relative = absolute
                    .strip_prefix(root)
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|_| absolute.clone());
                let type_allowed = options
                    .type_filter
                    .as_ref()
                    .is_none_or(|filter| filter.matches(&native_relative));
                match entry.file_type {
                    FileType::File => {}
                    FileType::Dir => return Ok(ocean_walker::WalkDecision::Include),
                    FileType::Symlink => {
                        if type_allowed && absolute.is_file() {
                            summary.skipped.linked_files =
                                summary.skipped.linked_files.saturating_add(1);
                        }
                        return Ok(ocean_walker::WalkDecision::Include);
                    }
                }
                if !type_allowed {
                    summary.skipped.filtered = summary.skipped.filtered.saturating_add(1);
                    return Ok(ocean_walker::WalkDecision::Include);
                }
                if candidates.len() >= limits.max_candidates.unwrap_or(limits.max_global_items) {
                    exceeded = true;
                    return Ok(ocean_walker::WalkDecision::Stop);
                }
                candidates.push(Candidate {
                    identity: FileIdentity {
                        absolute,
                        native_relative,
                        display_relative: entry.display_relative_path.to_string(),
                    },
                });
                Ok(ocean_walker::WalkDecision::Include)
            },
            |failed| {
                let gone_or_closed = matches!(
                    failed.error.kind(),
                    io::ErrorKind::NotFound
                        | io::ErrorKind::NotADirectory
                        | io::ErrorKind::PermissionDenied
                );
                if failed.path == root && !gone_or_closed {
                    let error = WalkError::<SearchError>::InvalidData {
                        path: root.to_path_buf(),
                        message: failed.error.to_string(),
                    };
                    return Err(SearchError::Walk(error.to_string()));
                }
                summary.skipped.directory_errors =
                    summary.skipped.directory_errors.saturating_add(1);
                Ok(ocean_walker::WalkDecision::Include)
            },
        )
        .map_err(|error| match error {
            WalkError::Interrupted(error) => error,
            other => SearchError::Walk(other.to_string()),
        })?;
    if exceeded {
        return Err(SearchError::InvalidRequest(match limits.max_candidates {
            Some(max) => format!("more than {max} files to search; search a narrower folder"),
            None => "candidate count exceeds max_global_items".into(),
        }));
    }
    Ok(candidates)
}

fn mentions_node_modules(globs: &[String]) -> bool {
    globs.iter().any(|glob| {
        with_slashes(glob)
            .split('/')
            .any(|component| component == "node_modules")
    })
}

fn display_path(path: &Path) -> String {
    with_slashes(&path.to_string_lossy())
}

/// Only Windows separates folders with a backslash. Elsewhere it is a character of a name, and
/// in a glob it makes the next character count as itself.
fn with_slashes(text: &str) -> String {
    if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text.to_owned()
    }
}

#[derive(Default)]
struct FileWork {
    searched: bool,
    matches: Vec<ContentMatch>,
    match_count: u64,
    limited: bool,
    /// A line was cut to what was left of the text budget.
    cut: bool,
    skipped: SkipCounters,
}

/// With `deliver`, a content search passes each match on when it finds the next one, without a
/// limit on their number, and returns only the last one.
fn search_candidate<H>(
    candidate: &Candidate,
    options: &SearchOptions,
    matcher: &RegexMatcher,
    stage_budget: usize,
    deliver: Option<&mut dyn FnMut(ContentMatch)>,
    heartbeat: &H,
) -> Result<FileWork, SearchError>
where
    H: Fn() -> Result<(), Interruption> + Sync,
{
    beat(heartbeat)?;
    let mut file = match open_leaf(&candidate.identity.absolute) {
        Ok(file) => file,
        Err(skipped) => {
            return Ok(FileWork {
                skipped,
                ..FileWork::default()
            });
        }
    };
    let read_limit = options
        .limits
        .max_file_bytes
        .checked_add(1)
        .ok_or_else(|| {
            SearchError::InvalidLimits("file cap plus classifier byte overflow".into())
        })?;
    let mut bytes = Vec::new();
    let mut chunk = [0u8; READ_CHUNK_BYTES];
    while bytes.len() < read_limit {
        beat(heartbeat)?;
        let remaining = read_limit - bytes.len();
        let count = match file.read(&mut chunk[..remaining.min(READ_CHUNK_BYTES)]) {
            Ok(count) => count,
            Err(_) => {
                return Ok(FileWork {
                    skipped: SkipCounters {
                        read_errors: 1,
                        ..SkipCounters::default()
                    },
                    ..FileWork::default()
                });
            }
        };
        if count == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
    beat(heartbeat)?;
    if bytes.len() > options.limits.max_file_bytes {
        return Ok(FileWork {
            skipped: SkipCounters {
                oversized: 1,
                ..SkipCounters::default()
            },
            ..FileWork::default()
        });
    }
    search_loaded(&bytes, options, matcher, stage_budget, deliver, heartbeat)
}

/// Open a listed file, or say what it counts as instead.
fn open_leaf(path: &Path) -> Result<File, SkipCounters> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let opened = options
        .open(path)
        .and_then(|file| Ok((file.metadata()?, file)));
    let (metadata, file) = opened.map_err(|error| match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => SkipCounters {
            vanished: 1,
            ..SkipCounters::default()
        },
        #[cfg(unix)]
        _ if error.raw_os_error() == Some(libc::ELOOP) => SkipCounters {
            symlinks: 1,
            ..SkipCounters::default()
        },
        _ => SkipCounters {
            open_errors: 1,
            ..SkipCounters::default()
        },
    })?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(SkipCounters {
                symlinks: 1,
                ..SkipCounters::default()
            });
        }
    }
    if !metadata.is_file() {
        return Err(SkipCounters {
            not_regular: 1,
            ..SkipCounters::default()
        });
    }
    Ok(file)
}

fn search_loaded<H>(
    content: &[u8],
    options: &SearchOptions,
    matcher: &RegexMatcher,
    stage_budget: usize,
    deliver: Option<&mut dyn FnMut(ContentMatch)>,
    heartbeat: &H,
) -> Result<FileWork, SearchError>
where
    H: Fn() -> Result<(), Interruption> + Sync,
{
    beat(heartbeat)?;
    // Text can hold a stray zero byte.
    if content.contains(&0) && std::str::from_utf8(content).is_err() {
        return Ok(FileWork {
            skipped: SkipCounters {
                binary: 1,
                ..SkipCounters::default()
            },
            ..FileWork::default()
        });
    }
    let content = match options.line_rule {
        LineRule::Newline => Cow::Borrowed(content),
        LineRule::RustLines => without_windows_line_endings(content),
    };
    let collect_content = options.output_mode == OutputMode::Content;
    let mut searcher = SearcherBuilder::new()
        .line_number(collect_content)
        .multi_line(options.multiline)
        .before_context(if collect_content {
            options.context_before
        } else {
            0
        })
        .after_context(if collect_content {
            options.context_after
        } else {
            0
        })
        .build();
    let mut sink = CollectSink {
        heartbeat,
        collect_content,
        stop_after: match options.output_mode {
            OutputMode::Content => options.search_per_file_limit(),
            OutputMode::FilesWithMatches => 1,
            OutputMode::Count => usize::MAX,
        },
        line_rule: options.line_rule,
        max_line_bytes: options.limits.max_line_bytes,
        stage_budget,
        staged_bytes: 0,
        deliver,
        matches: Vec::new(),
        count: 0,
        before: Vec::new(),
        limited: false,
        cut: false,
    };
    let reader = HeartbeatReader {
        content: &content,
        heartbeat,
    };
    if let Err(error) = searcher.search_reader(matcher, reader, &mut sink) {
        return match error.downcast::<Interruption>() {
            Ok(interruption) => Err(SearchError::Interrupted(interruption)),
            Err(_) => Ok(FileWork {
                searched: true,
                skipped: SkipCounters {
                    search_errors: 1,
                    ..SkipCounters::default()
                },
                ..FileWork::default()
            }),
        };
    }
    beat(heartbeat)?;
    Ok(FileWork {
        searched: true,
        matches: sink.matches,
        match_count: sink.count,
        limited: sink.limited,
        cut: sink.cut,
        skipped: SkipCounters::default(),
    })
}

impl SearchOptions {
    fn search_per_file_limit(&self) -> usize {
        self.limits.max_matches_per_file
    }
}

/// Hands loaded text to the searcher in parts and asks the heartbeat before each one, so that a
/// search can also be ended where nothing matches.
struct HeartbeatReader<'a, H> {
    content: &'a [u8],
    heartbeat: &'a H,
}

impl<H> Read for HeartbeatReader<'_, H>
where
    H: Fn() -> Result<(), Interruption> + Sync,
{
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        (self.heartbeat)().map_err(io::Error::other)?;
        let size = buffer.len().min(READ_CHUNK_BYTES);
        self.content.read(&mut buffer[..size])
    }
}

struct CollectSink<'a, 'd, H> {
    heartbeat: &'a H,
    collect_content: bool,
    stop_after: usize,
    line_rule: LineRule,
    max_line_bytes: usize,
    stage_budget: usize,
    staged_bytes: usize,
    deliver: Option<&'d mut dyn FnMut(ContentMatch)>,
    matches: Vec<ContentMatch>,
    count: u64,
    before: Vec<TextLine>,
    limited: bool,
    cut: bool,
}

impl<H> CollectSink<'_, '_, H>
where
    H: Fn() -> Result<(), Interruption> + Sync,
{
    fn stage_line(&mut self, line_number: u64, bytes: &[u8]) -> Option<TextLine> {
        let remaining = self.stage_budget.saturating_sub(self.staged_bytes);
        if remaining == 0 {
            self.limited = true;
            return None;
        }
        let bytes = match self.line_rule {
            LineRule::Newline => bytes,
            // A carriage return that is left here belongs to the line.
            LineRule::RustLines => bytes.strip_suffix(b"\n").unwrap_or(bytes),
        };
        let line = text_line(line_number, bytes, self.max_line_bytes.min(remaining));
        self.staged_bytes = self.staged_bytes.saturating_add(line.text.len());
        self.cut |= line.truncation.is_some() && remaining < self.max_line_bytes;
        Some(line)
    }
}

impl<H> Sink for CollectSink<'_, '_, H>
where
    H: Fn() -> Result<(), Interruption> + Sync,
{
    type Error = io::Error;

    fn matched(
        &mut self,
        _searcher: &Searcher,
        matched: &SinkMatch<'_>,
    ) -> Result<bool, Self::Error> {
        (self.heartbeat)().map_err(io::Error::other)?;
        self.count = self.count.saturating_add(1);
        if !self.collect_content {
            return Ok(if self.stop_after == usize::MAX {
                true
            } else {
                usize::try_from(self.count).is_ok_and(|count| count < self.stop_after)
            });
        }
        if let Some(deliver) = &mut self.deliver {
            // The match before this one has all its context now.
            self.matches.drain(..).for_each(deliver);
        } else if self.matches.len() >= self.stop_after {
            self.before.clear();
            self.limited = true;
            return Ok(false);
        }
        let Some(line) = self.stage_line(matched.line_number().unwrap_or(0), matched.bytes())
        else {
            self.before.clear();
            return Ok(false);
        };
        self.matches.push(ContentMatch {
            line,
            context_before: std::mem::take(&mut self.before),
            context_after: Vec::new(),
            match_position: matched.absolute_byte_offset(),
        });
        // Continue so grep-searcher can deliver trailing context for this match. If this match
        // filled the per-file cap, the next matched record supplies truthful truncation evidence.
        Ok(true)
    }

    fn context(
        &mut self,
        _searcher: &Searcher,
        context: &SinkContext<'_>,
    ) -> Result<bool, Self::Error> {
        (self.heartbeat)().map_err(io::Error::other)?;
        if !self.collect_content {
            return Ok(true);
        }
        let Some(line) = self.stage_line(context.line_number().unwrap_or(0), context.bytes())
        else {
            return Ok(false);
        };
        match context.kind() {
            SinkContextKind::Before => self.before.push(line),
            SinkContextKind::After => {
                if let Some(last) = self.matches.last_mut() {
                    last.context_after.push(line);
                }
            }
            SinkContextKind::Other => {}
        }
        Ok(true)
    }
}

/// Replace each `\r\n` by `\n`, which leaves every line number as it was.
fn without_windows_line_endings(content: &[u8]) -> Cow<'_, [u8]> {
    if !content.contains(&b'\r') {
        return Cow::Borrowed(content);
    }
    let mut copy = Vec::with_capacity(content.len());
    for line in content.split_inclusive(|byte| *byte == b'\n') {
        if let Some(line) = line.strip_suffix(b"\r\n") {
            copy.extend_from_slice(line);
            copy.push(b'\n');
        } else {
            copy.extend_from_slice(line);
        }
    }
    Cow::Owned(copy)
}

fn trim_line_ending(mut bytes: &[u8]) -> &[u8] {
    if bytes.last() == Some(&b'\n') {
        bytes = &bytes[..bytes.len() - 1];
        if bytes.last() == Some(&b'\r') {
            bytes = &bytes[..bytes.len() - 1];
        }
    }
    bytes
}

fn text_line(line_number: u64, bytes: &[u8], max_bytes: usize) -> TextLine {
    let bytes = trim_line_ending(bytes);
    let original_bytes = bytes.len();
    // Bound the raw slice before lossy conversion. Invalid UTF-8 can expand by at most 3x, but
    // this prevents an arbitrarily long matching record from being materialized before clipping.
    let raw_prefix_bytes = original_bytes.min(max_bytes);
    let mut text = String::from_utf8_lossy(&bytes[..raw_prefix_bytes]).into_owned();
    let lossy_bytes = text.len();
    if text.len() > max_bytes {
        let mut boundary = max_bytes;
        while boundary > 0 && !text.is_char_boundary(boundary) {
            boundary -= 1;
        }
        text.truncate(boundary);
    }
    let was_truncated = raw_prefix_bytes < original_bytes || text.len() < lossy_bytes;
    let truncation = was_truncated.then_some(Truncation {
        original_bytes,
        returned_bytes: text.len(),
    });
    TextLine {
        line_number,
        text,
        truncation,
    }
}

fn content_text_bytes(matched: &ContentMatch) -> usize {
    matched
        .context_before
        .iter()
        .chain(std::iter::once(&matched.line))
        .chain(matched.context_after.iter())
        .fold(0usize, |sum, line| sum.saturating_add(line.text.len()))
}

fn commit_memory<H>(
    mut work: FileWork,
    options: &SearchOptions,
    summary: &mut SearchSummary,
    heartbeat: &H,
) -> Result<MemoryOutput, SearchError>
where
    H: Fn() -> Result<(), Interruption> + Sync,
{
    beat(heartbeat)?;
    match options.output_mode {
        OutputMode::Content => {
            let mut selected = Vec::new();
            let mut skipped = 0u64;
            for matched in work.matches.drain(..) {
                beat(heartbeat)?;
                if skipped < options.offset {
                    skipped += 1;
                    continue;
                }
                if u64::try_from(selected.len()).unwrap_or(u64::MAX) >= options.limit {
                    summary.limit_reached = true;
                    break;
                }
                let bytes = content_text_bytes(&matched);
                if usize::try_from(summary.result_text_bytes)
                    .unwrap_or(usize::MAX)
                    .saturating_add(bytes)
                    > options.limits.max_result_text_bytes
                {
                    summary.limit_reached = true;
                    break;
                }
                summary.result_text_bytes = summary.result_text_bytes.saturating_add(bytes as u64);
                selected.push(matched);
            }
            summary.units_returned = selected.len() as u64;
            summary.reported_files = u64::from(!selected.is_empty());
            summary.overscanned_matches =
                summary.matches_seen.saturating_sub(summary.units_returned);
            Ok(MemoryOutput::Content(selected))
        }
        OutputMode::Count => {
            let available = work.match_count.saturating_sub(options.offset);
            let count = available.min(options.limit);
            summary.units_returned = count;
            summary.reported_files = u64::from(count > 0);
            summary.limit_reached = count < available;
            Ok(MemoryOutput::Count(count))
        }
        OutputMode::FilesWithMatches => {
            let matched = work.match_count > 0 && options.offset == 0 && options.limit > 0;
            summary.units_returned = u64::from(matched);
            summary.reported_files = u64::from(matched);
            summary.limit_reached = work.match_count > 0 && !matched;
            Ok(MemoryOutput::FilesWithMatches(matched))
        }
    }
}

fn empty_path_output(mode: OutputMode) -> PathOutput {
    match mode {
        OutputMode::Content => PathOutput::Content(Vec::new()),
        OutputMode::Count => PathOutput::Count(Vec::new()),
        OutputMode::FilesWithMatches => PathOutput::FilesWithMatches(Vec::new()),
    }
}

fn path_output_saturated(options: &SearchOptions, summary: &SearchSummary) -> bool {
    summary.units_returned >= options.limit
        || summary.reported_files >= options.limits.max_reported_files as u64
        || (options.output_mode == OutputMode::Content
            && summary.result_text_bytes >= options.limits.max_result_text_bytes as u64)
}

fn commit_file<H>(
    identity: &FileIdentity,
    mut work: FileWork,
    options: &SearchOptions,
    output: &mut PathOutput,
    summary: &mut SearchSummary,
    heartbeat: &H,
) -> Result<(), SearchError>
where
    H: Fn() -> Result<(), Interruption> + Sync,
{
    beat(heartbeat)?;
    summary.add_file(&work);
    match output {
        PathOutput::Content(rows) => {
            let mut reported_this_file = false;
            for matched in work.matches.drain(..) {
                beat(heartbeat)?;
                if summary.overscanned_matches < options.offset {
                    summary.overscanned_matches = summary.overscanned_matches.saturating_add(1);
                    continue;
                }
                if summary.units_returned >= options.limit
                    || (!reported_this_file
                        && summary.reported_files >= options.limits.max_reported_files as u64)
                {
                    summary.limit_reached = true;
                    summary.overscanned_matches = summary.overscanned_matches.saturating_add(1);
                    continue;
                }
                let text_bytes = content_text_bytes(&matched);
                let owned = usize::try_from(summary.result_text_bytes).unwrap_or(usize::MAX);
                if owned.saturating_add(text_bytes) > options.limits.max_result_text_bytes {
                    summary.limit_reached = true;
                    summary.overscanned_matches = summary.overscanned_matches.saturating_add(1);
                    continue;
                }
                summary.result_text_bytes =
                    summary.result_text_bytes.saturating_add(text_bytes as u64);
                rows.push(FileContentMatch {
                    file: identity.clone(),
                    matched,
                });
                if !reported_this_file {
                    summary.reported_files = summary.reported_files.saturating_add(1);
                    reported_this_file = true;
                }
                summary.units_returned = summary.units_returned.saturating_add(1);
            }
        }
        PathOutput::Count(rows) => {
            let skipped = options
                .offset
                .saturating_sub(summary.overscanned_matches)
                .min(work.match_count);
            summary.overscanned_matches = summary.overscanned_matches.saturating_add(skipped);
            let available = work.match_count.saturating_sub(skipped);
            let selected = available.min(options.limit.saturating_sub(summary.units_returned));
            if selected > 0 && rows.len() < options.limits.max_reported_files {
                rows.push(FileCount {
                    file: identity.clone(),
                    count: selected,
                });
                summary.reported_files = summary.reported_files.saturating_add(1);
                summary.units_returned = summary.units_returned.saturating_add(selected);
            } else if selected > 0 {
                summary.limit_reached = true;
            }
            if selected < available {
                summary.limit_reached = true;
            }
        }
        PathOutput::FilesWithMatches(rows) => {
            if work.match_count == 0 {
                return Ok(());
            }
            if summary.overscanned_matches < options.offset {
                summary.overscanned_matches = summary.overscanned_matches.saturating_add(1);
            } else if summary.units_returned < options.limit
                && rows.len() < options.limits.max_reported_files
            {
                rows.push(MatchedFile {
                    file: identity.clone(),
                });
                summary.reported_files = summary.reported_files.saturating_add(1);
                summary.units_returned = summary.units_returned.saturating_add(1);
            } else {
                summary.limit_reached = true;
            }
        }
    }
    Ok(())
}

/// Pass a file's matches and its end to `visit`. A `limited` file is read again, because its rows
/// were dropped. A visitor that wants only counts turns `options` into a count of the other files.
fn visit_file<H>(
    candidate: &Candidate,
    mut work: FileWork,
    options: &mut SearchOptions,
    matcher: &RegexMatcher,
    summary: &mut SearchSummary,
    heartbeat: &H,
    visit: &mut impl FnMut(PathEvent<'_>) -> Wanted,
) -> Result<(), SearchError>
where
    H: Fn() -> Result<(), Interruption> + Sync,
{
    beat(heartbeat)?;
    let file = &candidate.identity;
    let mut text_bytes = 0u64;
    let mut deliver = |matched: ContentMatch| {
        text_bytes = text_bytes.saturating_add(content_text_bytes(&matched) as u64);
        visit(PathEvent::Match { file, matched });
    };
    if work.limited {
        work = search_candidate(
            candidate,
            options,
            matcher,
            usize::MAX,
            Some(&mut deliver),
            heartbeat,
        )?;
    }
    // A file of the same window may have its rows although only counts are wanted by now.
    if options.output_mode == OutputMode::Content {
        for matched in work.matches.drain(..) {
            beat(heartbeat)?;
            deliver(matched);
        }
    }
    summary.add_file(&work);
    summary.result_text_bytes = summary.result_text_bytes.saturating_add(text_bytes);
    if work.match_count > 0 {
        summary.units_returned = summary.units_returned.saturating_add(work.match_count);
        summary.reported_files = summary.reported_files.saturating_add(1);
        let done = PathEvent::FileDone {
            file,
            matches: work.match_count,
        };
        if visit(done) == Wanted::Counts {
            options.output_mode = OutputMode::Count;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{
        compile_globs, content_text_bytes, display_path, mentions_node_modules, open_leaf,
        path_output_saturated, text_line, trim_line_ending, ContentMatch, OutputMode, PathOptions,
        SearchError, SearchLimits, SearchOptions, SearchSummary, SkipCounters, TextLine,
        Truncation,
    };

    #[test]
    fn trim_line_ending_removes_only_lf_and_crlf() {
        assert_eq!(trim_line_ending(b"line\n"), b"line");
        assert_eq!(trim_line_ending(b"line\r\n"), b"line");
        assert_eq!(trim_line_ending(b"line\r"), b"line\r");
        assert_eq!(trim_line_ending(b"line"), b"line");
    }

    #[test]
    fn text_line_clips_at_utf8_boundaries() {
        for (input, limit, expected, original_bytes, returned_bytes) in [
            ("aéz\r\n", 2, "a", 4, 1),
            ("é\u{1f600}z", 4, "é", 7, 2),
            // Three bytes of the emoji leave room for the lossy replacement.
            ("é\u{1f600}z", 5, "é\u{fffd}", 7, 5),
        ] {
            let line = text_line(1, input.as_bytes(), limit);
            assert_eq!(line.text, expected);
            assert_eq!(
                line.truncation,
                Some(Truncation {
                    original_bytes,
                    returned_bytes,
                })
            );
        }
    }

    #[test]
    fn text_line_exact_fit_needs_no_truncation() {
        let line = text_line(1, "aé\n".as_bytes(), 3);
        assert_eq!(line.text, "aé");
        assert_eq!(line.truncation, None);
    }

    #[test]
    fn text_line_zero_limit_returns_no_bytes() {
        let line = text_line(1, b"abc", 0);
        assert_eq!(line.text, "");
        assert_eq!(
            line.truncation,
            Some(Truncation {
                original_bytes: 3,
                returned_bytes: 0,
            })
        );
    }

    #[test]
    fn text_line_counts_expanded_replacement_character_in_returned_bytes() {
        let line = text_line(1, b"a\xffb", 4);
        assert_eq!(line.text, "a\u{fffd}");
        assert_eq!(
            line.truncation,
            Some(Truncation {
                original_bytes: 3,
                returned_bytes: 4,
            })
        );
    }

    #[test]
    fn a_file_that_is_gone_is_no_open_error() {
        let temp = tempfile::TempDir::new().unwrap();
        std::fs::write(temp.path().join("file"), "").unwrap();
        let gone = SkipCounters {
            vanished: 1,
            ..SkipCounters::default()
        };
        // Its folder may have become a file.
        for path in ["gone", "file/gone"] {
            assert_eq!(open_leaf(&temp.path().join(path)).unwrap_err(), gone);
        }
    }

    #[test]
    fn mentions_node_modules_requires_a_whole_path_component() {
        assert!(mentions_node_modules(&["node_modules/**".into()]));
        assert_eq!(
            mentions_node_modules(&[r"a\node_modules\b".into()]),
            cfg!(windows)
        );
        assert!(!mentions_node_modules(&["my_node_modules/x".into()]));
    }

    fn glob_limit_options(globs: &[&str], max_globs: usize, max_glob_bytes: usize) -> PathOptions {
        let search = SearchOptions {
            limits: SearchLimits {
                max_globs,
                max_glob_bytes,
                ..SearchLimits::default()
            },
            ..SearchOptions::default()
        };
        PathOptions {
            globs: globs.iter().map(|glob| (*glob).to_string()).collect(),
            ..PathOptions::new("root", search)
        }
    }

    #[test]
    fn compile_globs_accepts_exactly_max_globs() {
        let options = glob_limit_options(&["*.rs", "*.md"], 2, 1024);
        assert!(compile_globs(&options).unwrap().is_some());
    }

    #[test]
    fn compile_globs_rejects_more_than_max_globs() {
        let options = glob_limit_options(&["*.rs", "*.md", "*.toml"], 2, 1024);
        assert!(matches!(
            compile_globs(&options),
            Err(SearchError::InvalidRequest(message)) if message == "glob count limit exceeded"
        ));
    }

    #[test]
    fn compile_globs_rejects_total_bytes_over_max_glob_bytes() {
        let mut options = glob_limit_options(&["aaaa", "bbbb"], 16, 8);
        // Exactly `max_glob_bytes` total bytes is still accepted.
        assert!(compile_globs(&options).unwrap().is_some());
        options.globs.push("c".to_string());
        assert!(matches!(
            compile_globs(&options),
            Err(SearchError::InvalidRequest(message)) if message == "glob byte limit exceeded"
        ));
    }

    #[test]
    fn compile_globs_without_globs_returns_none() {
        let options = glob_limit_options(&[], 16, 1024);
        assert!(compile_globs(&options).unwrap().is_none());
    }

    #[test]
    fn path_output_saturated_fires_at_unit_limit_boundary() {
        let options = SearchOptions::default();
        let below = SearchSummary {
            units_returned: options.limit - 1,
            ..SearchSummary::default()
        };
        assert!(!path_output_saturated(&options, &below));
        let at = SearchSummary {
            units_returned: options.limit,
            ..SearchSummary::default()
        };
        assert!(path_output_saturated(&options, &at));
    }

    #[test]
    fn path_output_saturated_fires_at_reported_files_boundary() {
        let options = SearchOptions {
            limits: SearchLimits {
                max_reported_files: 2,
                ..SearchLimits::default()
            },
            ..SearchOptions::default()
        };
        let below = SearchSummary {
            reported_files: 1,
            ..SearchSummary::default()
        };
        assert!(!path_output_saturated(&options, &below));
        let at = SearchSummary {
            reported_files: 2,
            ..SearchSummary::default()
        };
        assert!(path_output_saturated(&options, &at));
    }

    #[test]
    fn path_output_saturated_fires_at_result_text_bytes_boundary_in_content_mode() {
        let options = SearchOptions {
            output_mode: OutputMode::Content,
            limits: SearchLimits {
                max_result_text_bytes: 16,
                ..SearchLimits::default()
            },
            ..SearchOptions::default()
        };
        let below = SearchSummary {
            result_text_bytes: 15,
            ..SearchSummary::default()
        };
        assert!(!path_output_saturated(&options, &below));
        let at = SearchSummary {
            result_text_bytes: 16,
            ..SearchSummary::default()
        };
        assert!(path_output_saturated(&options, &at));
    }

    #[test]
    fn path_output_saturated_ignores_result_text_bytes_in_count_and_files_modes() {
        let saturated_text = SearchSummary {
            result_text_bytes: u64::MAX,
            ..SearchSummary::default()
        };
        let count = SearchOptions {
            output_mode: OutputMode::Count,
            ..SearchOptions::default()
        };
        assert!(!path_output_saturated(&count, &saturated_text));
        let files = SearchOptions {
            output_mode: OutputMode::FilesWithMatches,
            ..SearchOptions::default()
        };
        assert!(!path_output_saturated(&files, &saturated_text));
        let content = SearchOptions::default();
        assert!(path_output_saturated(&content, &saturated_text));
    }

    fn content_line(line_number: u64, text: &str) -> TextLine {
        TextLine {
            line_number,
            text: text.to_string(),
            truncation: None,
        }
    }

    #[test]
    fn content_text_bytes_without_context_counts_only_the_match_line() {
        let matched = ContentMatch {
            line: content_line(2, "needle in the line"),
            context_before: Vec::new(),
            context_after: Vec::new(),
            match_position: 0,
        };
        assert_eq!(content_text_bytes(&matched), "needle in the line".len());
    }

    #[test]
    fn content_text_bytes_sums_before_match_and_after_lines() {
        let matched = ContentMatch {
            line: content_line(2, "match"),
            context_before: vec![content_line(1, "before")],
            context_after: vec![content_line(3, "after")],
            match_position: 0,
        };
        assert_eq!(
            content_text_bytes(&matched),
            "before".len() + "match".len() + "after".len()
        );
    }

    #[test]
    fn content_text_bytes_counts_utf8_bytes_not_chars() {
        // Four characters, but 2 + 4 + 2 + 1 = 9 UTF-8 bytes.
        let text = "é\u{1f680}éz";
        assert_eq!(text.chars().count(), 4);
        assert_eq!(text.len(), 9);
        let matched = ContentMatch {
            line: content_line(1, text),
            context_before: Vec::new(),
            context_after: Vec::new(),
            match_position: 0,
        };
        assert_eq!(content_text_bytes(&matched), 9);
    }

    #[test]
    #[cfg(not(windows))]
    fn display_path_keeps_relative_and_absolute_unix_paths() {
        assert_eq!(
            display_path(Path::new("crates/ocean-search/src/lib.rs")),
            "crates/ocean-search/src/lib.rs"
        );
        assert_eq!(
            display_path(Path::new("/tmp/ocean/needle.txt")),
            "/tmp/ocean/needle.txt"
        );
    }

    fn options_with_limits(max_result_text_bytes: usize, path_window: usize) -> SearchOptions {
        SearchOptions {
            limits: SearchLimits {
                max_result_text_bytes,
                path_window,
                ..SearchLimits::default()
            },
            ..SearchOptions::default()
        }
    }

    #[test]
    fn path_stage_budget_per_candidate_default_limits_divide_text_bytes_by_window() {
        let options = SearchOptions::default();
        assert_eq!(options.limits.path_window, 64);
        assert_eq!(
            options.path_stage_budget_per_candidate(),
            SearchLimits::default().max_result_text_bytes / 64
        );
        assert_eq!(options.path_stage_budget_per_candidate(), 128 * 1024);
    }

    #[test]
    fn path_stage_budget_per_candidate_is_zero_for_zero_window_without_panicking() {
        assert_eq!(
            options_with_limits(1024, 0).path_stage_budget_per_candidate(),
            0
        );
        assert_eq!(
            options_with_limits(0, 0).path_stage_budget_per_candidate(),
            0
        );
    }

    #[test]
    fn path_stage_budget_per_candidate_is_zero_when_text_bytes_are_below_window() {
        assert_eq!(
            options_with_limits(63, 64).path_stage_budget_per_candidate(),
            0
        );
        assert_eq!(
            options_with_limits(0, 64).path_stage_budget_per_candidate(),
            0
        );
    }

    #[test]
    fn path_stage_budget_per_candidate_returns_quotient_for_exact_multiples() {
        assert_eq!(
            options_with_limits(64, 64).path_stage_budget_per_candidate(),
            1
        );
        assert_eq!(
            options_with_limits(640, 64).path_stage_budget_per_candidate(),
            10
        );
        assert_eq!(
            options_with_limits(1000, 1).path_stage_budget_per_candidate(),
            1000
        );
        // Non-exact division truncates toward zero.
        assert_eq!(
            options_with_limits(100, 64).path_stage_budget_per_candidate(),
            1
        );
    }
}
