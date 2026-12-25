//! W0 / M2c — effective per-turn harness-profile seam.
//!
//! A client's [`HarnessProfile`] (its row in [`ocean_core::clients`]) selects
//! only the behaviors this seam actually controls today:
//!
//! - hashline-tagged reads plus `hashline_edit` (W1);
//! - oversized tool-result spill to `artifact://` (W3);
//! - the `lsp` code-intelligence tool (TASK-26);
//! - provider-only command-output minimization for built-in `bash` argv
//!   invocations, with turn-pinned `read artifact://<id>` recovery footers and
//!   raw live/checkpoint/session history (Minimizer M2c), overridable via the
//!   operator kill-switch env var [`COMMAND_MINIMIZATION_ENV`].
//!
//! Memory providers are registered globally and are not profile-gated. Stream
//! rules and rich-context collection are not wired, so they are deliberately
//! absent from [`EffectiveHarnessCapabilities`] rather than advertised as
//! booleans that no runtime branch reads.

use ocean_core::clients::{client, HarnessProfile};

/// Operator kill-switch env var for Minimizer M2c command-output minimization.
///
/// Setting `OCEAN_COMMAND_MINIMIZATION` to `0`, `false`, `off`, `no`, or
/// `disabled` (case-insensitive, surrounding whitespace ignored) disables
/// `command_output_minimization` for all profiles. Unset or any other value
/// retains each profile's default.
pub const COMMAND_MINIMIZATION_ENV: &str = "OCEAN_COMMAND_MINIMIZATION";

/// The complete set of behaviors currently controlled by [`HarnessProfile`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct EffectiveHarnessCapabilities {
    /// Tag `read` output, retain snapshots, and offer `hashline_edit`.
    pub hashline_edits: bool,
    /// Spill oversized tool results and expose their `artifact://` recovery URI.
    pub artifact_spill: bool,
    /// Offer the `lsp` code-intelligence tool (TASK-26). Voice turns cannot use
    /// it: definitions, references, and diagnostics are dense structured text
    /// that is unusable when spoken, and the tool's own registration cost is
    /// pointless on a surface that will never render it.
    pub code_intelligence: bool,
    /// Enable provider-only command-output minimization for explicitly
    /// tokenized built-in `bash` `argv` invocations (Minimizer M2c). Enabled
    /// for `Factory`, `Cli`, and `Tui` unless disabled via
    /// [`COMMAND_MINIMIZATION_ENV`]; off for `Web`, `Voice`, and `Acp` unless
    /// explicitly opted in on `PromptControl`.
    pub command_output_minimization: bool,
}

fn command_minimization_disabled(value: Option<&str>) -> bool {
    value.is_some_and(|raw| {
        matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "off" | "no" | "disabled"
        )
    })
}

/// The shared Surface UI renders the exact permission preview and requires
/// a click. No other client offers to show one.
pub fn structural_edits(
    profile: HarnessProfile,
    can_preview: bool,
    has_decision_token: bool,
) -> bool {
    profile == HarnessProfile::Web && can_preview && has_decision_token
}

/// Whether a turn is offered the owner's machines: it comes from a screen where
/// a person can answer, and it has the token that their answer needs. `sender` is
/// the client that sent the turn, not the chat it runs in: a wake that arrives in
/// the terminal's chat has nobody in front of it.
pub fn machines(sender: Option<&str>, has_decision_token: bool) -> bool {
    client(sender).machines && has_decision_token
}

/// Return the effective gates applied to `PromptControl` for this turn,
/// consulting [`COMMAND_MINIMIZATION_ENV`] for the operator kill-switch.
///
/// `Factory`, `Tui`, and `Cli` enable command-output minimization by
/// default unless `OCEAN_COMMAND_MINIMIZATION` is set to a falsy value
/// (`0`, `false`, `off`, `no`, or `disabled`). `Acp`, `Web`, and `Voice`
/// leave command-output minimization off.
pub fn effective_capabilities(profile: HarnessProfile) -> EffectiveHarnessCapabilities {
    let env_value = std::env::var(COMMAND_MINIMIZATION_ENV).ok();
    effective_capabilities_with_env(profile, env_value.as_deref())
}

/// Pure profile capability matrix given an explicit
/// [`COMMAND_MINIMIZATION_ENV`] value.
fn effective_capabilities_with_env(
    profile: HarnessProfile,
    command_minimization_env: Option<&str>,
) -> EffectiveHarnessCapabilities {
    let minimization_enabled = !command_minimization_disabled(command_minimization_env);
    match profile {
        HarnessProfile::Factory | HarnessProfile::Tui | HarnessProfile::Cli => {
            EffectiveHarnessCapabilities {
                hashline_edits: true,
                artifact_spill: true,
                code_intelligence: true,
                command_output_minimization: minimization_enabled,
            }
        }
        HarnessProfile::Acp => EffectiveHarnessCapabilities {
            hashline_edits: true,
            artifact_spill: true,
            code_intelligence: true,
            command_output_minimization: false,
        },
        HarnessProfile::Web => EffectiveHarnessCapabilities {
            hashline_edits: false,
            artifact_spill: true,
            code_intelligence: true,
            command_output_minimization: false,
        },
        HarnessProfile::Voice => EffectiveHarnessCapabilities {
            hashline_edits: false,
            artifact_spill: false,
            code_intelligence: false,
            command_output_minimization: false,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocean_core::clients::CLIENTS;
    use std::ffi::OsString;
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    struct CommandMinimizationEnvGuard {
        previous: Option<OsString>,
    }

    impl CommandMinimizationEnvGuard {
        fn set(value: Option<&str>) -> Self {
            let previous = std::env::var_os(COMMAND_MINIMIZATION_ENV);
            match value {
                Some(v) => std::env::set_var(COMMAND_MINIMIZATION_ENV, v),
                None => std::env::remove_var(COMMAND_MINIMIZATION_ENV),
            }
            Self { previous }
        }
    }

    impl Drop for CommandMinimizationEnvGuard {
        fn drop(&mut self) {
            match &self.previous {
                Some(prev) => std::env::set_var(COMMAND_MINIMIZATION_ENV, prev),
                None => std::env::remove_var(COMMAND_MINIMIZATION_ENV),
            }
        }
    }

    #[test]
    fn structural_edits_require_the_surface_permission_ui() {
        for name in ["surface-web", "surface-tauri", "surface-extension"] {
            let profile = client(Some(name)).harness;
            assert!(structural_edits(profile, true, true));
            assert!(!structural_edits(profile, false, true));
            assert!(!structural_edits(profile, true, false));
        }
        for name in [
            "tui",
            "agentsworld-chat",
            "factory",
            "cli",
            "headless",
            "acp-zed",
            "leo-voice",
            "room",
            "",
        ] {
            assert!(!structural_edits(client(Some(name)).harness, true, true));
        }
        assert!(!structural_edits(client(None).harness, true, true));
    }

    #[test]
    fn only_screens_where_a_person_can_answer_get_machines() {
        const SCREENS: [&str; 4] = ["tui", "surface-web", "surface-tauri", "surface-extension"];
        for name in SCREENS {
            assert!(machines(Some(name), true), "{name}");
            assert!(!machines(Some(name), false), "{name} without a token");
        }
        for name in [
            "factory",
            "factory-console",
            "cli",
            "acp-zed",
            "agentsworld-chat",
            "agentsworld-thread",
            "agentsworld-wake",
            "surface-mobile",
            "surface-canvas",
            "surface-slack",
            "ocean-imessage",
            "grokbot",
            "leo-voice",
            "call-voice",
            "room",
            "ocean-room/planning",
            "heartbeat",
            "heartbeat-cron",
            "ocean-subagent",
            "crew-demo",
            "headless",
            "ocean-daemon-restart",
            "somebody-else",
            "TUI",
            " tui",
            "",
        ] {
            assert!(!machines(Some(name), true), "{name}");
        }
        assert!(!machines(None, true));
        // A client that is added later gets them only on purpose.
        let with_machines = CLIENTS.iter().filter(|client| client.machines);
        let with_machines: Vec<_> = with_machines.map(|client| client.name).collect();
        assert_eq!(with_machines, SCREENS);
    }

    #[test]
    fn verified_in_repo_emitters_keep_their_effective_behavior() {
        // Source anchors: ocean-tui/shell, AgentsWorld factory workers,
        // ocean-cli, ocean-acp/daemon, daemon voice adapters + persistent_rooms,
        // and ocean-heartbeat.
        let cases = [
            ("tui", [true, true, true, true]),
            ("factory", [true, true, true, true]),
            ("factory-console", [true, true, true, true]),
            ("agentsworld-chat", [true, true, true, true]),
            ("cli", [true, true, true, true]),
            ("acp-zed", [true, true, true, false]),
            ("leo-voice", [false; 4]),
            ("call-voice", [false; 4]),
            ("room", [true, true, true, true]),
            ("heartbeat", [true, true, true, true]),
        ];
        for (client_type, [h, a, c, m]) in cases {
            assert_eq!(
                effective_capabilities_with_env(client(Some(client_type)).harness, None),
                EffectiveHarnessCapabilities {
                    hashline_edits: h,
                    artifact_spill: a,
                    code_intelligence: c,
                    command_output_minimization: m,
                },
                "client_type={client_type}"
            );
        }
    }

    #[test]
    fn effective_matrix_contains_only_shipped_profile_gates() {
        let caps = |p| effective_capabilities_with_env(p, None);
        let minimized = EffectiveHarnessCapabilities {
            hashline_edits: true,
            artifact_spill: true,
            code_intelligence: true,
            command_output_minimization: true,
        };
        for p in [
            HarnessProfile::Factory,
            HarnessProfile::Tui,
            HarnessProfile::Cli,
        ] {
            assert_eq!(caps(p), minimized);
        }
        assert_eq!(
            caps(HarnessProfile::Acp),
            EffectiveHarnessCapabilities {
                command_output_minimization: false,
                ..minimized
            }
        );
        assert_eq!(
            caps(HarnessProfile::Web),
            EffectiveHarnessCapabilities {
                hashline_edits: false,
                artifact_spill: true,
                code_intelligence: true,
                command_output_minimization: false,
            }
        );
        assert_eq!(
            caps(HarnessProfile::Voice),
            EffectiveHarnessCapabilities {
                hashline_edits: false,
                artifact_spill: false,
                code_intelligence: false,
                command_output_minimization: false,
            }
        );
    }

    #[test]
    fn factory_profile_and_command_minimization_kill_switch_env() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let min_on = |p| effective_capabilities(p).command_output_minimization;

        let _unset = CommandMinimizationEnvGuard::set(None);
        let factory = client(Some("factory")).harness;
        assert_eq!(factory, HarnessProfile::Factory);
        assert_eq!(
            effective_capabilities(factory),
            EffectiveHarnessCapabilities {
                hashline_edits: true,
                artifact_spill: true,
                code_intelligence: true,
                command_output_minimization: true,
            }
        );
        assert!(min_on(HarnessProfile::Cli) && min_on(HarnessProfile::Tui));
        for p in [
            HarnessProfile::Web,
            HarnessProfile::Voice,
            HarnessProfile::Acp,
        ] {
            assert!(!min_on(p));
        }

        for kill in ["0", "false", "FALSE", "off", " off ", "no", "disabled"] {
            let _g = CommandMinimizationEnvGuard::set(Some(kill));
            assert_eq!(
                effective_capabilities(factory),
                EffectiveHarnessCapabilities {
                    hashline_edits: true,
                    artifact_spill: true,
                    code_intelligence: true,
                    command_output_minimization: false,
                },
                "OCEAN_COMMAND_MINIMIZATION={kill:?}"
            );
            assert!(!min_on(HarnessProfile::Cli) && !min_on(HarnessProfile::Tui));
        }

        for active in ["1", "true", "on", ""] {
            let _g = CommandMinimizationEnvGuard::set(Some(active));
            assert!(min_on(factory), "OCEAN_COMMAND_MINIMIZATION={active:?}");
            for p in [
                HarnessProfile::Web,
                HarnessProfile::Voice,
                HarnessProfile::Acp,
            ] {
                assert!(!min_on(p), "OCEAN_COMMAND_MINIMIZATION={active:?}");
            }
        }
    }

    #[test]
    fn command_minimization_disabled_handles_none_falsy_truthy_case_and_whitespace() {
        assert!(!command_minimization_disabled(None));

        for falsy in [
            "0",
            "false",
            "FALSE",
            "False",
            "off",
            "OFF",
            "no",
            "No",
            "disabled",
            "DISABLED",
            "  0  ",
            "\tfalse\n",
            "  OFF\r\n",
            "  Disabled ",
        ] {
            assert!(
                command_minimization_disabled(Some(falsy)),
                "expected disabled for {falsy:?}"
            );
        }

        for enabled in [
            "",
            "   ",
            "1",
            "true",
            "TRUE",
            "on",
            "yes",
            "enabled",
            "disable",
            "falsehood",
            "00",
            "off please",
        ] {
            assert!(
                !command_minimization_disabled(Some(enabled)),
                "expected enabled for {enabled:?}"
            );
        }
    }
}
