# How to Compile, Run, and Develop `rayucode-v2`

```bash
cd /home/rayu/rayu/rayucode-v2
```

> **Product Scope:** `rayucode-v2` holds the shared Rust engine (`rayu`, CLI/TUI, `rayu serve` daemon, `rayu api-bridge`, `rayu acp`) and the shared TypeScript packages (`sdk/typescript`, `packages/*`). **RayuCode Desktop** and **RayuCode for VS Code** live in [`Choeng-Rayu/rayucode-app`](https://github.com/Choeng-Rayu/rayucode-app). End-user guides live at **[rayucode.com/docs](https://rayucode.com/docs)** ([`Rayu-Code/RayuCode-Docs`](https://github.com/Rayu-Code/RayuCode-Docs)).

---

## 0. Quick Start (Users & Engine Developers)

### Install or Uninstall Prebuilt Releases

```bash
# Install latest release (Linux & macOS) -> ~/.rayu/builds/versions/<ver>/rayu + ~/.local/bin/rayu
curl -fsSL https://rayucode.com/install | bash

# Update channels (or switch back to stable from preview)
rayu update
rayu update --channel preview
rayu update --channel stable
# Note: config.toml update_channel = "main" falls back to checking stable on public release builds.

# Uninstall local managed install
bash scripts/uninstall.sh
```

### Authenticate (`Rayu`-Only Production Builds)

Production `rayucode-v2` builds are unconditionally **Rayu-only** (third-party provider runtimes are disconnected in `crates/un-use-provider/`).

```bash
# Recommended: browser loopback OAuth -> ~/.rayu/rayu-auth.json (CLI)
rayu login --provider rayu

# Or API key -> persisted in ~/.config/rayucode/rayu.env or passed via env:
export RAYU_API_KEY=rayu_sk_live_...
```

### Key CLI Subcommands & Flags

- `rayu` — Launch the interactive Ratatui TUI (auto-starts shared `rayu serve` daemon at `$XDG_RUNTIME_DIR/rayu.sock` / `/run/user/$UID/rayu.sock`)
- `rayu run [--json|--ndjson] "<prompt>"` — Headless one-shot turn (`tool_profile=coding`)
- `rayu serve [--server-name NAME] [--product cli|vscode|desktop]` — Persistent background daemon
- `rayu api-bridge [--api-socket PATH | --stdio] [--product ...]` — Harness API `v1.21` NDJSON bridge (`rayu-api.sock`) for Desktop, VS Code, and SDKs
- `rayu acp [--profile ...] [--product ...]` — Agent Client Protocol server for external editors
- `rayu self-dev [--build]` — Enter/build canary self-development session
- `rayu update [--channel preview|stable]` — Self-update binary
- `rayu server <start|promote|reload|stop --force>` — Lifecycle management for the shared daemon
- `rayu mcp <list|test|login|logout>`, `rayu skills <list|install|enable|disable>` — Manage MCP servers & Agent Skills
- `rayu cloud <move|return|where|replace|env|sessions>`, `rayu ambient <status|log|trigger|stop>`, `rayu pair` — Cloud handoff, background ambient mode, and mobile/web pairing
- `rayu --claude-code [-- <args>]` / `rayu --claude-app` / `rayu --claude-app-restore` — Route Claude Code or Claude Desktop through the local Rayu bridge
- `rayu --ssh <HOST>` — Attach local TUI to a remote `rayu serve` daemon over SSH

### Essential TUI Controls & Slash Commands

- **Modes (`Shift+Tab`):** Cycles `FullManage -> Plan -> Default -> AcceptEdits -> Orchestrator -> FullManage`.
- **Multi-agent & Swarm:** `/swarm` was removed in favor of **`Orchestrator` mode (`Shift+Tab`)**, **`/board` (`Alt+N`)**, `/activity`, `/bg`, `/agents`, `/swarm-prompt`, and the model's `swarm` tool.
- **Core Slash Commands:** `/plan`, `/improve`, `/refactor`, `/overnight`, `/changes` (`Alt+R`), `/keep`, `/undo`, `/redo`, `/model`, `/effort`, `/fast`, `/skills`, `/workspace`, `/resume`, `/back` (`Alt+B`), `/board` (`Alt+N`), `/activity`.

---

## 1. Build & Install from Source (Recommended for Engine Dev)

Fast release build (builds and installs `~/.local/bin/rayu`, `rayucode`, and standalone `rayucode-harness-api-bridge` via `scripts/install_release.sh`, updates `stable` and `current` channel symlinks, and reloads any running `rayu` daemon; public releases and clients use the unified `rayu api-bridge` subcommand inside `rayu`):

```bash
umask 022 && bash scripts/install_release.sh --fast
```

Full LTO release build (slower, maximum optimization):

```bash
umask 022 && bash scripts/install_release.sh
```

> Add `CARGO_NET_OFFLINE=true` if building offline.

## 2. Changing `.env`

The Rust `rayu` binary does **not** load `./.env` at runtime. It reads process
environment variables plus `~/.config/rayucode/*.env`. Cargo is the only reader
of `./.env`, through `crates/rayucode-build-meta/build.rs`, and only for
`RAYU_FALLBACK_MODEL`. Everything else in the file is inert unless you export
it yourself.

| Key | Read when | How a change takes effect |
| --- | --- | --- |
| `RAYU_FALLBACK_MODEL` | compile-time default | rebuild; or export it / put it in `~/.config/rayucode/rayu.env` (no rebuild) |
| `RAYU_API_URL`, `RAYU_GATEWAY_URL`, `RAYU_WEB_URL` | process env only | source it before launching, then restart the daemon |
| `RAYU_TELEMETRY`, `RAYU_NO_TELEMETRY`, `RAYU_NO_AUTO_UPDATE`, `RAYU_API_KEY` | process env only | same: export before launching |

If `.env` sets `RAYU_API_URL`, `RAYU_GATEWAY_URL`, and `RAYU_WEB_URL` to
`http://localhost:...`, that is a local-backend override. `http` is only accepted
for loopback hosts; anything else silently falls back to the production `https://`
default rather than sending a token to an untrusted origin.

### 2.1 Compile-time default (`RAYU_FALLBACK_MODEL`)

```bash
cd /home/rayu/rayu/rayucode-v2

# 1. Rebuild, install, and reload the daemon on the new binary in one step.
umask 022 && bash scripts/install_release.sh --fast

# 2. Confirm the value the build script actually baked in.
grep -h -oE 'rustc-env=RAYU_FALLBACK_MODEL=.*' \
  target/release/build/rayucode-build-meta-*/output
```

`.env` is a declared Cargo build input, so **any** edit (even whitespace) reruns
the build script and re-checks its dependents on the next `cargo` call. You do
not need `cargo clean`. No other file in the repository reads `./.env`.

A normal compile always picks up the current `.env`, with two exceptions:

1. **An exported process variable wins over the file.**
   `RAYU_FALLBACK_MODEL=none cargo build ...` beats the value in `.env`.
   Cargo treats that as a separate build configuration, so it rebuilds and bakes
   the exported value instead of the file value. Unset the variable and rebuild
   to get the file back.
2. **Content replaced behind an old mtime can be skipped.** Cargo decides whether
   `.env` changed by comparing mtimes. Overwriting the contents while forcing the
   timestamp backwards leaves the previous value baked in. Normal editing never
   does this, and a plain `touch .env` is the fix if it ever happens.

Editing `.env` does not rebuild anything by itself; the next `cargo` command
does. That is why a rebuild only ever reflects the file as it stood when the
compile started.

`rayucode-v2` builds are unconditionally Rayu-only (Rayu Account OAuth or
`RAYU_API_KEY`); archived third-party provider crates in `crates/un-use-provider/`
are not compiled in.

### 2.2 Runtime keys (endpoints, auth gate, telemetry)

Runtime keys are **not** baked into the build. They reach a process only through
its environment, so a local test run needs either an exported shell or the
launcher below. Running `./target/release/rayu` with nothing exported talks to
production regardless of what `.env` says.

The easiest correct local run:

```bash
cd /home/rayu/rayu/rayucode-v2
scripts/rayu-local.sh                # interactive TUI against your .env
scripts/rayu-local.sh run 'Say hello'
```

`scripts/rayu-local.sh` sources `.env`, points `RAYU_HOME` at `./.rayu-local`
so a local `rayu login` cannot overwrite your real `~/.rayu/rayu-auth.json`, and
binds a private socket so it never competes with the running daemon. It prints
the binary, the resolved API URL, and the socket before it execs.

Equivalent by hand:

```bash
cd /home/rayu/rayu/rayucode-v2
set -a && source .env && set +a
RAYU_HOME=$PWD/.rayu-local ./target/release/rayu --no-update \
  --socket $PWD/.rayu-local/rayu.sock
```

To make the **installed** `rayu` use these endpoints too, export before launch:

```bash
set -a && source .env && set +a
rayu
```

The daemon inherits the environment of whichever process started it. A running
`rayu serve` keeps the values it started with, so editing `.env` while the daemon
is up has no effect on it. A full stop/start is what picks up new runtime values:

```bash
rayu server stop --force          # drops any live headless/swarm sessions
set -a && source .env && set +a
rayu                              # respawns the daemon with the new environment
```

`rayu server reload` re-execs the daemon onto the newest binary but keeps the
daemon's **existing** environment, so it applies a rebuild without applying new
runtime variables. Use it after a compile-time change, or after `install.sh`,
when only the binary moved.

Sandbox run that never touches your real `~/.rayu`:

```bash
set -a && source .env && set +a
RAYU_HOME=$(mktemp -d) ./target/release/rayu run --no-update 'Say hello'
```

### 2.3 Verifying which values a process actually has

```bash
# What binary you are actually running, and where it points:
strings ./target/release/rayu | grep -oE 'https://(api|gateway)\.rayucode\.com[a-z/]*|https://rayucode\.com' | sort -u
strings ./target/release/rayu | grep -c 'localhost:4000' || true   # 0 = not baked in

# What the live daemon really sees (authoritative, no guessing):
pid=$(pgrep -f 'rayu serve' | head -1)
tr '\0' '\n' < /proc/$pid/environ | grep -E \
  '^RAYU_(API_URL|GATEWAY_URL|WEB_URL|TELEMETRY|NO_TELEMETRY|NO_AUTO_UPDATE|FALLBACK_MODEL)='

# Client-side spot checks:
rayu login --provider rayu --print-auth-url   # URL reflects RAYU_WEB_URL
rayu provider list                            # Rayu-only: one "rayu" row
```

If `rayu login --print-auth-url` prints `https://rayucode.com/...` while your
`.env` says `RAYU_WEB_URL=http://localhost:3000`, the file was not sourced in
that shell; that command is the fastest way to see it. The same is true when the
`environ` grep above prints nothing at all: the running daemon was started
without those variables, so it is using the built-in production defaults.

## 3. Build Only (Without Installing)

```bash
# Debug build
cargo build --locked --bin rayu

# Release build
cargo build --release --locked --bin rayu
```

## 4. Compile Just One Part (Do Not Rebuild Everything)

You almost never need `cargo build` on the whole workspace. Cargo caches every
crate that did not change, so pick the smallest target that covers your edit.

### 4.1 Which crate do I need?

| You changed | Command | Notes |
| --- | --- | --- |
| TUI rendering/panels/markdown | `cargo check -p rayucode-tui --lib` | Skips the `rayu` binary and linking |
| One TUI leaf crate | `cargo check -p rayucode-tui-render` | Swap in `-style`, `-markdown`, `-messages`, `-core`, `-anim`, `-workspace`, `-mermaid`, `-permissions`, `-usage-overlay`, `-session-picker`, `-account-picker`, `-tool-display`, `-visual-debug` |
| Server, agent loop, tools | `cargo check -p rayucode-app-core` | Rebuilds `rayucode-base` only if it changed |
| Providers, auth, config, sessions | `cargo check -p rayucode-base` | Everything above it is then stale, so check again after |
| CLI args / dispatch (`src/cli/`) | `cargo check -p rayucode --bin rayu` | Root crate only |
| Hosted Rayu provider / metadata | `cargo check -p rayucode-provider-rayu-runtime` | Swap in `-core`, `-doctor`, `-env`, `-metadata` |
| Harness API & bridge (`v1.21`) | `cargo check -p rayucode-harness-api -p rayucode-harness-api-server` | Protocol + NDJSON bridge |
| Shared TS SDK / session-core / UI / ACP | `pnpm --dir sdk/typescript run typecheck` | Swap in `packages/session-core`, `packages/ui`, `packages/acp-client` (or use `npm --prefix <pkg> run typecheck`) |
| Docs only | nothing | Skip the build |

`cargo check` runs the compiler front-end and skips codegen plus linking, so it
is the fastest way to prove an edit compiles. Use it in the inner loop, then do
one real build at the end.

### 4.2 Common flags that cut time

```bash
# Typecheck only, no binary, no link
cargo check -p rayucode-tui --lib

# Skip default features (pdf + bedrock no-op) during iteration
cargo check -p rayucode-tui --lib --no-default-features

# Lint a single crate without re-linting its dependencies
cargo clippy -p rayucode-tui --lib --no-deps

# Tests for one crate, one filter
cargo test -p rayucode-tui --lib info_widget

# Only the library, never the auxiliary binaries
cargo build -p rayucode-tui --lib
```

Do not pass `--all-targets` or `--bins` while iterating: `rayu`, `test_api`,
`rayu-harness`, and the four `dev-bins` benchmarks each link a separate copy of
the full dependency graph.

### 4.3 Producing a runnable binary for just one part

A `cargo check` or `--lib` build produces no executable. To actually run a TUI
change you still need the `rayu` binary, but you can build only that target in
the fast `selfdev` profile instead of a full release build:

```bash
scripts/dev_cargo.sh build --profile selfdev -p rayucode --bin rayu
```

`scripts/dev_cargo.sh` is worth using over bare `cargo` here: it sizes jobs from
available memory, enables the parallel front-end, picks a fast linker, and uses
`sccache` when present. `scripts/cargo_exec.sh` forwards to it for consistency.

Then run that binary against its own socket so you do not disturb the shared
daemon or your current session:

```bash
./target/selfdev/rayu run --no-update --socket /run/user/1000/rayu-mytest.sock 'Say hello'
```

The release profile directories are `target/release` (fast) and
`target/release-lto` (LTO), so `scripts/install_release.sh --fast` and the
`selfdev` profile never invalidate each other's cache.

### 4.4 Feature profiles for scoped work

`scripts/dev_cargo.sh` and `scripts/test_fast.sh` read
`RAYU_DEV_FEATURE_PROFILE`:

```bash
RAYU_DEV_FEATURE_PROFILE=minimal scripts/test_fast.sh   # no default features (skips pdf/bedrock)
RAYU_DEV_FEATURE_PROFILE=pdf       scripts/dev_cargo.sh check -p rayucode-tui
RAYU_DEV_FEATURE_PROFILE=full      scripts/dev_cargo.sh build --profile selfdev -p rayucode --bin rayu
```

Keep the same value between runs. Switching feature sets invalidates the
incremental cache for every crate whose features changed.

### 4.5 Shared TypeScript Packages (Desktop, VS Code & Web)

There is no root `package.json`; run scripts directly per workspace package (`sdk/typescript`, `packages/session-core`, `packages/ui`, `packages/acp-client`):

```bash
# Typecheck + test + build every TS package (use `pnpm --dir <pkg>` or `npm --prefix <pkg>`)
pnpm --dir sdk/typescript run check
pnpm --dir packages/session-core run check
pnpm --dir packages/ui run check
pnpm --dir packages/acp-client run check
```

> If `pnpm` / Corepack cache is not populated locally, replace `pnpm --dir <pkg>` with `npm --prefix <pkg>` (using the already-installed dependencies).

## 5. Run

```bash
# Interactive TUI (installed binary)
rayu

# Interactive TUI (direct from build output)
./target/release/rayu

# One-shot prompt (plain, JSON, or streaming NDJSON)
rayu run "Say hello"
rayu run --json "Say hello"
rayu run --ndjson "Say hello"

# Authenticate with Rayu account or API key
rayu login --provider rayu
# Or via env var:
RAYU_API_KEY=rayu_sk_live_... rayu
```

### Running Local Desktop & VS Code Against a Local `rayu` Engine Build

1. Build `rayu` locally (for example `scripts/dev_cargo.sh build --profile selfdev -p rayucode --bin rayu`).
2. In sibling [`../rayucode-app`](https://github.com/Choeng-Rayu/rayucode-app), unpackaged Electron Desktop and VS Code dev hosts automatically pick up `../rayucode-v2/target/{selfdev,release,debug}/rayu`, or you can pin an exact binary via `RAYU_BINARY=/abs/path/to/rayu`.
3. Both Desktop and VS Code connect via the shared v1.21 `rayu api-bridge` at `base_runtime_dir()/rayu-api.sock` (`$XDG_RUNTIME_DIR/rayu-api.sock`) while keeping product sign-ins isolated (`~/.rayu/auth/desktop.json`, `~/.rayu/auth/vscode.json`).

## 6. Useful Verification Commands

```bash
# Check installed version
rayu --version

# Reload running shared server onto the newest installed build
rayu server reload

# Run quick offline Rust tests
cargo test --offline -p rayucode-message-types -- rayu_credits
cargo test --offline -p rayucode-provider-rayu-runtime
cargo test --offline -p rayucode-harness-api

# Verify engine contract hook tests
bash scripts/hooks/test_engine_contract_check.sh

# Build & test all four shared TypeScript packages
npm --prefix sdk/typescript run check
npm --prefix packages/session-core run check
npm --prefix packages/ui run check
npm --prefix packages/acp-client run check
```

## 7. Multi-Product Developer Docs

- Overview & Contract: [docs/ECOSYSTEM.md](docs/ECOSYSTEM.md), [docs/MULTI_PRODUCT_ARCHITECTURE.md](docs/MULTI_PRODUCT_ARCHITECTURE.md)
- Shared Packages (`rayucode-sdk`, `@rayu-dev/rayucode-sdk`, `@rayu-dev/rayucode-session-core`, `@rayu-dev/rayucode-ui`, `@rayu-dev/rayucode-acp-client`): [docs/SHARED_PACKAGES_DEV.md](docs/SHARED_PACKAGES_DEV.md)
- CLI & TUI (Ratatui): [docs/PRODUCT_CLI_DEV.md](docs/PRODUCT_CLI_DEV.md)
- Desktop App (Electron + React 19 in `Choeng-Rayu/rayucode-app`): [docs/PRODUCT_DESKTOP_DEV.md](docs/PRODUCT_DESKTOP_DEV.md)
- VS Code Extension (`Choeng-Rayu/rayucode-app/vscode`): [docs/PRODUCT_VSCODE_DEV.md](docs/PRODUCT_VSCODE_DEV.md)
- RayuCode Web (Next.js): [docs/PRODUCT_WEB_DEV.md](docs/PRODUCT_WEB_DEV.md)
- Public User Docs (`Rayu-Code/RayuCode-Docs`): [https://rayucode.com/docs](https://rayucode.com/docs)
