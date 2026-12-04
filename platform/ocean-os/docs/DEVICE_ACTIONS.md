# Room device actions (operator reference)

**Default off; not a production-readiness claim.** The daemon implements registry
validation, Room grant admission, dedicated-key SSH and local auditing. This
guide and [inert example](devices.toml.example) do not provision devices, install
gates, approve packages, or authorize live calls. Device-side interfaces below
are illustrative contracts pending implementation and deployment review.

## Authority and configuration

The daemon reads `devices.toml` from its runtime config directory, beside
`member.toml` and `rooms.db`, not from a Room package or client checkout. The
normal directory resolution is `OCEAN_CONFIG_DIR`, then
`$XDG_CONFIG_HOME/ocean-rs`, then `$HOME/.config/ocean-rs` (USERPROFILE is the
home fallback). Confirm the directory used by the running daemon before setup.
Missing registry means no device grants. An unreadable or invalid registry
fails closed as an empty registry at the Room authority boundary; no partial
file is accepted. There is no implicit device discovery or default grant.

The example uses a deliberately nonexistent absolute identity path and gate
path and an unconfigured DNS token. It contains no host inventory, username,
key material or credentials. **Do not copy it into a live daemon config.** The
parser test reads it in a temporary directory and constructs argv only; it
never invokes SSH.

### Schema actually parsed

Source authority: [`registry.rs`](../crates/ocean-daemon/src/device_actions/registry.rs).
Unknown fields at every level reject the whole file.

- `[devices.<id>]`: required `ssh_alias` and `identity_file`; one or more
  `[[devices.<id>.actions]]`. Device, action, argument and SSH alias names are
  1–64 lowercase ASCII letters, digits, `_` or `-`. No dots, `user@host`, colons,
  wildcards or whitespace. `identity_file` must be absolute, with no `..` or
  control characters; parsing does not verify key existence or restrictions.
- Each action requires `name` and `argv`. The first word is fixed. Exactly one
  `"--requester", "{requester}"` pair is mandatory. The daemon supplies the
  binding's agent member ID; the model cannot declare or override `requester`.
  Other slots are whole words like `"{phone}"`, each declared and used once.
  No arbitrary shell command, interpolation or model-supplied command word.
- `reason_required` and `writes` default to false. Use both for mutating
  contracts. Every `writes = true` action must declare positive `daily_cap`
  (at most 10,000) and `cooldown_minutes` (at most 527,040). Read actions may
  also declare limits. Omitting `writes` does not make a remote mutation safe.
- `[[devices.<id>.actions.arg]]` requires `name` and exactly one rule:
  `pattern`, `one_of`, or both integer `min` and `max` (inclusive).
  `max_chars` is optional, 1–4,096, default 4,096. Patterns are whole-match,
  nonempty, at most 512 bytes, and must not have leading `^` or trailing `$`.
  Enums have 1–64 unique nonempty tokens, at most 128 bytes each, containing
  ASCII alphanumerics or `- _ . / + @ =`. All arguments are required strings
  at invocation, including integers; undeclared args, empty/control-containing,
  overlong or leading-`-` values are refused.
- Limits: 256 KiB file, 64 devices, 128 actions/device, 64 argv words/action,
  32 args/action, 1,024 characters/fixed word. Duplicate action/arg names fail.

## Example contracts, not shipped device APIs

All eight actions are on `example_device` in the complete TOML fixture. All
invoke a fixed nonexistent `device-gate` with a fixed subcommand and injected
requester. Writing examples require a reason, cap 2/day and 60-minute cooldown.

- `comfyui_restart`: `restart`; no model arguments. Pending supervised restart
  interface and device-side safety/health checks.
- `render_submit`: `submit --prompt {prompt}`; 1–500 characters. Pending bounded
  render queue, workload allowlist and output handling.
- `render_status`: `render-status --job {job}`; eight lowercase hex characters.
  Pending read-only job lookup.
- `status`: `status`; no model arguments. Pending read-only health interface.
- `kill_switch`: `kill-switch --state {state}`; `on` or `off`. Pending device-side
  interlock semantics; not an emergency-stop availability guarantee.
- `phone_pause` / `phone_resume`: `phone-pause` / `phone-resume --phone {phone}`;
  integer string 1–4. Pending rail/device mapping and state transition checks.
- `request_post`: `request-post --request {request} --force {force}`; eight
  lowercase hex characters and explicit string `false` or `true`. Pending
  reviewed request lookup, posting authorization and device-side force policy.
  This is not a generic publishing grant and does not authorize live posting.

`reason` is a top-level `device_action` field, not automatically forwarded to
the gate. For required reasons, supply a nonblank explanation without controls;
the Room tool limits it to 500 characters (the pure registry validator permits
1,000). The fixture's `force` is an ordinary required enum argument, **not** a
built-in daemon override. It cannot bypass Room grants, permission checks,
reasons, caps or cooldowns; do not infer production force semantics from it.

## Deployment prerequisites (not performed by this guide)

1. Complete the runtime audit and obtain operator deployment approval. Review
   each actual device interface and gate independently; none is supplied here.
2. Establish Tailscale connectivity/ACLs and DNS resolution from the daemon's
   execution environment. `ssh_alias` must resolve directly. Transport uses
   `ssh -F none`: user SSH config aliases, HostName/User/Port overrides and
   ProxyCommand are not read. Account selection must work without those
   overrides; no target username is encoded in this registry schema.
3. Provision a dedicated identity per device, stored only on the daemon host
   with restrictive filesystem ownership/mode. Do not reuse a personal key.
   On the device, pin its public key in `authorized_keys` to a reviewed forced
   command gate and disable PTY, agent/X11 forwarding, port forwarding and user
   rc (e.g. OpenSSH `restrict` plus `command=...` where supported). The gate
   must strictly parse/allowlist the received command and arguments, reject
   everything else, enforce device-side authorization and never eval arbitrary
   `SSH_ORIGINAL_COMMAND`. A restricted key without a correct gate is unsafe.
4. Verify the host key through a trusted channel and provision normal known-host
   verification for the daemon environment. Transport does not disable host
   verification or accept new keys automatically. It disables agent identity,
   multiplexing and forwarding, and uses public-key-only batch authentication;
   a missing/untrusted host key or unusable dedicated identity must fail.
5. Review the real registry with the operator. Declare exact
   `device:<device>:<action>` capabilities in the agent package's
   `capabilities` list in `agent.toml`; for the fixture, one declaration would be
   `device:example_device:status`. Declarations are eligibility, not authority.
   The operator must explicitly grant the exact registry-backed capability on
   the Room binding. Preview `device_action_grants` lists eligible declarations;
   binding details list held grants, without SSH/identity/argv metadata.
6. Re-review/reapprove package updates and changed device contracts with the
   operator; never treat a retained name as consent to broader behavior.
   Ordinary runtime permission-mode checks still apply. A tool offering any
   write action requires permission (including its read calls); in Automatic
   mode it waits for approval. Per-call binding/revocation/cancellation checks
   do not turn operator instructions into authority.

## Invocation, limits, audit and interruption

Use only the offered `device_action` tool and its granted catalog. For example,
with an explicitly approved real binding the *shape* of a read call is:

```json
{"device":"example_device","action":"status","args":{}}
```

Do not run this against the inert fixture. No shell/SSH fallback is authorized.
The daemon builds fixed argv and quotes remote words for OpenSSH; the remote
forced-command gate remains a required independent boundary.

Limits are per requester and exact grant across rooms of this daemon, not a
fleet-wide global cap. Daily usage is UTC-day usage; cooldown uses the last
counted attempt. A durable reservation precedes SSH so concurrent or failed
attempts cannot silently regain headroom. Failed/interrupted sends may consume
usage. Unreadable/unwritable ledger state fails closed; bounded scans also
refuse when usage cannot be proven. Do not clear the ledger to evade a limit.

The local append-only ledger is `device-actions.jsonl` under absolute
`$XDG_STATE_HOME/ocean`, else absolute `$HOME/.local/state/ocean`, else the
absolute default config directory. It records timestamp, attempt ID, requester,
room, target/grant, bounded args, reason, result/status and duration. Reservation
and outcome rows share an attempt ID. A fixed audit line is also written to Room
history; device stdout/stderr is returned bounded to the caller, not persisted
there. Avoid secrets in args and reasons; local logs are not a remote attestation
or tamper-proof audit service. Audit persistence failures are logged, not proof
that every failed attempt was durably recorded.

SSH is bounded to 30 seconds and 64 KiB per output stream. Turn cancellation or
timeout terminates the local SSH process; it does **not** prove the remote work
stopped or rolled back. Failure, dropped future, timeout or cancellation can
leave an unknown remote outcome. The daemon reports once and does not retry.
Inspect state through an approved read path and involve the operator before a
new write; never automatically replay an uncertain action.

### Device actions instruction snippet

Add to an approved package's instructions as guidance, not as a grant:

```text
## Device actions
Use only the device_action tool and the exact granted catalog. Supply all
listed args as strings and a concrete reason for every write. Never invent a
device, action, requester or shell command. Never use shell/SSH as a fallback.
Do not set force=true without explicit operator authorization for that request.
Respect caps and cooldowns. Report refusal or failure once; do not retry an
uncertain write. Cancellation does not prove remote rollback. Ask the operator
and use an approved read-only status action to resolve an unknown outcome.
```

## Offline validation

From `platform/ocean-os`:

```sh
cargo fmt --all -- --check
cargo test --locked -p ocean-daemon checked_in_device_example_loads_through_production_registry
cargo check --locked -p ocean-daemon
cargo xtask docs-check
```

The regression loads the checked-in file via `DeviceRegistry::load`, checks all
eight grants, constructs representative argv and checks write limits/reasons
and required force validation. It validates schema consistency, not deployability.
Runtime anchors: [`device_actions.rs`](../crates/ocean-daemon/src/device_actions.rs),
[`ssh.rs`](../crates/ocean-daemon/src/device_actions/ssh.rs),
[`room_agent_authority.rs`](../crates/ocean-daemon/src/room_agent_authority.rs).
