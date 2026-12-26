//! When a hook runs: its `match`, `projects`, `kinds` and `min_secs`.

use std::path::{Path, PathBuf};

use anyhow::{ensure, Context as _};
use futures::future::join_all;
use ocean_spawn::folder::look_in_time;
use regex::Regex;

use crate::{
    home_path,
    payload::{About, Payload},
    HookCommand, OnFailure,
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
    pub async fn wants(&self, payload: &Payload) -> bool {
        let subjects = payload.news.subjects();
        let fits = |pattern: &String| {
            // One that cannot be read was refused with the settings.
            Pattern::read(pattern).map_or(true, |pattern| {
                subjects.iter().any(|name| pattern.fits(name))
            })
        };
        (self.matches.is_empty() || self.matches.iter().any(fits))
            && payload.news.lasted(self.min_secs)
            && self.covers(&payload.about).await
    }

    /// Whether it is for this chat, whatever happens in it.
    pub async fn covers(&self, about: &About) -> bool {
        self.enabled
            && (self.kinds.is_empty() || self.kinds.contains(&about.kind))
            && (self.projects.is_empty() || self.has_project(Path::new(&about.cwd)).await)
    }

    /// Whether `cwd` is one of `projects` or inside of one, also through a link.
    async fn has_project(&self, cwd: &Path) -> bool {
        let projects = self.projects.iter().filter_map(|it| home_path(it).ok());
        let mut projects: Vec<PathBuf> = projects.collect();
        let holds =
            |projects: &[PathBuf], cwd: &Path| projects.iter().any(|it| cwd.starts_with(it));
        if holds(&projects, cwd) {
            return true;
        }
        let Ok(real) = look_in_time(cwd).await else {
            // Nobody can tell. A hook that has to check something is not left out for that.
            return self.on_failure == OnFailure::Block;
        };
        let looks = projects.iter().map(|project| look_in_time(project));
        let without_links = join_all(looks).await;
        projects.extend(without_links.into_iter().flatten().flatten());
        holds(&projects, cwd) || real.is_some_and(|real| holds(&projects, &real))
    }
}
