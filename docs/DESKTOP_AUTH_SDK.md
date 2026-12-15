# Desktop Rayu Authentication Architecture

RayuCode Desktop (`Choeng-Rayu/rayucode-app`) authenticates users with **Rayu Cloud OAuth** (`rayu login` browser loopback flow) or a **Rayu API key** (`RAYU_API_KEY`, `rayu_sk_live_…`). Authentication lives in Electron's main process — never in the sandboxed renderer — and integrates with the shared Harness API `v1.21` engine.

> **Production Scope:** Released `rayu` binaries are Rayu-only (`other_providers_enabled() == false` in `crates/rayucode-build-meta`). Desktop does not expose third-party OAuth or BYOK provider sign-in flows.

---

## Electron Auth Modules (`Choeng-Rayu/rayucode-app`)

| Component | File in `rayucode-app` | Responsibility |
|---|---|---|
| **Auth Manager** | `electron/auth-bridge.ts` (`RayuAuthManager`) | Manages loopback OAuth server, manual callback completion, token refresh, `RAYU_API_KEY` validation, cached credits/models, and state broadcasts (`auth-changed`) |
| **Shared Auth Helpers** | `electron/shared/rayu-product-auth.ts` | Shared by Desktop and VS Code (`rayuHostAuthManager.ts`): URL validation, directory precedence, `0600`/`0700` file hardening, `/desktop/token` & `/cli/refresh` requests, `rayu.env` read/write, cache purging |
| **Preload IPC Bridge** | `electron/preload.cjs` (`window.rayu.auth`) | Exposes `getState`, `refresh`, `signInWithBrowser`, `cancelSignIn`, `signInWithApiKey`, `completeCallback`, `signOut`, `onAuthChange`, and model-access policy IPCs under `assertTrustedSender` |

---

## Shared `v1.21` Daemon, `Hello.product`, & Session Isolation

In Harness API `v1.21+` (`shared_daemon_v1`, `product_isolation`):

1. **Shared Socket & Handshake:** Desktop connects to `sharedApiSocketPath()` (`base_runtime_dir()/rayu-api.sock` on Unix, named pipe on Windows) — spawning `rayu --no-update api-bridge --api-socket <path>` with `RAYU_PRODUCT` stripped — and sends `Hello.product: "desktop"`.
2. **Per-Product Sign-In Storage (`ownsDesktopSignIn`):**
   - When the connected engine advertises `product_isolation` and `product:desktop`, Desktop reads and writes **`<authDir>/auth/desktop.json`** (`0700` directory, `0600` file).
   - `<authDir>` resolves in exact parity with `crates/rayucode-base/src/rayu/urls.rs`:
     ```text
     RAYU_AUTH_CONFIG_DIR > RAYU_HOME > RAYU_CONFIG_DIR > ~/.rayu
     ```
   - CLI keeps `<authDir>/rayu-auth.json` and VS Code keeps `<authDir>/auth/vscode.json`. Signing out of Desktop when `product_isolation` is enabled removes only `auth/desktop.json` and leaves CLI/VS Code sessions and the shared `RAYU_API_KEY` intact.
3. **Pre-Isolation & `< v1.21` Compatibility:**
   - Before an engine connection confirms `product_isolation` (or when talking to a `< v1.21` engine), Desktop uses `<authDir>/rayu-auth.json` and `/cli/token`. Once `setProductIsolation(true)` runs on a pre-isolation sign-in, `migratePreIsolationSession` promotes it to `auth/desktop.json`.
   - If a `< v1.21` engine without `shared_daemon_v1` occupies the shared socket, `daemon-client.ts` falls back to launching an isolated `--product desktop` instance.

---

## OAuth Loopback Flow & `RAYU_API_KEY`

### 1. Browser OAuth (`signInWithBrowser` / `completeManualCallback`)

1. `RayuAuthManager.signInWithBrowser()` generates a 16-byte random hex `state`, starts an ephemeral HTTP server on `127.0.0.1` (random port), and opens `{web}/cli-login?port=<port>&state=<state>&client=desktop` (omitting `client` when non-isolated) in the OS browser (`shell.openExternal`, falling back to `open` / `rundll32` / `xdg-open`).
2. `pendingAuthUrl` is exposed in `RayuAuthState` so the UI can show a manual copy/paste fallback if a browser redirect is blocked (`completeManualCallback(rawCallbackUrl)`).
3. On callback (with 5-minute timeout), Desktop validates `state === expectedState` and exchanges the code via `POST {api}/desktop/token` (or `/cli/token` when non-isolated) with `x-rayu-client: desktop`.
4. The resulting `{ accessToken, refreshToken, expiresAt, user }` is written atomically (`0600`) to `auth/desktop.json`, and `refreshAccountDetails()` fetches credits (`GET {gateway}/v1/credits`) and model entitlements (`GET {api}/me/entitlements`).
5. Proactive refresh triggers when within `RAYU_REFRESH_SKEW_MS` (60s) of `expiresAt` via `POST {api}/cli/refresh`.

### 2. API Key (`signInWithApiKey`)

- Accepts keys prefixed with `rayu_sk_live_`, validates them against `GET {gateway}/v1/credits`, clears any Desktop OAuth session file, and saves `RAYU_API_KEY=<key>` to `<appConfigDir>/rayu.env` (`RAYU_HOME/config/rayucode`, `RAYU_CONFIG_DIR/config/rayucode`, macOS `~/Library/Application Support/rayucode`, Windows `%APPDATA%\rayucode`, or Linux `${XDG_CONFIG_HOME:-~/.config}/rayucode`).
- Whenever both an OAuth session and `RAYU_API_KEY` exist, the OAuth JWT takes precedence (`getGatewayCredential()`).
- URL overrides (`RAYU_API_URL`, `RAYU_WEB_URL`, `RAYU_GATEWAY_URL`) are validated by `isSafeRayuBaseUrl()` (HTTPS or loopback HTTP only, no embedded credentials) before sending bearer tokens.

---

## Note for Rust SDK Consumers (`crates/rayucode-sdk`)

If you are building a standalone Rust tool rather than Electron Desktop:
- `crates/rayucode-sdk` still provides `AuthClient`, `AuthOptions`, `AuthFlow`, and `RayucodeClient::notify_auth_changed()` (gated by `auth_changed_notification`), and `RayucodeClient::connect` / `launch` can pass `product` (`Hello.product` or `--product` fallback).
- In production builds, `other_providers_enabled()` is `false`, so only the `rayu` provider (`rayu login` / `RAYU_API_KEY`) is registered at runtime.
