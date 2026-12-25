//! `cargo xtask unused` shows the code that no program reaches: whole packages, and
//! public functions, for which the compiler never warns. It deletes nothing.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use crate::docs_check::{package_name, parse_array, quoted_values, toml_section};
use crate::paths::workspace_root;

/// What somebody runs: the workspace it is in, and how to ask Cargo for it.
const PROGRAMS: [(&str, &[&str]); 9] = [
    (".", &["ocean-daemon", "--features", "legacy-chromium"]),
    (".", &["ocean-tui"]),
    (".", &["ocean-cli"]),
    (".", &["ocean-acp"]),
    (".", &["ocean-mcp"]),
    (".", &["ocean-heartbeat"]),
    (SURFACE, &["ocean-surface-proxy"]),
    (SURFACE, &["ocean-surface-ui"]),
    (
        "../../apps/ocean-surface/crates/ocean-tauri",
        &["ocean-tauri"],
    ),
];
const SURFACE: &str = "../../apps/ocean-surface";

struct Package {
    name: String,
    /// Relative to the workspace, with a slash at its end.
    folder: String,
    /// `unused` in `[package.metadata]`: why it is there although no program has it.
    reason: Option<String>,
    /// The day of its last commit.
    changed: String,
}

/// A Rust file: its path and its text.
type Source = (String, String);

pub fn run(args: &[String]) -> ExitCode {
    let timings = match args {
        [] => None,
        [flag, file] if flag == "--timings" => Some(PathBuf::from(file)),
        _ => {
            eprintln!("xtask unused: expected nothing or --timings FILE");
            return ExitCode::FAILURE;
        }
    };
    match survey(&workspace_root(), timings.as_deref()) {
        Ok(report) => {
            print!("{report}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("xtask unused: {error}");
            ExitCode::FAILURE
        }
    }
}

fn survey(root: &Path, timings: Option<&Path>) -> Result<String, String> {
    let seconds = match timings {
        Some(file) => build_seconds(&read(file)?),
        None => BTreeMap::new(),
    };
    let mut programs: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for (workspace, package) in PROGRAMS {
        let mut tree = Command::new(std::env::var_os("CARGO").unwrap_or("cargo".into()));
        tree.args(["tree", "--locked", "--edges", "normal,build"])
            .args(["--target", "all", "--prefix", "none", "--format", "{p}"])
            .arg("--package")
            .args(package);
        for part in local_packages(&output(tree.current_dir(root.join(workspace)))?) {
            programs.entry(part).or_default().push(package[0]);
        }
    }
    let git = |args: &[&str]| output(Command::new("git").args(args).current_dir(root));
    let mut packages = Vec::new();
    for folder in parse_array(&read(&root.join("Cargo.toml"))?, "members") {
        let manifest = read(&root.join(&folder).join("Cargo.toml"))?;
        let name = package_name(&manifest).ok_or(format!("{folder} has no package name"))?;
        // It is the one that asks.
        if name == env!("CARGO_PKG_NAME") {
            continue;
        }
        packages.push(Package {
            name,
            reason: toml_section(&manifest, "[package.metadata]")
                .lines()
                .find(|line| line.starts_with("unused"))
                .and_then(|line| quoted_values(line).pop()),
            changed: git(&["log", "-1", "--format=%cs", "--", &folder])?,
            folder: folder + "/",
        });
    }
    let mut sources = Vec::new();
    for path in git(&["ls-files", "--", "*.rs", ":/apps/*.rs"])?.lines() {
        sources.push((path.to_string(), read(&root.join(path))?));
    }
    Ok(report(&packages, &programs, &sources, &seconds))
}

fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))
}

fn output(command: &mut Command) -> Result<String, String> {
    let output = command
        .output()
        .map_err(|error| format!("{command:?}: {error}"))?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        return Err(format!("{command:?} failed: {error}"));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// The packages in the lines of `cargo tree` that are in a folder here.
fn local_packages(tree: &str) -> BTreeSet<String> {
    tree.lines()
        .filter(|line| line.contains(" (/"))
        .filter_map(|line| line.split(' ').next().map(str::to_string))
        .collect()
}

/// Package -> how long all its parts took, from the page of `cargo build --timings`.
fn build_seconds(page: &str) -> BTreeMap<String, f64> {
    let mut seconds = BTreeMap::new();
    let mut package = None;
    for line in page.lines() {
        let Some((key, value)) = line.trim().trim_end_matches(',').split_once(": ") else {
            continue;
        };
        match key {
            "\"name\"" => package = Some(value.trim_matches('"').to_string()),
            "\"duration\"" => {
                if let (Some(package), Ok(took)) = (package.take(), value.parse::<f64>()) {
                    *seconds.entry(package).or_default() += took;
                }
            }
            _ => {}
        }
    }
    seconds
}

fn report(
    packages: &[Package],
    programs: &BTreeMap<String, Vec<&str>>,
    sources: &[Source],
    seconds: &BTreeMap<String, f64>,
) -> String {
    let unreached: Vec<_> = packages
        .iter()
        .filter(|package| !programs.contains_key(&package.name))
        .collect();
    let functions = only_tests_name(sources.iter().filter(|(path, _)| {
        let part_of = |package: &&Package| path.starts_with(&package.folder);
        !path.starts_with("xtask/") && !unreached.iter().any(part_of)
    }));
    let mut text = String::from(
        "| Package | Part of | Lines | Build | Last change | Functions that likely only tests name |\n\
         | --- | --- | ---: | ---: | --- | ---: |\n",
    );
    for package in packages {
        let own = |path: &str| path.starts_with(&package.folder);
        let lines: usize = (sources.iter().filter(|(path, _)| own(path)))
            .map(|(_, source)| source.lines().count())
            .sum();
        let part_of = match programs.get(&package.name) {
            Some(programs) => programs.join(", "),
            None => format!(
                "**no program**: {}",
                package.reason.as_deref().unwrap_or("nobody said why")
            ),
        };
        let build = match seconds.get(&package.name) {
            Some(seconds) => format!("{seconds:.0} s"),
            None => String::new(),
        };
        let count: usize = (functions.iter().filter(|(path, _)| own(path)))
            .map(|(_, names)| names.len())
            .sum();
        let _ = writeln!(
            text,
            "| {} | {part_of} | {lines} | {build} | {} | {count} |",
            package.name, package.changed
        );
    }
    text.push_str(
        "\nPublic functions that likely only tests name, or nobody. This is a text search: \
         a function with the name of another one is missing, and a macro may call one of these.\n\n",
    );
    for (path, names) in functions {
        if packages.iter().any(|one| path.starts_with(&one.folder)) {
            let _ = writeln!(text, "- `{path}`: {}", names.join(", "));
        }
    }
    text
}

/// File -> its public functions whose names stand in no code outside tests.
fn only_tests_name<'a>(
    sources: impl Iterator<Item = &'a Source>,
) -> BTreeMap<&'a str, Vec<&'a str>> {
    let mut files = Vec::new();
    let mut tests = Vec::new();
    for (path, source) in sources {
        if ["/tests/", "/benches/", "/examples/"]
            .iter()
            .any(|folder| path.contains(folder))
        {
            continue;
        }
        let (code, modules) = without_tests(&tokens(source));
        let folder = match path.rsplit_once('/') {
            Some((folder, "lib.rs" | "main.rs" | "mod.rs")) => folder,
            _ => path.trim_end_matches(".rs"),
        };
        for module in modules {
            tests.push(format!("{folder}/{module}.rs"));
            tests.push(format!("{folder}/{module}/"));
        }
        files.push((path.as_str(), code));
    }
    files.retain(|(path, _)| !tests.iter().any(|test| path.starts_with(test)));

    let mut named = HashSet::new();
    let mut public = Vec::new();
    for (path, code) in &files {
        for (at, token) in code.iter().enumerate() {
            if at > 0 && code[at - 1] == "fn" {
                let before = code[..at - 1].iter().rev().find(|word| {
                    !matches!(**word, "const" | "async" | "unsafe" | "extern")
                        && !word.starts_with('"')
                });
                if before == Some(&"pub") {
                    public.push((*path, *token));
                }
            } else {
                // An attribute can name a function in a text: `#[serde(default = "yes")]`.
                named.extend(token.split(|c: char| !c.is_alphanumeric() && c != '_'));
            }
        }
    }
    let mut unnamed: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (path, function) in public {
        if !named.contains(function) {
            unnamed.entry(path).or_default().push(function);
        }
    }
    unnamed
}

/// `code` without what only a test build has and without its imports, and the modules
/// in files of their own that only a test build has.
fn without_tests<'a>(code: &[&'a str]) -> (Vec<&'a str>, Vec<&'a str>) {
    let mut kept = Vec::new();
    let mut modules = Vec::new();
    let mut at = 0;
    while let Some(rest) = code.get(at..).filter(|rest| !rest.is_empty()) {
        at += match rest {
            ["#", "!", "[", ..] if is_test(group(&rest[2..])) => return (Vec::new(), modules),
            ["#", "[", ..] if is_test(group(&rest[1..])) => {
                let attribute = 1 + group(&rest[1..]).len();
                let item = item(&rest[attribute..]);
                if let [.., "mod", name, ";"] = item {
                    modules.push(*name);
                }
                attribute + item.len()
            }
            // `use<'a>` in a type is no import, and a function with a new name shows only here.
            ["use", next, ..] if *next != "<" => {
                let import = item(rest);
                let renamed = import.windows(2).filter(|pair| pair[1] == "as");
                kept.extend(renamed.map(|pair| pair[0]));
                import.len()
            }
            _ => {
                kept.push(rest[0]);
                1
            }
        };
    }
    (kept, modules)
}

/// Whether an attribute leaves its item to test builds: `#[test]`, `#[cfg(test)]`.
fn is_test(attribute: &[&str]) -> bool {
    attribute.contains(&"test") && !attribute.contains(&"not") && attribute[1] != "cfg_attr"
}

/// From a bracket to the one that closes it.
fn group<'t, 'a>(code: &'t [&'a str]) -> &'t [&'a str] {
    let mut depth = 0;
    for (at, token) in code.iter().enumerate() {
        match *token {
            "(" | "[" | "{" => depth += 1,
            ")" | "]" | "}" => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return &code[..=at];
        }
    }
    code
}

/// The item, statement, field or match arm at the start of `code`.
fn item<'t, 'a>(code: &'t [&'a str]) -> &'t [&'a str] {
    let mut at = 0;
    while let ["#", rest @ ..] = &code[at..] {
        at += 1 + group(rest).len();
    }
    if code.get(at) == Some(&"pub") {
        at += 1;
        if code.get(at) == Some(&"(") {
            at += group(&code[at..]).len();
        }
    }
    // A comma ends a field or an arm. In these it may also stand between types.
    let types = matches!(
        code.get(at),
        Some(
            &("async"
                | "const"
                | "enum"
                | "extern"
                | "fn"
                | "impl"
                | "let"
                | "static"
                | "struct"
                | "trait"
                | "type"
                | "unsafe")
        )
    );
    while let Some(token) = code.get(at) {
        match *token {
            // The last field or arm may go without a comma.
            ")" | "]" | "}" => return &code[..at],
            "(" | "[" | "{" => {
                at += group(&code[at..]).len();
                if *token == "{" {
                    return &code[..at];
                }
            }
            ";" => return &code[..=at],
            "," if !types => return &code[..=at],
            _ => at += 1,
        }
    }
    code
}

/// The words, texts and signs of Rust code, without its comments.
fn tokens(source: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut rest = source;
    while let Some(first) = rest.chars().next() {
        let (token, after) = rest.split_at(token_length(rest, first));
        if !first.is_whitespace() && !token.starts_with("//") && !token.starts_with("/*") {
            tokens.push(token);
        }
        rest = after;
    }
    tokens
}

fn token_length(rest: &str, first: char) -> usize {
    let until = |from: usize, end: &str| {
        (rest[from..].find(end)).map_or(rest.len(), |at| from + at + end.len())
    };
    if rest.starts_with("//") {
        return until(0, "\n");
    }
    if rest.starts_with("/*") {
        let (mut end, mut depth) = (2, 1);
        while depth > 0 && end < rest.len() {
            let opens = rest[end..].starts_with("/*");
            let closes = rest[end..].starts_with("*/");
            depth = depth + i32::from(opens) - i32::from(closes);
            end += match rest[end..].chars().next() {
                _ if opens || closes => 2,
                next => next.map_or(0, char::len_utf8),
            };
        }
        return end;
    }
    let word = rest
        .find(|c: char| !c.is_alphanumeric() && c != '_')
        .unwrap_or(rest.len());
    let hashes = rest[word..]
        .bytes()
        .take_while(|byte| *byte == b'#')
        .count();
    match &rest[..word] {
        "r" | "br" | "cr" if rest[word + hashes..].starts_with('"') => {
            until(word + hashes + 1, &format!("\"{}", "#".repeat(hashes)))
        }
        "" | "b" | "c" if rest[word..].starts_with('"') => {
            let mut escaped = false;
            let end = rest[word + 1..].find(|c| {
                let ends = c == '"' && !escaped;
                escaped = c == '\\' && !escaped;
                ends
            });
            end.map_or(rest.len(), |end| word + end + 2)
        }
        "" if first == '\'' => {
            let mut chars = rest[1..].chars();
            match (chars.next(), chars.next()) {
                (Some('\\'), Some(escaped)) => until(2 + escaped.len_utf8(), "'"),
                (Some(only), Some('\'')) => only.len_utf8() + 2,
                // A lifetime.
                _ => 1,
            }
        }
        "" => first.len_utf8(),
        _ => word,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unnamed(sources: &[(&str, &str)]) -> Vec<String> {
        let sources: Vec<Source> = (sources.iter())
            .map(|(path, text)| (path.to_string(), text.to_string()))
            .collect();
        let functions = only_tests_name(sources.iter());
        functions
            .into_values()
            .flatten()
            .map(str::to_string)
            .collect()
    }

    #[test]
    fn comments_and_texts_are_told_from_code() {
        assert_eq!(
            tokens("a /* b /* c */ \" */ + \"//\\\"\" // d\nr#\"e\"f\"# '\"' '\\'' 'é' &'g h_1"),
            [
                "a",
                "+",
                "\"//\\\"\"",
                "r#\"e\"f\"#",
                "'\"'",
                "'\\''",
                "'é'",
                "&",
                "'",
                "g",
                "h_1"
            ]
        );
        // Neither ends.
        assert_eq!(tokens("a /* b").len(), 1);
        assert_eq!(tokens("\"a").len(), 1);
    }

    #[test]
    fn a_function_that_only_tests_name_is_found() {
        let library = r##"
            pub use inner::{lonely, renamed as other};
            /// See `lonely`.
            pub fn lonely() {}
            pub const unsafe extern "C" fn also_lonely() {}
            pub fn renamed() {}
            pub fn called() {}
            pub fn by_attribute() -> bool { true }
            pub(crate) fn seen_by_the_compiler() {}
            struct Settings {
                #[cfg(test)]
                pub probe: Vec<u8>,
                #[serde(default = "by_attribute")]
                on: bool,
            }
            fn private() { called(); let brace = '{'; }
            #[cfg(test)]
            mod tests {
                use super::*;
                #[test]
                fn one() { lonely(); also_lonely(); "}"; }
            }
        "##;
        assert_eq!(
            unnamed(&[("crates/a/src/lib.rs", library)]),
            ["lonely", "also_lonely"]
        );
        let caller = "fn main() { a::lonely(); a::also_lonely() }";
        let both = [
            ("crates/a/src/lib.rs", library),
            ("crates/b/src/main.rs", caller),
        ];
        assert!(unnamed(&both).is_empty());
    }

    #[test]
    fn files_that_only_a_test_build_has_do_not_count() {
        let library = (
            "crates/a/src/lib.rs",
            "pub fn lonely() {} #[cfg(test)] mod checks; mod real;",
        );
        let call = "fn one() { lonely() }";
        for path in [
            "crates/a/tests/all.rs",
            "crates/a/benches/speed.rs",
            "crates/a/src/checks.rs",
            "crates/a/src/checks/more.rs",
        ] {
            assert_eq!(unnamed(&[library, (path, call)]), ["lonely"], "{path}");
        }
        assert!(unnamed(&[library, ("crates/a/src/real.rs", call)]).is_empty());
        let marked = format!("#![cfg(test)] {call}");
        assert_eq!(
            unnamed(&[library, ("crates/a/src/real.rs", &marked)]),
            ["lonely"]
        );
    }

    #[test]
    fn a_test_build_ends_where_its_item_ends() {
        for item in [
            "#[cfg(test)] use a::b;",
            "#[cfg(test)] #[derive(Debug)] struct A<B, C>(B, C);",
            "#[cfg(any(test, feature = \"x\"))] pub(crate) fn a<B, C>(b: [u8; 2]) -> C { b; }",
            "#[tokio::test(start_paused = true)] async fn a() {}",
        ] {
            assert_eq!(
                without_tests(&tokens(&format!("{item} keep"))).0,
                ["keep"],
                "{item}"
            );
        }
        assert_eq!(
            without_tests(&tokens("{ #[cfg(test)] a: u8, b }")).0,
            ["{", "b", "}"]
        );
        assert_eq!(
            without_tests(&tokens("{ #[cfg(test)] a: u8 }")).0,
            ["{", "}"]
        );
        assert_eq!(
            without_tests(&tokens("#[cfg(not(test))] a")).0.last(),
            Some(&"a")
        );
    }

    #[test]
    fn a_package_without_a_program_is_named() {
        let tree = "ocean-tui v0.1.0 (/ocean/crates/ocean-tui)\n\
                    serde v1.0.228\nserde_derive v1.0.228 (proc-macro)\n\
                    ocean-store v0.1.0 (/ocean/crates/ocean-store) (*)\n";
        let reached = local_packages(tree);
        assert_eq!(
            reached,
            BTreeSet::from(["ocean-store".into(), "ocean-tui".into()])
        );
        let programs = (reached.into_iter())
            .map(|name| (name, vec!["ocean-tui"]))
            .collect();

        let package = |name: &str, reason: Option<&str>| Package {
            name: name.into(),
            folder: format!("crates/{name}/"),
            reason: reason.map(str::to_string),
            changed: "2026-12-25".into(),
        };
        let packages = [
            package("ocean-store", None),
            package("ocean-hands", Some("Waits for a screen.")),
            package("ocean-old", None),
        ];
        let source = |path: &str, text: &str| (path.to_string(), text.to_string());
        let sources = [
            source(
                "crates/ocean-store/src/lib.rs",
                "pub fn open() {}\npub fn drop_all() {}\n",
            ),
            source(
                "../../apps/desktop/src/main.rs",
                "pub fn main() { open() }\n",
            ),
            // What nothing reaches does not make its callees reached.
            source(
                "crates/ocean-hands/src/lib.rs",
                "pub fn act() { drop_all() }\n",
            ),
        ];
        let page = "const UNIT_DATA = [\n  {\n    \"name\": \"ocean-store\",\n    \"start\": 15.28,\n    \
                    \"duration\": 2.12,\n  },\n  {\n    \"name\": \"ocean-store\",\n    \"duration\": 0.9,\n";
        assert_eq!(
            report(&packages, &programs, &sources, &build_seconds(page)).lines().skip(2).collect::<Vec<_>>(),
            [
                "| ocean-store | ocean-tui | 2 | 3 s | 2026-12-25 | 1 |",
                "| ocean-hands | **no program**: Waits for a screen. | 1 |  | 2026-12-25 | 0 |",
                "| ocean-old | **no program**: nobody said why | 0 |  | 2026-12-25 | 0 |",
                "",
                "Public functions that likely only tests name, or nobody. This is a text search: a \
                 function with the name of another one is missing, and a macro may call one of these.",
                "",
                "- `crates/ocean-store/src/lib.rs`: drop_all",
            ]
        );
    }
}
