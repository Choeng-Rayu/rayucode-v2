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

Desktop and VS Code pin an engine release in `rayucode-app/engine.json`
(`version`, plus `sdk/typescript`, `packages/session-core`, `packages/ui`).
That pin usually lags `main`, so at any moment users run mixed versions:

- a new daemon with an older Desktop or VS Code client,
- an older daemon (already running, or auto-update pending) with a newer client,
- a CLI that is newer than both.

Every engine change must keep all of these combinations working.

## Product isolation (protocol 1.17)

Each product signs in to its Rayu account on its own and runs its own daemon.
Everything else in `~/.rayu` stays one shared copy.

| Separate per product | Shared by all products |
| --- | --- |
| Rayu account sign-in file | Sessions (labeled by the product that has them open) |
| Daemon process, daemon socket, `api-bridge` socket | Skills, MCP servers, `config.toml`, memory |
| Backend sign-in row (`client_auth_sessions`), revoked on its own | Provider credentials (Claude, OpenAI, ...) and the Rayu API key |

- The product comes from `--product <cli|vscode|desktop>` on `rayu serve` and
  `rayu api-bridge`, or `RAYU_PRODUCT`. Default is `cli`. Aliases `rayucode`,
  `vs-code`, `studio` and `tui` are accepted.
- Sign-in files: CLI keeps `~/.rayu/rayu-auth.json`. VS Code uses
  `~/.rayu/auth/vscode.json` and Desktop `~/.rayu/auth/desktop.json`
  (directory 0700, files 0600). Signing out of VS Code or Desktop leaves the
  shared API key in place. Signing out of the CLI clears it, as before.
- Runtime dir: `$XDG_RUNTIME_DIR/rayu-vscode` and `.../rayu-desktop` hold the
  non-CLI sockets. The CLI keeps the old path. An explicit `RAYU_RUNTIME_DIR`
  is used verbatim. The companion socket stays machine-wide.
- Login: the browser opens `{web}/cli-login?port=&state=&client=<product>`
  (no `client` for the CLI). The code is redeemed at `/cli/token`,
  `/vscode/token` or `/desktop/token`, and the refresh call sends
  `x-rayu-client`. Wire values stay `cli`, `rayucode` (VS Code) and `studio`
  (Desktop) so billing rows do not change.
- A session that is live in one product is refused in another, with
  "Session '…' is open in RayuCode <owner>". Owner records live in
  `~/.rayu/active_products/<session_id>` and ignore dead PIDs.
- The bridge advertises `product_isolation` and `product:<id>` in
  `Capabilities`. Clients read the product with `productFromCapabilities()`.
  An older daemon advertises neither, so a client must not assume isolation.
- Users see and revoke each sign-in at `{web}/dashboard/apps`
  (`GET`/`DELETE {api}/me/sessions`).

## Contract surfaces

| Surface | Location | Who breaks if it changes |
| --- | --- | --- |
| Harness API types: `ApiRequest`, `ApiEvent`, `RuntimeCommand`, `Capabilities` | `crates/rayucode-harness-api` | Desktop, VS Code, SDK users |
| Protocol version | `API_VERSION_MAJOR` / `API_VERSION_MINOR` in `crates/rayucode-harness-api/src/lib.rs`, mirrored in `sdk/typescript/src/protocol.ts` | Client version negotiation |
| API bridge server and framing | `crates/rayucode-harness-api-server` | Desktop, VS Code |
| Daemon protocol | `crates/rayucode-protocol` | CLI/TUI clients of the daemon, bridge |
| Rust SDK | `crates/rayucode-sdk` | Rust clients |
| TS SDK | `sdk/typescript` (`@rayu-dev/rayucode-sdk`, plus the `/browser` subpath with no Node builtins) | Desktop, VS Code extension host and webviews |
| Session reducer | `packages/session-core` | Desktop, VS Code |
| Shared UI | `packages/ui` (rules in `DESIGN.md`, baseline in `prototype/`) | Desktop, VS Code |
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
   and `packages/ui` together and keep `npm run check:ts` green.
6. Keep CLI flags the clients spawn stable. Add new flags; deprecate old ones
   without removing them.
7. Do not add Desktop or VS Code UI code here. Ship engine and package changes
   here, then bump `engine.json` in `rayucode-app`.
8. For each change, write down which products are affected and whether
   `rayucode-app` needs a follow-up. Put it in the commit body or PR description.

## Hosted services the engine talks to

These services live in separate repositories that are not part of this
checkout. This section covers only the contract the engine depends on. For
the full service map and the Web Bridge relay, see `rayu-web/AGENTS.md`.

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
- Every request sends `x-rayu-client` from `RAYU_CLIENT_PRODUCT`, falling
  back to the product from `RAYU_PRODUCT` (`cli`, `rayucode`, `studio`, `api`). The backend and gateway use it for attribution,
  so set it correctly when a new product entry point launches the engine.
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
| `sdk/typescript`, `packages/*` | `npm run typecheck:ts && npm run check:ts` |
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
