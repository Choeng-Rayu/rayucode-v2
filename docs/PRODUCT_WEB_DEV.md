# Product 4: RayuCode Web Developer Guide (`Choeng-Rayu/rayu-web`)

`Choeng-Rayu/rayu-web` (sibling checkout `../rayu-web`, private repository serving the public site at [`https://rayucode.com`](https://rayucode.com)) is a **Next.js App Router + NextAuth** application. It hosts RayuCode's marketing site, installers, public documentation portal, user account dashboard, billing/credits (Stripe and Bakong KHQR), OAuth device-handoff pages, and internal admin console.

> **Important Distinction:** `rayu-web` does **not** import `@rayu-dev/rayucode-ui` or `@rayu-dev/rayucode-sdk`, and does **not** open a local `rayu-api.sock` bridge. All live account, billing, and inference operations go through `rayu-backend` (`RAYU_API_URL`) and `rayu-gateway-rust` (`RAYU_GATEWAY_URL`).

---

## Tech Stack & Directory Layout (`../rayu-web`)

| Area | Stack / Implementation | Location in `rayu-web` |
|---|---|---|
| **Framework & Auth** | Next.js (`^16.4.5`, App Router, `output: 'standalone'`), React 19, NextAuth v5, Tailwind CSS v3 | `app/`, `lib/` |
| **Marketing & Pricing** | Home (`/`), Plans (`/plans`), Models (`/models`), Download (`/download`), Changelog (`/changelog`) | `app/(main)/_home/`, `app/(main)/plans/`, `app/(main)/models/`, `app/(main)/changelog/` |
| **OAuth Handoff Routes** | Loopback browser sign-in redirects for CLI/Desktop (`/cli-login`), VS Code (`/vscode-login`), and Studio (`/studio-login`) | `app/(main)/cli-login/`, `app/(main)/vscode-login/`, `app/(main)/studio-login/` |
| **Account Dashboard & Billing** | Usage charts, API keys (`/dashboard/api-keys`), connected product sessions (`/dashboard/apps`), Stripe & KHQR top-ups | `app/(main)/dashboard/`, `app/(main)/billing/`, `app/(main)/credits/` |
| **Public Installers** | `/install`, `/install.sh`, `/install.ps1` (from `rayucode-v2/scripts/`); `/desktop`, `/install-desktop.sh`, `/install-desktop.ps1` (from `rayucode-app/scripts/`) | `app/install/`, `app/desktop/`, `public/install*.{sh,ps1}` |
| **Public Documentation** | Static SSG Markdown docs synced from `Rayu-Code/RayuCode-Docs` + SupportBot retrieval corpus | `app/(main)/docs/`, `public/docs/`, `lib/supportBot/` |
| **Admin Console** | Staff-only provider, model catalog, plan, promo, and audit management | `app/admin/` |

---

## Visual Design System (`../rayu-web/DESIGN.md`)

Unlike the older dark-only prototype specs, `rayu-web` ships a **warm-paper light default** (`<html data-theme="light">`) with an automatic/toggleable dark mode (`app/layout.tsx`, `app/InlineScript.tsx`):

| Token | Light Default | Dark Mode | Role |
|---|---|---|---|
| `primary` | `#0f7b4f` | `#3dbd84` | Brand green accent, CTAs, savings/price highlights |
| `canvas` | `#f7f7f4` | `#11110e` | Page background |
| `surface` | `#ffffff` | `#1b1b17` | Cards and elevated containers |
| `ink` | `#26251e` | `#eceae3` | Primary headings and foreground text |
| `body` | `#5a5852` | `#b4b0a5` | Body copy |
| `hairline` | `#e6e5e0` | `#2a2924` | 1px structural borders |

Typography loads `Space Grotesk` (display), `Inter` (sans), `JetBrains Mono` (code/labels), and `Instrument Serif` (italic headline accents).

---

## Public Documentation Sync Pipeline (Option A)

End-user documentation lives in the public repository **[`Rayu-Code/RayuCode-Docs`](https://github.com/Rayu-Code/RayuCode-Docs)** and is synced into `rayu-web/public/docs/` at build/CI time:

```text
Rayu-Code/RayuCode-Docs (public GitHub repo: flat 01..33-*.md + README.md)
  │
  ├── CI (.github/workflows/docs-sync.yml: cron, repository_dispatch 'docs-updated', workflow_dispatch)
  │     └── scripts/sync-public-docs.mjs (or SYNC_LOCAL_DOCS=1 from ../RayuCode-Docs)
  │           ├── Copies *.md into public/docs/ (verifies line-1 `# H1`, zero YAML frontmatter, required slugs)
  │           ├── Syncs CHANGELOG.md from Choeng-Rayu/rayucode-v2 (or RayuCode-Docs)
  │           └── Runs scripts/build-search-index.mjs -> public/docs/search-index.json
  │
  └── Next.js Build / SSG (next build --webpack)
        ├── prebuild -> scripts/copy-docs.js -> build-search-index.mjs
        ├── app/(main)/docs/getDocs.ts + docsNav.ts + [slug]/page.tsx (generateStaticParams, dynamicParams = false)
        ├── app/(main)/docs/DocsRenderer.tsx (react-markdown + remark-gfm)
        └── lib/supportBot/docs.ts (/api/support-chat corpus)
```

### Preserved Contracts in `rayu-web` Docs

- **Flat numbered filenames without YAML frontmatter:** Every guide starts with `# Title` on line 1; `getDocs.ts`, `DocsRenderer.tsx`, `build-search-index.mjs`, and `supportBot/docs.ts` rely on this convention.
- **Test-coupled slugs and headings:** `01-installation`, `02-quickstart`, `04-models`, `15-api-keys`, `17-vscode-extension`, `19-credits-and-limits`, `20-how-token-credit-charge`, and `21-policies` (including all `LOCAL_PAYMENT_TERMS_*` legal sections) are asserted by `rayu-web`'s Vitest/Jest suites.
- **Canonical URLs referenced by the Rust engine (`crates/rayucode-base/src/rayu/urls.rs`):**
  - `{web}/cli-login?port=&state=[&client=]`
  - `{web}/dashboard`
  - `{web}/dashboard/api-keys`
  - `{web}/dashboard/apps`
  - `{web}/plans`
  - `{web}/install`, `{web}/install.sh`, `{web}/install.ps1`
  - `{web}/desktop`, `{web}/install-desktop.sh`, `{web}/install-desktop.ps1`
  - `{web}/docs` (and `/docs/06-cli-reference` for CLI reference)

---

## Hosted Backend & Gateway Integration

`rayu-web` reads `RAYU_API_URL` (`https://api.rayucode.com/api`) and `RAYU_GATEWAY_URL` (`https://gateway.rayucode.com`) server-side via `lib/config.ts`:
- Never connects directly to upstream LLM providers or stores provider API keys.
- `lib/cachePolicy.js` and `proxy.ts` serve `/docs` and `/docs/:path*` as Tier 1 public cacheable routes (`auth()`, `cookies()`, and `searchParams` are forbidden there).

---

## Local Development & Verification (`../rayu-web`)

```bash
cd /home/rayu/rayu/rayu-web

# Sync local docs from sibling ../RayuCode-Docs (when testing doc updates)
SYNC_LOCAL_DOCS=1 node scripts/sync-public-docs.mjs

# Verify installer script parity with rayucode-v2 & rayucode-app
bash scripts/check-installer-sync.sh

# Run tests, lint, typecheck, and production build
npm test
npm run lint
npm run typecheck
npm run build
```
