# Ocean OS operations

Status: concise current runbook. For exhaustive configuration, endpoint, and
troubleshooting detail, use
[`OCEAN_RUNTIME_OPERATOR_GUIDE.md`](OCEAN_RUNTIME_OPERATOR_GUIDE.md).

## Prerequisites

- Rust 1.88 or newer (`rust-version` is enforced by CI).
- Provider credentials for the selected model, unless using a test fixture.
- macOS system dependencies from the existing Cargo configuration for the
  default operated path; hosted Ubuntu feature lanes install GLib headers.

Never print, commit, or copy auth files into a worktree. Credential resolution
is owned by `ocean-providers`; inspect its current source and the extended
operator guide rather than maintaining another key-name table here.

## Build

```bash
cargo build --workspace --release
```

Narrow binaries:

```bash
cargo build -p ocean-daemon --release
cargo build -p ocean-tui --release
cargo build -p ocean-cli --release
```

The binaries are:

- `target/release/ocean-daemon`
- `target/release/ocean-tui`
- `target/release/ocean-rs`

## Run locally

The daemon refuses to start inside a Git repository by design. Build in the
checkout, then launch the absolute binary from a neutral directory:

```bash
repo="$(pwd)"
(
  cd "$HOME"
  OCEAN_MODEL=<model-alias> "$repo/target/release/ocean-daemon"
)
```

Default endpoint: `http://127.0.0.1:4780`.

```bash
curl -fsS http://127.0.0.1:4780/health
curl -fsS http://127.0.0.1:4780/ready
curl -fsS http://127.0.0.1:4780/metrics | head
```

In another terminal:

```bash
./target/release/ocean-tui health
./target/release/ocean-tui prompt "Reply with: pong"
./target/release/ocean-tui
```

An installed `ocean-tui` is called `ocean`. With a command, such as `health`, it runs
that command; without one the terminal opens. `ocean-rs` has the same commands and
no terminal.

The TUI startup chooser creates a new session or enters the resume, editor, or
project-graph flow. An explicit TUI session argument bypasses discovery; session
persistence still belongs to the daemon.

## When something is wrong

`ocean doctor` prints one line for each check, with `ok`, `warn` or `fail` and how to
fix it. It only reads, and works without a daemon. `--json` prints the same as JSON.
The exit code is 0, 1 for a warning or 2 for a failure.

| Check | What it looks at |
|---|---|
| `daemon` | Whether it answers, and the codes in `problems` of `/health` |
| `version` | How far this `ocean` and the running daemon are behind `main`. It asks GitHub, and is a warning without internet |
| `updater` | The last result of `ops/update-ocean-daemon.sh` |
| `disk` | A warning below 5 GB of free space, a failure below 1 GB |
| `space` | What takes up the space, one line for each kind of data with its size, its folder and what deletes it; see [Disk space](#disk-space) |
| `copies` | When the last [copy](#copies) was checked, what it could not read, and an unfinished restore |
| `logins` | The names of the providers that this terminal has a login for |
| `settings` | What in `ocean.toml` is [not in effect](OCEAN_RUNTIME_OPERATOR_GUIDE.md#mistakes-in-oceantoml), one line for each, without its content |
| `databases` | Their versions, and whether they can be read |
| `jobs` | launchd or systemd jobs with `ocean` in their name whose program is gone or that ended with an error |

`ocean doctor walls` is about something else: what
[walls around commands](#walls-around-commands) would have blocked.

Run it with the same environment as the daemon. A login that only the daemon has,
for example from its `mesh.env`, is not in the list.

## Model and provider selection

Select a model through the supported configuration or `OCEAN_MODEL`. There is
no safe reason for entry-point docs to freeze a copied model list; the current
catalog and aliases live in `ocean-providers::known_models` and are exposed by
the daemon's model routes/TUI picker.

`/ready`, `/v1/models`, and hosted fallback selection honor refusals observed
on real turns for the current credential and affected account or model. This
lookup makes no provider requests. Unready rows can report `unready_reason`
and `ready_again_at` in Unix seconds. A provider with backup accounts is unready
only while every account rests.

A refusal rests the account, or only the model it was about, until the reset that
the provider stated, for eight days at most. Without a stated reset the rest is
one minute, and doubles with every further refusal up to 30 minutes. A success
ends it. A new credential starts clean; a token that Ocean renews keeps the
limits of the old one, and so does a Codex token that the Codex CLI renews. When
Claude Code renews its own token, one refused request finds a limit again. Explicit turns still use configuration readiness, so they
can end a rest early.

All of this is in `provider-health.json` in the config directory, so it outlasts
a restart. The file knows accounts only by a hash of their credential. Delete it
to forget every rest; the next requests fill it again. Ocean takes over what an
older `provider-refusals.json` still holds when it starts, and deletes that file.

When the selected model has no credential because its login expired, `/ready`
renews the login with its refresh token, as a turn would. This covers logins
in Ocean's own auth file and in Claude Code's `.credentials.json`; Ocean only
reads the macOS keychain and Codex's own file. A request waits for at most two
seconds; a slower renewal goes on, and a later request shows the result. A
refused renewal is tried again after a minute. If `/ready` keeps reporting
`no_credential`, sign in again with `/login` in the TUI.

### Local model first token

A local route (`mesh`, `ollama`, `llama-cpp`, and `openai-compatible` on your
own network) waits longer for its first token than for later ones: a long
prompt's prefill or a model loading its weights can outlast the 120s stall
window (`OCEAN_PROVIDER_STALL_SECS`). `OCEAN_LOCAL_FIRST_TOKEN_SECS` (default
600; unset, empty, zero or invalid means the default; never below the stall
window) is how long such a route may stay silent before its first token. After
that the normal stall window applies between tokens. A local server that stays
silent for the whole first-token window is not sent the request again, since
that would queue a second copy behind the first: the turn fails once with a 503
"local model unavailable" error. A reply that has already sent its
`finish_reason` is kept even if the closing `[DONE]` comes late. Cloud routes
keep their current timeouts and retries.

Ollama decides how much context a model gets when it loads it. A turn on a model
that is not loaded therefore loads it first, shows that wait, and then fits the
chat to the real window. To skip this, name the window yourself in
`OCEAN_LOCAL_CONTEXT_WINDOWS`.

Your own network means this machine, a private, link-local or tailnet address,
a host name without a dot, and a name that ends in `.localhost`, `.local`,
`.lan`, `.internal`, `.home.arpa` or `.ts.net`.

### Models that Ocean does not know

Ocean has a table with the context window, reply length, thinking levels, picture
and cache support and price of every hosted model that it knows by name. Another
id is sent as written and counts as a newer model of its provider. Where the
provider's own model list is free to read, Ocean asks it about such a model: with
an Anthropic or Gemini API key, at DeepSeek and Kimi, and on an OpenAI-compatible
gateway such as OpenRouter. The question goes to the address of the route with its
key, at most once an hour while it gets an answer. Where a gateway's list does not
state the window, name it yourself in `OCEAN_LOCAL_CONTEXT_WINDOWS`.

### When a provider stops

A turn whose provider refuses it goes on with another one, also in the middle: the
finished rounds and tool results stay, and only the refused round is asked again.
No tool runs twice. Ocean first waits as described in the
[operator guide](OCEAN_RUNTIME_OPERATOR_GUIDE.md#when-a-failed-round-is-sent-again).
The turn stays where it is when that round had already shown something, or when the
request itself was refused.

The next route is the one on which this chat last finished a turn, then the last
one that worked in any chat, then `OCEAN_PROVIDER_FALLBACK` in order
(`OCEAN_PROVIDER_FALLBACK=glm/glm-5.4,deepseek-flash`). Without that list Ocean tries
its own order, but only routes that have answered a turn with the key or on the plan
you have now. Each provider is asked once. The client shows every move. When all refuse, the
turn ends with the first refusal, names the others and says when the first of them can
answer again.

A chat in the terminal or the web app then waits and goes on by itself at that time, if it
is less than a day away: "waiting for Claude until 14:20". It repeats nothing that it
finished, and a restart of Ocean does not change it. Meanwhile you can

- cancel it: Esc in the terminal, or Cancel;
- let it go on now: `/now`, or Go on now;
- choose another model, which goes on at once;
- write something else, which takes its place and has the unfinished work before it.

A turn with which [Ocean woke the chat](SESSION_MESSAGES.md#wakes) waits in the same way.
Commands in the background and helpers go on in any case. After a cancel nothing wakes the
chat for them: what they left comes with your next message. To stop them as well, use
`/stop` once the terminal no longer shows the wait.

A login without credit, a rejected login and a model outside the plan do not come back by
themselves, so nothing waits for those.

Never replaced: a model asked for with `exact_model`, a model whose agent sets
`fallback = "none"`, and a local model by a hosted one. An agent whose model does not
exist stops and says so. The Grok, Cursor and Antigravity programs can hand a turn
over before they have done anything, but never take one.

### Chats that stay on your own computers

A chat that starts on a local model stays on your own computers, and the client says
so: "This chat stays on your own computers." No request of it goes to a hosted model:
not a turn, a stand-in, its title, its summary, a council, its advisor, a voice chat about
it or work that it gives to another chat. A turn, a role or an agent that names a hosted model for it fails
with that reason. The chat may leave again when you choose a hosted model for it, with
`/model`, in the web app or in the editor, and the client says that too. The web app
keeps its model when you open another chat, which is no choice for that chat. It then
offers "Let it leave" when a message was refused.

Your own computers are this one, those on your network or tailnet and your mesh peers.
A local engine behind a public address is not one of them, and neither is a model of
Ollama's cloud (`...:cloud`, `...-cloud`), which an Ollama server on this computer only
passes on.

An agent and a room can have the same mark:

- `local_only = true` in the `agent.toml` of an agent. It can be a
  [helper](SESSION_MESSAGES.md#helpers) only of a chat that stays there too.
- `PUT /v1/rooms/persistent/{key}/prefs` with `{"local_only":true}` for a room. Its
  agents and its summary then need a local model, so name one as `summarize` in
  `[roles]`.

Nobody can choose these away in a chat. The mark is about requests to models. Tools
still do what you allow them to, such as a web search, and so do dictation and reading
aloud. A note that such a chat or agent saves is told only to those that stay on your own
computers too, also in a room.

### Backup accounts for one provider

Someone with two Codex (or Claude, GLM, Kimi, ...) plans can give Ocean both.
When the main login is refused for a rate limit, a spent plan or an empty
balance (HTTP 429 or 402, or Anthropic's 400 for an API organization that is out
of credit or past its spend limit), the same request moves to the next login for that
provider with the same model and context, at any round of a turn. The refused
login rests as described above, a plain rate limit for a minute at least, and
every later request tries the main login first again once it is over, so work
returns to it on its own. A login whose plan does not include the model rests for
that model only. Only when every login is refused does the turn move to another
provider.

Set `OCEAN_ACCOUNT_SPREAD=1` to rotate new turns across the provider's ready
logins instead. The rotation is daemon-wide per provider, skips resting logins,
and keeps one turn on its starting login across rounds unless that login is
refused. Unset it or set it to `0` to retain priority-order behavior. Requests that a
[login hub](#login-hub) serves for other hosts always start in priority order.

A local or mesh turn never fails over to a hosted model. To keep local chats
answering when one engine is stuck, list other local routes in
`OCEAN_LOCAL_FALLBACK`, in order, for example
`OCEAN_LOCAL_FALLBACK=mesh/qwen4-uncensored:35b-a3b-q4km@studio`. A local turn
whose round fails before producing any output (connection refused, dropped, or
silent past `OCEAN_PROVIDER_STALL_SECS`) moves to the first ready entry that it has
not tried. Entries that resolve to anything but Ollama,
llama.cpp, a mesh peer or an `openai-compatible` server on your own network are
ignored. Such a server counts as local: its chats never fall back to a hosted
model (even with a login hub), only to `OCEAN_LOCAL_FALLBACK` entries, and it
can itself be listed there.

To give one kind of work its own local model, name it in `[roles]` and list the
other engine as its backup. For computer control the role is `hands` (reserved:
nothing in Ocean reads it yet):

```toml
[roles]
hands = "ollama/qwen4:35b"
```

```sh
OCEAN_OLLAMA_BASE_URL=http://127.0.0.1:11434/v1
OCEAN_LLAMA_CPP_BASE_URL=http://127.0.0.1:8110/v1
OCEAN_LOCAL_FALLBACK=llama-cpp/deepseek-flash
```

Either engine can come first. Use the model names your own servers report.

A mesh peer gets one request per model at a time, so a second turn on the same
model waits on this daemon until the first request ends. A batching server
(oMLX, vLLM) can take more: set `OCEAN_MESH_PARALLEL` to comma-separated
`peer=n` entries, by name from `OCEAN_MESH_PEERS`, by base URL, or `*` for every
peer, for example `OCEAN_MESH_PARALLEL=studio-fast=8`. Without it, a chat waits
behind every long agent turn already using that model. Leave Ollama peers at 1.

Local models share one line per machine. Every Ocean process on the host (one
daemon per seat, the TUI, tests) takes a turn through lock files in a shared
directory before sending to Ollama, llama.cpp or an `openai-compatible` route
whose URL is loopback, so a one-slot server never queues a request silently
behind another. Turns go first come first served per model; a process that
exits gives up its place. Cloud providers are not gated. By default one request
per model runs at once. `OCEAN_LOCAL_PARALLEL` raises it for a batching server,
as comma-separated `url=n` entries by base URL or `*` for every server, for
example `OCEAN_LOCAL_PARALLEL=http://127.0.0.1:8080/v1=4`.
A request waits in that line for five minutes at most, and at a mesh peer as well;
`OCEAN_LOCAL_GATE_WAIT_SECS` sets another limit in seconds, and `0` none. After that
the turn fails as a busy local model (message
starting `local model unavailable:`) and moves on to `OCEAN_LOCAL_FALLBACK`
instead of queueing, never to a hosted model. A cancelled wait is not counted
as busy.
`OCEAN_LOCAL_GATE_DIR` moves the lock directory (default `ocean-model-gate`
under the system temporary directory); every process that shares a server must
use the same one. The gate is Unix only. If the directory cannot be used for
several seconds, a turn falls back to the per-process gate.
`ocean-daemon --gate-status` prints one line per queue on this host, as
`model-gate <key> live L/S, queued N, oldest pending <age>`, removes tickets
left by exited processes on the way, and exits 1 with `STUCK` when turns have
waited 15 minutes while a slot is free.

Both settings below are opt-in; with neither set, each URL keeps its own line
per model. A server reached by more than one URL (a relay and a direct port)
looks like two servers, so name it: `OCEAN_LOCAL_SERVER` takes comma-separated
`url=name` entries, and URLs given one name share one line per model, for
example `OCEAN_LOCAL_SERVER=http://127.0.0.1:8110/v1=ds41u,http://100.64.0.10:8001/v1=ds41u`.
`OCEAN_LOCAL_SERVER_PARALLEL` caps requests across all models of one named
server, as comma-separated `name=n` entries, for example
`OCEAN_LOCAL_SERVER_PARALLEL=ds41u=1`: a second model then waits for the
server's slot even though its own model slot is free. A cap needs a named
server and a count of at least 1; anything else sets no cap.

Add a backup login in either of these ways:

- Sign in through the daemon with an account label:
  `POST /v1/auth/providers/codex/login?account=2` (also `claude` and `chatgpt`), or
  with `/login codex 2` in the TUI or "Add backup" under Coding plans in the web app. Use a browser profile signed in to the second
  account: an account that is signed in already is refused (`same_account`), because
  it would share the limits. (A Claude login saved by an earlier Ocean does not say
  which organization it is for, so check that yourself.) The login is stored as `openai-codex#2` next to
  `openai-codex` in Ocean's `auth.json`, refreshed like the main login, and never
  replaces it. `/logout` in the TUI or
  `POST /v1/auth/providers/codex/logout?account=2` removes it.
- For Codex, list extra Codex CLI `auth.json` files (one per `CODEX_HOME`) in
  `OCEAN_CODEX_BACKUP_AUTH_FILES`, separated like `PATH`.
- For API-key providers, add `"<provider>#<label>": {"api_key": "..."}` blocks,
  for example `"glm#2"`.

Ocean renews a plan's login before a model round when its token ends within five
minutes. When a provider refuses a token, Ocean renews it once and asks that round
again; only a second refusal moves on to the next login.

Logins are tried as main, then labels in order (`2` before `10`, numbers before
names). Each switch is a visible `account_switched` turn event naming the
provider, the two account labels, the reason and when the refused login is
expected back, and a daemon log line. `GET /v1/auth/providers` lists every
login and whether it is ready, resting or rejected. Failover only uses the logins in this
daemon's own provider setup. `OCEAN_CODEX_BASE_URL` points the Codex route at
another server, for a local stand-in when testing this; `OCEAN_ANTHROPIC_BASE_URL`
(for both Claude logins), `OCEAN_GOOGLE_BASE_URL` and `OCEAN_DEEPSEEK_BASE_URL` do so
for Claude, Gemini and DeepSeek.

### Login hub

A login hub lets hosts without their own provider logins borrow the logins of
one Ocean daemon. The hub is the mini's daemon by default; it needs its own
provider logins and never relays through another hub.

On the hub, make a key for every host that borrows. It is printed once, works at
once, and opens the hub's one route and nothing else:

```bash
ocean hub key new rt-host       # and `ocean hub key list`
ocean hub key remove rt-host    # it stops working at once
```

The hub must be reachable from the other hosts on the private network or tailnet,
never from the public Internet. `OCEAN_BIND` takes several addresses, separated by
commas. Name the loopback address first, which this machine's own programs and the
installer use, and then the private one:

```bash
OCEAN_BIND=127.0.0.1:4780,<private address>:4780
OCEAN_ALLOWED_HOSTS=mini
```

A supervised daemon reads both from `~/.config/ocean-rs/mesh.env` too
([launcher setup](../ops/README.md#login-hub)). `OCEAN_ALLOWED_HOSTS` holds the name
by which the hosts call the hub. The first address has to be there when the daemon
starts. A later one may come up afterwards, as that of a VPN does; the daemon looks
for it every five seconds. Every address serves the whole daemon, and most routes ask
for no key, so opening one needs explicit operator approval (see the trust boundary in
[OCEAN_RUNTIME_OPERATOR_GUIDE.md](OCEAN_RUNTIME_OPERATOR_GUIDE.md)).

On every other host set:

- `OCEAN_LOGIN_HUB_URL` — the hub daemon's base URL, for example
  `http://mini:4780` (not a model-server `/v1` URL).
- `OCEAN_LOGIN_HUB_KEY` — the key that the hub made for this host.

Supervised daemons read both from `~/.config/ocean-rs/mesh.env`
([launcher setup](../ops/README.md#login-hub)).

A hub takes its operator key only from its own machine. To a host without a hub key it
answers 401 and says how to make one; the host's turn goes on with another provider if
it may. A hub from before the hub keys takes only its operator key. So update the hub
first and then give each host its key; a host may stay on an older Ocean. Without `OCEAN_LOGIN_HUB_KEY` a host still sends the
`operator.key` in its config directory, for a hub that has not been updated.

Only the model call is relayed, through the hub's
`POST /v1/hub/model-stream`. The agent loop, code, files, tools and tests stay
on the job's machine; the hub never runs the job, and provider credentials
never leave the hub. The host names a provider and a model, and the hub looks both up
in its own table: it alone decides the address, the protocol and the login. It refuses
a model that is not in there, for example one that only a newer Ocean knows. Several
logins of one provider take each other's place on the hub as in its own turns, and the
host learns why a request was refused and when the limit ends.

A host with its own login for a provider keeps using it; the hub is used only
when no local login exists, so a local login is chosen before the hub is
considered rather than as an outage fallback. The hub is probed with
`GET /health` (two-second timeout, cached 15 seconds). When it is unreachable,
the hub-backed provider is not ready and is excluded from fallback. The turn
can still continue on another locally credentialed catalog route when the
agent's fallback policy allows it; otherwise it fails as provider not ready.

Exceptions, which always run their CLI locally with their own login on the
job's machine and never use the hub: Codex (`openai-codex`), Grok, Cursor and
Antigravity native CLIs.

Manual fleet acceptance: with the Claude and Google logins removed from
`rt-server-2`, an agent job on `rt-server-2` completes one turn on Claude and
one on Gemini through the mini's daemon.

## Chat titles

A chat is called by its first words until a small model has read them. After the
first answer Ocean asks for a title of three to seven words, and once more when
you have written about six messages. So a chat costs two small calls at most, also
one that began before Ocean had titles.

- Only chats that a person leads get one: never those of the factory, of helpers,
  of programs or of rooms.
- The words go to the provider that has just answered in this chat, to its
  cheapest model that is ready, and to no other provider. A chat on a local model
  asks that same model. An answer of the wrong shape is asked for once more. When the provider is not ready, and in a chat on the Grok,
  Cursor or Antigravity CLI, the first words stay.
- A call that fails, or takes longer than 20 seconds, is not repeated. A refusal
  does not change which providers and logins count as ready.
- A title that you give is never replaced, nor is one that came with a turn (the
  `title` of `POST /v1/agent/turns`).

Every call writes one line `asked for a title` with the chat's id, the model and
its tokens into the daemon log, never the title. To switch the calls off, write
this into `<config_dir>/ocean.toml` and restart the daemon:

```toml
[titles]
automatic = false
```

## What requests use

`usage.db` in the config directory has a row for each request to a model: who asked
(chat, turn, round, client and purpose), the route, the model and the login, the
tokens, the time to the first word and to the end, the cost, and for a failure its
kind, status, code and reset. It never holds the text of a request, a key or an
account name; a login is there by a hash and by its label in Ocean.

| Column | Meaning |
|---|---|
| `purpose` | `turn`, `title`, `summary`, `advisor`, `council` (a Longhouse worker) or `relay` (sent for another Ocean through this one's login) |
| `pays` | `plan` for a subscription, `key` for an account that is billed by token, `local` for a model on your own machines |
| `fresh`, `cached`, `written`, `output` | Tokens, each counted once. `reasoning` is a part of `output` |
| `nano_usd` | Billionths of a US dollar at the provider's list price of the day `price_read_on`. For a plan that is what the same work costs without it |
| `tries` | How often Ocean sent the request. A second login or another model is a row of its own |

An empty field is not known, which is not zero: a cancelled reply does not say what
it used, and a model whose provider publishes no price has no cost. Prices are in
Ocean itself, and an old row keeps the price of its day. Two costs are estimates.
DeepSeek's price at peak hours also counts on China's public holidays, and Grok's
own CLI reports a whole run, so the higher price of a long prompt is left out.

Rows stay for 90 days. The table `days` keeps their sums per day (UTC), model,
login, client and purpose for good.

No turn waits for this file. When it cannot be written, turns go on, `problems` in
`/health` has `usage-not-saved`, and `usage_rows_lost` counts the rows that are
missing. The daemon log has the reason. It is not in the [copies](#copies) yet.

`/spend` in the terminal shows what this chat, today and the last seven days used, how
much of that week [helpers](SESSION_MESSAGES.md#helpers) used, the cost for each login,
and what is left of the limits. A helper is the client `ocean-helper`, and a chat that
Ocean woke counts as itself. Two routes answer the same
for other programs. They need `usage_rows` of `1` or more in `/health`.
[`ops/ocean_week.py`](../ops/README.md#counting-how-much-work-runs-in-ocean) counts whole
days, also how much of the owner's work runs in Ocean at all.

```bash
# by=model (the default), login, client or session; since in Unix milliseconds;
# session=<id> for one chat
curl -fsS "http://127.0.0.1:4780/v1/usage?by=login&since=1798156800000"
curl -fsS http://127.0.0.1:4780/v1/limits
```

`/v1/usage` has a `total` and up to 1,000 `groups`, the most expensive ones first;
`left_out` counts the others. `tokens` and `nano_usd` are null when no request of the
group said it, and `unknown_tokens` and `unknown_cost` count the requests that are
missing in them. `since_ms` says where the sums begin. For a time from which rows are
gone, that is the start of its day in UTC. Chats are only in the rows, so their sums
go back 90 days at most.

A [connected device](OCEAN_RUNTIME_OPERATOR_GUIDE.md#connected-devices) gets neither route.

### What is left of a limit

`/v1/limits` lists each login whose last answers name a window that is still open, with
all such windows: the share used, the reset, its length, and when the provider said
so (`read_at_ms`). Ocean sends no request of its own for this. It reads:

| Login | Where the numbers come from |
|---|---|
| Claude and Anthropic | The headers `anthropic-ratelimit-*` of each answer. A plan has windows such as `5h` and `7d` |
| ChatGPT plan | The headers `x-codex-primary-*` and `x-codex-secondary-*` of each answer |
| OpenAI and others with an API key | The headers `x-ratelimit-*` of each answer |
| Antigravity and Grok | `agy usage --json` and `grok usage --json`, when a client asks for the limits, at most every five minutes and for 15 seconds at most |

So a login that has not answered lately has an old reading or none, and use outside
Ocean shows with its next answer. After you sign in with another account under the same
label, the readings of the one before stay until the first answer of the new one. A window is gone after its reset, because nobody has
said yet how the next one is used. A header that is missing or that Ocean does not
understand is no reading. `problem` says why a program gave none.

The table `limits` in `usage.db` has the name and the number of every limit header
that arrived last, also of those that Ocean does not use:

```bash
sqlite3 -readonly ~/.config/ocean-rs/usage.db "SELECT provider, login, name, value,
  datetime(at_ms / 1000, 'unixepoch') FROM limits"
```

## Starting code

An agent begins with words and looks for the code itself. Ocean can do the first part
of that. In front of the first message of a chat it then puts the code that the task
names: functions whole, files as outlines, the tests that mention them and the files
that usually change with them, about 5,000 tokens and never more than 10,000. This is
off, because nobody has shown yet that it saves more than it costs. To change that,
write this into `<config_dir>/ocean.toml` and restart the daemon:

```toml
[code]
starting_pack = "trial"  # or "on" for every chat, or "off"
```

- Only files that Git tracks are looked at, and none that can hold a credential. A
  task that names nothing known gets no code. Nor does an agent without `read`, a
  turn of a room, a chat on the Grok, Cursor or Antigravity CLI, a model with a
  window under 64,000 tokens, or a chat in which a [`PreToolUse` hook](HOOKS.md#events)
  runs for `Read`: such a hook decides about each file, and it cannot see this code.
- A message waits 0.3 seconds at most. The first chat in a repository usually has no
  code, because Ocean then learns behind it what the repository defines. In a large one
  the tests and the related files can be missing. The functions come after about 0.15
  seconds in a repository with 50,000 source files, so a chat on a busy computer or in
  a much larger repository can get no code at all. Git reads every file of a checkout
  that was just copied, which takes too long in a large one: run `git status` there
  once, and it saves that they are unchanged.
- The code goes to the model and is saved with the chat. No client shows it, and it
  is no part of a title or a search. Only an Ocean from before this setting shows it
  as a part of the message. The daemon log has a line `the first message has the code`
  or `no starting pack` for each chat that could get some.
- What Ocean has learned is in `code/` in its state folder, one file for each
  repository, for you only. It holds names, lines and signatures, no function bodies.
  Delete it when you like. What nobody uses for 30 days goes by itself, and earlier when
  Ocean needs [more space than it may](#disk-space).

`trial` gives code to half of the factory's jobs: those whose chat id ends with 0, 2,
4, 6, 8, a, c or e. The [usage rows](#what-requests-use) then compare the halves. Wait
for about 200 jobs in each, and put the start of the trial in place of the date.
`may_have_code` is the half, not the code: a job of it that names nothing known, or
whose code was not found in time, had none. How many had some is the number of lines
`the first message has the code` in the daemon log since then. If those are few, the
halves differ less than the code does.

```bash
sqlite3 -readonly -header ~/.config/ocean-rs/usage.db "
  SELECT may_have_code, count(*) AS jobs, avg(rounds) AS rounds, avg(usd) AS usd FROM (
    SELECT substr(session, -1) IN ('0','2','4','6','8','a','c','e') AS may_have_code,
      count(*) AS rounds, sum(nano_usd) / 1e9 AS usd
    FROM requests
    WHERE client = 'factory' AND purpose = 'turn' AND failure IS NULL
      AND at_ms >= unixepoch('2027-01-01') * 1000
    GROUP BY session)
  GROUP BY may_have_code"
```

## People first

Jobs and people share one Ocean. When there is not enough for everybody, people
do not wait for the jobs:

- Of the 24 turns that can run at once, four are only for people. A job that would
  be the 21st is refused with 429, as before when all 24 were taken.
  [`OCEAN_MAX_CONCURRENT_TURNS`](OCEAN_RUNTIME_OPERATOR_GUIDE.md) changes the limit.
- When a model of a login was rate limited, the requests that wait for it stand in a
  line, those of people first. One goes when the limit ends, and each one that gets
  through lets two more go, until nobody waits. A request stands there a minute at
  most. If a request has used up its attempts at the limit, the programs behind it are
  refused with it and move on to the next login or provider, also when the provider
  refused that one only for its size. A login that Ocean only
  tries before it moves to another provider is asked at once.
- Shell commands that the agents of programs run get a lower processor priority
  (10 steps of `nice`). On a computer with time to spare that changes nothing.

A client counts as a person's when its name does so in the table of clients
(`ocean-core/src/clients.rs`) and the request proves whose it is. A name alone proves
nothing, because every program can use any. Proof is what the owner's own routes
accept: a connected device, or the owner's key in the header `X-Ocean-Operator`. The
terminal and the editor bridge send the key to an Ocean on the same computer, and the
web server of Ocean Surface sends it for whoever is signed in there. A turn without
proof runs like a program's and is refused nothing else. That is so for:

- a terminal or an editor that is connected to an Ocean on another computer
- a Surface web server with its login off, one that cannot read the key, or one whose
  Ocean runs on another computer
- the Surface desktop app and the browser extension
- AgentsWorld, also its chat, until it sends the key
- turns that go on after a restart, unless a connected device sent them

A program that runs as the owner and reads the key out of its file on purpose is not
stopped by this.

## Projects

The Git repository of a chat is a project by itself. It is known in every client,
in its worktrees and in a second clone, because its id comes from the address of
`origin`, or from its folder when it has none. `GET /v1/projects` lists such
projects after the registered ones, with `implicit: true`. Ocean finds them in
the folders of its chats and writes nothing down for them.

Registering a folder (`POST /v1/projects`) still has a use. Only a registered
project has a name of your choice, settings, extensions of its own and memories
apart from the rest. It takes the place of the implicit one and gets a new id. It
also owns the chats in every folder below its own, unless a nearer one is
registered.

The list of chats looks at each folder once. When a repository gets another
`origin`, open one of its chats or restart the daemon.

The GitHub views of a project show public repositories. To let them ask the
GitHub CLI, and so show every repository that its login can read, write this into
`<config_dir>/ocean.toml` and restart the daemon:

```toml
[github]
use_gh = true
```

`gh` then answers for public repositories too. It is only asked to read, gets 30
seconds, and uses the login of `gh auth login` for github.com; Ocean never sees a
token, and `GH_TOKEN` in the daemon's environment does not count.

An agent that [waits for the checks of a commit](SESSION_MESSAGES.md#waits) asks `gh` in the
same way. That needs no setting, because it asks for your permission instead.

## Permissions

Mutating tools are gated unless the operator explicitly enables a trusted mode.
The CLI's non-interactive default is deny; use an explicit permission mode when
a scripted run is intended to approve tools. Do not change this posture merely
to make an automation stop prompting. No mode approves a
[call that needs a person](OCEAN_RUNTIME_OPERATOR_GUIDE.md#calls-that-need-a-person);
a scripted run is denied such a call at once.

### Delete guard

One mistaken `rm`, `mv`, `find` or `rsync` can erase logins, settings and
tools. In `skip_all` mode nobody is asked first. The delete guard sits below
the permission check, so it applies in `manual`, `automatic` and `skip_all`
alike.

**It guards against mistakes. It is not a sandbox or a security boundary.** See
[What it does not do](#what-it-does-not-do).

The bash tool puts a private folder first on the command search path. It holds
guard programs named `rm`, `unlink`, `mv`, `find` and `rsync`, which are the
daemon's own executable. Each one checks its targets after the shell has
expanded them, then refuses or runs the real program. No setting or approval
is needed.

#### What is protected

- **Home** is the account's home folder and the daemon's own `HOME`. A `HOME`
  set inside a command changes nothing. On macOS the same folders count under
  `/System/Volumes/Data`, where the system shows that disk a second time.
- **Kept** items cannot be deleted or moved away themselves: `/` and everything
  directly in it, the parents of the home folder, the home folder, every folder
  directly in it, every item directly in it whose name starts with a dot, on
  macOS everything directly in `~/Library`, each `keep_children` folder with
  everything directly in it, and the root folder of a mounted disk with the
  folders that hold it. On macOS everything directly in `/Volumes` counts as a
  disk, and on Linux every mount point in `/mnt`, `/media` or `/run/media`.
- **Sealed** folders are `~/.config`, `~/.local`, `XDG_CONFIG_HOME` and
  `XDG_STATE_HOME` when the daemon has them, and on macOS
  `~/Library/Application Support`.
- **Locked** folders are `~/.ssh`, Ocean's config and state folders, the folders
  in `protect`, and on macOS `~/Library/Keychains`.
- The **level** is how many names a path is below a sealed folder.
  `~/.config/gh` is level 1 and `~/.config/gh/hosts.yml` is level 2.

The first line that matches decides, for each target of `rm` and `unlink` and
each source of `mv`:

| Target | Result |
|---|---|
| Does not exist | the real program runs |
| `/`, a home folder, a parent of one, or a folder that holds a sealed or locked folder | refused |
| A locked folder or anything in it | refused |
| A sealed folder itself | refused |
| In a sealed folder and in the turn's working folder, when that is at level 3 or deeper | allowed |
| In a sealed folder, created since this bash call began | allowed |
| In a sealed folder, level 1 | refused |
| In a sealed folder, level 5 or deeper | allowed |
| In a sealed folder, a folder at levels 2 to 4 | refused |
| In a sealed folder, a file or link at levels 2 to 4 | one per bash call |
| Kept | refused, except a visible folder in the home folder created since this bash call began |
| Anything else | allowed |

All targets are checked first, so one refused target means that nothing is
deleted. A command must not empty a main folder either. It is refused when it
names two or more items that together are everything visible in one of these:

- a folder directly in the home folder, unless that is the working folder or was
  created since this bash call began
- the working folder, when that is inside a sealed folder
- the root folder of a mounted disk

This also applies to a `find` without a filter and to an `rsync` with
`--remove-source-files`, for example when the shell has expanded `folder/*` into
their paths. A clean-up that happens to pick everything visible is refused as
well when it goes through `rm`, as in `find ~/Downloads -mtime +30 -exec rm {} +`.
With `-delete` the filter decides.

On macOS, setting an item's date back also sets back the time it was created.
So a folder that was unpacked or copied with older dates, for example with
`tar`, `cp -p` or `rsync -a`, does not count as created since the call began.

- `mv` may rename a file in its own folder, move an item at level 2 or deeper
  within its sealed folder, and put a file into a protected folder or over an
  existing file. It is refused when an empty file would replace a protected
  file that has content.
- `find` is checked when it deletes with `-delete`, or with `-exec` and its
  variants running `rm`, `unlink` or `mv`. A kept folder needs a filter that
  picks out what to delete, such as a name, an age or a size, before every
  action that deletes. A test after `!` and `-prune` only leave something out,
  so they are no filter. An age is a filter in both forms, so
  `! -newermt 2026-11-01` counts.
- `rsync` is checked with a `--delete` option or `--remove-source-files`, as a
  `find` without a filter. With `--delete`, a local source without a slash at
  the end, as in `rsync -a --delete ~/Documents /Volumes/Backup/`, is checked as
  `/Volumes/Backup/Documents`, because rsync deletes only there. The destination
  itself is checked for a source with a slash at the end, for a remote source,
  and with `--relative`, `--files-from`, `--delete-missing-args` or an option
  that the guard does not know. Remote paths are not checked.

#### What the agent sees

```text
ocean: refused: this rm would delete /home/me/.config/gh, which Ocean protects. This rm deleted nothing. Leave it in place and tell the owner. If it must go, the owner can run the command in their own terminal.
```

The refused program exits with 1. The bash result starts with the refusals and
is a tool error, even when the last command of the call succeeded. A command
that clears its environment and also runs in a process group of its own, as
`sudo` can do, is refused as well, but only the program's error output, the
record, `/health` and the daemon log show it. When a command goes on in the background
as a [job](SESSION_MESSAGES.md#jobs), the call starts with what was refused so far but
is no error, and the result of the job lists every refusal. For a background process
without a job, only those four show a refusal that comes after its call.

There is no approval that an agent can ask for. To delete a protected item, run
the command in your own terminal. The guard applies to commands that Ocean
starts, and to a shell that uses a search path saved from an Ocean shell; see
[Effects on scripts](#effects-on-scripts).

#### Settings

Both lists in the daemon's `<config_dir>/ocean.toml` can only add protection.
They are read when the daemon starts.

```toml
[delete_guard]
protect = ["~/important"]      # locked: nothing in it can be deleted
keep_children = ["~/projects"] # every item directly in it is kept
```

Use absolute paths or paths that start with `~/`. An entry that is neither is
left out and mentioned in the health reason. When the file is not TOML, the
lists of the last good copy apply and the reason says so. See
[Mistakes in `ocean.toml`](OCEAN_RUNTIME_OPERATOR_GUIDE.md#mistakes-in-oceantoml).

To turn the guard off, start the daemon with `OCEAN_DELETE_GUARD=off`. The
daemon logs a warning, and `/health` reports `off`. Setting it inside a command
does nothing.

#### Health and record

```bash
curl -s http://127.0.0.1:4780/health | jq .delete_guard
# {"state":"active","reason":null,"refusals_since_start":0,"last_refusal_at":null}
```

| State | Meaning |
|---|---|
| `starting` | the self-test has not finished |
| `active` | the guard works |
| `off` | it was turned off at startup |
| `unsupported` | this system has no guard (Windows); bash is unchanged |
| `broken` | bash refuses every command |

Every refusal, and every file allowed as the one of its call, is a line in
`delete-guard.jsonl` in Ocean's state folder, `$XDG_STATE_HOME/ocean` or
`~/.local/state/ocean`. A line has the time, the result, the program, up to 20
paths, the reason, the working folder, the process group, and the session and
tool call ids. It never has the command text. The daemon also logs refusals as
warnings. It creates the file when it starts. When `sudo` runs a guard program
as root, the program only adds lines to that file and creates nothing in the
state folder.

#### When it is `broken`

The daemon tests the guard at startup by asking it to delete a test folder of
its own. If that fails, or the guard's files cannot be created, bash answers
every command with this:

```text
ocean: bash is paused because the delete guard is not working: REASON. Other tools still work. Tell the owner to fix this, or to restart the daemon with OCEAN_DELETE_GUARD=off.
```

1. Read `delete_guard.reason` in `/health` and the daemon log.
2. Check that Ocean's state folder exists, that the daemon can write to it, and
   that programs may run from there. If the self-test did not finish, look for a
   wrapper named `rm` in the folders that your login files add to `PATH`.
3. Run any bash command. The daemon repairs the files and tests again, at most
   once a minute.
4. If bash has to work before you find the cause, restart the daemon with
   `OCEAN_DELETE_GUARD=off`.

A damaged guard folder is repaired before the next bash call without any of
this. On macOS the first bash call after a restart can wait a few seconds while
the system checks the new program files.

Do not share Ocean's state folder between a Mac and a container. Each daemon
would put its own guard programs in the place of the other's, and commands then
fail with `cannot execute binary file`.

#### Effects on scripts

- Bash also gets functions named `rm`, `unlink` and `mv` that call the guard. A
  function of yours with one of these names is kept.
- `bash -x` shows a second line for each of these three commands, with the path
  of the guard program.
- After `rm ... &`, `kill $!` stops the shell that waits for `rm`, not `rm`
  itself. The same is true for `unlink` and `mv`.
- `command -v rm` prints `rm` instead of a path, so `[ -x "$(command -v rm)" ]`
  fails. Use `type -P rm` to get a path. The same is true for `unlink` and `mv`.
- When one of these three fails, `$BASH_COMMAND` in an ERR trap is `return $?`.
- A wrapper of yours that runs the next `rm` on the search path works when it
  leaves out its own file or its own folder. The guard checks the command, runs
  the wrapper, checks what the wrapper runs, and then skips the wrapper. A bash
  wrapper that expects to be first on the search path, and for example runs the
  second match, starts itself again without end, because every new bash puts the
  guard first.
- A `find` or `rsync` can also run below another one, so the guard skips these
  only after 64 rounds. A script that nests its own calls deeper than that gets
  the next `find` on the search path instead of the first.
- Tools such as CMake and Autoconf save the paths of the programs they find. In
  an Ocean shell that is a path in `delete-guard/bin` in Ocean's state folder,
  which stays the same when the daemon restarts or is updated. The guard then
  also checks these commands when you run the build in your own terminal. To
  save the system's paths, configure the build outside Ocean.
- A search path that was saved in an Ocean shell, for example in a shell profile
  or a scheduled job, keeps the guard for whatever uses it. Remove the
  `delete-guard/bin` entry to undo that. `ocean-update` leaves the entry out of
  its own schedule.

#### What it does not do

- It checks five standard programs when a command or script calls them. It does
  not stop a program that deletes files itself.
- It does not stop a file from being overwritten or edited.
- It allows some deletes in sealed folders: one named file per bash call, and
  anything at level 5 or deeper.
- It covers Ocean's bash tool. It does not cover other programs that Ocean
  starts, or other machines.
- It does not stop an agent that sets out to get around it. That needs a
  sandbox.
- It does not replace [copies](#copies).

### Walls around commands

A wall limits what a command and everything it starts can do. The operating system
holds it, so it counts for every program and not only for the five of the delete guard.
Behind a wall, a program can write only to its project and that project's repository, to
the folders for temporary files, and to the caches of build tools. It cannot ask the
keychain, stop other programs, connect to a program that runs commands for others, or have
macOS start one. What Git runs, its hooks and its settings, cannot be written.

Nor can it read the folders that hold logins, such as `~/.ssh`, even one in the project.
On macOS a private file elsewhere in your home folder, such as `.env` or `*.pem`, is
closed too, by the same names as in the file preview. On Linux only files such as `.netrc`
and `.npmrc` directly in the home folder are. **Private files of the project itself stay
readable**, and so do those in temporary folders and in the caches: a wall neither stops
nor counts it when a command reads the project's own `.env`.

So far a wall only records. Nothing is blocked, and it is off until you ask for it in
`ocean.toml` and restart the daemon:

```toml
[walls]
factory = "record"
```

Then each command of AgentsWorld's factory starts behind a wall that lets everything
happen and tells macOS to log what a blocking one would have stopped. The daemon reads
that log and counts it by program and folder, in Ocean's state folder under `walls/`,
where the numbers survive a restart. See them with:

```bash
ocean doctor walls
# A wall would have blocked this. Walls were recorded for 6 days in all, first 7 days ago and last just now.
#
#      312  write    cargo             ~/.cargo/bin
#        8  read     node              ~/projects/other
#        2  start    bash              /usr/bin/sandbox-exec
```

The first line says how long the daemon really recorded. If that is much less than the
time since the first look, it was stopped or could not read the log for the rest, and
nobody knows what a wall would have blocked then. A daemon that is killed loses up to half
a minute.

The numbers say what would stop working if the wall blocked:

- `write` and `read` name the folder of the file, at most three folders deep.
- `start` is a program that has something done outside the wall, such as `open`, or one
  that macOS starts in no wall: those with the rights of another user, such as `ps`, and
  those with a sandbox of their own, such as Swift's builds and browsers. While it
  records, a wall lets these run outside, and what they do is not counted.
- `appleevent-send` fails even while a wall only records, because an app
  does nothing for a program in a sandbox. `osascript` runs outside and still works.
- `connect` names a port or a socket, `ask` a service of macOS, and `signal` stands for
  one to a program outside.

A recording wall adds about a hundredth of a second to the start of a command. It needs
macOS, because Linux has no sandbox that only records, and an account that may
administer the computer, because others cannot read its log; `ocean doctor walls` says so
when nothing is recorded. Delete the file in `walls/` while the daemon is stopped to
count from zero.

## Copies

While the daemon runs, it copies Ocean's data every 15 minutes, so a mistake, a
failed update or a damaged file costs little work. No setting is needed.
`ocean-daemon --copy-now` makes a copy at once, for example before an update, and
prints where it is. Run it with the same environment as the daemon, which may
keep running.

The copies are in `copies/<name of the config folder>-<code>` in Ocean's state
folder, `$XDG_STATE_HOME/ocean` or `~/.local/state/ocean`. The code stands for
the path of the config folder, because several daemons can share a state folder.
Only your account can read the copies.

Nothing deletes the copies of a config folder that is gone, because that is when you
need them. So give a daemon with a temporary config folder its own state folder too,
with `XDG_STATE_HOME`. Otherwise its copies stay until you delete them by hand.

| Copied | Not copied |
|---|---|
| Chats, agents and saved tool output (`artifacts`) | Logins and keys such as `auth.json`, `mcp-logins.json`, `operator.key`, `*.pem` and `*.env` |
| `skills`, and `assistants` with what each client tells the model | Extensions and their settings |
| `rooms.db`, `memory.sqlite`, `titles.db` and `room-attachments` | Connected devices, and whether they may come in |
| `observatory.db`, once a day and with `--copy-now` | The browser profile |
| `ocean.toml`, `projects.json`, `member.toml`, `devices.toml` | Links, and `.git` folders in `agents`, `assistants` and `skills` |
| The approval mode and the last model (`permission_mode_pref`, `yolo_pref`, `last_model`) | The prompts typed in the terminal (`tui_history`), what you took off the list of what needs you (`needs-you-seen.json`), what requests used (`usage.db`), and what Ocean makes again by itself, such as `session-index.db` |

Nothing else in the state folder is copied. The downloads of private browsers, the
undo record, the output of jobs, the log, the reports of the watchdog and what Ocean
learned of your [code](#starting-code) stay where they are after a restore. The last good `ocean.toml` in `settings/` is a copy itself, and the next
start or turn with a correct file renews it.

The keys of shared rooms are in `rooms.db`, so they are in the copies too. A key
that stands in a chat or in an agent's own text is copied with it.

- All copies from the last 2 hours are kept, then the last one of each hour for
  24 hours and the last one of each day for 14 days, unless the
  [limit](#disk-space) needs their space. What you delete in Ocean can
  stay in the copies that long.
- Without a change there is no new copy. `last-check` has the time of the last
  round, and a line for everything that round could not read.
- A copy is a folder of gzipped files under their usual names. `list.json.gz`
  has the size and SHA-256 of what each one unpacks to. A file that did not
  change is the same file on disk in several copies and takes no more space, so
  never change anything inside a copy.
- In a test with 770 MB of data, the first copy took 220 MB and all copies of two
  weeks together 1.6 GB, almost half of that for `observatory.db`. Chats were cut
  to 200 messages then. A chat that changed is in each copy as a whole, so one of
  100 MB that is in use every day needs several GB.

### Put a copy back

```bash
ocean restore                 # lists the copies, the newest first
ocean restore 128             # checks copy 128 and unpacks it into a new folder
ocean restore 128 --use       # puts it in the place of the present data
```

Run it with the same environment as the daemon. If it finds no copy, it names the
folders with copies of other config folders. It takes the number or the name of
a copy, or the path of one from a second disk. Every file is compared with its
SHA-256 first, and a copy with a changed byte is refused before anything happens.

`--use` needs a stopped daemon. A supervised one starts again by itself, and the
update schedule starts one that does not run. So disable its job too:

```bash
# macOS
launchctl disable "gui/$(id -u)/dev.risingtides.ocean-daemon"
launchctl bootout "gui/$(id -u)/dev.risingtides.ocean-daemon"
# Linux
systemctl --user disable --now ocean-daemon
```

`--use` shows what it will replace and waits for a typed `yes`. The present data
moves to `replaced-<time>` in the state folder, and only then the data from the copy
takes its place. Nothing is deleted. What the copy does not have stays where it is.
A copy leaves out logins, keys, links and `.git` folders. If an agent, a skill or a
chat misses one, take it from `replaced-<time>`.

Turns that were sent with a `message_id` go back to their state in the copy as well.
That includes every prompt from the terminal app, the web app and `ocean prompt`. One
that ran at that moment runs once more if a person wrote it or if it was sent with
`on_restart: "resume"`. One that was sent later is unknown, so whoever sends it again
starts it anew. Messages that Ocean had queued at that moment start once more too,
even if they ran after the copy was made, unless their deadline has passed.

Then start the daemon again:

```bash
# macOS
launchctl enable "gui/$(id -u)/dev.risingtides.ocean-daemon"
launchctl bootstrap "gui/$(id -u)" ~/Library/LaunchAgents/dev.risingtides.ocean-daemon.plist
# Linux
systemctl --user enable --now ocean-daemon
```

If a restore is cut off, for example by a power cut, neither the daemon nor a new
copy starts before `ocean restore --use` has finished it.

Delete the `replaced-` and `restored-` folders yourself when you no longer need
them.

`ocean restore --use` does not work when the data and the copies are on different
disks. Then, and without the `ocean` program, stop the daemon as above and do it by
hand. Move the present folder away and do not unpack a copy over it, because an old
`rooms.db-wal` damages another `rooms.db`.

```bash
copy=~/.local/state/ocean/copies/ocean-rs-<code>/<number>-<time>
mv ~/.config/ocean-rs ~/ocean-rs-before
cp -Rp "$copy" ~/.config/ocean-rs
gunzip -r ~/.config/ocean-rs
```

Then bring back what a copy leaves out, such as logins, extensions, links and
`chrome-profile`, from `~/ocean-rs-before`. When `OCEAN_DB_PATH`,
`OCEAN_TITLES_DB_PATH`, `OCEAN_AGENTS_DIR`, `OCEAN_ASSISTANTS_DIR` or
`OCEAN_SKILLS_DIR` is set, move that item to its place; `room-attachments` belongs
beside `rooms.db`.

For a single file, `gunzip -c "$copy/ocean.toml.gz"` prints it.

### Second disk

The copies do not help when the disk itself breaks. To have the newest one on
another disk as well, name a folder there in `<config_dir>/ocean.toml`, a separate
one for each Ocean, and restart the daemon.

```toml
[copies]
second_disk = "/Volumes/Backup/ocean"
```

Once a day (UTC) the daemon writes `ocean-<date>.tar` there, with its SHA-256 in
a file beside it, and keeps the newest 14. Until the next day begins, the disk may
be disconnected. After `tar -xf`, the folder in the file is a copy like the
others, except for one thing: such a disk may not protect its files, so the keys
of shared rooms are not in it. After a restore those rooms are there but not
connected, and need a new invitation. Everything else, such as your chats, can be
read by whoever has the disk.

On macOS and Linux the daemon refuses a folder on the disk of the system or of
the data. That is how it notices that the second disk is not connected.

### Codes for what is wrong

`problems` in `/health` and `GET /v1/status` has a code for each thing that needs you,
and the daemon log has the reason. A code disappears after the next round, or the next
look at the disk, that finds nothing wrong. A mistake in `[copies]` is in
`settings_problems` instead. `messages` in `GET /v1/status` has a sentence for each of
both kinds. The terminal counts them in its bottom row, where `/status` shows the
sentences, and the web app shows them above the chat, but not on a connected device.

| Code | Meaning |
|---|---|
| `copy-failed` | There is no new copy, or something in it could not be read and has its last good version; `last-check` names it. Together with `second-disk-failed`: that disk stopped answering while today's file was written, and the copies wait for it. The older copies stay. |
| `disk-low` | Less than 5 GB are free, so only one copy a day is made; see [Disk space](#disk-space). |
| `storage-limit` | What Ocean deletes by itself needs more than its limit, and the rest of it cannot go yet. |
| `usage-not-saved` | What requests to models have used is not written down; see [What requests use](#what-requests-use). |
| `delete-guard-broken` | Bash refuses every command; see [When it is `broken`](#when-it-is-broken). |
| `second-disk-failed` | Today's file is not on the second disk: it is not connected, it does not answer, it is full, or the folder is on the disk of the system. |

### Databases from a newer Ocean

`rooms.db`, `memory.sqlite` and `titles.db` carry a version number. A daemon that
finds a higher one than it knows names the file and does not start, because it
could damage the data. Start the newer daemon again, or put back a copy from
before the update.

A newer Ocean can also put something into a copy that an older one does not know.
`ocean restore --use` names it and leaves it in the copy.

An Ocean from before #2698 reads the chats of a newer one, but shows two things in
them as plain text: the line `[workspace: ...]` in front of a message, and steps of
found tools under the name `call_tool`. Nothing in the chats is damaged, and a newer
Ocean shows them as they should be again.

## Search engine

The `grep` tool searches with the engine `classic` by default. Start the daemon
with `OCEAN_SEARCH_ENGINE=native` to search with `ocean-search` instead. From 256
files on, each search then reads four at a time; `OCEAN_WALK_WORKERS` sets
another number. To go back, start the daemon without `OCEAN_SEARCH_ENGINE`. Any
other value, and `native` on Windows, logs a warning and leaves `classic` in
place.

Both engines have the same limits and follow the same ignore rules. `native`
differs in this:

- The agent's tool has four more options: `glob` searches only the files that
  match it, `context` shows up to 20 lines before and after each match,
  `ignore_case` ignores case, and `output` lists files or counts matches instead
  of showing lines. The tool's description asks the agent to use it instead of
  `rg` or `grep` in the shell. A switch of the engine therefore changes the start
  of every prompt once, at the restart, and never while the daemon runs.
- Paths inside the session folder are shown relative to it.
- One line below the matches counts the links to files, binary files and files
  over 4 MiB that were skipped.
- Matches come in path order, not in the order in which the disk lists files.
- Links to files below the searched folder are not searched.
- `.git` folders below it are not searched, even when an ignore rule asks for
  hidden files. You can still name one as the path.
- Text in an older encoding than UTF-8 is searched, and a byte-order mark no
  longer hides a match at the start of a file.
- A folder with more than 250,000 files is refused, with the advice to search a
  narrower one.

Every `grep` result names its engine in the event stream, as `search.engine` in
`result.metadata_json`. For `native` the number of files searched and the reasons
for skipping others stand next to it.

## Disk space

`ocean doctor` names everything that Ocean has on the disk. `GET /v1/status` has the
same without folders, from the last look of the daemon: it takes one 20 seconds after
it starts and then every hour, slowly and beside its work. `all_right` there is `true`
when `problems` and `settings_problems` are empty.

These kinds are deleted by Ocean itself:

| Kind | Deleted |
|---|---|
| [Copies](#copies) of the data | after 14 days, most of them earlier |
| [Undo record](#undo-record) | after 14 days, earlier above 2 GB |
| Output of [commands in the background](SESSION_MESSAGES.md#jobs) | after 7 days |
| Downloads of private browsers | after 7 days |
| Private browsers | when they close, or at the next start after a crash |
| Long results of tools (`artifacts`) | after a day |
| What Ocean learned of your [code](#starting-code) | after 30 days without use |
| Programs of the updater, and their source (`~/.local/share/ocean-daemon`) | by the updater, all but the newest four programs |
| Build of the updater (the `target` folders in that source) | when the limit is reached |
| Logs | beyond 120 MB |

Together they may take up 10 GB. When they need more, the daemon deletes the build of
the updater; the next update starts from the source. If that is not enough, everything
older than 7 days goes, then 3 days, one day, 6 hours and one hour, and it stops as
soon as the rest fits. The build stays while an update runs, or when it cannot be
deleted. Nothing else goes for it then: `problems` has `storage-limit` until a later
look deletes it. If the code stays although no update runs, the daemon log has the
reason. The lock of an updater that was killed goes with the updater's next run, or after a day
when no program is named in it. What was
written to the undo record less than an hour ago gives its space back an hour later.
Another limit, in GB, goes into `<config_dir>/ocean.toml` and counts from the next start:

```toml
[storage]
limit_gb = 40
```

The limit never deletes the newest copy, what the last day changed in the undo record,
a job that runs or whose result its chat has not read, or files that Ocean did not
make. All other data, such as chats, notes, rooms with their files, agents and
[what requests use](#what-requests-use), does not count and is never deleted for it. If that leaves too much, `problems` in `/health` has
`storage-limit`. There is no limit, and nothing is deleted for it, with a mistake in
`[storage]`, with a name of a section that Ocean does not know and no `[storage]`
beside it, and while the file is not TOML.

Several Oceans with one state folder share the undo record, the downloads, the logs, what
they learned of your code and the updater's folders. Each counts them in full, so the
smallest limit applies to them.

Below 5 GB of free space `problems` has `disk-low`, and Ocean makes only one copy a day
instead of one every 15 minutes. `ocean-daemon --copy-now` still makes one at once.

What you can delete yourself: single chats, the `replaced-` and `restored-` folders of
[`ocean restore`](#put-a-copy-back), and the copies of an Ocean that is gone. The
browser pool with its virtual machine, which can take up 60 GB, and the models of the
Whisper server go with `ops/install-browser-pool.sh --uninstall --purge` and
`ops/install-whisper-server.sh --uninstall --purge`. Only their usual folders and the
updater's own one are looked at, not those that `COLIMA_HOME` or `OCEAN_UPDATE_REPO`
name.

## How files are saved

The tools that edit files save a file whole or not at all, and a rename in many files in
all of them or in none. The new text waits in a file beside the old one, whose name begins
with `.ocean-save-`, and takes its place in one step. When somebody else changed the file
meanwhile, their text stays and the agent is told to read it again.

If Ocean or the computer stops in the middle, each file is still whole, except one that
Ocean had to write in place (see below), but of several that belong together some can have
the new text and others the old one. A file that waited can stay behind. It is not part of
your project. After ten minutes Ocean removes it: when it saves something in that
folder again, or, in a Git project with an [undo record](#undo-record), at the next change
or ten minutes after its next start. You can delete it too.

Rights, owner and extended attributes stay as they are. A file with several names (hard
links) is saved under one of them, and the agent is told so. If a folder takes no new
files, or a file belongs to somebody else, Ocean writes into the file itself. It keeps the
old text in the temporary folder meanwhile, but a crash at that moment can leave a part of
the new text in the file. On Windows a saved file has the rights that its folder gives.

## Undo record

Ocean keeps a private record of what every turn changes in a project, so that a
turn can be taken back.

Before and after each tool call that may write files, and around each launch of
Grok, Cursor or Antigravity, Ocean copies the project folder into a Git
repository of its own below `~/.local/state/ocean/undo` (`$XDG_STATE_HOME/ocean/undo`
when that is set). Only the owner can read this folder. All worktrees of a
project share one repository there.

Recording only reads the project. Its branch, staging area, files, reflog and
hooks stay as they are, and no hook, filter or file monitor that it or your Git
settings name is run.

These are not recorded:

- Folders outside a Git repository, the home folder, folders with credentials and
  the daemon's own folders.
- Projects with more than 50,000 files or 2 GB.
- Factory turns, because their worktrees are thrown away.
- What a [job](SESSION_MESSAGES.md#jobs), or a program that a command left running,
  writes while no tool call runs. The record of a call ends when its command goes on
  in the background. What the job writes during a later call of the same chat counts as
  the work of that call. For other chats a file that changes while a job runs in the
  project is shared, until the daemon restarts.
- What changes while a tool only waits, for a person or for a helper, or works on
  another machine or device.
- Anything on Windows, or when the daemon does not know the home folder (`HOME`).

These files are left out of the copies, so they do not come back:

- Files that Git ignores, unless the project tracks them.
- Files larger than 32 MiB.
- Files with credentials, such as `.env`, `auth.json` and `*.pem`, tracked or not.
- Repositories inside the project, submodules included.
- Files that Ocean may not read.

A plan names those that the turn created or deleted. It also names a file with
credentials or a file over 32 MiB when the turn wrote it.

On a disk that ignores case, as on most Macs, a rename that only changes the case
of a name is not recorded.

A tool waits until the copy before it is made. The first copy of a large project
can take several seconds, later ones much less. After 30 seconds the tool runs
without a record. It also does when Git is missing or the disk is full.

The record is kept for 14 days. If it needs more than 2 GB, or all of Ocean more than
its [limit](#disk-space), older turns go sooner, but what the last day changed always
stays. The daemon cleans up ten
minutes after it starts and then once a day. So a file that you delete from a
project stays in the record for about two weeks. To erase the record at once,
stop the daemon and delete the `undo` folder.

### Take a turn back

Type `/rewind` in the terminal, pick a turn and press Enter to see the plan. Enter
again carries it out. The turn need not be the last one, and later turns stay as
they are. `/rewind` in the web app shows the same, but not on a connected device. Other
clients use `GET /v1/sessions/{id}/changes` and
`POST /v1/sessions/{id}/undo`: without a `digest` the second one only returns the
plan, with the plan's `digest` it carries out exactly that plan. When a file of the
plan has changed meanwhile, it answers 409 and writes nothing.

- A file that nobody touched after the turn becomes what it was before. A file
  that the turn created is deleted.
- When somebody edited other lines later, only the turn's own changes go.
- When the same lines were edited later, or a file that is not text, the file is
  left alone. So is a file that another chat may have changed at the same time, for
  example when both edited it at once, and one from a call during which Ocean
  stopped. The plan names each with the reason.
- Commits, databases, everything outside the project and anything already sent
  stay. An undo never touches the project's branch or staging area.
- A deleted file comes back with the usual permissions, because Ocean records only
  whether a file can be run. If only you could read it, set that again.
- What you change by hand while a command or an outside program of the turn runs
  counts as a change of the turn, because Ocean cannot tell the two apart. Look
  for such files in the plan. The same goes for what a command of a chat in
  another folder writes here. The edit tools of such a chat do name their files.
  A tool of an MCP server counts like a command, because Ocean cannot know whether
  it writes files.
- A chat that still works cannot be taken back. Other chats may go on.

The undo is a turn of its own in the list, so `/rewind` can take it back too. The
next prompt of the chat tells the model which files changed.

## Project instructions

Ocean loads native `AGENTS.md` from the turn directory up to the nearest Git
checkout root. A nested repository or linked worktree has its own root. For a
directory outside Git, the turn directory is the root. An `.ocean/AGENTS.md`
file applies when the turn runs within that `.ocean/` subtree.

Automatic ancestor imports of `CLAUDE.md` and `.pi/instructions.md` have
ended. Move shared instructions into the appropriate `AGENTS.md`, or enable a
named fallback in the operator's daemon `<config_dir>/ocean.toml`.

```toml
[[project_compatibility]]
root = "/absolute/canonical/path/to/worktree"
sources = ["claude"] # eligible fallback is CLAUDE.md
```

Use the physical checkout path from `pwd -P` at the workspace root on Unix.
On Windows, use the canonical extended path (for example
`'\\?\C:\src\worktree'` as a TOML literal string). Give each worktree its own
entry and list each source once. The `codex` source enables
`AGENTS.override.md`. A directory's `AGENTS.md` takes precedence over both.
If both enabled fallbacks exist in a directory without `AGENTS.md`, Ocean
skips that directory's imports and logs the two source names. Pi guidance
can be migrated to native `AGENTS.md`.

In a Git checkout, an agent also gets the rules of the folders below or beside
the turn directory when it reads or writes a file there: the parts of their
instruction files that name the file or its folder, each once in a chat, and
again after a summary. If no part names it, the agent is told that the file with
the rules exists. Ocean sends about 1,500 tokens of rules at most before each
answer, less to a model with a small window, and the rest before the next one.
Files that Git ignores, `node_modules` and nested repositories bring no rules.

Remove a source or its entire entry to revoke it for subsequent turns,
including resumed sessions. Invalid daemon configuration disables
compatibility imports while native guidance remains available. Project-local
settings and project registration do not grant compatibility trust.

## Saved notes

An agent saves what later chats should know with `retain` and looks for it with
`recall`. A note belongs to the project of the chat, and every working copy of a
repository is the same project, by the address of its `origin`. When you have registered
one copy, the others use its notes too, and when you have registered several, each has its
own. A folder of the repository or a worktree that you register is a project by itself,
and its notes stay apart from those of the rest. With `personal: true`,
or from a folder that belongs to no project, it is one of your own and counts in every
project. The notes of a room stay in the room.

The first message of a chat tells the agent up to five notes that fit your question,
with their chat, client, commit and age, as information and not as orders. A note that
nobody used for half a year, or that names a file that is gone, comes last and says
"check this".

What a chat that stays on your own computers saves or changes, only other chats that stay
there find, and so it is with the lessons of a job on a local model. `/memory` says so
beside such a note.

`/memory` in the terminal lists your own notes and those of all projects, and searches
them while you type. After ↑ or ↓, `x` forgets the chosen note once you say yes: no chat
is told of it again, but old chats and backups still have its text. `/memory add <note>`
saves one for the project of the terminal's folder, and `/memory add --personal <note>`
for every project. When a note says nearly the same already, nothing is saved and that
one is shown. Adding and forgetting need the owner's key, so they work only in a terminal
on the computer that Ocean runs on. Connected devices neither see nor change the list.

A job of AgentsWorld can look for notes but not save or change any, because nobody has
looked at its work yet. It may end its last message with up to three lines that begin with
`lesson:`. They wait where nobody finds them, `/memory` included, until AgentsWorld says
what became of the work (`POST /v1/memory/outcome`). When it was merged, they are notes of
the project like others and say so, unless one says nearly the same already. When it was
dropped, or taken back after the merge, no chat is told of them, or no longer. The job's
own chat hears of it too, in case somebody goes on there. Without that word from
AgentsWorld a lesson waits forever.

A repository keeps its notes when you register it as a project, give it another
`origin` or move it on the same disk. Notes from then on belong to the new project. The
same holds for a folder that you register: its chats keep the notes that they could use
until then.
Another copy with the new address does not get the older ones, because Ocean cannot
tell a renamed repository from a new one that began as a copy. Neither does a copy that
you make by hand or restore from a backup after the change, nor a repository on
Windows. If you remove the project of a folder that is not a whole repository, its chats
lose the notes of that project too, unless another project is registered for the same
folder: then they keep what they could use. `/memory` still has them all, as notes of "an
earlier project" when nothing else tells its name.

A repository without an address is known by its folder, for notes as for projects. So
another one without an address in the same folder has the same notes.

For some folders an Ocean from before 2026-12-26 took another project: the newest one when
several are registered for the same folder, and that of a folder above a linked worktree
before that of its main checkout. The chats in these folders still find what those projects
had when a newer Ocean first opened the file, as long as the projects are registered.

To know whose notes a chat uses, Ocean looks at its folder and at those of all registered
projects. One that says nothing for 3 seconds, because its disk does not answer, is left
out until it does. Only the first to ask wait for it, projects on other disks lose
nothing, and you can remove the one there. A turn that you start in such a folder waits,
with its hooks, until the disk answers, and you can stop it meanwhile. A disk may need a few
seconds to wake up. After ten, the terminal and the web app say that it does not answer, and
after ten minutes the turn counts as silent, for the
[`Notification` hooks](HOOKS.md#events) and in `GET /v1/running`. An editor says so once, and
`ocean prompt` says nothing.
An agent of a room does not wait for more than these ten seconds: the room is told that its
agent cannot work because the disk with its folder does not answer. Ask it again once the
disk does; a schedule tries again at its next time. Nor can such a folder be given to a room.
A tool of a running turn that would work there, or names a file there, ends with
`the disk with this folder does not answer`, and the model reads that. So does everything
else that asks about such a folder, such as the changes of a chat, taking a turn back, its
rules, the folder picker and a new project: the first one after ten seconds, the others at
once. A file there that is only linked from a folder elsewhere, or that a chat elsewhere
wrote, takes nothing else away from that folder: the changes of that chat leave the file out
and say so, and so does its handover. When the disk stops answering in the middle of taking a turn back, that waits for
the disk, because it must not end half done. Ocean itself
starts, works in other folders and stops as always. Its log names the folder. Only a shell
command that names a file there runs until its time limit.
When the disk stops answering during a turn, its agent still finds notes, but none says
that a file is gone, and a note or a lesson that is saved then does not remember its
files. If you register or remove a project meanwhile, its chats may not keep the notes
that they could use.

An older Ocean opens the file, and what it saves or changes is found later, unless it is
in one of these folders. It shows a chat only your own notes and those of registered
projects, and it does not know which ones are only for chats that stay on your own
computers.

## Skills

A skill is a folder with a `SKILL.md`, or a `skill.yaml`, that says how to do
something. Ocean finds yours in `skills` in the config folder (`OCEAN_SKILLS_DIR`
names another one) and in `~/.agents/skills`, `~/.claude/skills`,
`~/.codex/skills` and `~/.spawner/skills`. A link counts when it leads to the
folder of a skill. A file gives the name as `name:` or `skill:`, or else in its
first heading.

A project's own skills count when you trust the project: with an entry for it in
`[[project_compatibility]]`, `skills` counts, and with the source `codex`,
`claude` or `opencode` also `.agents/skills`, `.claude/skills` or
`.opencode/skills`. `/rules` in the terminal offers to write that entry, for the
owner on the same computer. The entry also enables what the source stands for
above. A project cannot use links for its skills.

If a prompt names a skill, the agent gets a line such as
`skill://docker: when to use it` with the message: at most three, each once in a
chat and again after a summary. It opens one with `read skill://docker` and
another file of that folder with `read skill://docker/setup.md`. Nothing outside
the folder opens that way, and a skill is text that grants no rights. Of a job
from AgentsWorld only the task between `<!--task-->` and `<!--/task-->` counts; a
job without these marks gets no hint. `OCEAN_LONGHOUSE_PREPARE=0` turns the hints
off.

If several skills have the same address, the project's counts first, then
Ocean's, then those in `.agents`, `.claude`, `.codex` and `.spawner`. The daemon
looks for changes every minute and before it opens a skill. A file that it cannot
use is named once in its log, and in the `diagnostics` of `POST /v1/skills/query`.

## macOS supervised daemon

The supported service is `dev.risingtides.ocean-daemon`.

Before installing, make cleanliness and synchronization explicit operator preconditions:

```bash
git fetch origin
test "$(git branch --show-current)" = main
test -z "$(git status --porcelain)"
test "$(git rev-parse HEAD)" = "$(git rev-parse origin/main)"
./ops/install-ocean-daemon.sh
```

The installer itself refuses a non-`main` branch, builds release code, installs the plist, and bootstraps launchd with a neutral working directory. It does not prove that `main` is clean or synchronized with `origin/main`; the preflight above does.

After a reviewed code change has merged to `main`:

```bash
git fetch origin
git merge --ff-only origin/main
cargo build --workspace --release
curl -fsS http://127.0.0.1:4780/metrics | \
  awk '$1 == "ocean_turns_in_flight" { print }'
launchctl kickstart -k "gui/$(id -u)/dev.risingtides.ocean-daemon"
curl -fsS http://127.0.0.1:4780/health
```

Wait for `ocean_turns_in_flight 0` before restarting. Restart only the named
LaunchAgent; do not use a broad `pkill`.

A command that goes on in the background as a [job](SESSION_MESSAGES.md#jobs) survives a
restart, with all that it prints. So does another process that an agent left in the
background, such as one of a factory turn. But if that one prints to the log that Ocean
keeps for it, and not to a file of its own, nobody reads its output any more: it gets
an error when it prints, which ends most programs.

Inspect service state and logs:

```bash
launchctl print "gui/$(id -u)/dev.risingtides.ocean-daemon"
tail -n 200 ~/.local/state/ocean/logs/daemon.log
```

If the daemon does not start, its reason is in `/private/tmp/ocean-daemon.log`.

Use the actual plist/script paths if local configuration differs; the tracked
installer and `ops/README.md` are authoritative.

## Rooms and federation

Rooms are daemon-local by default: a room, its transcript, roster and artifacts
live in `rooms.db` in the config dir (`OCEAN_CONFIG_DIR`, else
`$XDG_CONFIG_HOME/ocean-rs`, else `~/.config/ocean-rs`; `OCEAN_DB_PATH`
overrides the full path). The files that people attach are in the folder
`room-attachments` beside `rooms.db`, which has only their names and sizes.
Federation is what lets a room span daemons: invites,
the Bedrock room stream, and the container workspace lane.
`OCEAN_FEDERATION_URL` enables transport for rooms that already hold a Bedrock
credential; `OCEAN_FEDERATION_OWNER_TOKEN` separately lets this daemon bootstrap
an existing Local room as its Bedrock owner. Missing the owner token does not
disable existing credentialed rooms or invite redemption. Missing or invalid
transport configuration moves credentialed non-revoked rooms to `recovering`;
revoked rooms remain revoked. As of 2026-09-01 the tracked plist carries neither
variable, so the operated daemon cannot bootstrap Local rooms and cannot run
transport for any credentials already in `rooms.db`. The mechanics are in
`OCEAN_RUNTIME_OPERATOR_GUIDE.md` under "Federated-room
Bedrock bridge"; this section is the operator's order of operations. The
tracked completion state is the Ocean Rooms section of `../ROADMAP.md`; the
Phase 1 rollout gates remain authoritative in
`specs/2026-08-25-ocean-rooms-phase1-room-agent-authorization-manifest.md`.

### Enable federation

1. Bedrock must be reachable over HTTPS at its origin with its federation
   schema applied: `npm run db:check` there must report `roomMembersReady`
   and `roomComputeReady`, and `operatorRoomsReady` once ocean-bedrock #117 is
   deployed. Production today is `https://ocean-bedrock-production.up.railway.app`.
2. Mint the daemon's owner bearer on Bedrock. Today that is an admin token
   (`npm run token:create` there); Bedrock's own handoff warns that path scopes
   do not constrain an admin token, so it is full-instance authority, and
   ocean-bedrock #117 adds the operator path that will replace it. Treat the
   value as a production secret.
3. Install a supported untracked owner-only login loader for the supervised
   daemon. It must set:
   - `OCEAN_FEDERATION_URL` — the Bedrock origin, nothing after the host.
   - `OCEAN_FEDERATION_OWNER_TOKEN` — the bearer from step 2.

   The loader must read the bearer from an owner-only (`0600`) file or Keychain
   item, call `launchctl setenv` for both values on every fresh GUI login, and
   complete before the daemon's `RunAtLoad` start. Neither the tracked template
   nor the rendered plist may contain either federation value. The repository
   does not ship that loader yet, so production enablement stops here: do not
   substitute a manual edit of either plist.
4. Once that loader exists, use its reviewed install/activation procedure after
   turns drain. It must lint every plist before stopping the healthy daemon,
   inject the variables without printing or recording the bearer in shell
   history or logs, and use the guarded `bootout` → wait → `bootstrap` → `enable` →
   `kickstart` sequence from `ops/install-ocean-daemon.sh`. Stop if any custody,
   ordering, teardown, bootstrap, or health assertion fails.
5. Verify, in this order. First the revision:

   ```bash
   curl -fsS http://127.0.0.1:4780/health
   ```

   Then bootstrap one existing Local room as its Bedrock owner by minting an
   invite from the surface's room invite control, or by POSTing
   `/v1/rooms/persistent/<key>/invites` with the body the operator guide
   documents; the response is the only place the invite code and `onboard_url`
   appear. Then read the room's access state:

   ```bash
   curl -fsS "http://127.0.0.1:4780/v1/rooms/persistent/<key>/snapshot?before_seq=18446744073709551615&limit=1"
   ```

   `access.state` must move from `connecting` to `live` within one reconnect
   interval. A `recovering` that never turns `live` means the origin was
   rejected, the token is invalid, or Bedrock is down; the daemon moves every
   credentialed room there on bad configuration rather than leaving stale
   `live` chrome. Then post a message in that room: it answers 202 and reaches
   the transcript only when Bedrock's ordered stream confirms it, and the
   snapshot's `outbox` must drain to empty.
6. Record the verification in a new `events/` file with the daemon revision and the
   room key, as the 2026-08-31 install entry did. The runbook is not evidence
   that federation was enabled; keep that operational state explicit in the
   Ocean Rooms roadmap or its accepted successor contract.

### The workspace lane

The daemon proxies a federated room's Bedrock workspace under
`GET|POST /v1/rooms/persistent/{key}/workspace/{leaf}` with the room's own
credential, so no browser ever holds the bearer. It needs the room to be
federated (a credential in `rooms.db`) and Bedrock to run a compute driver with
its runtime Worker deployed. Bedrock's typed refusals (`workspace_absent`,
`repo_unbound`, `federation_unavailable`) are relayed as states, not errors.
Owner verbs (provision, destroy, repo bind and unbind, secrets set) forward
only for the actor that resolves to the credential's own principal. CI pulls
need a `GH_TOKEN` room secret set through `secrets/set`; Bedrock returns no
secret value on any route.

### Reading the bridge

`/metrics` carries these room series:

- `ocean_rooms_by_access_state{state}`: open rooms in each access state
  (`local`, `connecting`, `live`, `recovering`, `revoked`). `live` is caught up,
  `recovering` is replaying from the durable cursor or misconfigured, `revoked`
  means this principal's membership was removed and nothing is writable.
- `ocean_room_outbox_pending{room}` and `ocean_room_outbox_failed{room}`: rows
  that wait to be sent or that failed, for every open room (0 when empty).
- `ocean_room_outbox_oldest_pending_seconds{room}`: age of the oldest pending
  row of the room, 0 when it has none. A row that ages while the state is
  `live` means the sender is not being confirmed; the ordered SSE stream is the
  only confirmation rail, a ledger 201 never is. Rows that already waited when
  the daemon first ran this version count from that upgrade.
- `ocean_room_federation_reconnects_total`: reconnects the bridge scheduled
  since the daemon started, after any connection to a shared room ended. A
  count that keeps rising means a room cannot hold its connection.
- `ocean_room_metrics_failures_total`: scrapes where the room projection could
  not be read; the room gauges are left out of such a scrape.
- `ocean_room_database_waiting_seconds` and `ocean_room_database_running_seconds`
  (`call="read"|"write"`): time that calls waited for the room database and used it.

The snapshot's `access.state` and `outbox` carry the same signals per room.
Beyond them:

- The daemon log (`~/.local/state/ocean/logs/daemon.log`) carries the bridge's
  reconnects and refusals under the `room_federation` module; jittered
  reconnects cap at 60 s.
- Presence follows the SSE lease: a disconnect downgrades every projected
  member to Unavailable in the same access commit.

### Rollback

Remove the two variables from the protected loader source, have that loader
clear only those named variables from the per-user launchd domain, then repeat
its guarded restart procedure. Never edit either daemon plist. Local rooms are
untouched; credentialed rooms sit in `recovering` with honest chrome; nothing
is deleted. Restoring the protected values through the loader resumes from the
persisted cursor.

### rooms.db migration rehearsal

The Phase 1 manifest's rollout gate 4 asks for a migration rehearsal on a real
**pre-Phase-1 schema**, including rollback. The 2026-08-31 rehearsal in
`events.md` was useful but does not close this gate: its `rooms.db` source had
already been opened by Phase 1 and already carried the additive
`room_agent_bindings` and `room_agent_decisions` tables (both empty). The
downgrade portion exercised the memory migration and proved that an older
daemon ignored those empty additive tables; it did not prove that the candidate
creates the room-agent tables from the pre-Phase-1 schema or that rollback
restores a database without them. The gate remains open until a new
`events/` file records the proof below. Procedure:

1. Prefer a retained transactionally consistent backup taken before the Phase 1
   cutover. If none exists, reconstruct the old schema only in an isolated
   online backup of the live database: first require both Phase 1 tables to be
   empty, then drop `room_agent_decisions` before `room_agent_bindings`. Stop if
   either table contains data; that copy cannot honestly stand in for a
   pre-Phase-1 source. Create isolated config roots for both halves of the
   rehearsal; the candidate must not inherit live `titles.db`, extension
   projects, observatory, or any other daemon state:

   ```bash
   rooms_rehearsal_dir="$(mktemp -d /tmp/ocean-rooms-rehearsal.XXXXXX)"
   mkdir -p "$rooms_rehearsal_dir/candidate-config" "$rooms_rehearsal_dir/rollback-config"
   running_ocean_db_path="<OCEAN_DB_PATH from the running launchd job, or empty>"
   running_ocean_config_dir="<effective OCEAN_CONFIG_DIR or resolved default>"
   if [ -n "$running_ocean_db_path" ]; then
     live_rooms_db="$running_ocean_db_path"
   else
     live_rooms_db="$running_ocean_config_dir/rooms.db"
   fi
   test -f "$live_rooms_db"
   sqlite3 "$live_rooms_db" ".timeout 10000" \
     ".backup '$rooms_rehearsal_dir/candidate-config/rooms.db'"
   test "$(sqlite3 "$rooms_rehearsal_dir/candidate-config/rooms.db" \
     "SELECT coalesce(sum(rows),0) FROM (SELECT count(*) AS rows FROM room_agent_bindings UNION ALL SELECT count(*) FROM room_agent_decisions);")" = 0
   sqlite3 "$rooms_rehearsal_dir/candidate-config/rooms.db" \
     "DROP TABLE room_agent_decisions; DROP TABLE room_agent_bindings;"
   test "$(sqlite3 "$rooms_rehearsal_dir/candidate-config/rooms.db" \
     "SELECT count(*) FROM sqlite_master WHERE type='table' AND name IN ('room_agent_bindings','room_agent_decisions');")" = 0
   sqlite3 "$rooms_rehearsal_dir/candidate-config/rooms.db" "PRAGMA quick_check;"
   sqlite3 "$rooms_rehearsal_dir/candidate-config/rooms.db" \
     ".backup '$rooms_rehearsal_dir/pre-upgrade-rollback.db'"
   sqlite3 "$rooms_rehearsal_dir/pre-upgrade-rollback.db" "PRAGMA quick_check;"
   ```

   Resolve both placeholders by reading only the named non-secret path values
   from their protected source or, when they live in the rendered daemon plist,
   with targeted `plutil -extract EnvironmentVariables.OCEAN_DB_PATH raw` and
   `plutil -extract EnvironmentVariables.OCEAN_CONFIG_DIR raw` reads. Never run
   `launchctl print` to discover them: that dumps the whole environment and can
   expose the owner bearer. Use `OCEAN_DB_PATH` first; only when it is absent may
   the source fall back to `rooms.db` under the daemon's effective config dir.
   Replace the angle-bracket placeholders before running the command, and
   require both `quick_check` calls to print `ok`. When
   a retained pre-cutover backup exists, use SQLite's backup API to seed
   `candidate-config/rooms.db` from it, require the `sqlite_master` absence
   query above to return zero, and do not run either the row-count query or the
   two `DROP TABLE` statements: a genuine pre-Phase-1 database has no such
   tables to count. The row-count query belongs only to reconstruction from a
   current database, while its tables still exist and must be proven empty
   before they are dropped.
2. Resolve the exact candidate and previous immutable artifacts under
   `~/.local/libexec/ocean-daemon/`. The rollback artifact must be a revision
   from **before Phase 1**, not merely the artifact preceding the current
   release. Verify both are executable and run the candidate on a spare
   loopback port from the neutral rehearsal directory. Both the candidate and
   rollback binaries refuse to run from any Ocean repository worktree;
   `OCEAN_UNSUPERVISED=1` bypasses the loaded-supervisor guard, not the cwd
   guard.

   ```bash
   candidate_bin="$HOME/.local/libexec/ocean-daemon/ocean-daemon-<candidate-rev>"
   previous_bin="$HOME/.local/libexec/ocean-daemon/ocean-daemon-<pre-phase1-rev>"
   test -x "$candidate_bin" && test -x "$previous_bin"
   (cd "$rooms_rehearsal_dir" && \
     env -u OCEAN_FEDERATION_URL -u OCEAN_FEDERATION_OWNER_TOKEN \
       -u OCEAN_TITLES_DB_PATH -u OCEAN_PLUGINS_DIR \
       XDG_STATE_HOME="$rooms_rehearsal_dir/state" \
       OCEAN_CONFIG_DIR="$rooms_rehearsal_dir/candidate-config" \
       OCEAN_DB_PATH="$rooms_rehearsal_dir/candidate-config/rooms.db" \
       OCEAN_BIND=127.0.0.1:18791 OCEAN_UNSUPERVISED=1 \
       "$candidate_bin")
   ```

   Keep this process in its own terminal. `XDG_STATE_HOME` keeps the
   [copies](#copies) that it makes of the rehearsal data, room tokens included,
   inside the rehearsal directory. Only the copied `rooms.db` enters the
   isolated config root; no production config file is imported. Federation,
   title-database, and plugin-directory overrides are explicitly removed from
   the rehearsal process even if the operator shell exported them, so copied
   credentials, pending outbox rows, or pending redemptions cannot contact
   Bedrock, open the live title registry, or launch production plugins. A turn
   with a `message_id` that was running when the copy was made ends as
   `interrupted` in the copy. The candidate never resumes it, because the saved
   request names the config folder of the daemon that runs the turn.
3. Through the candidate, list rooms and read one snapshot. Before stopping it,
   require SQLite to report both `room_agent_bindings` and
   `room_agent_decisions`; a clean open alone is not migration proof. Record the
   source room/message counts and the post-open table count.
4. Actually exercise rollback. Stop the candidate, restore the untouched
   pre-upgrade backup into the separate rollback config with SQLite's backup
   API, run `quick_check`, then start the **previous** immutable artifact on a
   second spare port with the same unsupervised and isolation controls:

   ```bash
   sqlite3 "$rooms_rehearsal_dir/pre-upgrade-rollback.db" \
     ".backup '$rooms_rehearsal_dir/rollback-config/rooms.db'"
   sqlite3 "$rooms_rehearsal_dir/rollback-config/rooms.db" "PRAGMA quick_check;"
   test "$(sqlite3 "$rooms_rehearsal_dir/rollback-config/rooms.db" \
     "SELECT count(*) FROM sqlite_master WHERE type='table' AND name IN ('room_agent_bindings','room_agent_decisions');")" = 0
   (cd "$rooms_rehearsal_dir" && \
     env -u OCEAN_FEDERATION_URL -u OCEAN_FEDERATION_OWNER_TOKEN \
       -u OCEAN_TITLES_DB_PATH -u OCEAN_PLUGINS_DIR \
       XDG_STATE_HOME="$rooms_rehearsal_dir/state" \
       OCEAN_CONFIG_DIR="$rooms_rehearsal_dir/rollback-config" \
       OCEAN_DB_PATH="$rooms_rehearsal_dir/rollback-config/rooms.db" \
       OCEAN_BIND=127.0.0.1:18792 OCEAN_UNSUPERVISED=1 \
       "$previous_bin")
   ```

   List the same rooms and read the same snapshot through the previous binary;
   room and message counts must match the pre-upgrade backup. Stop it only after
   that read succeeds. This previous-binary read is the rollback proof; merely
   retaining or deleting a backup is not.
5. Record both exact revisions, the pre-open zero and post-open two-table
   results, both `quick_check` results, the room/message counts before candidate
   migration and after rollback, and the two isolated config paths in
   a new `events/` file. Remove the temporary rehearsal directory only after the evidence
   is captured.

### Bedrock ordering this daemon depends on

ocean-bedrock #117 makes Bedrock's `register()` write `room_members.operator_id`,
so Bedrock migration `db/013` must be applied to its production database before
any deploy containing #117, or legacy room registration (the path the owner
bootstrap above uses) answers 500. Bedrock's `npm run deploy:status` and
`npm run db:check` are the checks; this daemon cannot see either.

## Install the TUI

Feature branches must build and test the TUI normally. Installation is a
separate delivery gate: after review and merge, update a clean checkout whose
HEAD is contained in `origin/main`, then run:

```bash
./ops/install-ocean-tui.sh
```

The installer runs the locked release build, publishes an immutable
revision-named artifact under `~/.local/libexec/ocean-tui/`, verifies its ad-hoc
code signature, and atomically updates `~/.local/bin/ocean`. This avoids stale
or untraceable binaries and avoids overwriting a running Mach-O in place.

After installation, run a real multi-second PTY/TUI smoke rather than treating
`--help` as launch proof. A TUI change is not shipped merely because a release
binary exists under a worktree's `target/` directory.

## Verification

Docs-only:

```bash
cargo xtask docs-check
git diff --check
```

Canonical local merge gate:

```bash
cargo xtask ci
```

Build compatibility:

```bash
cargo xtask ci --compatibility
cargo +1.88.0 xtask ci --msrv
```

A pull request runs the checks of `cargo xtask ci` in parallel jobs; the
compatibility and MSRV commands run only locally.

## Recovery rules

- If `/health` fails, inspect launchd state and the daemon log before restarting
  repeatedly. The reason for a failed start is in `/private/tmp/ocean-daemon.log`.
- If the daemon reports a repository cwd, fix the service working directory;
  do not bypass the startup guard with `OCEAN_ALLOW_REPO_CWD=1`.
- If a surface appears stale, compare the daemon revision and client revision;
  session/runtime bugs can affect every client simultaneously.
- If a turn is active, preserve it or wait for it to drain before deployment.
- Roll back by rebuilding and deploying a reviewed known-good `main` revision;
  never mix binaries from an uncommitted checkout.
- If data is lost or damaged, stop the daemon and [put a copy
  back](#put-a-copy-back).
