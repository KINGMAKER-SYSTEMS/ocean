# Experimental codex-plan realtime voice

`POST /v1/voice/realtime/session` can answer a Surface realtime voice session
through a ChatGPT Codex login (the `codex-plan` provider) instead of an OpenAI
API key. The feature is experimental: it depends on the `thread/realtime/*`
methods of `codex app-server`, which upstream marks experimental, and the daemon
requires `codex` >= 0.169 (checked with `codex --version` before spawning
`codex app-server`). An older or missing binary is treated as unavailable and
the daemon moves to the next provider.

## Transport constraint

Only WebRTC works. Codex 0.169 refuses the websocket transport for ChatGPT auth
with `realtime conversation requires API key auth`, so the daemon relays the
browser's SDP offer through the app-server and returns the answer SDP. The
daemon classifies that refusal, and usage-limit errors, as an auth-or-limit
failure and falls back to the next provider.

## Configuration

Both keys are read from the daemon environment.

- `OCEAN_VOICE_REALTIME_PROVIDERS`: JSON array giving the provider order, for
  example `["codex-plan","openai-api"]` (the default). Recognised entries are
  `codex-plan` and `openai-api`; unknown entries and duplicates are dropped, and
  an empty or unparseable value restores the default.
- `OCEAN_VOICE_REALTIME_CODEX_ACCOUNT`: the Codex login that serves voice, as an
  `openai-codex#N` label (for example `openai-codex#2`). Unset, `main`,
  `openai-codex` and `openai-codex#main` select the primary login. A labeled
  account must have its own Codex CLI home; an unknown label or one without a
  CLI home is refused rather than falling back to the primary account.

Sign in a labeled account as described in
[`platform/ocean-os/docs/OPERATIONS.md`](../platform/ocean-os/docs/OPERATIONS.md).

## Provider field

The JSON response names the provider that is live, and Surface reads it from
the `provider` field:

- `codex-plan`: `{"provider": "codex-plan", "answer_sdp": "..."}`. Surface
  completes the WebRTC connection with the answer SDP.
- `openai-api`: the minted client secret plus `"provider": "openai-api"`.

A non-auth `codex-plan` failure returns 502 with `"provider": "codex-plan"` and
a sanitized `error`; it does not fall back. If no provider can serve the
session, the response is 502 with a generic `error`.

## Manual acceptance

1. Install `codex` >= 0.169 and sign the chosen account in with a ChatGPT Pro
   login.
2. Start the daemon with no OpenAI API key configured, and with
   `OCEAN_VOICE_REALTIME_PROVIDERS` unset or `["codex-plan"]`. Set
   `OCEAN_VOICE_REALTIME_CODEX_ACCOUNT` if the voice login is a labeled account.
3. Open a Surface realtime voice session.
4. Pass: the session connects and the session response carries
   `"provider": "codex-plan"`. A response of `openai-api`, or a 502, is a fail.

## Keep the voice account out of factory work

Voice uses a Codex usage limit that factory workers must not spend. Where the
voice login is a dedicated label such as `openai-codex#2`, exclude that label
from AgentsWorld's worker routing, so that no AgentsWorld worker is assigned to
it. Do this in the AgentsWorld routing configuration, which is outside this
repository, and make sure the label in the exclusion matches
`OCEAN_VOICE_REALTIME_CODEX_ACCOUNT` exactly. Check it by confirming that no
worker run lists the voice label as its account after the change. If workers
share the primary login, give voice its own labeled login first; excluding
`main` would stop all factory work on that machine.

## Verification

`cargo test --locked -p ocean-daemon --bin ocean-daemon voice_realtime` covers
provider order, account resolution and error classification. The Surface
acceptance check above is manual.
