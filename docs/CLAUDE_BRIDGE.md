# Claude Code & Claude Desktop bridge

> **Status:** Implemented (CLI/TUI engine)
> **Updated:** 2026-12-13
>
> Claude Code runs on Linux, macOS, and Windows. Claude Desktop's
> third-party-gateway profile is only read by the macOS and Windows builds;
> `--claude-app` therefore errors on Linux before it contacts the daemon. The
> macOS/Windows Desktop flow is implemented but not exercised on those hosts by
> this repository's Linux test suite.

`rayu --claude-code` and `rayu --claude-app` point Anthropic's Claude clients at
this machine's Rayu daemon instead of Anthropic. The daemon serves a loopback,
Anthropic-compatible endpoint (the "bridge") that forwards every request to the
Rayu gateway with your own Rayu credential, and answers `/v1/models` from the
daemon's shared Rayu model catalog. Claude Code and Claude Desktop are unchanged;
they just believe they are talking to Anthropic.

## Commands

| Command | What it does |
| --- | --- |
| `/claude-code [restore \| <model>]` | Built-in AI setup command available across **CLI/TUI**, **Desktop App**, and **VS Code Extension**. Configures Claude Code permanently against `https://gateway.rayucode.com/anthropic` using a `RAYU_API_KEY` (zero local proxy; asks whether to paste the key into the current Rayu prompt bar or directly into `~/.claude/settings.json`), launches the local bridge, or restores Anthropic defaults. |
| `/claude-desktop [restore]` | Built-in AI setup command available across **CLI/TUI**, **Desktop App**, and **VS Code Extension**. Separately configures **Claude Desktop** either via the fixed 5-slot local bridge (full Rayu catalog) or permanently against `https://gateway.rayucode.com/anthropic` (Claude-named models only), or restores first-party mode. |
| `rayu --claude-code [-m <model>] [-- ARGS...]` | Start the daemon if needed, pick a Rayu model, exec `claude` with the Rayu bridge as its Anthropic endpoint. `ARGS` are passed to `claude` verbatim. |
| `rayu --claude-app` | Write Claude Desktop's managed third-party profile to point at the Rayu bridge (supporting classic Squirrel/Programs installs, Windows MSIX / Microsoft Store packages, and macOS Spotlight lookup), then open or (after confirmation) restart the app. macOS/Windows only. |
| `rayu --claude-app-restore` | Undo the profile written by `--claude-app` and reopen Claude Desktop. |

`-y`/`--yes` answers the confirmations (install Claude Code, restart Claude
Desktop). The launch flags are mutually exclusive and cannot be combined with a
subcommand.

### Model selection (`--claude-code`)

Precedence: `--model <id>` > the last choice saved in
`<rayu-config-dir>/claude-launch.json` > the catalog's default model > the first
usable row. A `rayu:` prefix is accepted (`--model rayu:<id>` is the same id).
**A non-interactive launch (stdin or stdout is not a terminal) must pass
`--model`**: silently guessing a model for automation would let a bug look like a
successful run. An unknown id fails with the list of models the bridge offers.

### Environment handed to Claude Code

The launcher execs `claude --model <id> [--settings <path>] ARGS...` with a fixed
environment that binds the session to the bridge and prevents Claude's own
provider settings from winning:

- `ANTHROPIC_BASE_URL=http://127.0.0.1:<port>`, `ANTHROPIC_AUTH_TOKEN=<bridge token>`,
  `ANTHROPIC_API_KEY=` (empty).
- `CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST=1` and every `CLAUDE_CODE_USE_*`
  cloud/backend switch emptied.
- `ANTHROPIC_DEFAULT_{OPUS,SONNET,HAIKU}_MODEL` and `CLAUDE_CODE_SUBAGENT_MODEL`
  set to catalog ids (a tier that the catalog no longer lists falls back to the
  selected model).
- `CLAUDE_CODE_MAX_CONTEXT_TOKENS`, `CLAUDE_CODE_MAX_OUTPUT_TOKENS` (capped at
  128k), and `CLAUDE_CODE_AUTO_COMPACT_WINDOW` (only when the model has a context
  window of at least 100k) from the model's catalog row. An explicit user setting
  of one of these is never overwritten.
- Anthropic attribution/reporting/feedback switches turned off, since this
  session never leaves the machine.

The token is passed only through the child's environment; it is never printed or
logged, and it never reaches the settings file.

### `/model` picker lineup

Claude Code builds its `/model` picker from its own built-in aliases plus the
`ANTHROPIC_DEFAULT_*_MODEL` overrides, so on its own it shows Claude's models
and three alias rows — not the Rayu catalog. The launcher instead writes
`<rayu-config-dir>/claude-code-settings.json` (atomically, `0600`, regenerated on
every launch) and passes it with `--settings`:

- `modelPicker.options` lists every usable row from the same catalog
  `/v1/models` serves, in catalog order with the catalog default first (falling
  back to the launch model, then the first row). Each row keeps the Rayu id as
  `model`, the catalog display name as `label` (the id when there is none), and a
  fact line as `description` (`1M context · 64k output`, whichever limits the
  catalog declares). Rows with unusable ids are dropped.
- `modelPicker.replaceBuiltInOptions: true` removes the Anthropic built-ins, the
  gateway-discovered rows, and the three duplicate alias rows.
- `modelSettings.<model>.autoCompactWindow` declares the compaction window for
  each row whose context window is at least 100k (capped at 1M), so switching
  models in the picker moves the compaction boundary with the model.

Requires Claude Code 2.1.242+ (2.1.288+ for the per-model windows). An older
binary gets a single hint to run `claude update` and no settings file. If `claude
--version` cannot be parsed, the lineup is still injected: unknown keys are
ignored by Claude Code, and an unparsable version is more likely new than old.

Claude Code has **no per-model context-window setting**. `CLAUDE_CODE_MAX_CONTEXT_TOKENS`
is global and applies to whatever model the session runs, so the launcher keeps
setting it from the launch model's row only; after a picker switch it is what
Claude Code budgets against. A per-model `[1m]` id suffix is not an option here
(Claude Code sends the suffixed id verbatim, and the Rayu gateway has no such
model), and neither is `behavesAs`/`modelOverrides`, which would make Claude Code
apply an Anthropic model's capabilities to a Rayu model. When the settings file
declares per-model windows, the launcher drops the global
`CLAUDE_CODE_AUTO_COMPACT_WINDOW` so it cannot override them.

`--claude-code -- --settings <file-or-json>` disables this: the user's settings
take precedence over the injected file, so the launcher prints one note saying
the picker was not installed and does not pass its own `--settings`.

The alias overrides below stay in place. When the catalog's tiers collapse to a
single model — which is what a gateway that reports one model for `capable`,
`balanced`, and `fast` does — the three alias rows point at that model, and the
picker lineup is what makes the rest of the catalog reachable.

## Configuration

```toml
[claude_bridge]
# Serve the bridge from the daemon (default: true).
enabled = true
# Loopback port for Claude Code (default: 7644).
port = 7644
# Loopback port for Claude Desktop (default: 7645).
desktop_port = 7645
# Optional Claude Desktop route -> Rayu model overrides,
# e.g. claude-sonnet-5 = "my-rayu-model"
```

Environment overrides (read wherever the config is loaded):

| Variable | Effect |
| --- | --- |
| `RAYU_CLAUDE_BRIDGE_ENABLED` | Enable/disable the bridge (`1`/`true`/`0`/`false`). |
| `RAYU_CLAUDE_BRIDGE_PORT` | Claude Code bridge port (`u16`). |
| `RAYU_CLAUDE_BRIDGE_DESKTOP_PORT` | Claude Desktop bridge port (`u16`). |

Changing any `[claude_bridge]` key requires a daemon restart (`rayu server stop`,
then relaunch): the listeners are created once at startup. `RAYU_CLAUDE_APP_AUTO_MODE=0`
turns off the `autoModeEnabled` profile key without adding a config surface.

The bridge is **not** started by test builds, nor by a temporary/isolated
server (`RAYU_TEMP_SERVER`), so an ephemeral server can never take the shared
7644/7645 ports from your real daemon. A bind failure is a warning in the daemon
log, never a startup failure.

A daemon you start yourself on a private socket (`rayu --socket X serve`) **does**
start the bridge and binds the configured ports. Running a second daemon
alongside your real one therefore needs distinct ports: set
`RAYU_CLAUDE_BRIDGE_PORT` and `RAYU_CLAUDE_BRIDGE_DESKTOP_PORT` in the second
daemon's environment *and* in the environment of any `rayu --claude-code`
launcher that should attach to it, so both sides agree on where the bridge lives.

## The bridge

Two listeners, both bound to `127.0.0.1` only:

- **Code** on `port` — used by `--claude-code`; `/v1/models` advertises Rayu model
  ids.
- **Desktop** on `desktop_port` — used by `--claude-app`; `/v1/models` advertises
  up to five fixed Claude Desktop route slots (`claude-sonnet-5`,
  `claude-fable-5`, `claude-opus-5`, `claude-haiku-4-5-20251001`,
  `claude-sonnet-4-6`), each mapped dynamically to a usable Rayu model and
  labelled with the Rayu name (`rayu_model` names the target), followed by
  usable Rayu models whose own ids contain `claude`. Non-Claude raw ids are not
  listed. Requests for a slot id are rewritten to its mapped Rayu target;
  Claude-named Rayu ids pass through unchanged.

### Daemon keepalive & runtime upgrades

Neither Claude Code nor Claude Desktop holds a Rayu RPC client connection
(`client_count == 0`), so the shared CLI daemon stays available while its
loopback Claude bridge listeners are serving:

- **Listener keepalive:** `Server::spawn_claude_bridge` passes an `Arc<()>`
  handle to each bound loopback bridge listener; while at least one listener is
  serving on the shared CLI daemon, the 5-minute idle monitor defers shutdown.
- **Active-stream upgrade protection:** forwarded `/v1/messages` and
  `/v1/messages/count_tokens` requests acquire a `runtime_activity` reservation
  for the full lifetime of the streaming response body so Desktop and VS Code
  idle runtime upgrades defer until in-flight Claude responses complete.
- **Product isolation:** only the shared CLI daemon (`Product::Cli`) binds
  ports `7644` / `7645` and runs Desktop profile sync; product-isolated daemons
  (`RAYU_PRODUCT=vscode|desktop`) stay off the shared bridge ports.

### Routes

| Route | Auth | Purpose |
| --- | --- | --- |
| `GET /_rayu/claude-bridge/health` | none | Liveness. `204` + `x-rayu-claude-bridge: 1`. Launchers probe it before trusting an existing listener. |
| `HEAD /api/hello` | none | Claude Code's cheap connectivity check. |
| `GET /v1/models` | bridge token | Usable Rayu models with limits, the account's default model, and the opus/sonnet/haiku tier ids. |
| `POST /v1/messages` | bridge token | Forwarded to `{gateway}/anthropic/v1/messages[?query]`. |
| `POST /v1/messages/count_tokens` | bridge token | Forwarded to `{gateway}/anthropic/v1/messages/count_tokens`. |
| anything else | bridge token | `404`. |

Both listeners are reachable by any local process, so the token is the only thing
that authorizes a request:

- The token is `<rayu-config-dir>/claude-bridge.token` — 64 lowercase hex
  characters from the OS CSPRNG, written atomically with `0600`. It is created on
  first use and reused, which is what lets a freshly launched CLI attach to a
  bridge the daemon created earlier. Comparison is constant-time.
- Accepted as `Authorization: Bearer <token>` or `x-api-key: <token>`.
- Every request that is not the two probes above needs it, including unknown paths
  (`/v1/models` and `/v1/messages` return `401` with an Anthropic-shaped error).

### Request checks

- **`Host`** must name this listener on loopback (`localhost`, `127.0.0.1`, `[::1]`
  and the listener's port). A missing or foreign `Host` is `403`. This is the
  DNS-rebinding closure: a page rebound to `127.0.0.1` still sends its own `Host`.
- **Any `Origin`** header is `403`. Native Claude clients never send one; a browser
  must never be able to borrow the bridge token.

### Forwarding

- Upstream is `{gateway_base}/anthropic/v1/messages[?query]` (the same route the
  Rayu provider runtime uses), validated as a safe Bearer destination before the
  credential is attached.
- The bridge token, the inbound `Authorization`/`x-api-key` credentials,
  `cookie`, `proxy-authorization`, `origin`, and hop-by-hop/framing headers never
  reach the gateway. `x-rayu-*` client headers are not forwarded
  either; the bridge sets its own (`x-rayu-client`, `x-rayu-query-source:
  claude_bridge`, request ids).
- `anthropic-*` headers (`anthropic-version`, `anthropic-beta`, ...) are forwarded
  verbatim. `x-claude-code-session-id` is mapped onto `x-rayu-session-id`.
- **Code mode leaves the body byte-identical** unless the model is written with a
  `rayu:` prefix, in which case only the `model` field is rewritten. **Desktop
  mode rewrites only the `model` field** on the five fixed route slots (and
  passes Claude-named Rayu ids through unchanged); `system`, `messages`, and
  every `cache_control` breakpoint are preserved.
- The response (including gateway errors such as context-length errors) is
  **streamed** back chunk by chunk verbatim (SSE pings and early tokens are
  never buffered), and redirects are **not** followed or relayed-to: a 3xx reaches
  Claude as a 3xx, so the Bearer credential can never move to a host we did not
  vet.
- A gateway `401` on an account JWT triggers one refresh and one replay; a 401
  arrives before any body byte, so this cannot duplicate model output. API keys
  cannot be renewed and are not retried.

### `/v1/models` and the shared catalog

The model list comes from the daemon's **process-shared** Rayu catalog cache
(`rayucode-provider-rayu-runtime`'s `bridge_catalog`), the same one behind the
model picker. A fresh cache answers without a network round trip; a stale one is
refreshed, and a failed refresh keeps the last good catalog rather than denying
service. Only rows marked usable are advertised. Without any Rayu credential the
route answers `401` with an authentication error asking you to sign in.

## Claude Desktop profile (`--claude-app`)

Claude Desktop is switched by writing its managed third-party ("3p") profile,
never by editing its inference settings in place:

- A fixed, UUID-shaped deployment profile
  `configLibrary/00000000-0000-4000-8000-0000000072a4.json` named `Rayu`, with
  `inferenceProvider = "gateway"`, `inferenceGatewayBaseUrl =
  http://127.0.0.1:<desktop_port>`, `inferenceGatewayAuthScheme = "bearer"`, the
  bridge token as `inferenceGatewayApiKey`, and `inferenceModels` built from
  `/v1/models`.
- `configLibrary/_meta.json` names the managed profile as `appliedId`, and every
  Claude config tree gets `deploymentMode = "3p"`.
- `--claude-app-restore` removes exactly those keys and the managed profile entry,
  flips `deploymentMode` back to `"1p"`, and leaves unrelated user settings alone.
  Missing or blank files are never created.

Because Claude rewrites its settings while shutting down, the profile is reapplied
after a confirmed quit and before the app is reopened; that reapply is skipped
when the app was merely started.

### Model list

Claude Desktop validates every `inferenceModels` entry's route id as an
Anthropic model (`isLikelyAnthropicModelId`) and rejects non-Anthropic vendor
names (DeepSeek, MiniMax, GLM, GPT, Kimi, Mistral, Qwen, ...) with *"Doesn't
look like an Anthropic model"* — even when `behavesAs` is set. `behavesAs` does
not bypass that check, so Rayu follows Ollama's fixed-slot pattern instead and
writes no `behavesAs`:

- **Five fixed slots (max 5 non-Claude models):**
  1. Explicit `[claude_bridge].desktop_routes` overrides apply first (valid slot
     keys pointing to usable catalog ids; invalid keys or unavailable targets
     are ignored).
  2. `claude-sonnet-5` (listed first, tier `sonnet`, family default) takes the
     account's live default model when free and usable. Desktop starts on the
     first entry and Auto mode's built-in check calls `claude-sonnet-5`.
  3. The remaining free slots (`claude-fable-5`, `claude-opus-5`,
     `claude-haiku-4-5-20251001`, `claude-sonnet-4-6`, and `claude-sonnet-5` if
     there is no default model) are filled dynamically in Rayu catalog order
     from usable non-Claude models. Each slot carries the Rayu model's display
     name as `labelOverride`.
  4. Any additional non-Claude models beyond the five slots are omitted from
     Desktop's list. To pick a different non-Claude model, pin it to a slot with
     `[claude_bridge].desktop_routes` in `config.toml` and restart the daemon.
- **Claude-named passthrough:** usable Rayu models whose ids contain `claude`
  (for example `claude-sonnet-5.5` or `us.anthropic.claude-sonnet-4-6`) pass
  Desktop's validator on their own. They are listed after the five slots under
  their real ids (with `labelOverride` when the label differs from the id and no
  tier), and never consume a slot automatically.
- **Sticky slot persistence:** to stop a gateway catalog reorder from silently
  routing an active Desktop chat to a different model during the profile-sync
  and config-recheck window, the Desktop bridge persists non-default slot
  assignments in `<rayu-config-dir>/claude-desktop-routes.json` (written
  atomically only when assignments change). A saved slot stays pinned while its
  target remains a usable non-Claude model and automatically refills in catalog
  order if that model disappears. `claude-sonnet-5` always follows the live
  account default (or an explicit override), never the saved file. Because slots
  are sticky once full, a brand-new non-Claude gateway model takes a slot only
  when a slotted model disappears or via `[claude_bridge].desktop_routes`; new
  Claude-named models appear automatically.
- **Trade-offs:**
  - **Tier aliases:** `claude-opus-5` and `claude-haiku-4-5-20251001` are filled
    in catalog order rather than from `subagentTiers`, so a Desktop sub-agent
    asking for the `opus` or `haiku` tier gets whichever Rayu model occupies
    that slot (or whichever model you pinned via `desktop_routes`).
  - **Context window:** Desktop assumes the slot's Claude context window (for
    example 1M on Opus/Sonnet 5). A slotted Rayu model with a smaller window
    relies on the gateway's context-length error reaching Desktop unchanged so
    Desktop can compact; the bridge streams gateway errors verbatim.

The daemon keeps this list current: about 30 s after `rayu serve` starts and then
every 5 minutes (the catalog TTL) it rereads the Desktop `/v1/models` and replaces
only `inferenceModels` in the managed profile. It does nothing when the profile no
longer routes Desktop through this bridge (for example after
`--claude-app-restore`), when the catalog read fails or is empty, or on Linux.
Claude Desktop rechecks its configuration every `configRecheckIntervalMinutes`
(default 10), so updates appear without re-running `rayu --claude-app`; a change
Desktop decides needs a relaunch is applied when it next restarts.

## See also

- `docs/ECOSYSTEM.md` — how the CLI/TUI, Desktop, and VS Code share one daemon.
- `crates/rayucode-provider-rayu-runtime/src/catalog.rs` — the shared catalog and
  `bridge_catalog`.
- `crates/rayucode-base/src/claude_setup.rs` — single-source-of-truth `/claude-code`
  and `/claude-desktop` AI setup command playbooks and parser.
- `crates/rayucode-base/src/claude_bridge/desktop_targets.rs` — shared cross-OS
  Claude Desktop profile paths (including Windows MSIX `LocalCache` trees).
- `crates/rayucode-app-core/src/claude_bridge/` — the listeners, routes, and
  forwarder.
- `src/cli/claude_launch/` — the launch flows, Windows MSIX/macOS Desktop
  detection, and the Desktop profile writer.
