# Tauri consent bridge freezes and sends room capability grants (#1757)

- worktree: factory/1757-let-the-tauri-consent-bridge-fre-443b6f
- date: 2026-12-19
- time: 05:05 UTC
- agent: ocean-glm (GLM on local, factory run ocean-1757-443b6f, attempt 1)
- type: feature
- area: apps/ocean-surface/crates/ocean-tauri
- validation: `cargo test --locked room_consent` from `apps/ocean-surface/crates/ocean-tauri` (45 passed, after the new tests first failed against the hard-coded `room_capability_grants: []`); `cargo fmt -- --check`; `cargo clippy --locked --lib --tests -- -D warnings`.

`room_consent.rs` now parses the daemon preview's `grantable_capabilities` (validated like `requested_capabilities`: ≤128 entries of ≤128 chars, no dialog-unsafe characters; anything else is `invalid_preview`), stores it on `Frozen` alongside the existing `device_action_grants`, and exposes it additively on `ConsentPreview` (`grantable_capabilities`, serde default empty). `begin_confirm` takes a third argument carrying the page's chosen grants: canonicalized (sorted, deduped), refused with `invalid_request` before any dialog unless every entry is in the frozen grantable set or `device_action_grants`, adopted under the native lock before the dialog opens, and — after one dispatch (lost acknowledgement) — a differing set removes the entry and returns `consent_invalidated`, exactly like the activation path. `Frozen::intent` sends the frozen set for authorize and reauthorize, the dialog gains a `Grants:` line via `capability_line`, and `room_consent_authorize` takes an optional `room_capability_grants` argument (absent keeps the frozen default-empty set). Design docs §5.1 step 4 and §10 no longer claim grants are always empty. Existing tests updated only where grants are chosen; the default-empty assertions stay.

New regression tests: `a_chosen_grant_is_adopted_sent_and_named_in_the_dialog` (chosen canonicalized grants in body and dialog text), `a_grant_outside_the_frozen_grantable_set_is_refused_before_any_dialog` (incl. a `device_action_grants` entry accepted), `a_dispatched_decision_never_replays_under_a_changed_grant_set`, `reauthorize_carries_the_chosen_grants_too`.
