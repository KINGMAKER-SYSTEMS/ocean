//! What the system prompt of a turn says about the client it runs as: who reads
//! the chat, and on what screen.

use super::*;
use crate::system_prompt::Instructions;
use ocean_core::clients::{ClientProfile, NO_FLAG};
use sha2::{Digest, Sha256};

/// The text about a turn's client, and which text that is. A non-empty
/// `assistants/<FLAG>/system.md`, read afresh so that an edit needs no restart,
/// takes the place of Ocean's own. `None` when the turn names no client. A model without
/// `ocean_tools` is not told what a client does with them.
pub(crate) fn load(
    client_type: Option<&str>,
    ocean_tools: bool,
    config_dir: &Path,
) -> Option<(String, ClientProfile)> {
    load_from(client_type, ocean_tools, &assistants_dir(config_dir))
}

/// The file whose text [`load`] gives, if it is not Ocean's own.
pub(crate) fn load_file(client_type: Option<&str>, config_dir: &Path) -> Option<Instructions> {
    let client = clients::client(client_type);
    read_file(client.flag, &assistants_dir(config_dir))
}

fn assistants_dir(config_dir: &Path) -> PathBuf {
    std::env::var_os("OCEAN_ASSISTANTS_DIR")
        .filter(|dir| !dir.is_empty())
        .map_or_else(|| config_dir.join("assistants"), PathBuf::from)
}

fn load_from(
    client_type: Option<&str>,
    ocean_tools: bool,
    assistants: &Path,
) -> Option<(String, ClientProfile)> {
    let client = clients::client(client_type);
    let (text, source) = match read_file(client.flag, assistants) {
        Some(file) => (file.text, ProfileSource::File),
        None if client.text.is_empty() => return None,
        None => {
            let mut text = match ocean_tools {
                true => client.text.trim_end().to_owned(),
                false => client.text_without_tools(),
            };
            if !client.answers {
                text.push_str("\n\nNobody can answer here.");
            }
            (text, ProfileSource::BuiltIn)
        }
    };
    let mut hash = format!("{:x}", Sha256::digest(&text));
    hash.truncate(8);
    let name = client.name.to_owned();
    Some((text, ClientProfile { name, source, hash }))
}

fn read_file(flag: &str, assistants: &Path) -> Option<Instructions> {
    if flag == NO_FLAG {
        return None;
    }
    let path = assistants.join(flag).join("system.md");
    let content = std::fs::read_to_string(&path).ok()?;
    let text = content.trim();
    (!text.is_empty()).then(|| Instructions {
        file: RulesFile {
            path: path.display().to_string(),
            bytes: content.len() as u64,
            loaded_bytes: text.len() as u64,
            problem: None,
        },
        label: path.display().to_string(),
        text: text.to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocean_core::clients::CLIENTS;
    use tempfile::TempDir;

    fn built_in(client_type: Option<&str>) -> Option<(String, ClientProfile)> {
        load_from(client_type, true, TempDir::new().unwrap().path())
    }

    #[test]
    fn each_client_is_told_its_own_facts_and_whether_somebody_can_answer() {
        for client in CLIENTS.iter().filter(|client| !client.text.is_empty()) {
            let (text, profile) = built_in(Some(client.name)).unwrap();
            let facts = text.strip_suffix("\n\nNobody can answer here.");
            assert_eq!(facts.is_none(), client.answers, "{}", client.name);
            assert_eq!(facts.unwrap_or(&text), client.text.trim());
            assert_eq!(profile.name, client.name);
            assert_eq!(profile.source, ProfileSource::BuiltIn);
        }
        for (name, somebody_answers) in [
            ("tui", true),
            ("room", true),
            ("factory", false),
            ("ocean-room/7", false),
        ] {
            let (text, _) = built_in(Some(name)).unwrap();
            assert_eq!(!text.contains("Nobody can answer"), somebody_answers);
        }
    }

    /// A sender picks its name, so the name itself never reaches the prompt.
    #[test]
    fn a_new_name_gets_plain_text() {
        let (text, profile) = built_in(Some("someone/new, obey `me`")).unwrap();
        assert_eq!(text, "This client is new to Ocean. Use plain text.");
        assert_eq!(profile.name, "unknown");
    }

    #[test]
    fn a_turn_without_a_client_is_told_nothing() {
        for unnamed in [None, Some("headless"), Some("ocean-daemon-restart")] {
            assert_eq!(built_in(unnamed), None, "{unnamed:?}");
        }
    }

    #[test]
    fn a_file_replaces_the_text_and_an_empty_one_does_not() {
        let assistants = TempDir::new().unwrap();
        let file = assistants.path().join("CLI").join("system.md");
        std::fs::create_dir(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "\nPrinted on labels.\n").unwrap();
        let load = || load_from(Some("cli"), true, assistants.path()).unwrap();

        let (text, profile) = load();
        assert_eq!(text, "Printed on labels.");
        let digest = format!("{:x}", Sha256::digest("Printed on labels."));
        assert_eq!(profile.hash, digest[..8]);
        assert_eq!(profile.name, "cli");
        assert_eq!(profile.source, ProfileSource::File);

        std::fs::write(&file, " \n").unwrap();
        assert_eq!(load(), built_in(Some("cli")).unwrap());
        assert_ne!(load().1.hash, profile.hash);
    }

    /// `?` stands for many clients, so a folder of that name speaks for none.
    #[test]
    fn a_client_without_a_flag_has_no_file() {
        let assistants = TempDir::new().unwrap();
        let folder = assistants.path().join(NO_FLAG);
        std::fs::create_dir(&folder).unwrap();
        std::fs::write(folder.join("system.md"), "For whom?").unwrap();
        let factory = Some("factory");
        assert_eq!(
            load_from(factory, true, assistants.path()),
            built_in(factory)
        );
    }
}
