# Shared Packages Developer Guide (`rayucode-sdk`, `@rayu-dev/rayucode-*`)

This guide explains how to develop, extend, and test the shared Rust and TypeScript packages inside `rayucode-v2` that power CLI/TUI, **Electron Desktop** & **VS Code Extension** (`Choeng-Rayu/rayucode-app`), and external ACP clients.

---

## Package Overview

| Package | Path | Language / Target | Consumers |
|---|---|---|---|
| `rayucode-harness-api` | [`crates/rayucode-harness-api`](../crates/rayucode-harness-api) | Rust (wire schema `v1.21`) | Daemon bridge + Rust SDK + TS parity test |
| `rayucode-sdk` | [`crates/rayucode-sdk`](../crates/rayucode-sdk) | Rust (blocking + SSH + `AuthClient`) | Rust automation & tools |
| `@rayu-dev/rayucode-sdk` | [`sdk/typescript`](../sdk/typescript) | TypeScript (Node `>= 20`) | **Desktop Main**, **VS Code Extension Host**, `session-core` |
| `@rayu-dev/rayucode-sdk/browser` | [`sdk/typescript/src/browser.ts`](../sdk/typescript/src/browser.ts) | Pure TypeScript (zero Node builtins) | **`packages/ui`**, **Desktop Renderer**, **VS Code Webview** |
| `@rayu-dev/rayucode-session-core` | [`packages/session-core`](../packages/session-core) | TypeScript (`./host`, `./client`, Vitest) | **Desktop** & **VS Code** session/workspace/socket-pool/turn core |
| `@rayu-dev/rayucode-ui` | [`packages/ui`](../packages/ui) | React 18/19 + TypeScript + CSS/Tailwind | Shared React components, theme tokens, `sessionReducer`, Markdown/Diff |
| `@rayu-dev/rayucode-acp-client` | [`packages/acp-client`](../packages/acp-client) | TypeScript (Node `>= 20`, Vitest) | External ACP hosts & Node tooling driving `rayu acp` |

---

## 1. Updating Protocol `v1.21` (`rayucode-harness-api` ↔ `@rayu-dev/rayucode-sdk`)

Schema drift is enforced automatically by unit tests on both sides (`schema_snapshot` / `capability_coverage` in Rust and `test/schema-parity.test.ts` in TypeScript).

### Checklist when adding an `ApiRequest` or `ApiEvent` variant
1. Update the Rust enums in `crates/rayucode-harness-api/src/requests.rs` and `crates/rayucode-harness-api/src/events.rs`.
2. Bump `API_VERSION_MINOR` in both:
   - `crates/rayucode-harness-api/src/lib.rs`
   - `sdk/typescript/src/protocol.ts`
3. Mirror the TypeScript union variant and add its snake_case tag to `KNOWN_REQUEST_KINDS` / `KNOWN_EVENT_KINDS` in `sdk/typescript/src/protocol.ts`.
4. Translate internal daemon messages in `crates/rayucode-harness-api-server/src/translate.rs`.
5. Update `packages/session-core` and/or `packages/ui/src/state/sessionReducer.ts` if shared session/UI state needs to handle the new event (keeping browser modules free of Node builtins).
6. Verify parity:
   ```bash
   CARGO_NET_OFFLINE=true cargo test --offline -p rayucode-harness-api -p rayucode-harness-api-server
   pnpm --dir sdk/typescript check
   ```

---

## 2. `@rayu-dev/rayucode-sdk/browser` Rule

Because Vite, esbuild, and browser bundles reject `node:net`, `node:fs`, `node:child_process`, or `Buffer`:
- **`sdk/typescript/src/browser.ts`** must ONLY re-export browser-safe modules (`protocol.ts`, `rayuCredits.ts`, `errors.ts`).
- `sdk/typescript/test/browser.test.ts` walks the compiled `dist/browser.js` dependency graph and fails if any `node:*` import or `Buffer` reference slips in.

### Credits API Parity
Both `@rayu-dev/rayucode-sdk/browser` and Rust `rayucode_sdk` expose the exact same micro-credit (`1_000_000` per credit) formatting:
- TypeScript: `formatRayuCredits`, `rayuCreditsLabel`, `formatRayuCreditsExact`, `rayuCreditsTooltip`, `RayuCreditsAccumulator`
- Rust: `format_rayu_credits`, `rayu_credits_label`, `format_rayu_credits_exact`, `rayu_credits_tooltip`, `RayuCreditsAccumulator`

---

## 3. `@rayu-dev/rayucode-session-core` (`packages/session-core`)

`packages/session-core` provides the shared host and client session infrastructure consumed by both Desktop and VS Code in `Choeng-Rayu/rayucode-app`:
- **`@rayu-dev/rayucode-session-core/host`** — host-side workspace registry, socket pool, and harness adapter.
- **`@rayu-dev/rayucode-session-core/client`** (also re-exported at root `.`) — browser-safe client session state and turn reconciliation.
- Run checks: `pnpm --dir packages/session-core check` (runs `tsc --noEmit`, `vitest run`, and `tsc`).

---

## 4. Extending `@rayu-dev/rayucode-ui` (`packages/ui`)

### Directory Map
```text
packages/ui/
  src/
    adapter/
      types.ts          # RayucodePlatformAdapter contract (web | vscode capabilities)
      transports.ts     # createWebSocketAdapter, createPostMessageAdapter
      context.tsx       # <RayucodePlatformProvider> & useRayucodePlatform()
    state/
      sessionReducer.ts # Pure Harness v1.21 state machine (streams, tools, credits, todos, perms)
    markdown/
      renderMarkdown.ts # marked + highlight.js + xss allowlist sanitizer
    components/
      RayucodeWorkspace.tsx # Full drop-in workspace (Sidebar + Header + Transcript + Composer)
      ChatTranscript.tsx, TurnCreditsFooter.tsx, ThinkingBlock.tsx
      Composer.tsx, ModelSelector.tsx, AgentActivityBar.tsx
      ToolCallCard.tsx, PermissionCard.tsx, DiffViewer.tsx
      TaskChecklistCard.tsx (./tasks), swarm/* (./swarm)
      SessionSidebar.tsx, SessionHeader.tsx, SettingsPanel.tsx
      TodoListCard.tsx, MarkdownRenderer.tsx, Icons.tsx
    styles/
      tokens.css        # Cascade layers + spacing/radius/typography tokens (no colors)
      components.css    # Semantic --rc-* rules (zero hardcoded hex)
      themes/web.css    # Web light/dark tokens (--rc-*)
      themes/vscode.css # VS Code --vscode-* variable mapping (zero hardcoded hex)
      tailwind.preset.ts# Shared Tailwind extend config (bg-rc-canvas, text-rc-accent, etc.)
  test/
    boundary.test.ts    # Ensures zero acquireVsCodeApi, zero Node builtins, zero hex in vscode.css
    session-reducer.test.ts
    components.test.ts  # SSR, XSS sanitization, TurnCreditsFooter, DiffViewer tests
```

### Design Rules for Shared Components
1. **Zero host globals inside `packages/ui`**:
   - Never call `acquireVsCodeApi()` or assume `window.WebSocket` inside components; route host actions through `useRayucodePlatform()` / `RayucodePlatformAdapter`.
   - `packages/ui/test/boundary.test.ts` fails if `acquireVsCodeApi` or `node:*` imports appear anywhere under `packages/ui/src/`.
2. **Zero hardcoded colors in `components.css` and `themes/vscode.css`**:
   - Always use semantic CSS custom properties (`var(--rc-bg)`, `var(--rc-fg)`, `var(--rc-accent)`, `var(--rc-border)`, etc.).
3. **XSS-safe Markdown**:
   - All model and tool output rendered as HTML must pass through `renderSafeMarkdown()` in `packages/ui/src/markdown/renderMarkdown.ts`.

---

## 5. `@rayu-dev/rayucode-acp-client` (`packages/acp-client`)

Typed bidirectional ACP v1 JSON-RPC 2.0 client (`AcpClient.spawn(...)`), IDE config generators (`buildIdeAcpConfig`), and `-32000` auth error helpers for external ACP integrations (`rayu acp`). See [`ACP.md`](./ACP.md).

---

## 6. Running Per-Package TypeScript Checks

`rayucode-v2` has no root `package.json`. Run checks per package with `pnpm --dir`:

```bash
# From /home/rayu/rayu/rayucode-v2
pnpm --dir sdk/typescript check
pnpm --dir packages/session-core check
pnpm --dir packages/ui check
pnpm --dir packages/acp-client check
```

Each package exposes `typecheck`, `build`, `test`, and `check` scripts in its own `package.json`. To test changes end-to-end inside `../rayucode-app`, run `pnpm sync:engine && pnpm install && pnpm build:engine && pnpm verify && pnpm verify:vscode` in `rayucode-app`.
