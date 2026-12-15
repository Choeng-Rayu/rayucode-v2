# Product 2: Desktop App Developer Guide (Electron + React 19)

RayuCode Desktop lives in the companion public repository **[`Choeng-Rayu/rayucode-app`](https://github.com/Choeng-Rayu/rayucode-app)** (typical sibling checkout `../rayucode-app`). It pairs an **Electron 45 + React 19 + Tailwind CSS v4** frontend with the shared **`rayu` Rust engine** (`rayu api-bridge` over Harness API `v1.21`) and consumes the shared TypeScript packages synced from `rayucode-v2`.

> **Repository Boundary:** `rayucode-v2` owns the Rust engine, CLI/TUI, `sdk/typescript`, `packages/*`, `DESIGN.md`, and `prototype/`. Do not re-add Desktop UI code inside `rayucode-v2`; release engine/SDK updates here and sync them into `rayucode-app`. End-user Desktop docs live in [RayuCode-Docs](https://github.com/Rayu-Code/RayuCode-Docs) ([rayucode.com/docs/08-desktop-app](https://rayucode.com/docs/08-desktop-app)).

---

## Tech Stack & Architecture (`Choeng-Rayu/rayucode-app`)

| Layer | Technology / Package | Responsibility | Location in `rayucode-app` |
|---|---|---|---|
| **Renderer UI** | React 19 (`19.3.1`), Tailwind CSS v4, Vite 8 (`8.3.8`), Radix UI, Zustand, TanStack Query | Composer (5 permission modes), quiet execution trace, inspector previews, Swarm/Agents/Automations/Plugins/Telegram views | `src/` (`src/App.tsx`, `src/features/*`) |
| **Desktop Message UI** | `@rayu-dev/rayucode-message-ui` | Shared Desktop + VS Code rich message/trace components | `packages/message-ui/` |
| **Electron Main & IPC** | Electron 45 (`45.4.1`), sandboxed `BrowserWindow`, `handleTrusted` IPC guard, `rayu-media://` | Daemon lifecycle (`daemon-client.ts`), Rayu OAuth & `RAYU_API_KEY` (`auth-bridge.ts`), Office/Browser/Terminal/Telegram/Git bridges | `electron/` (`electron/main.ts`, `electron/preload.cjs`) |
| **Shared Engine Packages** | `@rayu-dev/rayucode-sdk`, `@rayu-dev/rayucode-session-core`, `@rayu-dev/rayucode-ui` | Harness NDJSON client, session/turn reducer, socket pool, micro-credit formatting (`rayuCredits`) | `.engine/` (synced from `../rayucode-v2`) |
| **Rust Agent Engine** | `rayu` (`rayucode-v2`) | Multi-session daemon (`rayu serve`), Harness API (`rayu api-bridge` `v1.21`), tools, Swarm, MCP, gateway inference | `resources/bin/<os>-<arch>/` (packaged) or `../rayucode-v2/target/*` (local dev) |

### Security & Preload Boundary

- `electron/main.ts` creates sandboxed `BrowserWindow` instances (`contextIsolation: true`, `nodeIntegration: false`, `sandbox: true`, `webviewTag: true`).
- `electron/ipc-security.ts` validates every `ipcMain.handle` origin (`VITE_DEV_SERVER_URL` or `dist/index.html`) via `handleTrusted` / `assertTrustedSender`.
- `electron/preload.cjs` exposes the typed `window.rayu` bridge (`auth`, `harness`, `cloud`, `native`, `office`, `media`, `browser`, `telegram`, `agents`, etc.); raw Node APIs are never exposed to `src/`.

---

## Syncing Engine Packages & Sidecar Binary (`engine.json`)

`rayucode-app/engine.json` configures the engine repository and shared TS packages:

```json
{
  "repo": "Choeng-Rayu/rayucode-v2",
  "version": "latest",
  "packages": [
    "sdk/typescript",
    "packages/session-core",
    "packages/ui"
  ]
}
```

- **Local TypeScript package sync (`scripts/sync-engine.mjs`):**
  - When running locally (`!CI && !--remote`) with a sibling `../rayucode-v2` checkout present, `pnpm sync:engine` copies `sdk/typescript`, `packages/session-core`, and `packages/ui` directly from `../rayucode-v2` into `.engine/` and normalizes workspace dependencies to `workspace:*`.
  - With `--remote`, `--version <tag>`, or in CI, it resolves `"latest"` (or the pinned tag) from `Choeng-Rayu/rayucode-v2` GitHub Releases / `release-metadata` and clones only the 3 package paths.
- **Lockstep latest sync + Rust sidecar (`pnpm engine:latest`):**
  - `scripts/use-latest-engine.mjs` resolves the newest published `rayucode-v2` tag **once**, verifies `SHA256SUMS`, runs `sync-engine.mjs --remote --version <tag>` and `stage-rayu-binary.mjs --engine-version <tag>`, and verifies `.engine/sync-meta.json` and `resources/bin/<os>-<arch>/engine-manifest.json` match. Pass `--pin` (`pnpm engine:latest:pin`) to write the tag to `engine.json`.
  - Release CI stamps `bundledVersion` without overwriting `"version": "latest"`.

---

## Runtime Connection, `Hello.product`, & Binary Discovery

### 1. Shared Daemon & Harness API `v1.21`

- Desktop connects to `sharedApiSocketPath()` (`base_runtime_dir()/rayu-api.sock` on Unix, named pipe on Windows) via `SessionSocketPool` (`electron/daemon-client.ts`).
- When no bridge is listening, `electron/shared/shared-bridge-spawn.ts` spawns `rayu --no-update api-bridge --api-socket <path>` under `<socket>.spawn.lock`. `sharedEngineSpawnEnv` **deletes `RAYU_PRODUCT`** and sets `RAYU_NO_AUTO_UPDATE=1` and `RAYU_DEFERRED_AUTH_BOOTSTRAP=1` so the daemon stays shared across CLI, Desktop, and VS Code.
- On `Hello`, Desktop identifies as **`product: "desktop"`**. The v1.21+ bridge echoes `product_isolation`, `product:desktop`, `shared_daemon_v1`, `multi_product_sessions`, and (for local socket listeners) `upgrade_runtime_v1`.
- If an older `< v1.21` daemon occupies the socket without `shared_daemon_v1`, Desktop falls back to an isolated `--product desktop` instance until upgraded.

### 2. Local Binary Resolution Order (`resolveLocalRayuBinaryWithMeta`)

1. `RAYU_BINARY` environment override (when set and exists).
2. Unpackaged dev mode (`!isPackaged && !preferManaged`): newest existing binary in `../rayucode-v2/target/{selfdev,release,debug}/rayu(.exe)`.
3. Shared managed engine store (`$RAYU_HOME/builds`, `%LOCALAPPDATA%\rayu\builds`, or `~/.rayu/builds`) when `>=` bundled version (or `preferManaged`).
4. Bundled `resources/bin/<os>-<arch>/rayu(.exe)` (seeded into the shared store on first launch).
5. Local CLI installs (`~/.local/bin/rayu`, `~/.rayu/builds/{current,stable}/rayu`, `~/.cargo/bin/rayu`, Homebrew/system paths) and absolute `PATH` directories.
6. Auto-download of SHA-256 verified release assets from `Choeng-Rayu/rayucode-v2` into the shared store, with idle atomic upgrades via `ApiRequest::UpgradeRuntime`.

### 3. Auth, Models & Credits Patterns

- **Rayu Auth:** Implemented in `electron/auth-bridge.ts` and `electron/shared/rayu-product-auth.ts` (see [`DESKTOP_AUTH_SDK.md`](./DESKTOP_AUTH_SDK.md) for the complete flow, `~/.rayu/auth/desktop.json` isolation, loopback OAuth, and `RAYU_API_KEY`).
- **Gateway Model Order:** `runtime.routes` from `getRuntimeInfo` arrives ordered by the live Rayu gateway's `display_order` — never re-sort routes alphabetically in UI state.
- **Micro-Credits:** Reuse `@rayu-dev/rayucode-sdk`'s `RayuCreditsAccumulator` and `rayuCredits` helpers rather than reimplementing credit arithmetic.

---

## Local Development & Verification Workflow

### 1. Build the local Rust engine in `rayucode-v2`

```bash
cd /home/rayu/rayu/rayucode-v2
cargo build --profile selfdev -p rayucode --bin rayu
# Or install into ~/.rayu/builds/current and reload running daemons:
# umask 022 && CARGO_NET_OFFLINE=true bash scripts/install_release.sh --fast
```

### 2. Sync, build, and run Desktop in `rayucode-app`

```bash
cd /home/rayu/rayu/rayucode-app
pnpm sync:engine
pnpm install
pnpm build:engine
pnpm dev:electron     # Builds renderer + Electron main and launches Electron against ../rayucode-v2/target/*
```

To point Desktop at an explicit `rayu` binary:

```bash
RAYU_BINARY=/home/rayu/rayu/rayucode-v2/target/selfdev/rayu pnpm dev:electron
```

### 3. Verify & Package

```bash
cd /home/rayu/rayu/rayucode-app
pnpm verify          # typecheck + eslint + lint:design + vitest + build
pnpm test:release-scripts
# Packaging (stages binary + builds electron-builder target):
# pnpm package:mac | pnpm package:win | pnpm package:linux
```

For Desktop-specific UI tokens and visual parity rules, inspect `../rayucode-v2/DESIGN.md`, `../rayucode-v2/prototype/`, and `../rayucode-app/scripts/lint-design.mjs`.
