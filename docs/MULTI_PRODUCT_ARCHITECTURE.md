# RayuCode Multi-Product Architecture & Developer Overview

> The binding engine contract (products, compatibility rules, hosted services,
> required checks) is in [`ECOSYSTEM.md`](./ECOSYSTEM.md). This page is the
> broader architecture overview.

RayuCode is a multi-product AI coding platform built around **one shared Rust agent engine and daemon** (`rayu` — including `rayu serve` and `rayu api-bridge`, plus standalone `rayucode-harness-api-bridge`), paired with a **native Rust** terminal interface and **shared TypeScript / React packages** consumed by Desktop and VS Code in [`Choeng-Rayu/rayucode-app`](https://github.com/Choeng-Rayu/rayucode-app).

## Product & Repository Matrix

| Product | UI / Stack | Repo / Location | Core Integration | Developer Guide |
|---|---|---|---|---|
| **CLI & TUI** | **Ratatui** (Rust) | `rayucode-v2` (`src/`, `crates/rayucode-tui`, `crates/rayucode-app-core`) | Direct in-process + daemon Unix socket / Windows named pipe (`rayu.sock`) | [`PRODUCT_CLI_DEV.md`](./PRODUCT_CLI_DEV.md) |
| **Desktop App** | **Electron 45 + React 19 + Tailwind v4** | `Choeng-Rayu/rayucode-app` (`src/`, `electron/`, `packages/message-ui/`) | Stages `rayu` binary, talks to `rayu api-bridge` (`v1.21`, `Hello.product: "desktop"`) via `@rayu-dev/rayucode-sdk`, `@rayu-dev/rayucode-session-core`, `@rayu-dev/rayucode-ui` | [`PRODUCT_DESKTOP_DEV.md`](./PRODUCT_DESKTOP_DEV.md) |
| **VS Code Extension** | **React 19 + VS Code Webview** | `Choeng-Rayu/rayucode-app` (`vscode/`) | Extension Host + Webview using the same 3 shared TS packages; downloads/updates `rayu` (`Hello.product: "vscode"`) | [`PRODUCT_VSCODE_DEV.md`](./PRODUCT_VSCODE_DEV.md) |
| **RayuCode Web** | **Next.js App Router + NextAuth** | `Choeng-Rayu/rayu-web` (`../rayu-web`) | Public site, dashboard, billing, OAuth handoff (`/cli-login`, `/vscode-login`), Option A docs sync from `RayuCode-Docs` | [`PRODUCT_WEB_DEV.md`](./PRODUCT_WEB_DEV.md) |

---

## System Diagram: One Core Engine, Multiple Surfaces

```text
                       ┌────────────────────────────────────┐
                       │   Shared Rust Core (rayucode-v2)   │
                       │                                    │
                       │  • rayu serve (multi-session daemon│
                       │  • Auth, Rayu Gateway, Live Models │
                       │  • Tool Execution, Swarm, MCP Pool │
                       │  • Canonical rayu_credits Engine   │
                       └──────────┬──────────────┬──────────┘
                                  │              │
                  Internal socket │              │ rayu api-bridge (or standalone bridge)
                   (rayu.sock)    │              │ (Protocol v1.21 NDJSON / rayu-api.sock)
                                  │              │
                        ┌─────────▼───┐    ┌─────┴─────────────────────────────┐
                        │  1. CLI/TUI │    │        Shared TypeScript Core     │
                        │   (Ratatui) │    │  • @rayu-dev/rayucode-sdk         │
                        └─────────────┘    │  • @rayu-dev/rayucode-session-core│
                                           │  • @rayu-dev/rayucode-ui          │
                                           └──────────┬──────────────┬─────────┘
                                                      │              │
                                           ┌──────────▼───┐    ┌─────▼──────────┐
                                           │  2. Desktop  │    │   3. VS Code   │
                                           │ (Electron 45 │    │ (Extension Host│
                                           │  + React 19) │    │  + Webview)    │
                                           └──────────────┘    └────────────────┘
                                                    (Choeng-Rayu/rayucode-app)
```

External ACP clients (Zed, JetBrains, Neovim) connect separately via `rayu acp` and `@rayu-dev/rayucode-acp-client` (see [`ACP.md`](./ACP.md)).

---

## Repository Layout

### Inside `rayucode-v2` (Core Engine + Shared SDKs & Shared UI)
- `src/`, `crates/*` — Core Rust engine, Ratatui TUI, unified `rayu` binary (`serve`, `api-bridge`, `acp`), `rayucode-harness-api` (`v1.21`), `rayucode-harness-api-server` (also builds standalone `rayucode-harness-api-bridge`), `rayucode-sdk`.
- `sdk/typescript/` — `@rayu-dev/rayucode-sdk` (Node client + `@rayu-dev/rayucode-sdk/browser` zero-Node-builtin subpath).
- `packages/session-core/` — `@rayu-dev/rayucode-session-core` (shared host/client session, workspace registry, socket pool, turn reconciliation).
- `packages/ui/` — `@rayu-dev/rayucode-ui` (shared React UI components, `RayucodePlatformAdapter`, `sessionReducer`, sanitized Markdown, diff viewer, Tailwind preset, Web & VS Code theme CSS).
- `packages/acp-client/` — `@rayu-dev/rayucode-acp-client` (ACP v1 bidirectional JSON-RPC client and IDE config helpers).

### Sibling Repositories (`/home/rayu/rayu/`)
- `../rayucode-app/` — `Choeng-Rayu/rayucode-app`: RayuCode Desktop (`src/`, `electron/`) and RayuCode for VS Code (`vscode/`), plus shared `packages/message-ui/`. Syncs TS packages from `rayucode-v2` via `engine.json` (`"version": "latest"`) and `scripts/sync-engine.mjs`.
- `../rayu-web/` — `Choeng-Rayu/rayu-web`: Public site, dashboard, billing, OAuth handoff (`/cli-login`, `/vscode-login`), and static docs synced from `Rayu-Code/RayuCode-Docs`.
- `../RayuCode-Docs/` (`Rayu-Code/RayuCode-Docs`) — Public end-user documentation repo synced into `rayu-web`.
- `rayu-backend` (NestJS) and `rayu-gateway-rust` (LLM gateway) are separate hosted services. See [`ECOSYSTEM.md`](./ECOSYSTEM.md) for the endpoints the engine calls.

---

## Key Cross-Product Contracts (Do Not Duplicate Logic)

1. **Always go through the Harness API (`v1.21`) for first-party UI clients.**
   - Desktop and VS Code (`Choeng-Rayu/rayucode-app`) never re-implement LLM SSE loops, tool registries, or session storage in TypeScript.
   - Start or connect via `rayu api-bridge` (or standalone `rayucode-harness-api-bridge`, installed by `scripts/install_release.sh`) using `Hello.product` (`"desktop"` or `"vscode"`).
2. **Preserve server-side provider & model ordering.**
   - `rayucode-v2` returns configured **Rayu Auth / `RAYU_API_KEY`** routes in exact live gateway `display_order` in `runtime_info.routes`.
   - Frontend pickers (`ModelSelector`, TUI `/model`, Desktop/VS Code pickers) must preserve backend route order rather than re-sorting alphabetically.
3. **Never duplicate Rayu credits formatting or accumulation.**
   - Micro-credit arithmetic and formatting (`"Credits: 443.76"`, `"<0.01"`, `"2.5k"`, hover tooltips) live canonically in `rayucode-session-types` / `rayucode-harness-api` (re-exported by `rayucode-sdk`) and `sdk/typescript/src/rayuCredits.ts` (re-exported by `@rayu-dev/rayucode-sdk/browser`).
4. **Keep browser bundles free of Node builtins.**
   - React UI (`packages/ui`), Electron renderer (`src/`), and VS Code Webviews import only `@rayu-dev/rayucode-sdk/browser` (or preload IPC / `RayucodePlatformAdapter`) with zero Node builtins.

---

## Quick Verification Before Any Multi-Product Change

```bash
# 1. Build & install CLI + rayucode-harness-api-bridge into ~/.local/bin/
umask 022 && CARGO_NET_OFFLINE=true bash scripts/install_release.sh --fast

# 2. Verify Rust <-> TypeScript protocol schema parity
CARGO_NET_OFFLINE=true cargo test --offline -p rayucode-harness-api -p rayucode-harness-api-server

# 3. Verify shared TypeScript packages individually (no root package.json exists)
pnpm --dir sdk/typescript check
pnpm --dir packages/session-core check
pnpm --dir packages/ui check
pnpm --dir packages/acp-client check
```

For deep dives on each shared package, see [`SHARED_PACKAGES_DEV.md`](./SHARED_PACKAGES_DEV.md).
