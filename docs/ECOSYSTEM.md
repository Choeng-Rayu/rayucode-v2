# RayuCode Ecosystem and Engine Contract

This repository (`rayucode-v2`) holds the one Rust engine behind every
RayuCode product. A change here ships to three products at once and talks to
three hosted services. Read this before changing the protocol, the shared
TypeScript packages, CLI flags the clients spawn, auth/billing calls, or the
release pipeline.

## Products built on the engine

| Product | Repo / path | How it runs the engine | Shared code it consumes |
| --- | --- | --- | --- |
| CLI + TUI | `rayucode-v2` (`src/`, `crates/rayucode-tui`, `crates/rayucode-app-core`) | In-process, plus the daemon socket | Rust crates directly |
| RayuCode Desktop | `Choeng-Rayu/rayucode-app` (`src/`, `electron/`, Electron + React 19) | Stages the `rayu` binary at build time, talks to `rayu api-bridge` | `@rayu-dev/rayucode-sdk`, `@rayu-dev/rayucode-session-core`, `@rayu-dev/rayucode-ui` |
| RayuCode for VS Code | `Choeng-Rayu/rayucode-app` (`vscode/`) | Downloads and auto-updates the verified `rayu` binary from this repo's GitHub Releases | Same three TS packages |

Desktop and VS Code configure their engine source in `rayucode-app/engine.json`
(currently tracking `"version": "latest"` with `bundledVersion` stamped in
release CI, or a pinned release via `pnpm engine:latest --pin`, plus
`sdk/typescript`, `packages/session-core`, and `packages/ui`). Clients and
CLI binaries can be at different versions, so at any moment users run mixed
versions:

- a new daemon with an older Desktop or VS Code client,
- an older daemon (already running, or auto-update pending) with a newer client,
- a CLI that is newer than both.

Every engine change must keep all of these combinations working.

## Unified Shared Engine & Per-Product Identity (protocol 1.21+)

As of protocol **1.21** (`API_VERSION_MINOR = 21`), CLI/TUI, RayuCode Desktop, and RayuCode for VS Code share **one versioned binary store** and **one local daemon + Harness API bridge** while preserving independent per-product sign-in, attribution, and multi-UI live session mirroring.

| Separate per product (connection-scoped) | Shared across all products |
| --- | --- |
| Rayu account sign-in file (`rayu-auth.json`, `auth/desktop.json`, `auth/vscode.json`) | Single versioned binary store (`~/.rayu/builds/versions/<ver>/rayu` on Unix; `%LOCALAPPDATA%\rayu\builds\versions\<ver>\rayu.exe` on Windows; `$RAYU_HOME/builds` when set) under one cross-language `install.lock` |
| Backend sign-in row (`client_auth_sessions`), per-product refresh lock, and isolated model/entitlement/usage caches | Single local daemon (`rayu serve` at `base_runtime_dir()/rayu.sock`) and single Harness API bridge (`rayu api-bridge` at `base_runtime_dir()/rayu-api.sock`) |
| `x-rayu-client` header (`cli`, `desktop`, `vscode`, plus Rust wire IDs `studio`, `rayucode`) and active-product session badges (`SessionInfo.active_products`) | Sessions (attached simultaneously by multiple UIs with live `PeerUserMessage` + stream mirroring), skills, MCP servers, `config.toml`, memory, provider credentials, and shared Rayu API key |

- **Connection recovery**: A successful Harness API handshake requires the native daemon. If the API listener survives a daemon exit, the Desktop and VS Code launcher starts the daemon through the same `rayu api-bridge` entry point and reuses the listening bridge. On Linux, a GUI without `XDG_RUNTIME_DIR` can discover the current user's private `/run/user/<uid>`. Claude Code and Claude Desktop use HTTP listeners in the shared daemon. Those listeners keep it available between requests, and active forwarded responses defer packaged runtime upgrades.
- **Per-connection product identity**: Clients connect to `sharedApiSocketPath()` (`base_runtime_dir()/rayu-api.sock`) and declare `Hello.product` (`"cli"`, `"desktop"`, or `"vscode"`). The shared bridge validates `Hello.product` strictly, echoes `product_isolation`, `product:<id>`, `shared_daemon_v1`, `multi_product_sessions`, and (on local listeners only, omitted on `--stdio`) `upgrade_runtime_v1`, and tags daemon requests with `client_product`.
- **Sign-in files & cache isolation**: CLI keeps `~/.rayu/rayu-auth.json`; VS Code uses `~/.rayu/auth/vscode.json`; Desktop uses `~/.rayu/auth/desktop.json` (directory `0700`, files `0600`). Per-product token refresh, `AuthStatus` cache, hosted `CatalogCache`, and disk entitlement/usage caches stay isolated inside the single daemon. Signing out of Desktop or VS Code leaves the shared API key and other products' sign-ins intact; signing out of CLI clears the shared API key.
- **Multi-UI live session mirroring & permission safety**: CLI, Desktop, and VS Code can attach to the same live session concurrently without disconnecting peers. Peer prompts broadcast as `PeerUserMessage { session_id, content, product? }`, `SessionInfo.active_products` reports live attached products, and `~/.rayu/active_products/<session_id>` stores `<pid> <primary_product> [product1,product2,...]` (preserving legacy 2-token compatibility). Effective session permission mode never silently escalates when a more-permissive client attaches to a more-restrictive session (most-restrictive attached mode wins; active turn prompters are tracked per turn and fail closed if no interactive prompter remains).
- **Standalone auto-check & auto-install**: Installing only Desktop or only VS Code on a fresh machine checks for a verified Rust engine (rejecting legacy Node `rayu-cli` and untrusted workspace binaries), downloads and SHA-256 verifies the latest release into the shared store (writing `.sha256` `0o600` + `managed-binary.json` + channel markers), and starts the shared `api-bridge` + `serve` without `RAYU_PRODUCT`. Subsequent products reuse the binary and running daemon with zero duplicate downloads.
- **Idle-only safe upgrades (`upgrade_runtime_v1`)**: `ApiRequest::UpgradeRuntime { candidate }` verifies `candidate` strictly inside `<builds_dir>/versions/<strict_semver>/` against owner-only `.sha256` before any execution, returns `"busy"` whenever any product has an active turn (clients defer cleanly instead of killing the shared daemon), and atomically reloads both daemon and bridge once idle (Unix `exec()`, Windows detached `--wait-for-pid` with same-session `rayu.exe` verification). Tools and limits an app has set for a chat (`configure_tools`) do not hold an upgrade back. The new version continues with them, so nothing is allowed that was not allowed before, and an app's own tools answer again as soon as it has reconnected and registered them.
- **Backward-compatibility fallback (`< v1.21`)**: Legacy `--product <cli|vscode|desktop>` and `RAYU_PRODUCT` isolated runtime dirs (`$XDG_RUNTIME_DIR/rayu-vscode`, `.../rayu-desktop`) remain supported. If an older `< v1.21` CLI daemon occupies `base_runtime_dir()/rayu-api.sock` without advertising `shared_daemon_v1`, Desktop and VS Code attempt an idle upgrade when supported or fall back cleanly to their legacy isolated sockets so per-product sign-in is preserved. `RayucodeClient.launch()` also continues to provide isolated private instances for SDK automation.
- **Isolated daemons never adopt the CLI channels**: a daemon started with `RAYU_PRODUCT=vscode` or `desktop` reloads into its own binary, never into `~/.rayu/builds/shared-server`, `stable`, or `current`, and never reports those channels as an update. Those channels belong to the CLI daemon; an isolated daemon is upgraded only through its app's `UpgradeRuntime` request.
- Users see and revoke each product sign-in independently at `{web}/dashboard/apps` (`GET`/`DELETE {api}/me/sessions`).

## Contract surfaces

| Surface | Location | Who breaks if it changes |
| --- | --- | --- |
| Harness API types: `ApiRequest`, `ApiEvent`, `RuntimeCommand`, `Capabilities` | `crates/rayucode-harness-api` | Desktop, VS Code, SDK users |
| Protocol version | `API_VERSION_MAJOR` / `API_VERSION_MINOR` in `crates/rayucode-harness-api/src/lib.rs`, mirrored in `sdk/typescript/src/protocol.ts` | Client version negotiation |
| API bridge server and framing | `crates/rayucode-harness-api-server` | Desktop, VS Code |
| Daemon protocol | `crates/rayucode-protocol` | CLI/TUI clients of the daemon, bridge |
| Rust SDK | `crates/rayucode-sdk` | Rust clients |
| TS SDK | `sdk/typescript` (`@rayu-dev/rayucode-sdk`, plus the `/browser` subpath with no Node builtins) | Desktop, VS Code extension host and webviews |
| Session reducer | `packages/session-core` (`@rayu-dev/rayucode-session-core`) | Desktop, VS Code |
| Shared UI | `packages/ui` (`@rayu-dev/rayucode-ui`, rules in `DESIGN.md`, baseline in `prototype/`) | Shared React UI components, theme tokens, adapters |
| ACP client | `packages/acp-client` (`@rayu-dev/rayucode-acp-client`) | External ACP IDEs & Node tooling (`rayu acp`) |
| CLI flags and subcommands spawned by clients (`rayu api-bridge`, `rayu serve`, `--socket`, ...) | `src/cli` | Desktop, VS Code launchers |
| Release artifacts | `.github/workflows/release.yml` (6 OS/arch binaries + `SHA256SUMS`, `engine-released` dispatch) | Desktop packaging, VS Code downloader, installers |
| Rayu service calls | `crates/rayucode-base/src/rayu/*`, `crates/rayucode-provider-rayu-runtime` | All three products (login, credits, models) |

## Compatibility rules

1. Protocol changes are additive. New fields are `Option<_>` or have
   `#[serde(default)]`. Unknown fields and enum variants must be tolerated on
   both sides. Never rename or remove a field, variant, or command in place.
2. Bump `API_VERSION_MINOR` for additive changes and keep the TS mirror in
   `sdk/typescript/src/protocol.ts` equal. `API_VERSION_MAJOR` changes only
   with explicit maintainer sign-off and a migration plan for `rayucode-app`.
3. Gate new behavior behind a `Capabilities` flag so an old client never
   receives events it cannot render, and a new client can detect an old daemon.
4. Update the schema snapshot and capability coverage tests
   (`crates/rayucode-harness-api/src/harness_api_tests/`) in the same change.
5. If the TS packages change, update `sdk/typescript`, `packages/session-core`,
   `packages/ui`, and `packages/acp-client` together and run each package's
   `pnpm --dir <pkg> check` (`typecheck`, `test`, `build`).
6. Keep CLI flags the clients spawn stable. Add new flags; deprecate old ones
   without removing them.
7. Do not add Desktop or VS Code UI code here. Ship engine and package changes
   here, then bump `engine.json` in `rayucode-app`.
8. For each change, write down which products are affected and whether
   `rayucode-app` needs a follow-up. Put it in the commit body or PR description.

## Hosted services the engine talks to

These services live in separate repositories that are not part of this
checkout. This section covers only the contract the engine depends on. For
`rayu-web` (including Option A doc sync from [`Rayu-Code/RayuCode-Docs`](https://github.com/Rayu-Code/RayuCode-Docs) published at [`https://rayucode.com/docs`](https://rayucode.com/docs)), see [`PRODUCT_WEB_DEV.md`](./PRODUCT_WEB_DEV.md) and `rayu-web/AGENTS.md`.

| Service | Role | Engine base URL (default) | Override |
| --- | --- | --- | --- |
| `rayu-backend` (NestJS) | Accounts, auth tokens, entitlements, billing, admin, Socket.IO Web Bridge relay | `https://api.rayucode.com/api` | `RAYU_API_URL` |
| `rayu-gateway-rust` (Rust, Axum) | LLM gateway: proxies Rayu-plan traffic to upstream providers, meters credits | `https://gateway.rayucode.com` | `RAYU_GATEWAY_URL` |
| `rayu-web` (Next.js) | Public site, dashboard, CLI login page, pricing | `https://rayucode.com` | `RAYU_WEB_URL` |

`rayu-backend` and `rayu-gateway-rust` share one Postgres database. The
defaults and the validation live in `crates/rayucode-base/src/rayu/urls.rs`.

Endpoints the engine calls:

| Endpoint | Service | Caller |
| --- | --- | --- |
| `GET {web}/cli-login?port=&state=[&client=]` (browser) | rayu-web | `rayu/login.rs` |
| `POST {api}/cli/token`, `/vscode/token`, `/desktop/token` | rayu-backend | `rayu/login.rs` |
| `POST {api}/cli/refresh` | rayu-backend | `rayu/refresh.rs` |
| `GET {api}/me` | rayu-backend | `rayu/api.rs` |
| `GET {api}/me/entitlements` (JWT model catalog) | rayu-backend | `rayu/api.rs`, `provider-rayu-runtime/src/catalog.rs` |
| `GET {gateway}/v1/credits` | rayu-gateway-rust | `rayu/api.rs`, `rayu/apikey.rs` (API-key validation) |
| `GET {gateway}/v1/models` (API-key model catalog) | rayu-gateway-rust | `provider-rayu-runtime/src/catalog.rs` |
| `POST {gateway}/anthropic/v1/messages` (SSE) | rayu-gateway-rust | `provider-rayu-runtime/src/lib.rs` |
| `{web}/dashboard`, `/dashboard/api-keys`, `/plans` (links only) | rayu-web | `rayu/urls.rs` |

Rules for service code:

- Bearer credentials (account JWT, or a `rayu_sk_live_…` key from
  `RAYU_API_KEY`) are sent only to validated base URLs: https to any host,
  plain http only to loopback, and no embedded userinfo. An invalid override
  falls back to the production default. Keep this guarantee.
- Every request sends `x-rayu-client` derived from the active connection's product identity: Rust sends `cli`, `studio` (Desktop), `rayucode` (VS Code), or `api` (`RAYU_CLIENT_PRODUCT=api`), while `rayucode-app` TypeScript auth/notification clients (`electron/auth-bridge.ts`, `vscode/host/auth/rayuHostAuthManager.ts`) send `"desktop"` and `"vscode"` directly (accepted by current gateways). The backend and gateway use this header for attribution.
- The model catalog comes from the services. Follow "Provider model discovery"
  in `AGENTS.md`: cache, force-refresh, keep the last good catalog, and keep
  the gateway's `display_order`.
- Changing a request or response shape is a cross-repo change. Coordinate it
  with the backend or gateway. Keep the old shape accepted until every
  supported engine version has moved off it.
- The engine never holds upstream provider secrets for Rayu-plan traffic.
  Those stay inside the gateway.

## Checks to run per change

| You touched | Run in `rayucode-v2` |
| --- | --- |
| `crates/rayucode-harness-api*`, `crates/rayucode-protocol`, `crates/rayucode-sdk` | `cargo test -p rayucode-harness-api -p rayucode-harness-api-server` |
| `sdk/typescript`, `packages/*` | `pnpm --dir sdk/typescript check && pnpm --dir packages/session-core check && pnpm --dir packages/ui check && pnpm --dir packages/acp-client check` |
| `crates/rayucode-base/src/rayu/*`, `crates/rayucode-provider-rayu-runtime` | `cargo test -p rayucode-provider-rayu-runtime` and `cargo test -p rayucode-base --lib rayu::` |
| `src/cli` flags or subcommands | `cargo test -p rayucode --lib cli::` and smoke-test `rayu api-bridge --help` |
| `.github/workflows/release.yml`, `packaging/` | Keep all 6 targets, the `SHA256SUMS` step and the `engine-released` dispatch. Check with a preview release (`preview.yml`, see `RELEASING.md`) |

Downstream check in `rayucode-app`, before or right after an engine release
that changes any contract surface:

```bash
pnpm sync:engine && pnpm install && pnpm build:engine && pnpm verify && pnpm verify:vscode
```

## Automatic reminder hook

`scripts/hooks/engine-contract-check.sh` is a `post_tool_feedback` hook. When
an agent edits a file on a contract surface, the hook adds a short checklist
to the tool result. The checklist names the affected products, the rules, and
the commands to run. The hook does nothing for other files or other
repositories. See `AGENTS.md` for how to install it.
