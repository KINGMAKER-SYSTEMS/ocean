//! W0 / M2c — effective per-turn harness-profile seam.
//!
//! A turn's `client_type` selects only the behaviors this seam actually
//! controls today:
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
//!
//! Unknown/missing clients retain the existing CLI fallback. AgentsWorld
//! worker turns (`factory`) map explicitly to [`HarnessProfile::Factory`].
//! Every Ocean Surface host is mapped explicitly: the browser/PWA
//! (`surface-web`), the Chrome extension (`surface-extension`) and the Tauri
//! desktop shell (`surface-tauri`) all run the one shared Leptos/WASM Surface
//! UI, so they share the Web profile, and Surface voice turns (`leo-voice`)
//! use Voice. Before this mapping the Tauri desktop fell through to the CLI
//! profile (ocean-surface PR #233 found the drift when it pinned Surface
//! against the published session-wire contract).

/// Operator kill-switch env var for Minimizer M2c command-output minimization.
///
/// Setting `OCEAN_COMMAND_MINIMIZATION` to `0`, `false`, `off`, `no`, or
/// `disabled` (case-insensitive, surrounding whitespace ignored) disables
/// `command_output_minimization` for all profiles. Unset or any other value
/// retains each profile's default.
pub const COMMAND_MINIMIZATION_ENV: &str = "OCEAN_COMMAND_MINIMIZATION";

/// Which effective harness bundle a turn uses, resolved from `client_type`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum HarnessProfile {
    /// Ocean TUI.
    Tui,
    /// AgentsWorld factory worker turns (`client_type = "factory"`).
    Factory,
    /// The Ocean Surface hosts: browser/PWA, Chrome extension, Tauri desktop.
    Web,
    /// Voice-only turns.
    Voice,
    /// CLI plus the compatibility fallback for missing/unknown callers.
    Cli,
    /// Agent Client Protocol bridge (`ocean-acp`, currently Zed).
    Acp,
}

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

impl HarnessProfile {
    /// Resolve the current profile without changing compatibility behavior.
    ///
    /// Known mappings:
    /// - `tui` → [`Tui`](Self::Tui)
    /// - `factory` → [`Factory`](Self::Factory)
    /// - `surface-web`, `surface-extension`, `surface-tauri` → [`Web`](Self::Web)
    /// - `leo-voice`, `call-voice` → [`Voice`](Self::Voice)
    /// - `cli` → [`Cli`](Self::Cli)
    /// - `acp-zed` → [`Acp`](Self::Acp)
    ///
    /// Every other value, including empty/missing values, internal `room` and
    /// `heartbeat` turns, and currently unmapped external surfaces, retains the
    /// existing [`Cli`](Self::Cli) fallback.
    pub fn from_client_type(client_type: Option<&str>) -> Self {
        match client_type {
            Some("tui") => Self::Tui,
            Some("factory") => Self::Factory,
            Some("surface-web") | Some("surface-extension") | Some("surface-tauri") => Self::Web,
            Some("leo-voice") | Some("call-voice") => Self::Voice,
            Some("cli") => Self::Cli,
            Some("acp-zed") => Self::Acp,
            _ => Self::Cli,
        }
    }

    /// The shared Surface UI renders the exact permission preview and requires
    /// a click. Other clients have automatic approvals or omit preview details.
    pub fn structural_edits(self, can_preview: bool, has_decision_token: bool) -> bool {
        self == Self::Web && can_preview && has_decision_token
    }

    /// Return the effective gates applied to `PromptControl` for this turn,
    /// consulting [`COMMAND_MINIMIZATION_ENV`] for the operator kill-switch.
    ///
    /// `Factory`, `Tui`, and `Cli` enable command-output minimization by
    /// default unless `OCEAN_COMMAND_MINIMIZATION` is set to a falsy value
    /// (`0`, `false`, `off`, `no`, or `disabled`). `Acp`, `Web`, and `Voice`
    /// leave command-output minimization off.
    pub fn effective_capabilities(self) -> EffectiveHarnessCapabilities {
        let env_value = std::env::var(COMMAND_MINIMIZATION_ENV).ok();
        self.effective_capabilities_with_env(env_value.as_deref())
    }

    /// Pure profile capability matrix given an explicit
    /// [`COMMAND_MINIMIZATION_ENV`] value.
    pub(crate) fn effective_capabilities_with_env(
        self,
        command_minimization_env: Option<&str>,
    ) -> EffectiveHarnessCapabilities {
        let minimization_enabled = !command_minimization_disabled(command_minimization_env);
        match self {
            Self::Factory | Self::Tui | Self::Cli => EffectiveHarnessCapabilities {
                hashline_edits: true,
                artifact_spill: true,
                code_intelligence: true,
                command_output_minimization: minimization_enabled,
            },
            Self::Acp => EffectiveHarnessCapabilities {
                hashline_edits: true,
                artifact_spill: true,
                code_intelligence: true,
                command_output_minimization: false,
            },
            Self::Web => EffectiveHarnessCapabilities {
                hashline_edits: false,
                artifact_spill: true,
                code_intelligence: true,
                command_output_minimization: false,
            },
            Self::Voice => EffectiveHarnessCapabilities {
                hashline_edits: false,
                artifact_spill: false,
                code_intelligence: false,
                command_output_minimization: false,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
        for client in ["surface-web", "surface-tauri", "surface-extension"] {
            let profile = HarnessProfile::from_client_type(Some(client));
            assert!(profile.structural_edits(true, true));
            assert!(!profile.structural_edits(false, true));
            assert!(!profile.structural_edits(true, false));
        }
        for client in [
            "tui",
            "factory",
            "cli",
            "headless",
            "acp-zed",
            "leo-voice",
            "room",
            "",
        ] {
            assert!(!HarnessProfile::from_client_type(Some(client)).structural_edits(true, true));
        }
        assert!(!HarnessProfile::from_client_type(None).structural_edits(true, true));
    }

    #[test]
    fn known_client_types_map_table_driven() {
        let cases = [
            ("tui", HarnessProfile::Tui),
            ("factory", HarnessProfile::Factory),
            ("surface-web", HarnessProfile::Web),
            ("surface-extension", HarnessProfile::Web),
            ("surface-tauri", HarnessProfile::Web),
            ("leo-voice", HarnessProfile::Voice),
            ("call-voice", HarnessProfile::Voice),
            ("cli", HarnessProfile::Cli),
            ("acp-zed", HarnessProfile::Acp),
        ];
        for (client_type, expected) in cases {
            assert_eq!(
                HarnessProfile::from_client_type(Some(client_type)),
                expected,
                "client_type={client_type}"
            );
        }
    }

    #[test]
    fn verified_in_repo_emitters_keep_their_effective_behavior() {
        // Source anchors: ocean-tui/shell, AgentsWorld factory workers,
        // ocean-cli, ocean-acp/daemon, daemon voice adapters + persistent_rooms,
        // and ocean-heartbeat.
        let cases = [
            ("tui", HarnessProfile::Tui, [true, true, true, true]),
            ("factory", HarnessProfile::Factory, [true, true, true, true]),
            ("cli", HarnessProfile::Cli, [true, true, true, true]),
            ("acp-zed", HarnessProfile::Acp, [true, true, true, false]),
            ("leo-voice", HarnessProfile::Voice, [false; 4]),
            ("call-voice", HarnessProfile::Voice, [false; 4]),
            ("room", HarnessProfile::Cli, [true, true, true, true]),
            ("heartbeat", HarnessProfile::Cli, [true, true, true, true]),
        ];
        for (client_type, profile, [h, a, c, m]) in cases {
            let resolved = HarnessProfile::from_client_type(Some(client_type));
            assert_eq!(resolved, profile, "client_type={client_type}");
            assert_eq!(
                resolved.effective_capabilities_with_env(None),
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
    fn surface_tauri_desktop_gets_the_web_profile_not_the_cli_fallback() {
        // The Tauri desktop hosts the same Leptos/WASM Surface as the browser
        // PWA, and `ocean-agent` already gives it the web surface prompt. Its
        // effective gates must equal the web Surface's, not the CLI fallback's
        // (which would turn hashline-tagged reads and `hashline_edit` on).
        let tauri = HarnessProfile::from_client_type(Some("surface-tauri"));
        assert_eq!(tauri, HarnessProfile::Web);
        assert_eq!(
            tauri.effective_capabilities_with_env(None),
            HarnessProfile::from_client_type(Some("surface-web"))
                .effective_capabilities_with_env(None)
        );
        assert_ne!(
            tauri.effective_capabilities_with_env(None),
            HarnessProfile::from_client_type(None).effective_capabilities_with_env(None)
        );
    }

    #[test]
    fn unknown_empty_and_missing_clients_retain_cli_fallback() {
        // `surface-gpui` is the abandoned GPUI desktop (ocean-surface froze
        // `crates/ocean-gui` on 2026-07-21); it is not a live host and keeps
        // the fallback rather than being restored as a client identifier.
        for client_type in [
            "surface-gpui",
            "surface-slack",
            "surface-canvas",
            "surface-mobile",
            "heartbeat-cron",
            "headless",
            "unknown",
            "",
        ] {
            assert_eq!(
                HarnessProfile::from_client_type(Some(client_type)),
                HarnessProfile::Cli,
                "client_type={client_type}"
            );
        }
        assert_eq!(HarnessProfile::from_client_type(None), HarnessProfile::Cli);
        assert_eq!(
            HarnessProfile::from_client_type(Some("headless"))
                .effective_capabilities_with_env(None),
            HarnessProfile::from_client_type(None).effective_capabilities_with_env(None)
        );
    }

    #[test]
    fn effective_matrix_contains_only_shipped_profile_gates() {
        let caps = |p: HarnessProfile| p.effective_capabilities_with_env(None);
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
        let min_on = |p: HarnessProfile| p.effective_capabilities().command_output_minimization;

        let _unset = CommandMinimizationEnvGuard::set(None);
        let factory = HarnessProfile::from_client_type(Some("factory"));
        assert_eq!(factory, HarnessProfile::Factory);
        assert_eq!(
            factory.effective_capabilities(),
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
                factory.effective_capabilities(),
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
