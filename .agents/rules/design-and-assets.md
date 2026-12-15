---
trigger: always_on
---

# RayuCode Shared Design, Tokens & Engine-Split Rule

1. **Repository Boundary:** `rayucode-v2` owns the shared Rust engine (`crates/`, `src/`), CLI/TUI, `sdk/typescript`, `packages/*`, and the golden visual specs (`DESIGN.md`, `prototype/`). Both RayuCode Desktop and RayuCode for VS Code (`vscode/`) live exclusively in `Choeng-Rayu/rayucode-app` — never recreate duplicate `desktop/` or `vscode/` apps inside `rayucode-v2`.
2. **Source of Truth:** Always read `DESIGN.md` before touching shared UI tokens or components. Inside `packages/ui/`, style exclusively with semantic `--rc-*` CSS custom properties and `rc-*` Tailwind classes (`packages/ui/src/styles/tailwind.preset.ts`); match `prototype/` 1:1.
3. **Strict Styling Ban:** Never introduce raw hex colors (`#...`), arbitrary Tailwind color values (`bg-[#...]`), default shadcn zinc/slate classes, or UI emojis in TSX.
4. **Verification Gate:** Run per-package TypeScript checks (`pnpm --dir sdk/typescript run check`, `pnpm --dir packages/session-core run check`, `pnpm --dir packages/ui run check`, `pnpm --dir packages/acp-client run check` — or `npm --prefix <pkg> run check`) before committing; run `pnpm test:release-scripts` inside `Choeng-Rayu/rayucode-app` when changing client release scripts there.
