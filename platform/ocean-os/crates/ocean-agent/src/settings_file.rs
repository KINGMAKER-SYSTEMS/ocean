//! Change one named entry of `<config_dir>/ocean.toml` and leave the rest of
//! the file as its owner wrote it, comments included.

use std::path::Path;

use anyhow::{anyhow, bail, ensure, Context, Result};
use serde::{de::IntoDeserializer as _, Deserialize as _, Serialize};
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, TableLike, Value};

use crate::{
    durable,
    settings::{self, entries, SettingsProblem, FILE},
};

/// The entries of a list such as `mcp.server` as they stand in the file, also those
/// that Ocean refuses.
pub fn read(config_dir: &Path, list: &str) -> Result<Vec<serde_json::Value>> {
    let (text, _) = checked(config_dir)?;
    let document: DocumentMut = text.parse()?;
    let list = list.split('.').try_fold(document.as_item(), |item, key| {
        item.as_table_like()?.get(key)
    });
    let values = entries(list).filter_map(plain).map(serde_json::to_value);
    Ok(values.collect::<Result<_, _>>()?)
}

/// Write `entry` into a list such as `mcp.server`, in place of the entry with
/// the same `name` if there is one. An entry that Ocean could not use, or that
/// takes another setting out of effect, is refused and nothing is written.
pub fn put(config_dir: &Path, list: &str, entry: &impl Serialize) -> Result<()> {
    put_by("name", config_dir, list, entry)
}

/// [`put`] for a list whose entries another setting tells apart, such as `root`.
pub(crate) fn put_by(
    key: &str,
    config_dir: &Path,
    list: &str,
    entry: &impl Serialize,
) -> Result<()> {
    let entry = toml_edit::ser::to_document(entry)?.into_table();
    let name = text_of(&entry, key).with_context(|| format!("an entry needs a `{key}`"))?;
    let name = name.to_owned();
    edit(config_dir, |document| {
        let list = list
            .split('.')
            .try_fold(document.as_item_mut(), |item, key| {
                let table = item.as_table_like_mut().context("expected a table")?;
                Ok::<_, anyhow::Error>(table.entry(key).or_insert_with(|| {
                    let mut table = Table::new();
                    table.set_implicit(true);
                    Item::Table(table)
                }))
            })?;
        if list.as_table().is_some_and(Table::is_empty) {
            *list = Item::ArrayOfTables(ArrayOfTables::new());
        }
        if let Some(index) = position(list, key, &name)? {
            let old = list.get_mut(index).and_then(Item::as_table_like_mut);
            merge(old.context("expected a table")?, entry);
            return Ok(());
        }
        match list {
            Item::ArrayOfTables(tables) => tables.push(entry),
            Item::Value(Value::Array(array)) => array.push(entry.into_inline_table()),
            _ => bail!("expected a list"),
        }
        Ok(())
    })
}

/// Take the entry with this `name` out of a list, with the comment directly
/// above it. Whether there was one.
pub fn remove(config_dir: &Path, list: &str, name: &str) -> Result<bool> {
    edit(config_dir, |document| {
        let mut keys = list.split('.');
        let list = keys.try_fold(document.as_item_mut(), |item, key| {
            item.as_table_like_mut()?.get_mut(key)
        });
        let Some(list) = list else {
            return Ok(false);
        };
        let Some(index) = position(list, "name", name)? else {
            return Ok(false);
        };
        match list {
            Item::ArrayOfTables(tables) => {
                let removed = tables.get(index).cloned();
                tables.remove(index);
                keep_comments(document, &removed.unwrap_or_default());
            }
            Item::Value(Value::Array(array)) => {
                array.remove(index);
            }
            _ => bail!("expected a list"),
        }
        Ok(true)
    })
}

fn edit<T>(config_dir: &Path, change: impl FnOnce(&mut DocumentMut) -> Result<T>) -> Result<T> {
    let _lock = durable::lock(&config_dir.join(".ocean.toml.lock"))?;
    let (text, mut known) = checked(config_dir)?;
    let mut document: DocumentMut = text.parse()?;
    let changed = change(&mut document)?;

    let edited = document.to_string();
    if edited == text {
        return Ok(changed);
    }
    let after = settings::parse(edited.as_bytes())
        .map_err(|_| anyhow!("the entry cannot be written to {FILE}"))?;
    for problem in after.problems {
        let same = known.iter().position(|known| {
            (&known.section, &known.reason) == (&problem.section, &problem.reason)
        });
        match same {
            Some(index) => known.swap_remove(index),
            None => bail!(
                "{FILE} was not changed: {}: {}",
                problem.section,
                problem.reason
            ),
        };
    }
    // A link to the file stays a link.
    let path = config_dir.join(FILE);
    let target = path.canonicalize().unwrap_or(path);
    durable::replace(&target, edited).with_context(|| format!("write {}", target.display()))?;
    Ok(changed)
}

/// The file, and what Ocean refuses in it. An error never quotes the file, because
/// a line may hold a key.
fn checked(config_dir: &Path) -> Result<(String, Vec<SettingsProblem>)> {
    let path = config_dir.join(FILE);
    let text = settings::read(config_dir).with_context(|| format!("read {}", path.display()))?;
    let parsed = settings::parse(&text).map_err(|line| match line {
        Some(line) => anyhow!("{FILE}, line {line}: not valid TOML"),
        None => anyhow!("{FILE} is not valid TOML"),
    })?;
    Ok((String::from_utf8(text)?, parsed.problems))
}

fn text_of<'a>(entry: &'a dyn TableLike, key: &str) -> Option<&'a str> {
    entry.get(key)?.as_str()
}

fn position(list: &Item, key: &str, name: &str) -> Result<Option<usize>> {
    let mut found = entries(Some(list)).enumerate().filter(|(_, entry)| {
        let entry = entry.as_table_like();
        entry.and_then(|entry| text_of(entry, key)) == Some(name)
    });
    let first = found.next();
    ensure!(found.next().is_none(), "several entries have this `{key}`");
    Ok(first.map(|(index, _)| index))
}

/// Make `old` say what `new` says. A setting that keeps its value is not
/// touched, and one that changes keeps the comment beside it.
fn merge(old: &mut dyn TableLike, new: Table) {
    let gone: Vec<String> = old
        .iter()
        .filter(|(key, _)| !new.contains_key(key))
        .map(|(key, _)| key.to_owned())
        .collect();
    for key in gone {
        old.remove(&key);
    }
    for (key, mut item) in new {
        let Some(existing) = old.get_mut(&key) else {
            old.insert(&key, item);
            continue;
        };
        if plain(existing).is_some_and(|value| Some(value) == plain(&item)) {
            continue;
        }
        if let (Some(existing), Some(value)) = (existing.as_value(), item.as_value_mut()) {
            *value.decor_mut() = existing.decor().clone();
        }
        *existing = item;
    }
}

/// The value without its formatting.
fn plain(item: &Item) -> Option<toml::Value> {
    let value = item.clone().into_value().ok()?;
    toml::Value::deserialize(value.into_deserializer()).ok()
}

/// Text above a removed table that a blank line separates from it, such as the
/// head of the file, moves on to the next table.
fn keep_comments(document: &mut DocumentMut, removed: &Table) {
    let above = removed.decor().prefix().and_then(|prefix| prefix.as_str());
    let Some((kept, _)) = above.and_then(|above| above.rsplit_once("\n\n")) else {
        return;
    };
    if !kept.contains('#') {
        return;
    }
    let place = removed.position().unwrap_or_default();
    if let Some(next) = next_table(document.as_table_mut(), place) {
        let decor = next.decor_mut();
        let below = decor.prefix().and_then(|prefix| prefix.as_str());
        let joined = format!("{kept}\n{}", below.unwrap_or("\n"));
        decor.set_prefix(joined);
    } else {
        let below = document.trailing().as_str().unwrap_or_default();
        let joined = format!("{kept}\n{below}");
        document.set_trailing(joined);
    }
}

/// The table that the file has first after `place`.
fn next_table(table: &mut Table, place: usize) -> Option<&mut Table> {
    table
        .iter_mut()
        .flat_map(|(_, item)| match item {
            Item::Table(table) => vec![table],
            Item::ArrayOfTables(tables) => tables.iter_mut().collect(),
            _ => Vec::new(),
        })
        .filter_map(|table| match table.position() {
            Some(position) if position > place => Some(table),
            _ => next_table(table, place),
        })
        .min_by_key(|table| table.position())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    const FILE_TEXT: &str = r#"# Ocean on this machine

# Notes server
[[mcp.server]]
name = "notes" # do not rename
command = "notes-server"
args = [
    "--quiet", # it logs a lot
]

# Search server
[[mcp.server]]
name = "search"
command = "search-server"

# Short answers
[roles]
fast = "deepseek/deepseek-chat" # cheap
"#;

    struct Fixture(tempfile::TempDir);

    impl Fixture {
        fn new(text: &str) -> Self {
            let dir = tempfile::tempdir().unwrap();
            fs::write(dir.path().join(FILE), text).unwrap();
            Self(dir)
        }

        fn text(&self) -> String {
            fs::read_to_string(self.0.path().join(FILE)).unwrap()
        }

        fn put(&self, entry: serde_json::Value) -> Result<()> {
            put(self.0.path(), "mcp.server", &entry)
        }

        fn remove(&self, name: &str) -> Result<bool> {
            remove(self.0.path(), "mcp.server", name)
        }

        fn servers(&self) -> Vec<String> {
            let settings = crate::Settings::load(self.0.path());
            assert_eq!(settings.problems, []);
            let servers = settings.config.mcp.server.into_iter();
            servers.map(|server| server.name).collect()
        }
    }

    #[test]
    fn a_new_entry_changes_nothing_else() {
        let file = Fixture::new(FILE_TEXT);
        file.put(json!({"name": "files", "command": "file-server"}))
            .unwrap();
        assert_eq!(file.servers(), ["notes", "search", "files"]);
        let added = "\n[[mcp.server]]\ncommand = \"file-server\"\nname = \"files\"\n";
        assert_eq!(file.text().replacen(added, "", 1), FILE_TEXT);
    }

    #[test]
    fn a_changed_entry_keeps_its_place_and_comments() {
        let file = Fixture::new(FILE_TEXT);
        file.put(
            json!({"name": "notes", "command": "notes-2", "args": ["--quiet"], "enabled": false}),
        )
        .unwrap();
        let expected = FILE_TEXT
            .replace("\"notes-server\"", "\"notes-2\"")
            .replace("a lot\n]\n", "a lot\n]\nenabled = false\n");
        assert_eq!(file.text(), expected);

        file.put(json!({"name": "notes", "command": "notes-server", "args": ["--quiet"]}))
            .unwrap();
        assert_eq!(file.text(), FILE_TEXT);
    }

    #[test]
    fn a_removed_entry_takes_only_its_own_comment() {
        let file = Fixture::new(FILE_TEXT);
        assert!(!file.remove("missing").unwrap());
        assert_eq!(file.text(), FILE_TEXT);

        assert!(file.remove("notes").unwrap());
        assert_eq!(file.servers(), ["search"]);
        let text = file.text();
        assert!(text.starts_with("# Ocean on this machine\n\n# Search server\n[[mcp.server]]"));
        assert!(!text.contains("notes") && !text.contains("Notes"), "{text}");

        assert!(file.remove("search").unwrap());
        assert_eq!(
            file.text(),
            "# Ocean on this machine\n\n# Short answers\n[roles]\nfast = \"deepseek/deepseek-chat\" # cheap\n"
        );

        let only = Fixture::new("# Head\n\n[[mcp.server]]\nname = \"a\"\ncommand = \"a\"\n");
        assert!(only.remove("a").unwrap());
        assert_eq!(only.text(), "# Head\n");
    }

    #[test]
    fn a_list_in_brackets_stays_one() {
        let file = Fixture::new("[mcp]\nserver = [{ name = \"a\", command = \"a\" }] # mine\n");
        file.put(json!({"name": "b", "command": "b"})).unwrap();
        file.put(json!({"name": "a", "command": "c"})).unwrap();
        assert_eq!(file.servers(), ["a", "b"]);
        assert!(file.remove("b").unwrap());
        assert_eq!(
            file.text(),
            "[mcp]\nserver = [{ name = \"a\", command = \"c\" }] # mine\n"
        );
    }

    #[test]
    fn a_missing_file_is_written_for_its_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        assert!(!remove(&config, "mcp.server", "a").unwrap());
        assert!(!config.join(FILE).exists());
        put(&config, "mcp.server", &json!({"name": "a", "command": "a"})).unwrap();
        let text = fs::read_to_string(config.join(FILE)).unwrap();
        assert_eq!(text, "[[mcp.server]]\ncommand = \"a\"\nname = \"a\"\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(config.join(FILE))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn an_edit_that_would_not_work_changes_nothing() {
        let searched = format!(
            "{FILE_TEXT}\n[[web_search.providers]]\nname = \"web\"\nadapter = \"brave_mcp\"\nserver = \"search\"\n"
        );
        let file = Fixture::new(&searched);
        for entry in [
            json!({"command": "nameless"}),
            json!({"name": "two words", "command": "x"}),
            json!({"name": "notes", "command": 5}),
        ] {
            assert!(file.put(entry.clone()).is_err(), "{entry}");
        }
        let misspelled = json!({"name": "x", "command": "x"});
        assert!(put(file.0.path(), "hooks.Stopp", &misspelled).is_err());
        // Web search would lose its server.
        let error = file.remove("search").unwrap_err().to_string();
        assert!(error.contains("web_search"), "{error}");
        assert_eq!(file.text(), searched);

        for broken in ["not = [valid", "mcp = 1", "mcp = { server = 1 }"] {
            let file = Fixture::new(broken);
            let entry = json!({"name": "a", "command": "a"});
            assert!(file.put(entry).is_err(), "{broken}");
            assert_eq!(file.text(), broken);
        }
        let twice = "[[mcp.server]]\nname = \"a\"\n[[mcp.server]]\nname = \"a\"\n";
        let file = Fixture::new(twice);
        assert!(file.remove("a").is_err());
        assert!(file.put(json!({"name": "a", "command": "a"})).is_err());
        assert_eq!(file.text(), twice);
    }

    #[test]
    fn a_problem_that_was_there_before_does_not_stop_an_edit() {
        let file = Fixture::new("[roles]\nfast = 5\n");
        file.put(json!({"name": "a", "command": "a"})).unwrap();
        assert!(file.text().starts_with("[roles]\nfast = 5\n"));
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_file_stays_linked() {
        let file = Fixture::new("");
        let real = file.0.path().join("dotfiles.toml");
        let link = file.0.path().join(FILE);
        fs::rename(&link, &real).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        file.put(json!({"name": "a", "command": "a"})).unwrap();
        assert!(link.symlink_metadata().unwrap().is_symlink());
        assert_eq!(file.servers(), ["a"]);
    }

    #[test]
    fn edits_at_the_same_time_all_count() {
        let file = Fixture::new("");
        std::thread::scope(|scope| {
            for index in 0..8 {
                let file = &file;
                scope.spawn(move || {
                    file.put(json!({"name": format!("s{index}"), "command": "x"}))
                        .unwrap();
                });
            }
        });
        assert_eq!(file.servers().len(), 8);
    }
}
