//! In-process factory for multiplayer Ocean.
//!
//! The daemon hosts this crate. It decides who may touch a room once a tailnet
//! enrollment exists, which node runs a job, and whether a reported head may
//! merge. It does not spawn processes or open GitHub.

/// Disk floor carried over from the factory's `min_free_gb` policy.
pub const MIN_FREE_GB: u32 = 20;

const BANNED_MARKERS: &[&str] = &[
    "--dangerously-bypass-approvals-and-sandbox",
    "--dangerously-skip-permissions",
    "--yolo",
    "--force",
    "--approve-for-me",
    "bypassPermissions",
    "bypass",
    "dangerously",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessKind {
    Ocean,
    ClaudeCli,
    CodexCli,
    Cursor,
}

impl HarnessKind {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "ocean" => Some(Self::Ocean),
            "claude-cli" => Some(Self::ClaudeCli),
            "codex-cli" => Some(Self::CodexCli),
            "cursor" => Some(Self::Cursor),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ocean => "ocean",
            Self::ClaudeCli => "claude-cli",
            Self::CodexCli => "codex-cli",
            Self::Cursor => "cursor",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnrolledNode {
    pub node_key: String,
    pub member_id: String,
    pub free_gb: u32,
    pub slots: u32,
    pub doctor_ok: bool,
    pub harnesses: Vec<HarnessKind>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdmitError {
    /// Enrollment is on and the caller presented no node key.
    Required,
    /// The presented key is not an enrolled node.
    UnknownNode,
}

/// Empty enrollment leaves the room on loopback trust (`Ok(None)`).
/// A non-empty enrollment requires the presented Tailscale node key.
pub fn admit_node(
    enrolled: &[EnrolledNode],
    presented: Option<&str>,
) -> Result<Option<EnrolledNode>, AdmitError> {
    if enrolled.is_empty() {
        return Ok(None);
    }
    let Some(presented) = presented.map(str::trim).filter(|key| !key.is_empty()) else {
        return Err(AdmitError::Required);
    };
    enrolled
        .iter()
        .find(|node| node.node_key == presented)
        .cloned()
        .map(Some)
        .ok_or(AdmitError::UnknownNode)
}

pub fn node_key_ok(key: &str) -> bool {
    let len = key.len();
    (8..=128).contains(&len)
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

pub fn member_id_ok(member: &str) -> bool {
    let len = member.len();
    (1..=80).contains(&len)
        && member
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'@' | b'-'))
}

/// Reject a harness argument that would disable a sandbox or an approval.
pub fn reject_banned_flags(args: &[impl AsRef<str>]) -> Result<(), &'static str> {
    for arg in args {
        let arg = arg.as_ref();
        if BANNED_MARKERS.iter().any(|marker| arg.contains(marker)) {
            return Err("harness flag would disable the sandbox or approvals");
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntakeError {
    NotHuman,
    Empty,
    TooLong,
}

/// A human coworker message is work. Agent, bot, and system rows are not.
pub fn intake(author_is_human: bool, prompt: &str) -> Result<String, IntakeError> {
    if !author_is_human {
        return Err(IntakeError::NotHuman);
    }
    let prompt = prompt.trim();
    if prompt.is_empty() {
        return Err(IntakeError::Empty);
    }
    if prompt.len() > 30_000 {
        return Err(IntakeError::TooLong);
    }
    Ok(prompt.to_string())
}

/// Pick the enrolled node with a free slot, enough disk, a passing doctor,
/// and the requested harness. Ties break on node key so two daemons agree.
pub fn place(nodes: &[EnrolledNode], harness: HarnessKind) -> Option<String> {
    let mut candidates: Vec<&EnrolledNode> = nodes
        .iter()
        .filter(|node| {
            node.doctor_ok
                && node.slots > 0
                && node.free_gb >= MIN_FREE_GB
                && node.harnesses.contains(&harness)
        })
        .collect();
    candidates.sort_by(|left, right| left.node_key.cmp(&right.node_key));
    candidates.first().map(|node| node.node_key.clone())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckReport {
    pub name: String,
    pub passed: bool,
    pub required: bool,
}

/// Merge only when the head the dispatcher saw is the head that was checked
/// and every required check passed. A rollup with no required check stays closed.
pub fn merge_allowed(observed_head: &str, reported_head: &str, checks: &[CheckReport]) -> bool {
    if observed_head.is_empty() || observed_head != reported_head {
        return false;
    }
    let required: Vec<&CheckReport> = checks.iter().filter(|check| check.required).collect();
    !required.is_empty() && required.iter().all(|check| check.passed)
}

/// Local Cursor SDK runs are confined to one checkout. They do not push.
pub fn cursor_local_cwd(cwd: &str) -> Result<String, &'static str> {
    let cwd = cwd.trim();
    if cwd.is_empty() || !cwd.starts_with('/') || cwd.contains('\0') {
        return Err("cursor local cwd must be an absolute path");
    }
    if cwd.split('/').any(|part| part == "..") {
        return Err("cursor local cwd must stay inside the job checkout");
    }
    Ok(cwd.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(key: &str, slots: u32, gb: u32, harnesses: &[HarnessKind]) -> EnrolledNode {
        EnrolledNode {
            node_key: key.into(),
            member_id: format!("member-{key}"),
            free_gb: gb,
            slots,
            doctor_ok: true,
            harnesses: harnesses.to_vec(),
        }
    }

    #[test]
    fn empty_enrollment_does_not_require_a_node_key() {
        assert_eq!(admit_node(&[], None).unwrap(), None);
    }

    #[test]
    fn enrolled_room_rejects_a_missing_or_unknown_node() {
        let nodes = vec![node("node-a", 1, 40, &[HarnessKind::Ocean])];
        assert_eq!(admit_node(&nodes, None), Err(AdmitError::Required));
        assert_eq!(
            admit_node(&nodes, Some("node-b")),
            Err(AdmitError::UnknownNode)
        );
        assert_eq!(
            admit_node(&nodes, Some("node-a")).unwrap().unwrap().member_id,
            "member-node-a"
        );
    }

    #[test]
    fn placement_skips_a_sick_or_full_node_and_is_stable() {
        let mut busy = node("node-b", 0, 40, &[HarnessKind::Cursor]);
        busy.doctor_ok = true;
        let mut sick = node("node-a", 2, 40, &[HarnessKind::Cursor]);
        sick.doctor_ok = false;
        let small = node("node-c", 1, 1, &[HarnessKind::Cursor]);
        let ready = node("node-d", 1, 40, &[HarnessKind::Ocean, HarnessKind::Cursor]);
        assert_eq!(
            place(&[busy, sick, small, ready], HarnessKind::Cursor).as_deref(),
            Some("node-d")
        );
        assert_eq!(place(&[], HarnessKind::Ocean), None);
    }

    #[test]
    fn merge_requires_the_observed_head_and_every_required_check() {
        let checks = vec![
            CheckReport {
                name: "build".into(),
                passed: true,
                required: true,
            },
            CheckReport {
                name: "lint".into(),
                passed: false,
                required: false,
            },
        ];
        assert!(merge_allowed("abc", "abc", &checks));
        assert!(!merge_allowed("abc", "def", &checks));
        assert!(!merge_allowed("abc", "abc", &[]));
        checks_fail_closed();
    }

    fn checks_fail_closed() {
        let red = vec![CheckReport {
            name: "build".into(),
            passed: false,
            required: true,
        }];
        assert!(!merge_allowed("abc", "abc", &red));
    }

    #[test]
    fn humans_submit_work_and_sandbox_bypass_flags_are_refused() {
        assert_eq!(intake(false, "do the thing"), Err(IntakeError::NotHuman));
        assert_eq!(intake(true, "  "), Err(IntakeError::Empty));
        assert_eq!(intake(true, " fix the map ").unwrap(), "fix the map");
        assert!(reject_banned_flags(&["--sandbox", "enabled"]).is_ok());
        assert!(reject_banned_flags(&["--dangerously-skip-permissions"]).is_err());
        assert!(reject_banned_flags(&["--yolo"]).is_err());
    }

    #[test]
    fn cursor_local_cwd_stays_absolute_and_inside_the_checkout() {
        assert_eq!(
            cursor_local_cwd("/tmp/job/checkout").unwrap(),
            "/tmp/job/checkout"
        );
        assert!(cursor_local_cwd("relative").is_err());
        assert!(cursor_local_cwd("/tmp/job/../other").is_err());
    }
}
