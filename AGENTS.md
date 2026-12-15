# Repository Guidelines

## Repository Scope

- The Rust CLI/daemon (`crates/`, `src/`) is the single coding engine shared across CLI/TUI and the standalone RayuCode client repository (`Choeng-Rayu/rayucode-app`, which houses both RayuCode Desktop and RayuCode for VS Code).
- `sdk/typescript` and `packages/*` (`session-core`, `ui`, `acp-client`) are the shared TypeScript packages (`Choeng-Rayu/rayucode-app` syncs `sdk/typescript`, `packages/session-core`, and `packages/ui` via `engine.json` and `scripts/sync-engine.mjs`).
- `prototype/` is the frozen HTML/CSS visual golden baseline shared by RayuCode Desktop and VS Code, codified in root `DESIGN.md`.
- **Both RayuCode Desktop (`desktop/`) and RayuCode for VS Code (`vscode/`) have moved permanently to `Choeng-Rayu/rayucode-app`.** Do not add or duplicate Electron/Desktop or VS Code extension UI code inside `rayucode-v2`; release engine/SDK updates here and bump `engine.json` in `Choeng-Rayu/rayucode-app`.

## Multi-Product Engine Contract (`docs/ECOSYSTEM.md`)

The Rust engine here ships to three products at once: the CLI/TUI, RayuCode
Desktop, and RayuCode for VS Code (both clients live in `Choeng-Rayu/rayucode-app`
and pin an engine release in `engine.json`). Users run mixed versions, so a
change is done only when all three keep working with older and newer peers.
The engine also talks to three hosted services: `rayu-backend` (NestJS, accounts,
auth, billing, `RAYU_API_URL`), `rayu-gateway-rust` (LLM provider gateway,
`RAYU_GATEWAY_URL`), and `rayu-web` (Next.js site and CLI login, `RAYU_WEB_URL`).
Read `docs/ECOSYSTEM.md` before touching any contract surface.

Before finishing an engine change, check:

1. **Products affected:** CLI/TUI, Desktop, VS Code. Name them in the commit body.
2. **Protocol** (`crates/rayucode-harness-api*`, `crates/rayucode-protocol`,
   `crates/rayucode-sdk`): additive only, new fields optional with serde
   defaults, `API_VERSION_MINOR` bumped in Rust and `sdk/typescript/src/protocol.ts`,
   new behavior gated by `Capabilities`, schema snapshot tests updated.
3. **Shared TS packages** (`sdk/typescript`, `packages/*`): run `pnpm --dir <pkg> run check` (or `npm --prefix <pkg> run check`) on `sdk/typescript`, `packages/session-core`, `packages/ui`, and `packages/acp-client`.
4. **CLI flags clients spawn** (`rayu api-bridge`, `rayu serve`): added, never renamed or removed.
5. **Service calls** (`crates/rayucode-base/src/rayu/*`, `crates/rayucode-provider-rayu-runtime`):
   bearer tokens only to validated base URLs, `x-rayu-client` kept, shape
   changes coordinated with backend/gateway.
6. **Release** (`release.yml`): all 6 targets, `SHA256SUMS`, `engine-released` dispatch intact.
7. **Follow-up:** note whether `rayucode-app` needs an `engine.json` bump.

**Contract hook.** `scripts/hooks/engine-contract-check.sh` adds this checklist to
the tool result whenever an agent edits a contract file. It does nothing
outside this repo. Enable it once per machine:

```toml
# ~/.rayu/config.toml
[hooks]
post_tool_feedback = ["/home/<you>/rayu/rayucode-v2/scripts/hooks/engine-contract-check.sh"]
```

Tests: `bash scripts/hooks/test_engine_contract_check.sh`.

## Shared UI & Design Token Rules (`DESIGN.md`, `packages/ui/`)

Every coordinator, sub-agent, and swarm worker touching shared UI (`packages/ui/`) MUST follow these binding rules:

1. **Read Authority Files First:** Before writing any UI code, read `DESIGN.md` and the matching `prototype/*.html` reference file.
2. **Single-Source Semantic Token Styling:**
   - All theme/accent colors, borders, specular bevels, and surfaces MUST come from semantic tokens: `--rc-*` / `rc-*` CSS custom properties and Tailwind preset (`packages/ui/src/styles/{tokens.css,components.css,themes/*,tailwind.preset.ts}`) inside `packages/ui/`, and the `DESIGN.md` `src/styles/globals.css` tokens (`bg-chrome`, `bg-canvas`, `bg-pane`, `bg-raised`, `bg-inset`, `bg-active`, `text-ink`, `text-body`, `text-muted`, `text-accent`, `border-hairline`, `border-premium`) in Desktop (`Choeng-Rayu/rayucode-app`).
   - Raw hex literals (`#...`), arbitrary Tailwind color classes (`bg-[#...]`), default shadcn zinc/slate classes, and UI emojis in TSX are forbidden.
3. **Client Repo Sync Contract (`Choeng-Rayu/rayucode-app`):**
   - `release.yml` compiles the unified `rayu` binary (CLI + TUI + Daemon + `api-bridge`) once for all 6 OS/arch targets with `SHA256SUMS` and notifies `Choeng-Rayu/rayucode-app` (`engine-released` dispatch when `RAYUCODE_APP_DISPATCH_TOKEN` is configured).
   - Keep `ApiRequest`, `ApiEvent`, `RuntimeCommand`, and `Capabilities` backwards-compatible across mixed client/daemon versions.

## TUI style

- UI chrome must not wrap: startup headers, account rows, status labels, and
  other compact UI rows should fit their available terminal-cell width or
  truncate with an ellipsis. Count Unicode display cells, not characters.
  Preserve one logical row per visual row, including at narrow widths.
  Chat prose and other intentionally multiline content may wrap normally.
- Reuse the info widget's limit-bar renderer for usage indicators instead of
  introducing a different bar glyph, color, or used/remaining convention.

## Development Workflow

- **Commit and push as you go** - Make small, scoped commits and push them to
  the current branch's remote as meaningful work is completed, rather than
  waiting until the end of the task. Preserve unrelated changes and never
  force-push unless the user explicitly authorizes it.
- **Use the user's Git identity** - Create commits with the configured
  `user.name` and `user.email`. Do not override them with `Rayu`, `RayuCode`, `Rayu agent`,
  or a fabricated agent email. Preserve existing contributor attribution when
  integrating work. If no identity is configured, ask rather than inventing one.
- **Welcome pull requests from everyone** - Review contributions on their merits,
  regardless of whether the author is a maintainer, an existing contributor, a
  first-time contributor, or an agent. Good PRs can be merged directly after review
  and validation. Do not require a maintainer-authored rewrite merely because of
  who submitted the change. See `CONTRIBUTING.md` for the contribution policy.
- **Prefer master/main** - Work directly on the repository's primary branch
  (`master` or `main`) by default. Do not create a branch or worktree merely to
  start a task. Only do so when the user explicitly requests it or isolation is
  genuinely necessary, and explain the concrete reason first.
- **Keep work scoped** - Preserve unrelated work. If already on a branch with
  ongoing changes, finish and integrate safely rather than switching blindly.
  When the user asks you to review or integrate a PR or branch, you may inspect,
  test, and integrate that contribution regardless of author status. Do not pull
  in unrelated branches or merge a PR without user authorization.

## Provider model discovery

- Model arrays are offline fallbacks, not release allowlists. Providers with a
  catalog must discover new model IDs without a RayuCode release and expose them
  through switching lists and structured model routes.
- Implement both cached prefetch and explicit refresh. Explicit refresh must
  bypass fresh caches. Preserve the last good catalog on network, authentication,
  or malformed-response failures, and scope persistent caches to their endpoint.
- Wire new providers into the shared refresh fanout and model-update publication,
  including long-lived sessions, not only startup or login.
- Regression tests must discover an arbitrary future model absent from all
  fallback arrays, using the provider's actual response schema. Check picker
  routes, forced refresh with a fresh cache, and last-good behavior on failure.
- If a backend has no discovery API, document that limitation instead of
  presenting a hardcoded list or a no-op refresh as live discovery.

## Install Notes
- `~/.local/bin/rayu` is the launcher symlink used from `PATH`.
- `~/.rayu/builds/current/rayu` is the active local/source-build channel; self-dev builds and `scripts/install_release.sh` point the launcher here.
- `~/.rayu/builds/stable/rayu` is the stable release channel; `scripts/install.sh` installs this and points the launcher here.
- `~/.rayu/builds/versions/<version>/rayu` is the **unified shared binary store** used by CLI, RayuCode Desktop, and RayuCode for VS Code (coordinated via `<builds_dir>/install.lock`, with owner-only `.sha256` verification manifests and `managed-binary.json` for `upgrade_runtime_v1`).
- `~/.rayu/builds/canary/rayu` still exists for canary/testing flows, but it is not the primary self-dev install path.
- On Windows, the equivalents are `%LOCALAPPDATA%\\rayu\\bin\\rayu.exe` for the launcher, `%LOCALAPPDATA%\\rayu\\builds\\stable\\rayu.exe` for stable, and `%LOCALAPPDATA%\\rayu\\builds\\versions\\<version>\\rayu.exe` for immutable shared installs (overridden by `$RAYU_HOME/builds` when set); `scripts/install.ps1` currently installs the stable channel.
- In protocol v1.21+ (`shared_daemon_v1`), CLI, Desktop, and VS Code attach to one shared `rayu serve` (`base_runtime_dir()/rayu.sock`) and one shared `rayu api-bridge` (`base_runtime_dir()/rayu-api.sock`), passing per-connection `Hello.product` (`cli`, `desktop`, `vscode`) for independent Rayu sign-in (`~/.rayu/rayu-auth.json`, `~/.rayu/auth/desktop.json`, `~/.rayu/auth/vscode.json`) and live multi-UI session mirroring. Legacy `--product` / `RAYU_PRODUCT` isolated sockets remain supported for `< v1.21` fallback.
- Ensure `~/.local/bin` is **before** `~/.cargo/bin` in `PATH`.

## Verifying a change at runtime

`cargo build` alone proves nothing about behavior. `rayu run` and interactive
sessions are served by the long-lived daemon at
`~/.rayu/builds/shared-server/rayu`, which is a symlink into
`~/.rayu/builds/versions/<version>/`. Until that symlink is repointed and the
daemon restarted (`rayu self-dev --build`), a freshly built binary is inert and
every runtime check silently measures the old code.

To test a change without disturbing the shared daemon or the caller's session,
run your build against its own socket:

```bash
cargo build --profile selfdev
./target/selfdev/rayu run --no-update --socket /run/user/1000/rayu-mytest.sock '<prompt>'
```

Two things that waste time otherwise:

- `crate::logging::info` writes to a log file, not stderr, so instrumenting a
  code path with it produces no visible output under `--trace`. Use `eprintln!`
  for throwaway diagnostics and delete it before committing.
- Confirm which binary you are actually inspecting. `strings` on
  `builds/shared-server/rayu` reads a 70-byte symlink, not a program; resolve it
  with `readlink -f` first.
