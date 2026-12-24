# Room device actions

**Default off.** The daemon implements grant admission, fixed argv validation,
dedicated-key SSH and local auditing. The [inert example](devices.toml.example)
is schema test data. Keep it out of live daemon configuration. Its unconfigured
SSH name and nonexistent key and gate paths require no host inventory,
usernames or credentials. Device-side interfaces and deployment are pending.

## Daemon registry

The daemon reads `devices.toml` beside `member.toml` and `rooms.db` in its runtime
config directory. Check the running daemon's environment for `OCEAN_CONFIG_DIR`,
then `$XDG_CONFIG_HOME/ocean-rs`, then `$HOME/.config/ocean-rs` (Windows can
fall back to `USERPROFILE`). A missing, unreadable or invalid file leaves no
device grants available. The daemon accepts the registry as a unit.

The [registry parser](../crates/ocean-daemon/src/device_actions/registry.rs)
rejects unknown fields and duplicate action or argument names.

- `[devices.<id>]` requires `ssh_alias`, `identity_file` and at least one
  `[[devices.<id>.actions]]` entry. IDs, aliases, action names and argument
  names use 1–64 lowercase ASCII letters, digits, underscores or hyphens.
  `identity_file` begins with `/` and contains neither `..` nor control characters.
  Parsing checks the path syntax only.
- Each action requires `name` and `argv`. Use a fixed first word and exactly one
  `"--requester", "{requester}"` pair. The daemon fills it with the binding's
  agent member ID. Each other slot occupies one whole word, such as `"{phone}"`,
  and must be declared and used exactly once. The agent supplies values only.
- `reason_required` and `writes` default to false. Set both for mutations. Every
  write requires positive `daily_cap` (up to 10,000) and `cooldown_minutes` (up
  to 527,040). Read actions can also set limits.
- Each `[[devices.<id>.actions.arg]]` needs a `name` and exactly one rule:
  `pattern`, `one_of`, or inclusive integer `min` and `max`. Regexes match
  the whole value and allow up to 512 bytes with no leading `^`, trailing
  `$` or surrounding whitespace. Enums take 1–64 unique nonempty strings,
  each up to 128 bytes using ASCII alphanumerics or `- _ . / + @ =`.
  Optional `max_chars` is 1–4,096 and defaults to 4,096. Supply every declared
  argument as a string, including integers. Invocation rejects undeclared
  arguments and empty, overlong, control-containing or leading-`-` values.
- Limits are 256 KiB per file, 64 devices, 128 actions per device, 64 argv
  words and 32 arguments per action, and 1,024 characters per fixed word.

## Example contracts and pending interfaces

All eight actions use `example_device`, a fixed gate command and the injected
requester. The write examples require a reason, cap usage at two per UTC day,
and set a 60-minute cooldown.

| Action | Fixed subcommand and typed arguments | Pending device-side work |
| --- | --- | --- |
| `comfyui_restart` | `restart` | Supervised restart and safety/health checks |
| `render_submit` | `submit --prompt {prompt}`, 1–500 characters | Bounded queue, workload allowlist and output handling |
| `render_status` | `render-status --job {job}`, eight lowercase hex digits | Read-only job lookup |
| `status` | `status` | Read-only health check |
| `kill_switch` | `kill-switch --state {state}`, `on` or `off` | Interlock semantics and emergency-stop availability |
| `phone_pause` | `phone-pause --phone {phone}`, integer string 1–4 | Rail/device mapping and transition validation |
| `phone_resume` | `phone-resume --phone {phone}`, integer string 1–4 | Rail/device mapping and transition validation |
| `request_post` | `request-post --request {request} --force {force}`, eight lowercase hex digits and string `false` or `true` | Reviewed request lookup, posting authorization and force policy |

Supply a nonblank `reason` without control characters when required. This is a
top-level `device_action` field, capped at 500 characters by the tool and kept
out of remote argv. The example's `force` is a required enum in `args`. Grants,
permissions, reasons, caps and cooldowns apply to either value. Require explicit
operator authorization before `force = "true"`. Live posting requires its own
authorization.

## Deployment prerequisites

1. Obtain operator deployment approval after reviewing the runtime and each
   device interface. The examples supply no gate or production readiness evidence.
2. Verify Tailscale reachability, ACLs and DNS from the daemon host. The registry
   alias must resolve directly. OpenSSH runs with `-F none`, so account selection
   and connectivity must work without SSH-config `User`, `HostName`, port or proxy
   overrides. The schema has no target username field.
3. Provision a dedicated per-device identity with restrictive ownership and mode
   on the daemon host. On the device, restrict its public key in `authorized_keys`
   to a reviewed forced command (for example, OpenSSH `restrict` and `command=`
   where supported). Disable PTY, forwarding (agent, port and X11) and user rc.
   The gate must parse and allowlist the fixed command and arguments, enforce
   device-side authorization, and reject unexpected input without evaluating
   `SSH_ORIGINAL_COMMAND` as shell code.
4. Verify the host key through a trusted channel and provision `known_hosts`
   for the daemon's OS account. SSH uses public-key-only batch
   authentication with the dedicated identity, agent and multiplexing disabled,
   and normal host-key checks. Unknown and changed host keys must fail.
5. List exact `device:<device>:<action>` entries in the package's `agent.toml`
   `capabilities`, for example `device:example_device:status`. The list limits
   direct turns too, and a device grant gives them no tool: also list what they
   need, for example `builtin:read`. `ocean agents lint` reports a list that
   leaves a direct turn without tools. The preview lists
   eligible `device_action_grants`. The Room operator explicitly approves each
   grant on the binding. Binding details list held grants. Both views omit SSH
   aliases, identity paths and argv. [Room authority](../crates/ocean-daemon/src/room_agent_authority.rs)
6. Reapprove changed package contents against the new definition digest. Review
   and reapprove changed device contracts before using them, even if the grant
   ID is unchanged. The ordinary runtime permission mode still applies. In
   Automatic mode, a tool that offers any write requires approval even for a
   read call. The daemon rechecks binding authority before dispatch.

## Invocation, limits and audit

Use the offered `device_action` tool with `device`, `action`, declared string
`args` and `reason` when required. A read call has the shape
`{"device":"example_device","action":"status","args":{}}`. Use an approved real
binding for operations and keep all calls on the Room tool path. The transport
quotes each fixed argv word for OpenSSH. The forced command independently
validates what arrives. [SSH transport](../crates/ocean-daemon/src/device_actions/ssh.rs)

Quotas are per requester and exact grant across Rooms on this daemon. The
daemon reserves a UTC-day slot durably before SSH. Cooldown blocks overlap and
runs from the last settled dispatch. A failure or interruption can spend a slot.
Unreadable quota state or failure to persist the reservation blocks dispatch.
An unfinished reservation can block further calls even after the day rolls over.
Keep the `device-quota-*.json` snapshots alongside the ledger.

The append-only local `device-actions.jsonl` lives under absolute
`$XDG_STATE_HOME/ocean`, else absolute `$HOME/.local/state/ocean`, else the
absolute default config directory. Reservation and outcome rows share an
attempt ID. Rows include timestamp, requester, Room, target/grant, a bounded
argument-name summary, result, status and duration. Validated reasons appear
only on settled dispatch outcomes. The Room gets a best-effort summary without
argument values, argv, reasons or device output. The tool returns bounded output
to the caller. Keep secrets out of reasons.
Settlement write failures are logged and can retain the dispatch fence.
[Device action runtime](../crates/ocean-daemon/src/device_actions.rs)

SSH has a 30-second deadline and a 64 KiB limit per output stream. Cancellation,
timeout or a dropped call terminates the local SSH process. Remote work may
already have started or finished. The daemon does not retry. Verify remote
state through an approved read path and involve the operator before any new
write when the outcome is unknown.

### Device actions instruction snippet

Add this guidance to an approved package's instructions. Tool authority comes
from the Room binding.

```text
## Device actions
Use device_action with the exact granted device and action. Supply the listed
arguments as strings and a concrete reason for every write. Leave requester
to the daemon. Never fall back to shell or SSH. Pass force as "true" only with
explicit operator authorization for that request. Use "false" otherwise when
force is required. Respect caps and cooldowns.
Report refusal or failure once. After a timeout or cancellation, treat the
remote outcome as unknown. Check it with an approved read-only action and
involve the operator before a new write. Never automatically retry.
```

## Offline validation

From `platform/ocean-os`, run
`cargo test --locked -p ocean-daemon --bin ocean-daemon checked_in_device_example_loads_through_production_registry`.
It loads the checked-in TOML through the production registry loader and checks
all eight grants, argv, write limits and argument validation without invoking SSH.
