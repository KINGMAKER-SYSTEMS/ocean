//! What a turn's message says about skills before the prompt.

use std::collections::HashSet;

use crate::{
    prepare::{CONSULT_MARKER, DEFAULT_TOP_N},
    SkillBrief, SkillIndex, TurnBrief,
};

/// What follows [`CONSULT_MARKER`]. Clients find the block by the marker and end
/// it at the first empty line, so nothing in it may hold one.
const REST_OF_HEADER: &str =
    " — skills that may fit this turn; give an address to `read` to open one; \
     recommendations only, not granted capabilities; you still route every \
     action through the normal permission gates):";

/// The longest description that a hint carries, in characters.
const DESCRIPTION_CHARS: usize = 240;

impl SkillBrief {
    /// The name as an address has it: `docker-containers`. Empty when neither the
    /// name nor the folder has a letter or digit that an address can hold.
    pub fn slug(&self) -> String {
        let of_name = slug(&self.name);
        if !of_name.is_empty() {
            return of_name;
        }
        let folder = self.source_path.parent().and_then(|path| path.file_name());
        slug(&folder.unwrap_or_default().to_string_lossy())
    }

    pub fn address(&self) -> String {
        format!("skill://{}", self.slug())
    }
}

fn slug(name: &str) -> String {
    let mut slug = String::new();
    for char in name.chars() {
        match char.to_ascii_lowercase() {
            char @ ('a'..='z' | '0'..='9' | '_' | '.') => slug.push(char),
            _ if slug.ends_with('-') => {}
            _ => slug.push('-'),
        }
    }
    slug.truncate(128);
    slug.trim_matches(['-', '.']).to_owned()
}

impl SkillIndex {
    /// The skill that an address names.
    pub fn find(&self, name: &str) -> Option<&SkillBrief> {
        let name = slug(name);
        self.skills().iter().find(|skill| skill.slug() == name)
    }

    /// The skills that a turn's prompt names, for [`hints`] to choose from.
    pub fn for_turn(&self, brief: &TurnBrief) -> Vec<SkillBrief> {
        self.named_by(brief, usize::MAX)
    }
}

/// The block that a message gets for the first three of `skills` that none of the
/// `earlier` messages of the chat told.
pub fn hints<'a>(
    skills: &[SkillBrief],
    earlier: impl IntoIterator<Item = &'a str>,
) -> Option<String> {
    let told: HashSet<&str> = earlier.into_iter().flat_map(told).collect();
    let mut block = format!("{CONSULT_MARKER}{REST_OF_HEADER}");
    let header = block.len();
    let addressed = skills.iter().map(|skill| (skill, skill.address()));
    let new = addressed.filter(|(_, address)| !told.contains(address.as_str()));
    for (skill, address) in new.take(DEFAULT_TOP_N) {
        block += &format!("\n- {address}");
        let when = one_line(&skill.description);
        if !when.is_empty() {
            block += &format!(": {when}");
        }
    }
    (block.len() > header).then_some(block)
}

/// The addresses in the block of hints that a message has.
fn told(message: &str) -> impl Iterator<Item = &str> {
    let block = message.split_once(CONSULT_MARKER).unwrap_or_default().1;
    let lines = block
        .lines()
        .skip(1)
        .map_while(|line| line.strip_prefix("- "));
    lines.map(|line| line.split_once(": ").map_or(line, |(address, _)| address))
}

fn one_line(text: &str) -> String {
    let words: Vec<_> = text.split_whitespace().collect();
    let line = words.join(" ").replace(char::is_control, "");
    match line.char_indices().nth(DESCRIPTION_CHARS) {
        Some((end, _)) => format!("{}…", &line[..end]),
        None => line,
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::SkillSource;

    fn skill(name: &str, description: &str) -> SkillBrief {
        SkillBrief {
            name: name.into(),
            description: description.into(),
            source_path: PathBuf::from("/skills/the folder/SKILL.md"),
            source: SkillSource::Ocean,
        }
    }

    #[test]
    fn an_address_holds_only_what_an_address_can() {
        for (name, address) in [
            ("docker", "skill://docker"),
            ("Docker & Containers", "skill://docker-containers"),
            ("v0.dev", "skill://v0.dev"),
            ("../../key", "skill://key"),
            ("Überblick (2)", "skill://berblick-2"),
            ("日本語", "skill://the-folder"),
        ] {
            let skill = skill(name, "");
            assert_eq!(skill.address(), address);
            let index = SkillIndex::new(vec![skill.clone()], Vec::new());
            assert_eq!(index.find(&skill.slug()), Some(&skill));
        }
        assert_eq!(slug(&"x".repeat(300)).len(), 128);
    }

    #[test]
    fn a_chat_hears_of_a_skill_once() {
        let index = SkillIndex::new(
            vec![
                skill("Docker", "Use for images.\n\n\tAnd \u{1b}[31mcontainers."),
                skill("Firebase", &"é".repeat(300)),
                skill("Angular", ""),
                skill("Kubernetes", "Use for clusters."),
            ],
            Vec::new(),
        );
        let ask = |words: &str| index.for_turn(&TurnBrief::from_prompt(words));
        let first = hints(&ask("a docker image for firebase"), []);
        let first = first.expect("two skills are named");
        assert!(first.starts_with("Longhouse consult (advisory"), "{first}");
        assert!(!first.contains("\n\n") && !first.contains('\u{1b}'));
        let told: Vec<_> = first.lines().skip(1).collect();
        assert_eq!(
            told,
            [
                "- skill://docker: Use for images. And [31mcontainers.".to_string(),
                format!("- skill://firebase: {}…", "é".repeat(240)),
            ]
        );

        // As a chat keeps it: in the middle of a message, with the prompt below.
        let message = format!("[TUI] [workspace: cwd /w]\n{first}\n\n- skill://angular\ndo it");
        let earlier = ["no hints here", message.as_str()];
        let again = hints(&ask("docker, firebase and angular"), earlier);
        assert_eq!(again.unwrap().lines().nth(1), Some("- skill://angular"));
        assert_eq!(hints(&ask("docker and firebase"), earlier), None);
        assert_eq!(hints(&ask("ship it"), []), None);

        // The fourth one that a prompt names comes with the next message.
        let all = ask("docker firebase angular kubernetes");
        let first = hints(&all, []).unwrap();
        assert_eq!(first.lines().count(), 1 + DEFAULT_TOP_N);
        let second = hints(&all, [&*first]).unwrap();
        assert_eq!(second.lines().count(), 2);
        assert_eq!(hints(&all, [&*first, &*second]), None);
    }

    #[test]
    fn of_a_job_only_its_task_counts() {
        let index = SkillIndex::new(vec![skill("Docker", "Use for images.")], Vec::new());
        let named = |client: &str, prompt: &str| {
            let brief = TurnBrief {
                client_type: Some(client.into()),
                ..TurnBrief::from_prompt(prompt)
            };
            index.for_turn(&brief).len()
        };
        let rules = "Never start docker.";
        for prompt in [
            rules.to_owned(),
            format!("{rules}\n<!--task-->\nFix the parser\n<!--/task-->\n{rules}"),
            // Without its end nothing says where the task stops.
            format!("<!--task-->\nFix the parser\n{rules}"),
        ] {
            assert_eq!(named("factory", &prompt), 0, "{prompt}");
            assert_eq!(named("tui", &prompt), 1, "{prompt}");
        }
        let job = format!("{rules}\n<!--task-->\nShrink the docker image\n<!--/task-->");
        assert_eq!(named("factory", &job), 1);
    }
}
