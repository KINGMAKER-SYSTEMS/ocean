//! When a hook runs: its `match`, `projects`, `kinds` and `min_secs`.

use std::path::{Path, PathBuf};

use anyhow::{ensure, Context as _};
use regex::Regex;

use crate::{
    home_path,
    payload::{About, Payload},
    HookCommand,
};

/// One entry of `match`, read as Claude Code reads a matcher.
enum Pattern<'a> {
    Any,
    /// Names divided by `|` or `,`.
    Names(Vec<&'a str>),
    Expression(Regex),
}

impl<'a> Pattern<'a> {
    fn read(text: &'a str) -> anyhow::Result<Self> {
        if ["", "*"].contains(&text) {
            return Ok(Self::Any);
        }
        let plain = |c: char| c.is_ascii_alphanumeric() || "_- ,|".contains(c);
        if text.chars().all(plain) {
            let names = text.split(['|', ',']).map(str::trim);
            return Ok(Self::Names(names.collect()));
        }
        let expression = Regex::new(text).ok();
        let expression = expression.context("`match` has an expression that Ocean cannot read")?;
        Ok(Self::Expression(expression))
    }

    fn fits(&self, subject: &str) -> bool {
        match self {
            Self::Any => true,
            Self::Names(names) => names.contains(&subject),
            Self::Expression(expression) => expression.is_match(subject),
        }
    }
}

/// Refuse a `match` that cannot be read or that has a name outside of `known`.
pub(crate) fn check(patterns: &[String], known: Option<&[&str]>) -> anyhow::Result<()> {
    for pattern in patterns {
        let pattern = Pattern::read(pattern)?;
        let Some(known) = known else { continue };
        let is_known = match &pattern {
            Pattern::Names(names) => names.iter().all(|name| known.contains(name)),
            pattern => known.iter().any(|name| pattern.fits(name)),
        };
        ensure!(
            is_known,
            "unknown name in `match`, expected one of `{}`",
            known.join("`, `")
        );
    }
    Ok(())
}

impl HookCommand {
    /// Whether it runs for this.
    pub fn wants(&self, payload: &Payload) -> bool {
        let subjects = payload.news.subjects();
        let fits = |pattern: &String| {
            // One that cannot be read was refused with the settings.
            Pattern::read(pattern).map_or(true, |pattern| {
                subjects.iter().any(|name| pattern.fits(name))
            })
        };
        self.covers(&payload.about)
            && (self.matches.is_empty() || self.matches.iter().any(fits))
            && payload.news.lasted(self.min_secs)
    }

    /// Whether it is for this chat, whatever happens in it.
    pub fn covers(&self, about: &About) -> bool {
        self.enabled
            && (self.kinds.is_empty() || self.kinds.contains(&about.kind))
            && (self.projects.is_empty() || self.projects.iter().any(|it| holds(it, &about.cwd)))
    }
}

/// Whether `cwd` is the folder `project` or inside of it, also through a link.
fn holds(project: &str, cwd: &str) -> bool {
    let spellings = |path: PathBuf| [path.canonicalize().ok(), Some(path)];
    let projects = home_path(project).ok().map(spellings);
    let projects: Vec<_> = projects.into_iter().flatten().flatten().collect();
    let mut folders = spellings(Path::new(cwd).to_owned()).into_iter().flatten();
    folders.any(|cwd| projects.iter().any(|project| cwd.starts_with(project)))
}
