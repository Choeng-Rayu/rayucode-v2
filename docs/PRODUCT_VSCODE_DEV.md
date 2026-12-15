# Product 3: VS Code Extension Developer Guide

RayuCode for VS Code lives permanently in **[`Choeng-Rayu/rayucode-app`](https://github.com/Choeng-Rayu/rayucode-app)** under `vscode/` (sibling checkout `../rayucode-app/vscode`). Do not add VS Code extension code back into `rayucode-v2`.

- **Extension repository:** [`Choeng-Rayu/rayucode-app/vscode`](https://github.com/Choeng-Rayu/rayucode-app/tree/main/vscode)
- **Key reference docs in `rayucode-app`:** `vscode/README.md`, `vscode/VSCODE_DESIGN.md`, `vscode/docs/ARCHITECTURE.md`, and `how-to-release-vscode.md`
- **Public end-user guide:** [RayuCode-Docs](https://github.com/Rayu-Code/RayuCode-Docs) ([rayucode.com/docs/17-vscode-extension](https://rayucode.com/docs/17-vscode-extension))

---

## Architecture & Entry Points (`../rayucode-app/vscode`)

| Layer | Entry Point (in `rayucode-app`) | Build Tool | Responsibility |
|---|---|---|---|
| **Extension Host** | `vscode/host/harnessExtension.ts` | `esbuild` (Node 22 CJS) | Activation (`^1.106.0`), commands, status bar, `BridgeManager` auto-download/spawn, `SessionHub` multi-surface fanout, typed RPC `featureRouters.ts`, `editorBridge.ts`, `gitChangesBridge.ts` (SCM delegation), `workspacePanelManager.ts`, and `rayuHostAuthManager.ts` |
| **Shared Protocol** | `vscode/shared/vscodeProtocol.ts` | TypeScript (`zod`) | Frozen browser-safe Host ↔ Webview message envelopes and typed RPC contracts |
| **Webview App** | `vscode/webview/src/main.tsx`, `vscode/webview/src/App.tsx` | Vite 6 + Tailwind CSS v4 (ESM) | React 19 UI across Secondary Sidebar `Workspace` (`rayucode.chat`), Editor Tab (`rayucode.workspace`), and `rayucode.swarm` tab, with 10 feature modules and self-hosted fonts |
| **Staging & VSIX** | `vscode/build.mjs`, `vscode/package.mjs` | Node + `@vscode/vsce` | Stages `vscode/dist/extension/{extension.js,media/*,package.json,README.md,CHANGELOG.md,LICENSE}` from `vscode/extension.manifest.json` and packages `vscode/dist/rayucode-<version>.vsix` |

---

## Runtime Contract (Harness API v1.21)

- **Engine Sync (`engine.json`):** `rayucode-app/engine.json` syncs `sdk/typescript`, `packages/session-core`, and `packages/ui` from `../rayucode-v2` (locally) or `Choeng-Rayu/rayucode-v2` releases into `.engine/`.
- **Binary Discovery & Auto-Download (`vscode/host/runtime/bridgeManagerCore.ts`):**
  - Resolves `rayu` from `rayucode.binaryPath` (global-scope only in untrusted workspaces), `RAYU_BINARY`, shared managed store (`~/.rayu/builds` / `%LOCALAPPDATA%\rayu\builds` / `$RAYU_HOME/builds`), local trusted repo `./target/{selfdev,release,debug}/rayu`, `~/.local/bin/rayu`, `~/.rayu/builds/{current,stable}/rayu`, absolute `PATH`, bundled fallback, or downloads and SHA-256 verifies a release from `Choeng-Rayu/rayucode-v2` into the shared store.
  - Checks for newer engine releases on startup and every **1 hour** when `rayucode.autoUpdateEngine` is enabled, applying idle atomic upgrades via `upgrade_runtime_v1`.
- **Shared Bridge & `Hello.product: "vscode"`:**
  - Connects to `sharedApiSocketPath()` (`base_runtime_dir()/rayu-api.sock`) or spawns `rayu --no-update api-bridge --api-socket <path>` (stripping `RAYU_PRODUCT`) under a lockfile guard when `rayucode.autoStartBridge` is enabled.
  - Handshakes with `Hello.product: "vscode"`. `SessionHub` holds one `@rayu-dev/rayucode-sdk` client per window and fans out frames across `rayucode.chat`, `rayucode.workspace`, and `rayucode.swarm`.
- **Per-Product Auth Isolation:**
  - `vscode/host/auth/rayuHostAuthManager.ts` (sharing `electron/shared/rayu-product-auth.ts`) stores VS Code's Rayu OAuth session in `~/.rayu/auth/vscode.json` (`RAYU_AUTH_CONFIG_DIR > RAYU_HOME > RAYU_CONFIG_DIR > ~/.rayu`) when `product_isolation` is active, keeping CLI (`rayu-auth.json`) and Desktop (`auth/desktop.json`) sign-ins independent.
  - Shared `RAYU_API_KEY` (`~/.config/rayucode/rayu.env`) is forwarded to the engine and never persisted in VS Code `settings.json` or extension state. Untrusted and virtual workspaces are disabled (`untrustedWorkspaces.supported: false`).
- **CSP & Assets:** Webview runs under a strict nonce CSP (`default-src 'none'`, `connect-src 'none'`, self-hosted assets via `webview.cspSource`).

---

## Developer Workflow (run from `../rayucode-app`)

### 1. Sync & Build Shared Engine Packages

```bash
cd /home/rayu/rayu/rayucode-app
pnpm sync:engine
pnpm install
pnpm build:engine
```

### 2. Standalone Webview Dev Preview (Vite + Mock Bridge)

Run the React 19 webview directly at `http://localhost:5174` using `vscode/index.html`:

```bash
cd /home/rayu/rayu/rayucode-app
pnpm --filter @rayu-dev/rayucode-vscode dev:webview
```

### 3. Design Linter, Typecheck, Tests, & Build

All colors, surfaces, borders, and tokens in the webview must come from `vscode/webview/src/styles/globals.css` (zero raw hex literals, zero arbitrary Tailwind colors, zero default gray/zinc/slate classes, zero UI emojis, zero Node builtins in webview code):

```bash
cd /home/rayu/rayu/rayucode-app
pnpm --filter @rayu-dev/rayucode-vscode lint:design
pnpm verify:vscode     # typecheck + lint:design + host & webview tests + build
```

Run live Rust contract tests (not executed in CI) when a local `rayu` binary is built:

```bash
cd /home/rayu/rayu/rayucode-app
pnpm --filter @rayu-dev/rayucode-vscode test:live-rust
```

### 4. Rust Harness API Verification (in `rayucode-v2`)

When modifying Harness API frames or runtime commands:

```bash
cd /home/rayu/rayu/rayucode-v2
CARGO_NET_OFFLINE=true cargo test --offline -p rayucode-harness-api -p rayucode-harness-api-server
CARGO_NET_OFFLINE=true cargo test --offline -p rayucode-app-core --lib runtime_commands
```

### 5. Package `.vsix` & Smoke-Test in VS Code

```bash
cd /home/rayu/rayu/rayucode-app
pnpm build:vscode      # Builds engine packages + extension host (esbuild) + webview (Vite 6)
pnpm package:vscode    # Packages vscode/dist/rayucode-<version>.vsix
```

Launch an Extension Development Host against the staged directory (there is no `.vscode/launch.json` in `rayucode-app`):

```bash
code --extensionDevelopmentPath="$PWD/vscode/dist/extension" /path/to/trusted-workspace
```

Or install the `.vsix` into a dedicated profile:

```bash
code --profile rayu-dev --install-extension "$PWD/vscode/dist/rayucode-<version>.vsix"
```

Verify the Secondary Sidebar (`rayucode.chat`), Editor Tab (`rayucode.workspace`), `rayucode.swarm` tab, and Source Control (`workbench.view.scm`) integration across Dark, Light, and Match VS Code Theme modes.

### 6. Release

Release versioning, Marketplace PATs, `pnpm release:vscode` (`scripts/publish_vscode.mjs`), and `.github/workflows/publish-vscode.yml` are documented in `how-to-release-vscode.md` inside `Choeng-Rayu/rayucode-app`.
