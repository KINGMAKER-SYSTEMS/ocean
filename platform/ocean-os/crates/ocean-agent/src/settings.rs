//! `<config_dir>/ocean.toml`, read so that one mistake switches off one thing.
//!
//! Every section is read on its own, and so is every entry of a list. What
//! cannot be used falls away and becomes a [`SettingsProblem`], which the log
//! and `GET /health` show. It never turns into something the owner did not ask
//! for: a broken `[browser]` means no browser, not the default one.

use std::{
    collections::HashMap,
    fmt, fs, io,
    ops::Range,
    path::{Path, PathBuf},
};

use anyhow::{ensure, Result};
use ocean_hooks::{HookCommand, HookEvent, HooksConfig};
use ocean_mcp::McpServerConfig;
use serde::{
    de::{DeserializeOwned, IntoDeserializer as _},
    Deserialize, Serialize,
};
use sha2::{Digest as _, Sha256};
use toml_edit::{
    visit::{self, Visit},
    ImDocument, Item, TableLike,
};

use crate::{
    config::{
        resolve_role_aliases, AlertsSection, BrowserSection, CodeSection, CopiesSection,
        DaemonConfig, DeleteGuardSection, GithubSection, McpSection, NativeCliSection,
        OffshoreSection, ProjectCompatibility, ProjectMcpApproval, ProjectRoots, StorageSection,
        TitlesSection, VoiceSection, VoiceSttConfig, VoiceTtsConfig, WallsSection, WebSearchConfig,
    },
    durable,
    project_mcp::MAX_SERVERS,
};

pub(crate) const FILE: &str = "ocean.toml";
const TOP_LEVEL: &str = "top level";
const SECTIONS: [&str; 20] = [
    "alerts",
    "browser",
    "code",
    "copies",
    "delete_guard",
    "github",
    "hooks",
    "mcp",
    "native_cli",
    "offshore",
    PROJECT_COMPATIBILITY,
    PROJECT_MCP,
    "provider_retry",
    "provider_round_timeout_secs",
    "roles",
    "storage",
    "titles",
    "voice",
    "walls",
    "web_search",
];
const MCP_SERVER: &str = "mcp.server";
const PROJECT_COMPATIBILITY: &str = "project_compatibility";
const PROJECT_MCP: &str = "project_mcp";
/// With any value but `continue`, a hook that has to be able to stop a turn.
const ON_FAILURE: &str = "on_failure";

/// What `ocean.toml` asks for, and what of it is not in effect.
#[derive(Debug, Clone, Default)]
pub struct Settings {
    pub config: DaemonConfig,
    pub problems: Vec<SettingsProblem>,
    /// Where [`load_and_keep`](Self::load_and_keep) keeps the copy.
    pub(crate) state_dir: Option<PathBuf>,
}

/// Something in `ocean.toml` that is not in effect. It never quotes the file,
/// because `GET /health` needs no credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsProblem {
    /// Such as `hooks.Stop`; `top level` for a name that is no section, and
    /// `ocean.toml` for the whole file.
    pub section: String,
    pub line: Option<usize>,
    pub reason: String,
    /// It is a hook that has to be able to stop a turn, so no turn starts.
    pub refuses_turns: bool,
}

impl SettingsProblem {
    /// These count from the next turn, as hooks do, and all other settings from the
    /// next start.
    pub fn is_about_tool_servers(&self) -> bool {
        ["mcp", MCP_SERVER].contains(&self.section.as_str())
    }

    pub(crate) fn is_about_hooks(&self) -> bool {
        self.section == "hooks" || self.section.starts_with("hooks.")
    }
}

impl fmt::Display for SettingsProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.section)?;
        if let Some(line) = self.line {
            write!(f, ", line {line}")?;
        }
        write!(f, ": {}", self.reason)
    }
}

impl Settings {
    /// Read the file as it is now. Without a file every section has its default.
    pub fn load(config_dir: &Path) -> Self {
        Self::load_from(config_dir, None, false)
    }

    /// What a daemon that starts now has in effect. Writes nothing.
    pub fn at_next_start(config_dir: &Path, state_dir: &Path) -> Self {
        Self::load_from(config_dir, Some(state_dir), false)
    }

    /// [`load`](Self::load), and keep a copy of the file in `state_dir`. When
    /// the file is not TOML, the last copy that was takes its place. It does not
    /// approve projects: that may be what the owner has just taken out.
    pub fn load_and_keep(config_dir: &Path, state_dir: Option<&Path>) -> Self {
        Self::load_from(config_dir, state_dir, true)
    }

    fn load_from(config_dir: &Path, state_dir: Option<&Path>, keep_copy: bool) -> Self {
        let copy = state_dir.map(|state_dir| copy_path(config_dir, state_dir));
        let copied = copy.as_ref().and_then(|copy| fs::read(copy).ok());
        let text = read(config_dir);
        let (cause, line) = match text.as_deref().map(parse) {
            Ok(Ok(mut settings)) => {
                if let (true, Some(copy), Ok(text)) = (keep_copy, &copy, &text) {
                    keep(copy, copied.as_deref(), text);
                }
                settings.state_dir = state_dir.map(Path::to_owned);
                return settings;
            }
            Ok(Err(line)) => ("not valid TOML", line),
            Err(_) => ("cannot be opened", None),
        };

        let copied = copied.and_then(|copied| Some((parse(&copied).ok()?, copied)));
        // A rule that only the broken file has would be off without a word.
        let refuses_turns = match (&text, &copied) {
            (Ok(text), Some((_, copied))) => rules(text) > rules(copied),
            (Ok(text), None) => rules(text) > 0,
            (Err(_), copied) => copied.is_none(),
        };
        let effect = match &copied {
            Some(_) => "the last good copy is in effect, without its project approvals",
            None => "none of its settings are in effect",
        };
        let problem = SettingsProblem {
            section: FILE.into(),
            line,
            reason: format!("{cause}, so {effect}"),
            refuses_turns,
        };

        let mut settings = copied.map(|(settings, _)| settings).unwrap_or_default();
        settings.state_dir = state_dir.map(Path::to_owned);
        settings.config.project_compatibility.clear();
        settings.config.project_mcp.clear();
        // The file may ask for a higher limit, and what is deleted does not come back.
        settings.config.storage = None;
        for problem in &mut settings.problems {
            problem.line = None; // of the copy
        }
        settings.problems.insert(0, problem);
        settings
    }

    /// Why no turn can start, if a hook that has to be able to stop one is not
    /// in effect.
    pub fn refusal(&self) -> Option<String> {
        let problem = self.problems.iter().find(|problem| problem.refuses_turns)?;
        Some(format!(
            "No turn starts, because a hook that must be able to stop one is not in effect. \
             {problem}. Correct ocean.toml."
        ))
    }

    /// What can take away a protection that `[delete_guard]` asks for.
    pub fn delete_guard_problems(&self) -> impl Iterator<Item = &SettingsProblem> {
        self.problems.iter().filter(|problem| {
            problem.section == FILE || problem.section.starts_with("delete_guard")
        })
    }

    /// What keeps an entry of `[hooks]`, or all of them under a misspelled name,
    /// from doing what the owner wrote.
    pub fn hook_problems(&self) -> Vec<SettingsProblem> {
        let about_hooks = |problem: &&SettingsProblem| {
            [FILE, TOP_LEVEL].contains(&problem.section.as_str()) || problem.is_about_hooks()
        };
        self.problems.iter().filter(about_hooks).cloned().collect()
    }

    /// What is wrong with the whole file, if nothing of it can be used.
    pub(crate) fn broken(&self) -> Option<&SettingsProblem> {
        self.problems.iter().find(|problem| problem.section == FILE)
    }

    /// What can keep a project's own instructions, commands, skills and tool
    /// servers out of a turn.
    pub(crate) fn project_problems(&self) -> impl Iterator<Item = &SettingsProblem> {
        let sections = [FILE, PROJECT_COMPATIBILITY, PROJECT_MCP];
        self.problems
            .iter()
            .filter(move |problem| sections.contains(&problem.section.as_str()))
    }
}

/// The file's bytes; none when there is no file.
pub(crate) fn read(config_dir: &Path) -> io::Result<Vec<u8>> {
    let path = config_dir.join(FILE);
    match fs::read(&path) {
        // A link that leads nowhere is still the owner's file.
        Err(error)
            if error.kind() == io::ErrorKind::NotFound && path.symlink_metadata().is_err() =>
        {
            Ok(Vec::new())
        }
        read => read,
    }
}

/// Daemons with different config folders can share a state folder.
fn copy_path(config_dir: &Path, state_dir: &Path) -> PathBuf {
    let config_dir = config_dir
        .canonicalize()
        .unwrap_or_else(|_| config_dir.to_owned());
    let name = Sha256::digest(config_dir.as_os_str().as_encoded_bytes());
    state_dir.join("settings").join(format!("{name:x}.toml"))
}

fn keep(copy: &Path, copied: Option<&[u8]>, text: &[u8]) {
    if copied.unwrap_or_default() != text {
        if let Err(error) = durable::replace(copy, text) {
            tracing::warn!(%error, "no copy of ocean.toml was kept");
        }
    }
}

/// How often the text of a file asks for a rule that has to be in effect.
fn rules(text: &[u8]) -> usize {
    text.windows(ON_FAILURE.len())
        .filter(|word| *word == ON_FAILURE.as_bytes())
        .count()
}

/// The settings of a file, or the line that is not TOML.
pub(crate) fn parse(text: &[u8]) -> Result<Settings, Option<usize>> {
    let valid = std::str::from_utf8(text).map_err(|error| Some(line(text, error.valid_up_to())))?;
    let document = ImDocument::parse(valid)
        .map_err(|error| error.span().map(|span| line(text, span.start)))?;
    let mut reader = Reader {
        text,
        root: document.as_item(),
        problems: Vec::new(),
    };
    let config = reader.config();
    let mut problems = reader.problems;
    problems.sort_by_key(|problem| problem.line);
    Ok(Settings {
        config,
        problems,
        state_dir: None,
    })
}

struct Reader<'d> {
    text: &'d [u8],
    root: &'d Item,
    problems: Vec<SettingsProblem>,
}

impl<'d> Reader<'d> {
    fn config(&mut self) -> DaemonConfig {
        let spelled = self.check_names(TOP_LEVEL, &SECTIONS);
        self.check_names("hooks", &HookEvent::ALL.map(HookEvent::as_str));
        self.check_names("mcp", &["server"]);
        self.check_names("delete_guard", &["protect", "keep_children"]);

        let servers = self.occurrences(MCP_SERVER, ["name"]);
        let mcp = self.servers(&servers);
        let roots = self.occurrences(PROJECT_COMPATIBILITY, ["root"]);
        let named = roots.keys().filter_map(|[root]| root.map(PathBuf::from));
        let on_disk = ProjectRoots::look_at(named.filter(|root| root.is_absolute()).collect());
        let grants = self.list(PROJECT_COMPATIBILITY, |grant: &ProjectCompatibility| {
            grant.validate(&on_disk)?;
            ensure!(
                roots.get(&[grant.root.to_str()]) == Some(&1),
                "another entry has this `root`"
            );
            Ok(())
        });
        let approvals = self.occurrences(PROJECT_MCP, ["root", "name"]);
        let mut per_root = HashMap::new();
        let project_mcp = self.list(PROJECT_MCP, |approval: &ProjectMcpApproval| {
            approval.validate()?;
            let name = Some(approval.name.as_str());
            ensure!(
                grants.iter().any(|grant| {
                    grant.root.as_os_str() == approval.root.as_os_str()
                        && grant.sources.contains(&approval.source)
                }),
                "no `[[project_compatibility]]` in effect grants this `root` and `source`"
            );
            // Also the name of a server that cannot be used.
            ensure!(
                !servers.contains_key(&[name]),
                "an `[[mcp.server]]` has this `name`"
            );
            ensure!(
                approvals.get(&[approval.root.to_str(), name]) == Some(&1),
                "another entry has this `root` and `name`"
            );
            let count = per_root.entry(approval.root.clone()).or_insert(0);
            *count += 1;
            ensure!(
                *count <= MAX_SERVERS,
                "a `root` can have {MAX_SERVERS} servers"
            );
            Ok(())
        });

        let guarded = |path: &String| {
            ensure!(
                Path::new(path).is_absolute() || path.starts_with("~/"),
                "must be an absolute or ~/ path"
            );
            Ok(())
        };
        let (roles, role_thinking) = resolve_role_aliases(&self.map("roles"));
        DaemonConfig {
            hooks: HooksConfig::from(HookEvent::ALL.map(|event| (event, self.hooks(event)))),
            voice: self.voice(),
            roles,
            role_thinking,
            provider_round_timeout_secs: self.map("provider_round_timeout_secs"),
            provider_retry: self.map("provider_retry"),
            offshore: self.table("offshore", OffshoreSection::validate),
            browser: self.table_or_default("browser", BrowserSection::validate),
            web_search: self.table("web_search", |search: &WebSearchConfig| {
                search.validate(&mcp.server)
            }),
            delete_guard: DeleteGuardSection {
                protect: self.list("delete_guard.protect", guarded),
                keep_children: self.list("delete_guard.keep_children", guarded),
            },
            copies: self.table("copies", |_: &CopiesSection| Ok(())),
            github: self
                .table("github", |_: &GithubSection| Ok(()))
                .unwrap_or_default(),
            titles: self.table_or_default("titles", |_: &TitlesSection| Ok(())),
            // Another name may stand for the missing `[storage]`, with a higher limit.
            storage: if spelled || self.find("storage").is_some() {
                self.table_or_default("storage", |_: &StorageSection| Ok(()))
            } else {
                None
            },
            alerts: self.table_or_default("alerts", |_: &AlertsSection| Ok(())),
            code: self
                .table("code", |_: &CodeSection| Ok(()))
                .unwrap_or_default(),
            walls: self
                .table("walls", |_: &WallsSection| Ok(()))
                .unwrap_or_default(),
            native_cli: self
                .table("native_cli", |_: &NativeCliSection| Ok(()))
                .unwrap_or_default(),
            mcp,
            project_compatibility: grants,
            project_mcp,
        }
    }

    /// `names` is how many entries have each name.
    fn servers(&mut self, names: &HashMap<[Option<&str>; 1], usize>) -> McpSection {
        let mut section = McpSection::default();
        for entry in self.items(MCP_SERVER) {
            let server = self.read(MCP_SERVER, entry, |server: &McpServerConfig| {
                server.check()?;
                ensure!(
                    names.get(&[Some(server.name.as_str())]) == Some(&1),
                    "another server has this `name`"
                );
                Ok(())
            });
            if let Some(server) = server {
                section.server.push(server);
                continue;
            }
            let name = entry.get("name").and_then(Item::as_str);
            let name = name.filter(|name| ocean_mcp::is_server_name(name));
            if let (Some(name), Some(problem)) = (name, self.problems.last()) {
                let reason = problem.reason.clone();
                section.refused.insert(name.to_owned(), reason);
            }
        }
        section
    }

    fn hooks(&mut self, event: HookEvent) -> Vec<HookCommand> {
        let section = format!("hooks.{}", event.as_str());
        for entry in entries(self.find(&section)) {
            if let Some(entry) = entry.as_table_like() {
                self.check_table(&section, entry, &HookCommand::SETTINGS);
            }
        }
        self.list(&section, |hook: &HookCommand| hook.validate(event))
    }

    fn voice(&mut self) -> VoiceSection {
        let spelled = self.check_names("voice", &["stt", "tts"]);
        VoiceSection {
            stt: self.table("voice.stt", VoiceSttConfig::validate),
            // Another name in `[voice]` may stand for the missing `tts`.
            tts: if spelled || self.find("voice.tts").is_some() {
                self.table_or_default("voice.tts", VoiceTtsConfig::validate)
            } else {
                None
            },
        }
    }

    fn find(&self, section: &str) -> Option<&'d Item> {
        if section == TOP_LEVEL {
            return Some(self.root);
        }
        section
            .split('.')
            .try_fold(self.root, |item, key| item.get(key))
    }

    /// The table at `section`, if there is one.
    fn table_like(&mut self, section: &str) -> Option<&'d dyn TableLike> {
        let item = self.find(section)?;
        let table = item.as_table_like();
        if table.is_none() {
            self.problem(section, "", item, None, "expected a table");
        }
        table
    }

    /// Whether a table has only the settings that exist.
    fn check_names(&mut self, section: &str, known: &[&str]) -> bool {
        let before = self.problems.len();
        if let Some(table) = self.table_like(section) {
            self.check_table(section, table, known);
        }
        self.problems.len() == before
    }

    fn check_table(&mut self, section: &str, table: &dyn TableLike, known: &[&str]) {
        for (key, item) in table.iter() {
            if !known.contains(&key) {
                let known = known.join("`, `");
                let reason = format!("unknown setting, expected one of `{known}`");
                self.problem(section, key, item, None, reason);
            }
        }
    }

    /// One table, or nothing when it is absent or broken.
    fn table<T: DeserializeOwned>(
        &mut self,
        section: &str,
        check: impl FnMut(&T) -> Result<()>,
    ) -> Option<T> {
        let item = self.find(section)?;
        self.read(section, item, check)
    }

    /// One table that has a default when it is absent, but not when it is
    /// broken: the default could allow more than the owner wrote.
    fn table_or_default<T: DeserializeOwned + Default>(
        &mut self,
        section: &str,
        check: impl FnMut(&T) -> Result<()>,
    ) -> Option<T> {
        match self.find(section) {
            Some(item) => self.read(section, item, check),
            None => Some(T::default()),
        }
    }

    /// The usable values of a table with free names.
    fn map<T: DeserializeOwned>(&mut self, section: &str) -> HashMap<String, T> {
        let table = self.table_like(section);
        table
            .into_iter()
            .flat_map(|table| table.iter())
            .filter_map(|(key, item)| {
                let value = self.read(section, item, |_| Ok(()))?;
                Some((key.to_owned(), value))
            })
            .collect()
    }

    /// The usable entries of a list.
    fn list<T: DeserializeOwned>(
        &mut self,
        section: &str,
        mut check: impl FnMut(&T) -> Result<()>,
    ) -> Vec<T> {
        self.items(section)
            .filter_map(|entry| self.read(section, entry, &mut check))
            .collect()
    }

    /// Every entry of a list.
    fn items(&mut self, section: &str) -> impl Iterator<Item = &'d Item> {
        let list = self.find(section);
        if let Some(item) = list.filter(|item| !item.is_array() && !item.is_array_of_tables()) {
            self.problem(section, "", item, None, "expected a list");
        }
        entries(list)
    }

    /// How many entries of a list, usable or not, share their text for `keys`.
    /// Ocean cannot tell which of them the owner means, so none is used.
    fn occurrences<const N: usize>(
        &self,
        section: &str,
        keys: [&str; N],
    ) -> HashMap<[Option<&'d str>; N], usize> {
        let mut counts = HashMap::new();
        for entry in entries(self.find(section)) {
            let shared = keys.map(|key| entry.get(key)?.as_str());
            *counts.entry(shared).or_default() += 1;
        }
        counts
    }

    fn read<T: DeserializeOwned>(
        &mut self,
        section: &str,
        item: &'d Item,
        mut check: impl FnMut(&T) -> Result<()>,
    ) -> Option<T> {
        let value = item.clone().into_value().ok()?;
        let (span, reason) = match T::deserialize(value.into_deserializer()) {
            Ok(value) => match check(&value) {
                Ok(()) => return Some(value),
                Err(error) => (None, error.to_string()),
            },
            Err(error) => (error.span(), plain(error.message())),
        };
        self.problem(section, "", item, span, reason);
        None
    }

    /// Note that `item`, found under `key`, is not in effect.
    fn problem(
        &mut self,
        section: &str,
        key: &str,
        item: &Item,
        span: Option<Range<usize>>,
        reason: impl Into<String>,
    ) {
        let start = span.map(|span| span.start).or_else(|| start(item));
        self.problems.push(SettingsProblem {
            section: section.into(),
            line: start.map(|start| line(self.text, start)),
            reason: reason.into(),
            refuses_turns: has_rule(key, item),
        });
    }
}

/// Both spellings of a list, `[[name]]` and `name = [..]`.
pub(crate) fn entries(list: Option<&Item>) -> impl Iterator<Item = &Item> {
    (0usize..).map_while(move |index| list?.get(index))
}

/// Whether a hook that has to be able to stop a turn is in `item`. One that is
/// switched off does not count.
fn has_rule(key: &str, item: &Item) -> bool {
    struct Rule(bool);

    impl<'d> Visit<'d> for Rule {
        fn visit_table_like(&mut self, table: &'d dyn TableLike) {
            if table.get("enabled").and_then(Item::as_bool) != Some(false) {
                visit::visit_table_like(self, table);
            }
        }

        fn visit_table_like_kv(&mut self, key: &'d str, item: &'d Item) {
            self.0 |= key == ON_FAILURE && item.as_str() != Some("continue");
            visit::visit_table_like_kv(self, key, item);
        }
    }

    let mut rule = Rule(false);
    rule.visit_table_like_kv(key, item);
    rule.0
}

/// Where an item starts. A table without a line of its own, such as the `mcp`
/// of `[[mcp.server]]`, starts with the first thing in it.
fn start(item: &Item) -> Option<usize> {
    match item.span() {
        Some(span) => Some(span.start),
        None => item
            .as_table_like()?
            .iter()
            .find_map(|(_, item)| start(item)),
    }
}

fn line(text: &[u8], offset: usize) -> usize {
    1 + text.iter().take(offset).filter(|b| **b == b'\n').count()
}

/// What the deserializer says, without the values and names it quotes.
fn plain(message: &str) -> String {
    if let Some(field) = message.strip_prefix("missing field ") {
        return format!("{field} is missing");
    }
    let what = [
        ("invalid type: ", "wrong type"),
        ("invalid value: ", "wrong value"),
        ("invalid length ", "wrong length"),
        ("unknown field ", "unknown setting"),
        ("unknown variant ", "unknown value"),
    ]
    .iter()
    .find_map(|(prefix, what)| message.starts_with(prefix).then_some(what));
    let (Some(what), Some((_, expected))) = (what, message.rsplit_once(", expected ")) else {
        return "cannot be read".into();
    };
    let expected = match expected {
        "a sequence" => "a list",
        "u64" | "usize" => "a whole number",
        "a nonzero u16" => "a whole number from 1 to 65535",
        "a nonzero u32" => "a whole number above 0",
        table if table.starts_with("struct ") => "a table",
        expected => expected,
    };
    format!("{what}, expected {expected}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::StartingPack, dead_disk::DeadDisk};

    const GOOD: &str = r#"
[[hooks.Stop]]
command = "/opt/tell"

[[mcp.server]]
name = "notes"
command = "notes-server"

[roles]
fast = "deepseek/deepseek-chat"

[delete_guard]
protect = ["/srv/data"]
"#;
    const RULE: &str = "[[hooks.Stop]]\ncommand = \"/opt/check\"\non_failure = \"block\"\n";

    fn parsed(text: &str) -> Settings {
        parse(text.as_bytes()).unwrap()
    }

    fn lines(settings: &Settings) -> Vec<String> {
        settings.problems.iter().map(ToString::to_string).collect()
    }

    /// The settings of [`GOOD`] are in effect.
    fn assert_good(settings: &Settings) {
        let config = &settings.config;
        assert_eq!(
            config.hooks.commands_for(HookEvent::Stop)[0].command,
            "/opt/tell"
        );
        assert_eq!(config.mcp.server[0].name, "notes");
        assert_eq!(config.role_model("fast"), Some("deepseek/deepseek-chat"));
        assert_eq!(config.delete_guard.protect, ["/srv/data"]);
    }

    /// A config folder and a state folder.
    struct Folders(tempfile::TempDir);

    impl Folders {
        fn new() -> Self {
            Self(tempfile::tempdir().unwrap())
        }

        fn config(&self) -> PathBuf {
            self.0.path().join("config")
        }

        fn start_with(&self, text: &str) -> Settings {
            fs::create_dir_all(self.config()).unwrap();
            fs::write(self.config().join(FILE), text).unwrap();
            self.start()
        }

        fn start(&self) -> Settings {
            Settings::load_and_keep(&self.config(), Some(&self.0.path().join("state")))
        }

        /// `GOOD` with a project the owner trusts.
        fn with_project(&self) -> String {
            let root = self.0.path().canonicalize().unwrap();
            format!(
                "{GOOD}{}{}",
                grant(&root),
                approval(&root, "files", "codex")
            )
        }
    }

    fn grant(root: &Path) -> String {
        format!("\n[[project_compatibility]]\nroot = {root:?}\nsources = [\"codex\"]\n")
    }

    fn approval(root: &Path, name: &str, source: &str) -> String {
        let command = if cfg!(windows) {
            r"C:\node"
        } else {
            "/bin/node"
        };
        format!(
            "\n[[project_mcp]]\nroot = {root:?}\nsource = \"{source}\"\nname = \"{name}\"\ncommand = {command:?}\n"
        )
    }

    #[test]
    fn hooks_that_are_told_about_a_turn_are_read_with_their_filters() {
        let settings = parsed(
            r#"
[[hooks.TurnEnd]]
name = "tell-me"
command = "~/bin/tell"
match = ["failed", "completed"]
kinds = ["chat", "foreman"]
min_secs = 60
env = ["TOKEN"]

[[hooks.Notification]]
command = "tell"
match = ["silent"]
"#,
        );
        assert_eq!(settings.problems, []);
        let end = &settings.config.hooks.commands_for(HookEvent::TurnEnd)[0];
        assert_eq!(end.name.as_deref(), Some("tell-me"));
        assert_eq!(end.matches, ["failed", "completed"]);
        assert_eq!(end.kinds.len(), 2);
        assert_eq!((end.min_secs, end.timeout_secs), (60, 60));
        assert_eq!(end.env, ["TOKEN"]);
        assert_eq!(
            settings.config.hooks.commands_for(HookEvent::Notification)[0].matches,
            ["silent"]
        );
    }

    #[test]
    fn a_misspelled_hook_setting_is_shown_and_the_hook_still_runs() {
        let settings = parsed("[[hooks.TurnEnd]]\ncommand = \"tell\"\nmin_sec = 60\n");
        assert_eq!(
            settings.config.hooks.commands_for(HookEvent::TurnEnd).len(),
            1
        );
        let [problem] = &settings.problems[..] else {
            panic!("{:?}", settings.problems);
        };
        assert_eq!(
            (problem.section.as_str(), problem.line),
            ("hooks.TurnEnd", Some(3))
        );
        assert!(problem.reason.contains("`min_secs`"), "{}", problem.reason);
        assert!(!problem.refuses_turns);
    }

    #[test]
    fn a_missing_file_gives_every_section_its_default() {
        let folders = Folders::new();
        let settings = folders.start();
        assert_eq!(settings.problems, []);
        assert!(settings.config.browser.is_some());
        assert!(settings.config.voice.tts.is_some());
        assert!(settings.config.titles.unwrap().automatic);
        assert_eq!(settings.config.alerts, Some(AlertsSection::default()));
        assert!(settings
            .config
            .hooks
            .commands_for(HookEvent::Stop)
            .is_empty());
        assert!(settings.config.mcp.server.is_empty());
        assert!(settings.config.web_search.is_none());
        assert!(!settings.config.native_cli.resume);
    }

    #[test]
    fn one_mistake_switches_off_one_thing() {
        let folders = Folders::new();
        let good = folders.with_project();
        for (mistake, section) in [
            (
                "[provider_round_timeout_secs]\nglm = 0",
                "provider_round_timeout_secs",
            ),
            ("[browser]\nmax_sessions = 0", "browser"),
            ("[voice.tts]\nproviders = []", "voice.tts"),
            ("[voice]\nspeech = 1", "voice"),
            ("[offshore]\nssh_host = \"h\"", "offshore"),
            ("[web_search]\nproviders = 1", "web_search"),
            ("[walls]\nfactory = \"block\"", "walls"),
            ("[native_cli]\nresume = 'yes'", "native_cli"),
            ("[[hooks.Stop]]\ncommand = \" \"", "hooks.Stop"),
            ("[[hooks.Stopp]]\ncommand = \"x\"", "hooks"),
            ("[[hooks.Stop]]\ncommand = \"./x\"", "hooks.Stop"),
            (
                "[[hooks.TurnEnd]]\ncommand = \"x\"\nkinds = [\"chats\"]",
                "hooks.TurnEnd",
            ),
            (
                "[[hooks.Notification]]\ncommand = \"x\"\nmatch = [\"failed\"]",
                "hooks.Notification",
            ),
            (
                "[[hooks.TurnEnd]]\ncommand = \"x\"\ntimeout_secs = 601",
                "hooks.TurnEnd",
            ),
            ("[[mcp.server]]\nname = \"a__b\"", "mcp.server"),
            ("[[mcp.server]]\nname = \"a\"", "mcp.server"),
            ("[[project_mcp]]\nroot = 1", "project_mcp"),
            (
                "[[project_compatibility]]\nroot = 1",
                "project_compatibility",
            ),
            ("[copies]\nsecond_disc = '/backup'", "copies"),
            ("[github]\nuse_gh = 'yes'", "github"),
            ("[titles]\nautomatic = 'no'", "titles"),
            ("[storage]\nlimit_gb = 0", "storage"),
            ("[alerts]\nbel = false", "alerts"),
            ("[code]\nstarting_pack = 'sometimes'", "code"),
            ("[brwser]\nheadful = true", "top level"),
        ] {
            let settings = parsed(&format!("{good}\n{mistake}\n"));
            assert_eq!(settings.problems.len(), 1, "{mistake}: {settings:?}");
            assert_eq!(settings.problems[0].section, section);
            assert!(settings.problems[0].line.is_some(), "{mistake}");
            assert_eq!(settings.refusal(), None, "{mistake}");
            assert_good(&settings);
            assert_eq!(settings.config.project_mcp.len(), 1, "{mistake}");
        }
    }

    #[test]
    fn a_broken_table_is_not_replaced_by_its_default() {
        let quiet = parsed("[alerts]\nbell = false\n").config.alerts.unwrap();
        assert_eq!((quiet.bell, quiet.desktop), (false, true));
        assert_eq!(parsed("[alerts]\nbell = 'no'\n").config.alerts, None);
        let off = parsed("[titles]\nautomatic = false\n");
        assert!(!off.config.titles.unwrap().automatic);
        assert!(!off.config.github.use_gh);
        let pack = |text| parsed(text).config.code.starting_pack;
        assert_eq!(pack(""), StartingPack::Off);
        assert_eq!(pack("[code]\nstarting_pack = 'yes'\n"), StartingPack::Off);
        assert_eq!(
            pack("[code]\nstarting_pack = 'trial'\n"),
            StartingPack::Trial
        );
        assert!(parsed("[github]\nuse_gh = true\n").config.github.use_gh);
        // A limit that Ocean cannot read may have been meant to be higher.
        let limit = |text| Some(parsed(text).config.storage?.limit_bytes());
        assert_eq!(limit(""), Some(10_000_000_000));
        assert_eq!(limit("[storage]\nlimit_gb = 40\n"), Some(40_000_000_000));
        assert_eq!(limit("[storage]\nlimit_gb = '40'\n"), None);
        assert_eq!(limit("[storge]\nlimit_gb = 40\n"), None);
        assert_eq!(
            limit("[storge]\nlimit_gb = 1\n[storage]\nlimit_gb = 40\n"),
            Some(40_000_000_000)
        );
        let folders = Folders::new();
        assert!(folders.start().config.storage.is_some());
        folders.start_with("[storage]\nlimit_gb = 5\n");
        let broken = folders.start_with("[storage]\nlimit_gb = 40GB\n");
        assert!(broken.config.storage.is_none());
        assert!(parsed("[titles]\nautomatc = false\n")
            .config
            .titles
            .is_none());
        let settings = parsed("[browser]\nbackend = 'remote'\n[voice.tts]\nlocal_url = 'x'\n");
        assert!(settings.config.browser.is_none());
        assert!(settings.config.voice.tts.is_none());
        // `[voice.tss]` may have been meant to keep replies on this machine.
        assert!(parsed("[voice.tss]\nproviders = ['local']")
            .config
            .voice
            .tts
            .is_none());
        for text in ["browser = 1", "voice = 1"] {
            let config = parsed(text).config;
            assert!(config.browser.is_none() || config.voice.tts.is_none());
        }
    }

    #[test]
    fn a_problem_names_its_line_and_quotes_nothing() {
        let settings = parsed(
            "[[mcp.server]]\nname = \"private\"\ncommand = 5\n\n[browser]\nprivate = \"private\"\nbackend = 1\n\n[private]\n",
        );
        assert_eq!(
            lines(&settings)[0],
            "mcp.server, line 3: wrong type, expected a string"
        );
        assert_eq!(settings.problems.len(), 3);
        for line in lines(&settings) {
            assert!(!line.contains("private"), "{line}");
        }
        // Without a value to point at, the entry itself.
        let settings = parsed("\n[[mcp.server]]\ncommand = \"x\"\n");
        assert_eq!(lines(&settings), ["mcp.server, line 2: `name` is missing"]);
    }

    #[test]
    fn servers_with_one_name_are_all_refused() {
        let server = "[[mcp.server]]\nname = \"a\"\ncommand = \"x\"\n";
        let settings = parsed(&format!("{GOOD}{server}{server}"));
        assert_eq!(settings.problems.len(), 2);
        assert_good(&settings);
        assert_eq!(settings.config.mcp.server.len(), 1);
        let refused = &settings.config.mcp.refused;
        assert_eq!(refused.len(), 1);
        assert_eq!(refused["a"], "another server has this `name`");
    }

    #[test]
    fn a_refused_server_is_known_by_its_name_if_that_can_be_used() {
        let settings = parsed(
            r#"
[[mcp.server]]
name = "written-out"
url = "https://tools.example/mcp"
headers = { Private = "Bearer private" }

[[mcp.server]]
name = "typed"
args = "private"

[[mcp.server]]
name = "private__name"
command = "x"

[[web_search.providers]]
name = "primary"
adapter = "brave_mcp"
server = "typed"
"#,
        );
        let mcp = &settings.config.mcp;
        assert!(mcp.server.is_empty() && settings.config.web_search.is_none());
        let names: Vec<_> = mcp.refused.keys().collect();
        assert_eq!(names, ["typed", "written-out"]);
        assert_eq!(mcp.refused["typed"], "wrong type, expected a list");
        assert!(mcp.refused["written-out"].contains("tools.env"));
        assert_eq!(settings.problems.len(), 4);
        for line in lines(&settings) {
            assert!(!line.to_lowercase().contains("private"), "{line}");
        }
    }

    #[test]
    fn a_mistake_approves_no_project_server() {
        let folders = Folders::new();
        let root = folders.0.path().canonicalize().unwrap();
        let good = approval(&root, "files", "codex");
        let approved = |text: &str| parsed(text).config.project_mcp.len();
        assert_eq!(approved(&format!("{}{good}", grant(&root))), 1);

        for text in [
            good.clone(),
            format!("{}{}", grant(&root), approval(&root, "files", "claude")),
            // The grant itself is broken, or there are two of them.
            format!("{}{good}", grant(&root).replace("codex", "codexx")),
            format!("{}{}{good}", grant(&root), grant(&root)),
            // Nobody can tell which of the two was meant.
            format!("{}{good}{good}", grant(&root)),
            // The name belongs to a server of the owner, even a broken one.
            format!("[[mcp.server]]\nname = \"files\"\n{}{good}", grant(&root)),
            format!(
                "[[mcp.server]]\nname = \"files\"\ncommand = 5\n{}{good}",
                grant(&root)
            ),
        ] {
            let settings = parsed(&text);
            assert!(settings.config.project_mcp.is_empty(), "{text}");
            assert!(settings
                .problems
                .iter()
                .any(|problem| problem.section == PROJECT_MCP));
        }

        let many: String = (0..=MAX_SERVERS)
            .map(|index| approval(&root, &format!("s{index}"), "codex"))
            .collect();
        assert_eq!(approved(&format!("{}{many}", grant(&root))), MAX_SERVERS);
    }

    #[test]
    fn a_hook_that_must_be_able_to_stop_a_turn_refuses_turns_when_it_is_not_in_effect() {
        for text in [
            // This Ocean has no event that enforces it.
            RULE.to_owned(),
            RULE.replace("/opt/check", ""),
            RULE.replace("Stop", "Stopp"),
            RULE.replace("hooks", "hook"),
            RULE.replace("\"block\"", "\"blok\""),
            RULE.replace("[[hooks.Stop]]", "[hooks.Stop]"),
            "hooks.Stop = [{ command = 1, on_failure = 'block' }]".into(),
            format!("{RULE}enabled = 'no'\n"),
        ] {
            let refusal = parsed(&text).refusal().unwrap_or_else(|| panic!("{text}"));
            assert!(refusal.contains(", line "), "{refusal}");
            assert!(!refusal.contains("/opt/check"), "{refusal}");
        }
        for text in [
            RULE.replace("block", "continue"),
            format!("{RULE}enabled = false\n"),
            RULE.replace("on_failure = \"block\"", "# on_failure = \"block\""),
        ] {
            assert_eq!(parsed(&text).refusal(), None, "{text}");
        }
    }

    /// Every turn reads them, also one whose folder is on another disk.
    #[test]
    fn trusted_projects_on_a_dead_disk_hold_up_nobody() {
        let folders = Folders::new();
        let disk = folders.0.path().canonicalize().unwrap().join("dead-trust");
        let roots: Vec<_> = (0..6).map(|name| disk.join(name.to_string())).collect();
        roots
            .iter()
            .for_each(|root| fs::create_dir_all(root).unwrap());
        let grants: String = roots.iter().map(|root| grant(root)).collect();
        let trusted = |settings: Settings| settings.config.project_compatibility.len();
        assert_eq!(trusted(folders.start_with(&grants)), 6);

        let disk = DeadDisk::with("/dead-trust");
        let begun = std::time::Instant::now();
        let settings = folders.start();
        assert!(begun.elapsed().as_secs() < 9, "it waits once for all");
        assert_eq!(settings.problems.len(), 6);
        for problem in &settings.problems {
            assert!(problem.to_string().contains("does not answer"), "{problem}");
        }
        assert_eq!(trusted(settings), 0);
        let begun = std::time::Instant::now();
        assert_eq!(trusted(folders.start()), 0);
        assert!(begun.elapsed().as_secs() < 1, "nobody waits for it again");

        drop(disk);
        let is_back = || trusted(folders.start()) == 6;
        while !is_back() && begun.elapsed().as_secs() < 60 {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(is_back());
    }

    #[test]
    fn a_file_that_is_not_toml_uses_the_last_good_copy() {
        let folders = Folders::new();
        assert_eq!(folders.start_with(&folders.with_project()).problems, []);

        let settings = folders.start_with("[roles\nfast = 'other'");
        assert_good(&settings);
        assert_eq!(settings.refusal(), None);
        assert_eq!(
            lines(&settings),
            ["ocean.toml, line 1: not valid TOML, so the last good copy is in effect, without its project approvals"]
        );
        // The owner may have been taking them out.
        assert!(settings.config.project_compatibility.is_empty());
        assert!(settings.config.project_mcp.is_empty());
        // It is still there after another start.
        assert_good(&folders.start());
        // Asking what a start would do keeps no copy.
        fs::write(folders.config().join(FILE), "[roles]").unwrap();
        let state = folders.0.path().join("state");
        let next = Settings::at_next_start(&folders.config(), &state);
        assert!(next.problems.is_empty() && next.config.roles.is_empty());
        fs::write(folders.config().join(FILE), "[roles").unwrap();
        assert_good(&Settings::at_next_start(&folders.config(), &state));

        let settings = folders.start_with("[roles]\nfast = 'other'");
        assert_eq!(settings.problems, []);
        assert!(settings
            .config
            .hooks
            .commands_for(HookEvent::Stop)
            .is_empty());
        // A file that is gone is not a broken one.
        fs::remove_file(folders.config().join(FILE)).unwrap();
        assert!(folders.start().config.roles.is_empty());
        assert!(folders.start_with("[roles").config.roles.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn the_copy_is_private_and_belongs_to_one_config_folder() {
        use std::os::unix::fs::PermissionsExt as _;

        let folders = Folders::new();
        folders.start_with(GOOD);
        let state = folders.0.path().join("state");
        let copy = copy_path(&folders.config(), &state);
        assert_eq!(fs::read_to_string(&copy).unwrap(), GOOD);
        assert_eq!(copy.metadata().unwrap().permissions().mode() & 0o777, 0o600);

        let other = folders.0.path().join("other");
        fs::create_dir(&other).unwrap();
        fs::write(other.join(FILE), "[roles").unwrap();
        let settings = Settings::load_and_keep(&other, Some(&state));
        assert!(settings
            .config
            .hooks
            .commands_for(HookEvent::Stop)
            .is_empty());
    }

    #[test]
    fn without_a_copy_nothing_is_in_effect() {
        let settings = Folders::new().start_with("[[hooks.Stop]\ncommand = 'x'");
        assert_eq!(settings.problems[0].line, Some(1));
        assert_eq!(settings.refusal(), None);
        assert!(settings.config.browser.is_none());
        assert!(settings.config.voice.tts.is_none());

        let refused = Folders::new().start_with(&format!("{RULE}broken ="));
        assert!(refused.refusal().unwrap().contains("ocean.toml, line 4"));
    }

    #[test]
    fn a_rule_that_only_the_broken_file_has_refuses_turns() {
        let folders = Folders::new();
        folders.start_with(GOOD);
        let settings = folders.start_with(&format!("{GOOD}{RULE}broken ="));
        assert_good(&settings);
        assert!(settings.refusal().is_some());
        assert_eq!(
            folders.start_with(&format!("{GOOD}broken =")).refusal(),
            None
        );
    }

    #[test]
    fn a_file_that_cannot_be_opened_is_not_a_missing_one() {
        let folders = Folders::new();
        fs::create_dir_all(folders.config().join(FILE)).unwrap();
        let settings = folders.start();
        assert!(settings.problems[0].reason.contains("cannot be opened"));
        // Nobody can tell whether it has a rule.
        assert!(settings.refusal().is_some());
    }
}
