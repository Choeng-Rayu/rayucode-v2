# rayu Docs

Internal engineering, architecture, protocol, and contributor documentation for the `rayucode-v2` Rust engine and shared TypeScript packages.

> **End-User Documentation:** Public user guides for CLI/TUI, Desktop, VS Code, models, plans, and hooks live in [RayuCode-Docs](https://github.com/Rayu-Code/RayuCode-Docs) and are published at [rayucode.com/docs](https://rayucode.com/docs).

## Layout

- `docs/*.md` — architecture, subsystem, and protocol docs for `rayucode-v2`.
- `docs/plans/` — forward-looking plans, roadmaps, and TODO trackers (may be partially implemented or historical).
- `docs/audits/` — point-in-time audits and reviews (historical snapshots).
- `docs/proposals/` — design proposals not yet committed to.
- `docs/dev/` — developer-facing process and testing notes.
- `docs/designs/` — subsystem design documents.
- `docs/codebase-map/` — detailed subsystem and crate-mapping notes.
- `docs/benchmarks/` & `docs/discovery-baselines/` — benchmark results and baseline measurements.
- `docs/evidence/` — verification evidence and probe artifacts.
- `docs/finance/` & `docs/sponsors/` — internal budget models and sponsor integration docs.
- `docs/superpowers/` — dated feature design specs and implementation plans.
- `docs/badges/` & `docs/images/` — README badges and documentation images.

## Key entry points

- **Engine Contract & Ecosystem (Read First):** [`ECOSYSTEM.md`](./ECOSYSTEM.md)
- **Multi-Product Architecture Overview:** [`MULTI_PRODUCT_ARCHITECTURE.md`](./MULTI_PRODUCT_ARCHITECTURE.md)
- **Per-Product Developer Guides**:
  - CLI & TUI (Rust + Ratatui): [`PRODUCT_CLI_DEV.md`](./PRODUCT_CLI_DEV.md)
  - Desktop App (Electron + React in [`Choeng-Rayu/rayucode-app`](https://github.com/Choeng-Rayu/rayucode-app)): [`PRODUCT_DESKTOP_DEV.md`](./PRODUCT_DESKTOP_DEV.md) & [`DESKTOP_AUTH_SDK.md`](./DESKTOP_AUTH_SDK.md)
  - VS Code Extension (`vscode/` in [`Choeng-Rayu/rayucode-app`](https://github.com/Choeng-Rayu/rayucode-app)): [`PRODUCT_VSCODE_DEV.md`](./PRODUCT_VSCODE_DEV.md)
  - RayuCode Web (Next.js App Router in `Choeng-Rayu/rayu-web`): [`PRODUCT_WEB_DEV.md`](./PRODUCT_WEB_DEV.md)
  - Shared Packages (`rayucode-sdk`, `@rayu-dev/rayucode-sdk`, `@rayu-dev/rayucode-session-core`, `@rayu-dev/rayucode-ui`, `@rayu-dev/rayucode-acp-client`): [`SHARED_PACKAGES_DEV.md`](./SHARED_PACKAGES_DEV.md)
- **Protocol, Harness & IDE Integration:**
  - [`HARNESS.md`](./HARNESS.md) — Harness NDJSON bridge protocol and client integration
  - [`ACP.md`](./ACP.md) — Agent Client Protocol (`rayu acp`) for external IDEs (Zed, JetBrains, Neovim)
  - [`RUNTIME_COMMANDS.md`](./RUNTIME_COMMANDS.md) — Slash-command metadata and `RuntimeCommand` routing
  - [`PANELS.md`](./PANELS.md) — TUI side-panel and diagram protocol
  - [`user-response.md`](./user-response.md) — Inline desktop `user_response` tool contract
- **Core Engine & Runtime Architecture:**
  - [`SERVER_ARCHITECTURE.md`](./SERVER_ARCHITECTURE.md), [`MODULAR_ARCHITECTURE_RFC.md`](./MODULAR_ARCHITECTURE_RFC.md), [`CRATE_OWNERSHIP_BOUNDARIES.md`](./CRATE_OWNERSHIP_BOUNDARIES.md), [`CODEBASE_MAP.md`](./CODEBASE_MAP.md)
  - [`SWARM_ARCHITECTURE.md`](./SWARM_ARCHITECTURE.md) — Multi-agent swarm coordination
  - [`MEMORY_ARCHITECTURE.md`](./MEMORY_ARCHITECTURE.md), [`MEMORY_BUDGET.md`](./MEMORY_BUDGET.md), [`MEMORY_INCIDENT_RUNBOOK.md`](./MEMORY_INCIDENT_RUNBOOK.md)
  - [`CONTEXT_COMPACTION.md`](./CONTEXT_COMPACTION.md) — What fills the context, and when it is compacted
  - [`SOFT_INTERRUPT.md`](./SOFT_INTERRUPT.md) & [`SESSION_HIBERNATION.md`](./SESSION_HIBERNATION.md)
  - [`MODEL_USAGE.md`](./MODEL_USAGE.md) & [`SYSTEM_PROMPT_CONFIG.md`](./SYSTEM_PROMPT_CONFIG.md)
  - [`AMBIENT_MODE.md`](./AMBIENT_MODE.md) & [`SAFETY_SYSTEM.md`](./SAFETY_SYSTEM.md)
- **Auth, Hooks & Remote / SSH:**
  - [`AUTH_CREDENTIAL_SOURCES.md`](./AUTH_CREDENTIAL_SOURCES.md) — Rayu session/API-key resolution and credential paths
  - [`HOOKS.md`](./HOOKS.md) & [`SPAWN_HOOK.md`](./SPAWN_HOOK.md) — Lifecycle hooks and terminal spawn hook
  - [`NATIVE_SSH.md`](./NATIVE_SSH.md) & [`ssh-slash-commands.md`](./ssh-slash-commands.md) — Remote SSH sessions and `/ssh` commands
  - [`PHONE.md`](./PHONE.md) — The RayuCode phone app: pairing, rights, and the command `phone`
  - [`CLAUDE_BRIDGE.md`](./CLAUDE_BRIDGE.md) — `--claude-code` / `--claude-app` bridge
  - [`MCP_REMOTE.md`](./MCP_REMOTE.md) — Remote MCP servers and OAuth 2.1
- **Terminal, Keybinds & Configuration:**
  - [`WINDOWS.md`](./WINDOWS.md), [`TERMINAL_CAPABILITIES.md`](./TERMINAL_CAPABILITIES.md)
  - [`TUI_COLOR_CONFIGURATION.md`](./TUI_COLOR_CONFIGURATION.md), [`KEYMAP_CONFLICTS.md`](./KEYMAP_CONFLICTS.md), [`WRAPPERS.md`](./WRAPPERS.md)
- **Refactoring & Quality:**
  - [`REFACTORING.md`](./REFACTORING.md), [`plans/CODE_QUALITY_10_10_PLAN.md`](./plans/CODE_QUALITY_10_10_PLAN.md)
- **Providers (Historical / Test-Gated Notes):**
  - [`PROVIDER_DOCTOR.md`](./PROVIDER_DOCTOR.md), [`AWS_BEDROCK_PROVIDER.md`](./AWS_BEDROCK_PROVIDER.md) *(third-party direct provider runtimes are disabled in production Rayu-only builds)*
- **Releases, Updates & Licensing:**
  - [`../RELEASING.md`](../RELEASING.md), [`RELEASE_CICD_GUIDE.md`](./RELEASE_CICD_GUIDE.md), [`PUBLIC_RELEASE_BUILDS.md`](./PUBLIC_RELEASE_BUILDS.md), [`UPDATE_CHANNELS.md`](./UPDATE_CHANNELS.md), [`RELEASE_LICENSING.md`](./RELEASE_LICENSING.md)
  - VS Code Marketplace release runbook: `how-to-release-vscode.md` in [`Choeng-Rayu/rayucode-app`](https://github.com/Choeng-Rayu/rayucode-app/blob/main/how-to-release-vscode.md)

## Conventions

- Docs describing current behavior live at the top level; anything speculative goes in `plans/` or `proposals/`.
- Prefer updating an existing doc over adding a near-duplicate.
- Root of the repo should only hold README, CONTRIBUTING, RELEASING, AGENTS, LICENSE, `how-to-run.md`, and similar meta files. Put subsystem docs here.
