//! The panel of `/context`, `/diff`, `/spend`, `/extensions`, `/jobs`, `/memory`,
//! `/rules`, `/lsp`, `/status` and `/mcp`: what the daemon knows about the session, its folder, the
//! use of the models, the tool servers or itself, to read and scroll through.

pub mod spend;

use std::{
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};

use crossterm::event::{KeyCode, KeyEvent, MouseButton, MouseEvent, MouseEventKind};
use ocean_core::{
    extensions::ListedExtension, ContextBreakdown, DiffFile, FileChange, FolderRules, RulesFile,
    SavedNote, SessionDiff, UntrustedSkills,
};
use ratatui::{
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear},
    Frame,
};

use super::{
    client::{Job, LspServer},
    components::{
        chat::{diff_line, sanitize_line},
        editor::wrap_ranges,
    },
    diff::{patch_rows, DiffRow},
    editor::size_label,
    panel::fit_cells,
    sessions::{ago, group_digits, short_cwd},
    theme::{self, g},
};

mod extensions;
mod memory;
mod status;
pub use memory::NoteKey;
pub use status::DaemonStatus;

const NOT_MEASURED: &str = "Not measured yet. Ocean measures the window at each answer, except \
                            from models that run in their own command line program.";
const WHEEL_ROWS: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Topic {
    Context,
    Extensions,
    Changes,
    Spend,
    Jobs,
    Memory,
    Rules,
    LanguageServers,
    Status,
    ToolServers,
}

impl Topic {
    fn title(self) -> &'static str {
        match self {
            Self::Context => "CONTEXT",
            Self::Extensions => "EXTENSIONS",
            Self::Changes => "CHANGES",
            Self::Spend => "SPEND",
            Self::Jobs => "JOBS",
            Self::Memory => "MEMORY",
            Self::Rules => "RULES",
            Self::LanguageServers => "LANGUAGE SERVERS",
            Self::Status => "STATUS",
            Self::ToolServers => "TOOL SERVERS",
        }
    }

    fn widest(self) -> u16 {
        match self {
            Self::Changes | Self::Jobs | Self::Memory | Self::ToolServers => 120,
            // The digest in a command stays on one line.
            Self::Extensions => 130,
            _ => 76,
        }
    }
}

#[derive(Debug)]
pub enum Answer {
    Context(Option<ContextBreakdown>),
    Extensions(Vec<ListedExtension>),
    Changes(Changes),
    Spend(Box<spend::Spend>),
    Jobs(Vec<Job>),
    Memory(Vec<SavedNote>),
    Rules(FolderRules),
    LanguageServers(Vec<LspServer>),
    Status(DaemonStatus),
    /// What `ocean mcp` says.
    ToolServers(String),
}

/// A session's changes, with the patch of each file read into rows.
#[derive(Debug)]
pub struct Changes {
    diff: SessionDiff,
    patches: Vec<Vec<DiffRow>>,
}

impl From<SessionDiff> for Changes {
    fn from(mut diff: SessionDiff) -> Self {
        let patches = diff.files.iter_mut();
        let patches = patches.map(|file| patch_rows(&std::mem::take(&mut file.patch)));
        Self {
            patches: patches.collect(),
            diff,
        }
    }
}

pub struct Panel {
    topic: Topic,
    /// Tells this panel's answer from that of a panel closed before it.
    request: u64,
    home: PathBuf,
    answer: Option<Result<Arc<Answer>, String>>,
    page: Page,
    /// The row at the top.
    scroll: usize,
    /// The extension or note that is shown whole.
    selected: usize,
    search: memory::Search,
    area: Rect,
}

impl Panel {
    pub fn new(topic: Topic, request: u64, home: PathBuf) -> Self {
        Self {
            topic,
            request,
            home,
            answer: None,
            page: Page::default(),
            scroll: 0,
            selected: 0,
            search: memory::Search::default(),
            area: Rect::default(),
        }
    }

    pub fn is(&self, topic: Topic) -> bool {
        self.topic == topic
    }

    pub fn answered(&mut self, request: u64, answer: &Result<Arc<Answer>, String>) {
        if request == self.request {
            self.answer = Some(answer.clone());
            self.page = Page::default();
            self.search.waits = false;
            self.selected = self.selected.min(self.entries().saturating_sub(1));
        }
    }

    /// The project that `key` says yes to. The panel waits for a new answer then.
    pub fn trusted_by(&mut self, key: &KeyEvent) -> Option<UntrustedSkills> {
        let Some(Ok(answer)) = &self.answer else {
            return None;
        };
        let Answer::Rules(rules) = &**answer else {
            return None;
        };
        let skills = rules.untrusted_skills.clone();
        let skills = skills.filter(|_| key.code == KeyCode::Char('y'))?;
        self.answer = None;
        self.page = Page::default();
        Some(skills)
    }

    /// Handles a key, and returns whether it closes the panel.
    pub fn key(&mut self, key: KeyEvent) -> bool {
        if matches!(key.code, KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q')) {
            return true;
        }
        if self.select(key.code) {
            return false;
        }
        let files = || self.page.files.iter().map(|(row, _)| *row);
        let row = match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.scroll.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => self.scroll + 1,
            KeyCode::PageUp => self.scroll.saturating_sub(self.visible()),
            KeyCode::PageDown => self.scroll + self.visible(),
            KeyCode::Home => 0,
            KeyCode::End => self.page.rows.len(),
            KeyCode::Left => files().rfind(|row| *row < self.scroll).unwrap_or(0),
            KeyCode::Right => files()
                .find(|row| *row > self.scroll)
                .unwrap_or(self.scroll),
            _ => return false,
        };
        self.scroll_to(row);
        false
    }

    /// Handles the mouse, and returns whether it closes the panel.
    pub fn mouse(&mut self, mouse: MouseEvent) -> bool {
        match mouse.kind {
            MouseEventKind::ScrollUp if self.select(KeyCode::Up) => {}
            MouseEventKind::ScrollDown if self.select(KeyCode::Down) => {}
            MouseEventKind::ScrollUp => self.scroll_to(self.scroll.saturating_sub(WHEEL_ROWS)),
            MouseEventKind::ScrollDown => self.scroll_to(self.scroll + WHEEL_ROWS),
            MouseEventKind::Down(MouseButton::Left) => {
                if !self.area.contains((mouse.column, mouse.row).into()) {
                    return true;
                }
                if let Some(row) = mouse.row.checked_sub(self.area.y + 1) {
                    self.select_at(self.scroll + usize::from(row));
                }
            }
            _ => {}
        }
        false
    }

    fn visible(&self) -> usize {
        self.area.height.saturating_sub(2).into()
    }

    /// Puts `row` at the top, but no row past the last page or the last file.
    fn scroll_to(&mut self, row: usize) {
        let mut last = self.page.rows.len().saturating_sub(self.visible());
        if let (1.., Some((file, _))) = (last, self.page.files.last()) {
            last = last.max(*file);
        }
        self.scroll = row.min(last);
    }

    pub fn draw(&mut self, frame: &mut Frame) {
        let full = frame.area();
        let width = self.topic.widest().min(full.width.saturating_sub(4));
        let columns = usize::from(width.saturating_sub(4));
        if self.page.width != columns {
            self.page = self.lay_out(columns);
        }
        let rows = self.page.rows.len();
        let height = match self.topic {
            // It stays where it is while somebody types.
            Topic::Memory => 30,
            _ => u16::try_from(rows + 2).unwrap_or(u16::MAX),
        };
        let height = height.min(full.height.saturating_sub(4));
        self.area = Rect::new(
            full.x + (full.width - width) / 2,
            full.y + (full.height - height) / 2,
            width,
            height,
        );
        self.scroll_to(self.row_of_selection());

        let mut title = format!(" {} ", self.topic.title());
        let files = self.page.files.iter();
        if let Some((_, file)) = files.rev().find(|(row, _)| *row <= self.scroll) {
            title += &format!("{} {} ", g("·", "-"), sanitize_line(file));
        }
        let mut keys = Span::raw("");
        if self.topic == Topic::Memory {
            title += &self.searched(columns.saturating_sub(title.len()));
            keys = colored(self.keys(), theme::COMMENT);
        }
        let mut block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(theme::EDGE).bg(theme::SLATE))
            .style(Style::default().bg(theme::SLATE))
            .title(Span::styled(
                fit_cells(&title, usize::from(width.saturating_sub(2))),
                Style::default()
                    .fg(theme::CYAN)
                    .add_modifier(Modifier::BOLD),
            ));
        let end = rows.min(self.scroll + self.visible());
        let position = format!(" {}-{end} of {rows} ", self.scroll + 1);
        let fits = keys.width() + position.len() <= columns;
        if fits && (end < rows || self.scroll > 0) {
            let position = Span::styled(position, Style::default().fg(theme::COMMENT));
            block = block.title_bottom(Line::from(position).right_aligned());
        }
        block = block.title_bottom(keys);
        let inner = block.inner(self.area);
        frame.render_widget(Clear, self.area);
        frame.render_widget(block, self.area);
        for (y, row) in (inner.y..inner.bottom()).zip(&self.page.rows[self.scroll..]) {
            frame.render_widget(
                row,
                Rect::new(inner.x + 1, y, inner.width.saturating_sub(2), 1),
            );
        }
    }

    fn lay_out(&self, width: usize) -> Page {
        let mut page = Page {
            width,
            ..Page::default()
        };
        match &self.answer {
            None => page.say("loading…", theme::COMMENT),
            Some(Err(error)) => page.say(error, theme::RED),
            Some(Ok(answer)) => match &**answer {
                Answer::Context(Some(context)) => page.context(context),
                Answer::Context(None) => page.say(NOT_MEASURED, theme::COMMENT),
                Answer::Extensions(extensions) => page.list_extensions(extensions, self.selected),
                Answer::Changes(changes) => page.changes(changes, &self.home),
                Answer::Spend(spend) => page.spend(spend),
                Answer::Jobs(jobs) => page.jobs(jobs),
                Answer::Memory(notes) => page.list_notes(notes, self.selected, &self.search),
                Answer::Rules(rules) => page.rules(rules, &self.home),
                Answer::LanguageServers(servers) => page.language_servers(servers),
                Answer::Status(status) => page.status(status),
                Answer::ToolServers(said) => {
                    said.lines().for_each(|line| page.say(line, theme::FG));
                }
            },
        }
        page
    }
}

/// An answer laid out in rows of `width` cells.
#[derive(Default)]
struct Page {
    width: usize,
    rows: Vec<Line<'static>>,
    /// The changed files whose patch is shown, each with the row it starts at.
    files: Vec<(usize, String)>,
    /// The rows of each extension or note.
    entries: Vec<Range<usize>>,
}

impl Page {
    fn blank(&mut self) {
        self.rows.push(Line::default());
    }

    fn say(&mut self, text: &str, color: Color) {
        self.hang(Vec::new(), vec![colored(text, color)]);
    }

    /// Adds `text` beside `head`, wrapped where it meets the edge.
    fn hang(&mut self, head: Vec<Span<'static>>, text: Vec<Span<'static>>) {
        let indent = head.iter().map(Span::width).sum();
        let mut plain = String::new();
        let mut styles = Vec::new();
        for span in &text {
            let clean = sanitize_line(&span.content);
            styles.extend(clean.chars().map(|char| (char, span.style)));
            plain += &clean;
        }
        let mut head = Some(head);
        for (start, end) in wrap_ranges(&plain, self.width.saturating_sub(indent)) {
            let mut row = head
                .take()
                .unwrap_or_else(|| vec![Span::raw(" ".repeat(indent))]);
            let runs = styles[start..end].chunk_by(|a, b| a.1 == b.1);
            row.extend(runs.map(|run| {
                Span::styled(
                    run.iter().map(|(char, _)| *char).collect::<String>(),
                    run[0].1,
                )
            }));
            self.rows.push(Line::from(row));
        }
    }

    fn context(&mut self, context: &ContextBreakdown) {
        let window = context.context_window;
        let used = context.used_tokens();
        let about = if context.counted { "" } else { "~" };
        let parts = &context.parts;
        let tools = format!(
            "{} of {} offered",
            context.tools_offered, context.tools_total
        );
        let mut messages = count(context.messages_total, "message");
        if context.messages_sent != context.messages_total {
            messages = format!("{} of {messages}", context.messages_sent);
        }
        let part = |label, tokens, color, detail| (label, "~", tokens, color, detail);
        let slices = [
            part("System prompt", parts.system, theme::BLUE, ""),
            part("Rules files", parts.rules, theme::MAGENTA, ""),
            part("Tools", parts.tools, theme::ORANGE, tools.as_str()),
            part("Conversation", parts.conversation, theme::CYAN, &messages),
            part(
                "Tool use",
                parts.tool_use,
                theme::GREEN,
                "calls and results",
            ),
            part("Images", parts.images, theme::YELLOW, ""),
            (
                "Last answer",
                about,
                context.reply_tokens,
                theme::DEEPBLUE,
                "",
            ),
        ];

        self.hang(Vec::new(), vec![bold(&context.model)]);
        let used_tokens = group_digits(used as usize);
        if window == 0 {
            self.say(&format!("{about}{used_tokens} tokens"), theme::FG);
        } else {
            let line = format!(
                "{about}{used_tokens} of {} tokens, {}",
                group_digits(window as usize),
                share(used, window)
            );
            self.say(&line, theme::FG);
            let cells = (0..self.width as u64).map(|cell| {
                let middle = (2 * cell + 1) * window / (2 * self.width as u64);
                let mut end = 0;
                let slice = slices.iter().find(|(_, _, tokens, ..)| {
                    end += tokens;
                    middle < end
                });
                match slice {
                    Some((_, _, _, color, _)) => colored(g("█", "#"), *color),
                    None => colored(g("░", "."), theme::EDGE),
                }
            });
            let bar = Line::from(cells.collect::<Vec<_>>());
            self.rows.push(bar);
        }
        self.blank();
        for (label, about, tokens, color, detail) in slices {
            if tokens > 0 {
                let swatch = colored(g("█ ", "# "), color);
                self.tokens(swatch, label, about, tokens, window, detail);
            }
        }
        if window > 0 {
            let swatch = colored(g("░ ", ". "), theme::EDGE);
            let free = window.saturating_sub(used);
            self.tokens(swatch, "Free", about, free, window, "");
        }

        self.blank();
        if let Some(cache) = context.cache {
            for (label, tokens) in [("From cache", cache.read), ("New in cache", cache.written)] {
                if tokens > 0 {
                    let whole = context.prompt_tokens;
                    self.tokens(Span::raw("  "), label, "", tokens, whole, "of the prompt");
                }
            }
            self.blank();
        }
        let measured = since(context.measured_ms);
        let mut remark = if context.counted {
            format!(
                "Counted by the provider {measured}. It counts a prompt as a whole, so Ocean \
                 estimates each part of it (~)."
            )
        } else {
            format!("Estimated by Ocean {measured}: the provider has not counted this prompt.")
        };
        if context.counted && context.cache.is_none() {
            remark += " It reported no use of its cache.";
        }
        self.say(&remark, theme::COMMENT);
    }

    fn tokens(
        &mut self,
        swatch: Span<'static>,
        label: &str,
        about: &str,
        tokens: u64,
        whole: u64,
        detail: &str,
    ) {
        let amount = format!("{about}{}", group_digits(tokens as usize));
        let mut row = vec![
            swatch,
            colored(&format!("{label:<14}{amount:>10}"), theme::FG),
            colored(&format!("{:>6}", share(tokens, whole)), theme::COMMENT),
        ];
        let taken: usize = row.iter().map(Span::width).sum();
        if taken + 2 + detail.len() <= self.width {
            row.push(colored(&format!("  {detail}"), theme::COMMENT));
        }
        self.rows.push(Line::from(row));
    }

    fn changes(&mut self, Changes { diff, patches }: &Changes, home: &Path) {
        let files = &diff.files;
        if !diff.root.is_empty() {
            let mut place = short_cwd(Path::new(&diff.root), Some(home));
            if let Some(base) = &diff.base {
                place += if base.session_start {
                    ", since the session started at "
                } else {
                    ", compared with "
                };
                place.extend(base.commit.chars().take(10));
            }
            self.say(&place, theme::COMMENT);
            let lines = files.iter().filter_map(|file| file.lines);
            let (added, removed) = lines.fold((0, 0), |(added, removed), lines| {
                (added + lines.added, removed + lines.removed)
            });
            let mut total = vec![bold(&match files.len() as u64 {
                0 => "No files changed".into(),
                changed => format!("{} changed", count(changed, "file")),
            })];
            if added > 0 {
                total.push(colored(&format!("  +{added}"), theme::GREEN));
            }
            if removed > 0 {
                total.push(colored(&format!("  -{removed}"), theme::RED));
            }
            self.hang(Vec::new(), total);
        }
        for note in &diff.notes {
            self.say(note, theme::COMMENT);
        }

        let own = files.partition_point(|file| file.by_session);
        for (heading, group) in [
            ("", &files[..own]),
            (
                "Changed since it started, but not among its recorded edits:",
                &files[own..],
            ),
        ] {
            if !group.is_empty() {
                self.blank();
                if !heading.is_empty() {
                    self.say(heading, theme::COMMENT);
                }
                self.file_list(group);
            }
        }
        for (file, patch) in files.iter().zip(patches) {
            if patch.is_empty() {
                continue;
            }
            self.blank();
            self.files.push((self.rows.len(), file.path.clone()));
            self.hang(Vec::new(), vec![bold(&file.path)]);
            let start = self.rows.len();
            for row in patch {
                let mut gutter = diff_line(row, usize::MAX).spans;
                let text = gutter.split_off(1);
                self.hang(gutter, text);
            }
            for row in &mut self.rows[start..] {
                row.style = Style::default().bg(theme::BG_DARK);
            }
        }
    }

    fn file_list(&mut self, files: &[DiffFile]) {
        let counts: Vec<(String, String)> = files
            .iter()
            .map(|file| {
                let lines = file.lines.unwrap_or_default();
                let shown = |sign, lines| match lines {
                    0 => String::new(),
                    lines => format!("{sign}{lines}"),
                };
                (shown('+', lines.added), shown('-', lines.removed))
            })
            .collect();
        let added_width = counts.iter().map(|(added, _)| added.len()).max();
        let removed_width = counts.iter().map(|(_, removed)| removed.len()).max();
        let (added_width, removed_width) = (added_width.unwrap_or(0), removed_width.unwrap_or(0));
        for (file, (added, removed)) in files.iter().zip(counts) {
            let (mark, color) = match file.change {
                FileChange::Added => ("A ", theme::GREEN),
                FileChange::Modified => ("M ", theme::YELLOW),
                FileChange::Deleted => ("D ", theme::RED),
            };
            let head = vec![
                colored(mark, color),
                colored(&format!("{added:>added_width$} "), theme::GREEN),
                colored(&format!("{removed:>removed_width$}  "), theme::RED),
            ];
            let mut text = vec![colored(&file.path, theme::FG)];
            if let Some(former) = &file.renamed_from {
                text.push(colored(&format!("  was {former}"), theme::COMMENT));
            }
            if let Some(note) = &file.note {
                text.push(colored(&format!("  {note}"), theme::COMMENT));
            }
            self.hang(head, text);
        }
    }

    fn rules(&mut self, rules: &FolderRules, home: &Path) {
        if rules.files.is_empty() {
            self.say("No instruction files apply to this folder.", theme::COMMENT);
        } else {
            self.rules_files(&rules.files, home);
        }
        if let Some(skills) = &rules.untrusted_skills {
            self.blank();
            let ask = format!("Trust this project's {}? y", count(skills.count, "skill"));
            self.say(&ask, theme::YELLOW);
            let names = skills.sources.iter().map(|source| match source.as_str() {
                "codex" => "Codex",
                "claude" => "Claude",
                "opencode" => "OpenCode",
                other => other,
            });
            let names = names.collect::<Vec<_>>().join(" and ");
            let more = format!("Then its instructions and commands for {names} count too.");
            self.say(&more, theme::COMMENT);
        }
    }

    fn rules_files(&mut self, files: &[RulesFile], home: &Path) {
        let loaded = files.iter().map(|file| file.loaded_bytes).sum();
        let about = format!(
            "{}, {} loaded at every turn{}",
            count(files.len() as u64, "file"),
            size_label(loaded),
            if files.len() > 1 {
                ", in this order"
            } else {
                ""
            }
        );
        self.say(&about, theme::COMMENT);
        self.blank();
        for (index, file) in files.iter().enumerate() {
            let size = match file.bytes {
                0 => String::new(),
                bytes => size_label(bytes),
            };
            let head = colored(&format!("{:>2}{size:>12}  ", index + 1), theme::COMMENT);
            let indent = head.width();
            let path = short_cwd(Path::new(&file.path), Some(home));
            self.hang(vec![head], vec![colored(&path, theme::FG)]);
            if let Some(problem) = &file.problem {
                let indent = Span::raw(" ".repeat(indent));
                self.hang(vec![indent], vec![colored(problem, theme::YELLOW)]);
            }
        }
    }

    fn jobs(&mut self, jobs: &[Job]) {
        if jobs.is_empty() {
            self.say(
                "this chat runs no command and waits for nothing",
                theme::COMMENT,
            );
        }
        for job in jobs {
            let (mark, color, state) = match (job.finished_ms, job.exit) {
                (None, _) => {
                    let waits = match &job.wait {
                        Some(wait) => format!(", until {}", clock(wait.until_ms)),
                        None if job.background => String::new(),
                        None => ", the turn waits for it".into(),
                    };
                    let state = format!("started {}{waits}", since(job.started_ms));
                    (g("● ", "* "), theme::GREEN, state)
                }
                (Some(at), exit) => {
                    let exit = exit.map_or(String::new(), |code| format!(", exit {code}"));
                    let state = format!("{}{exit}, {}", job.state, since(at));
                    (g("○ ", "o "), theme::COMMENT, state)
                }
            };
            let text = vec![
                bold(&format!("{}  ", job.job)),
                colored(&job.command, theme::FG),
                colored(&format!("  {state}"), color),
            ];
            self.hang(vec![colored(mark, color)], text);
        }
    }

    fn language_servers(&mut self, servers: &[LspServer]) {
        if servers.is_empty() {
            let none = "no language servers match this project (no root marker found)";
            self.say(none, theme::COMMENT);
        }
        let name_width = servers.iter().map(|server| server.name.len()).max();
        let name_width = name_width.unwrap_or(0);
        for server in servers {
            let (mark, color, state) = if server.ready {
                (g("● ", "* "), theme::GREEN, "ready".to_string())
            } else {
                let install = format!("install {}", server.command);
                (g("○ ", "o "), theme::YELLOW, install)
            };
            let text = vec![
                bold(&format!("{:<name_width$}", server.name)),
                colored(&format!("  {state}"), color),
                colored(
                    &format!("  {}", server.extensions.join(" ")),
                    theme::COMMENT,
                ),
            ];
            self.hang(vec![colored(mark, color)], text);
        }
    }
}

fn colored(text: &str, color: Color) -> Span<'static> {
    Span::styled(text.to_string(), Style::default().fg(color))
}

fn bold(text: &str) -> Span<'static> {
    colored(text, theme::FG).patch_style(Modifier::BOLD)
}

fn count(number: u64, what: &str) -> String {
    let plural = if number == 1 { "" } else { "s" };
    format!("{} {what}{plural}", group_digits(number as usize))
}

/// `part` as a share of `whole`, or nothing when that is unknown.
fn share(part: u64, whole: u64) -> String {
    match (part * 100).checked_div(whole) {
        None => String::new(),
        Some(0) if part > 0 => "<1%".into(),
        Some(percent) => format!("{percent}%"),
    }
}

/// How long ago a time in epoch milliseconds was.
pub fn since(ms: i64) -> String {
    match ago(ms.max(0) as u64).as_str() {
        "now" => "just now".into(),
        age => format!("{age} ago"),
    }
}

/// The local time, with the day if that is not today.
fn clock(ms: i64) -> String {
    let at = chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default();
    let at = at.with_timezone(&chrono::Local);
    let is_today = at.date_naive() == chrono::Local::now().date_naive();
    let format = if is_today { "%H:%M" } else { "%H:%M on %b %-d" };
    at.format(format).to_string()
}

#[cfg(test)]
mod tests;
