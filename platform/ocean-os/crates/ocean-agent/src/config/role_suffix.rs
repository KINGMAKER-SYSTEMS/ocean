//! The `[roles]` table at load: a value may name another role, and may end in
//! `:<level>` to give the role a thinking level.

use std::collections::{HashMap, HashSet};

use ocean_providers::ThinkingLevel;

/// A value cut into its alias and the thinking level that it ends in. The suffix is
/// only cut when it names a level; any other text after a colon (`llama3:8b`) is
/// part of the alias, and the `bool` says that one was left there.
fn split_level(value: &str) -> (&str, Option<ThinkingLevel>, bool) {
    match value.rsplit_once(':') {
        Some((alias, suffix)) => match ThinkingLevel::from_name(suffix) {
            Some(level) => (alias, Some(level), false),
            None => (value, None, true),
        },
        None => (value, None, false),
    }
}

/// Resolve `[roles]` values once, at config load. Returns the model alias of each
/// role and, apart, the thinking level of each role that has one.
///
/// A value that is exactly the name of another key resolves to what that key
/// resolves to, transitively; a value that names no role is the alias. A `:<level>`
/// suffix (see [`ThinkingLevel::from_name`]) is cut off first, and when roles name
/// each other the level met first, from the referring role on, wins. A suffix that
/// is no level stays in the alias, and one `warn` names the roles. A cycle
/// (`a = "b"` and `b = "a"`, or `a = "a"`) is detected with a visited set: every
/// role whose chain meets one is dropped from both tables — it then behaves like
/// an unknown role — and one `warn` names them. The walk never hangs and never
/// panics.
pub(crate) fn resolve_role_aliases(
    roles: &HashMap<String, String>,
) -> (HashMap<String, String>, HashMap<String, ThinkingLevel>) {
    let cut: HashMap<&str, (&str, Option<ThinkingLevel>)> = roles
        .iter()
        .map(|(role, value)| {
            let (alias, level, _) = split_level(value);
            (role.as_str(), (alias, level))
        })
        .collect();
    let mut odd: Vec<&str> = roles
        .iter()
        .filter(|(_, value)| split_level(value).2)
        .map(|(role, _)| role.as_str())
        .collect();
    let mut resolved = HashMap::with_capacity(roles.len());
    let mut levels = HashMap::new();
    let mut dropped: Vec<&str> = Vec::new();
    for role in roles.keys() {
        match follow_role_chain(&cut, role) {
            Some((alias, level)) => {
                resolved.insert(role.clone(), alias.to_string());
                levels.extend(level.map(|level| (role.clone(), level)));
            }
            None => dropped.push(role.as_str()),
        }
    }
    odd.retain(|role| !dropped.contains(role));
    if !odd.is_empty() {
        odd.sort_unstable();
        tracing::warn!(
            roles = %odd.join(", "),
            "[roles] a suffix after ':' is not a thinking level and stays part of the model alias"
        );
    }
    if !dropped.is_empty() {
        dropped.sort_unstable();
        tracing::warn!(
            roles = %dropped.join(", "),
            "[roles] cycle: these roles resolve through each other in a loop and are left unresolved"
        );
    }
    (resolved, levels)
}

/// The alias `start` resolves to, with the first thinking level on its chain, or
/// `None` when its chain meets a cycle.
fn follow_role_chain<'a>(
    cut: &HashMap<&'a str, (&'a str, Option<ThinkingLevel>)>,
    start: &'a str,
) -> Option<(&'a str, Option<ThinkingLevel>)> {
    let mut visited = HashSet::from([start]);
    let (mut alias, mut level) = *cut.get(start)?;
    while let Some(&(next, next_level)) = cut.get(alias) {
        if !visited.insert(alias) {
            return None;
        }
        level = level.or(next_level);
        alias = next;
    }
    Some((alias, level))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ThinkingLevel::{High, Low};

    fn table(rows: &[(&str, &str)]) -> HashMap<String, String> {
        rows.iter()
            .map(|(role, value)| (role.to_string(), value.to_string()))
            .collect()
    }

    #[test]
    fn a_level_suffix_is_cut_from_the_alias() {
        let (roles, levels) = resolve_role_aliases(&table(&[
            ("slow", "anthropic/claude-opus-4:high"),
            ("plain", "deepseek/deepseek-chat"),
        ]));
        assert_eq!(roles["slow"], "anthropic/claude-opus-4");
        assert_eq!(roles["plain"], "deepseek/deepseek-chat");
        assert_eq!(levels, HashMap::from([("slow".to_string(), High)]));
    }

    #[test]
    fn every_level_name_is_a_suffix() {
        for level in ThinkingLevel::ALL {
            let value = format!("m:{}", level.as_str());
            let (roles, levels) = resolve_role_aliases(&table(&[("r", &value)]));
            assert_eq!((roles["r"].as_str(), levels.get("r")), ("m", Some(&level)));
        }
    }

    #[test]
    fn the_referring_roles_suffix_wins() {
        let rows = [("slow", "opus:high"), ("advisor", "slow:low")];
        let (roles, levels) = resolve_role_aliases(&table(&rows));
        assert_eq!(roles["advisor"], "opus");
        assert_eq!(levels["advisor"], Low);
        assert_eq!(levels["slow"], High);
    }

    #[test]
    fn a_role_without_a_suffix_takes_the_one_it_names() {
        let rows = [
            ("slow", "opus:high"),
            ("advisor", "slow"),
            ("deep", "advisor"),
        ];
        let (roles, levels) = resolve_role_aliases(&table(&rows));
        assert_eq!(
            (roles["advisor"].as_str(), levels["advisor"]),
            ("opus", High)
        );
        assert_eq!((roles["deep"].as_str(), levels["deep"]), ("opus", High));
    }

    #[test]
    fn an_unknown_suffix_stays_in_the_alias() {
        let rows = [
            ("local", "llama3:8b"),
            ("odd", "opus:loud"),
            ("end", "opus:"),
        ];
        let (roles, levels) = resolve_role_aliases(&table(&rows));
        assert_eq!(roles["local"], "llama3:8b");
        assert_eq!(roles["odd"], "opus:loud");
        assert_eq!(roles["end"], "opus:");
        assert!(levels.is_empty());
    }

    #[test]
    fn a_cycle_with_suffixes_is_dropped_without_hanging() {
        let rows = [("a", "b:low"), ("b", "a:high"), ("fine", "opus:low")];
        let (roles, levels) = resolve_role_aliases(&table(&rows));
        assert_eq!(roles.len(), 1);
        assert_eq!(levels, HashMap::from([("fine".to_string(), Low)]));
    }
}
