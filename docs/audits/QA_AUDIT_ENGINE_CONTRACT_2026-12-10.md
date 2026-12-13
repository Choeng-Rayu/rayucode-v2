# Engine Contract QA Audit — Desktop & VS Code consumers

- **Date:** 2026-12-10
- **Method:** Read-only static trace of `rayucode-v2` @ `main` (`d9083a0`) and its consumers in `rayucode-app` @ branch `dev`.
- **Scope:** `crates/rayucode-harness-api`, `crates/rayucode-harness-api-server`, `crates/rayucode-app-core` (permission gate and tool registry), `crates/rayucode-protocol`.
- **Companion documents:**
  - Desktop: `rayucode-app/docs/QA_AUDIT_DESKTOP_2026-12-10.md`
  - VS Code: `rayucode-app/vscode/docs/QA_AUDIT_VSCODE_2026-12-10.md`

## Limits

1. **The consumers are not pinned to this checkout.** `rayucode-app/engine.json:3` reads `"version": "latest"`, resolved at build time. Everything below is verified against `rayucode-v2` `main` `d9083a0`. If the app resolves a different release, re-check against that tag before acting.
2. **`rayucode-v2` has uncommitted work.** `git status` showed 24 changed paths, including `crates/rayucode-app-core/src/tool/mod.rs`, `crates/rayucode-app-core/src/tool/permission_gate.rs`, `crates/rayucode-harness-api-server/src/lib.rs`, and `crates/rayucode-harness-api-server/src/capabilities.rs`. Line numbers were re-verified against the **working tree**.
3. **No engine build or test was run.** All findings are source-confirmed.

---

## 1. Confirmed defect — three Office tools have no permission class

`crates/rayucode-app-core/src/tool/permission_gate.rs` classifies tools in `classify_exact` (`:41-113`). `classify_tool` (`:32-39`) falls back to `ToolPermissionClass::Command` when no arm matches:

```rust
// permission_gate.rs:37-38
let resolved = super::Registry::resolve_tool_name(unqualified);
classify_exact(resolved).unwrap_or(ToolPermissionClass::Command)
```

`read_word`, `write_word`, and `read_powerpoint` have no arm, so all three are classified **`Command`**. Desktop registers all three (`rayucode-app/electron/desktop-tools.ts:180, 199, 218`).

### Effect on permission modes

`is_tool_hidden_for_mode` (`permission_gate.rs:129-143`) hides `Edit` and `Command` tools in both `Plan` and `Orchestrator`:

| Tool | Class | Plan / Orchestrator | Ask (Default) | Auto-edit | Full Manage |
|---|---|---|---|---|---|
| `read_word` | `Command` (fallback) | **hidden and blocked** | prompts | prompts | auto |
| `read_powerpoint` | `Command` (fallback) | **hidden and blocked** | prompts | prompts | auto |
| `write_word` | `Command` (fallback) | **hidden and blocked** | prompts | **prompts** | auto |
| `read_excel` | `ReadOnly` (`:58`) | available | no prompt | no prompt | auto |
| `write_excel` | `Edit` (`:81`) | hidden | prompts | **auto** | auto |
| `create_powerpoint` | `Edit` (`:82`) | hidden | prompts | **auto** | auto |
| `list_templates` | `ReadOnly` (`:60`) | available | no prompt | no prompt | auto |
| `browser_snapshot` | `ReadOnly` (`:59`) | available | no prompt | no prompt | auto |
| `save_template` | `Edit` (`:83`) | hidden | prompts | **auto** | auto |

Two concrete user-visible consequences:

1. **Read-only Word and PowerPoint reads are blocked in Plan mode.** `read_word` and `read_powerpoint` mutate nothing, yet `Plan` hides them (`:131-136`). The agent cannot read a `.docx` or `.pptx` while planning.
2. **`write_word` prompts in Auto-edit while `write_excel` does not.** `write_excel` is `Edit` (auto-allowed under `AcceptEdits`); `write_word` is `Command` (always prompts). The same class of operation behaves differently by file format.

This matches the app repo's own open handoff at `rayucode-app/docs/superpowers/plans/2026-12-01-engine-office-permissions-handoff.md`, which states the engine work is "not started". That handoff also claims `engine.json` is pinned to `v3.0.13`; it is not — see §4.

### Risk tier follows the class, so it is consistent

`crates/rayucode-app-core/src/tool/mod.rs:2239-2265` derives the tier **from** the permission class:

```rust
// mod.rs:2259-2264
match permission_gate::classify_tool(resolved) {
    ReadOnly | Coordinate => "safe",
    Edit => "bounded",
    Command => "confirm",
}
```

`permission_gate.rs:821-822` sets `risk_tier` from that function on every `PermissionRequest`. So the three missing tools surface as `"confirm"`, which is consistent with their `Command` class. Fixing the class fixes the tier automatically.

---

## 2. Retracted — the "risk tier contradicts permission class" finding

An earlier pass reported that `list_templates` and `browser_snapshot` are `ReadOnly` in the gate but `"confirm"` in the risk tier. **That is wrong.**

`crates/rayucode-harness-api-server/src/translate.rs:1948-2083` does contain a second, independent `infer_permission_risk_tier` whose default arm is `_ => "confirm"` (`:2080`) and which does not list `list_templates` or `browser_snapshot`. But it is a **fallback only**, used when the daemon event carries no `risk_tier`:

```rust
// translate.rs:2610-2613
let risk_tier = event["risk_tier"]
    .as_str()
    .map(str::to_string)
    .or_else(|| Self::infer_permission_risk_tier(tool_name, &event["input"]));
```

The daemon always populates `risk_tier` (`permission_gate.rs:821-822`), so on the live path `list_templates` and `browser_snapshot` are `"safe"`, matching their `ReadOnly` class. The `translate.rs` table is dead on the normal path.

**Not a defect, but worth noting:** the two tables can drift. `translate.rs` is the only tier source when `supports_permissions` is false or the event shape is unexpected (`translate.rs:2596-2609`). If it is ever reached for an Office tool, it would report `"confirm"` where the gate says `ReadOnly`. Keeping both in sync is a maintenance obligation, not a current bug.

---

## 3. Capability advertisement (verified)

`crates/rayucode-harness-api-server/src/lib.rs:905-944`. Unconditional capabilities plus conditional chains:

| Capability | Source | Condition |
|---|---|---|
| `PRODUCT_ISOLATION_CAPABILITY`, `MODEL_ACCESS_GOVERNANCE_CAPABILITY` | `:905-906` | always |
| product capability (`Product::current()`) | `:910-912` | always |
| `session_connections` | `:913` | `user_connections_supported` |
| `global_runtime_commands` | `:914` | `global_runtime_commands_supported` |
| `exact_session_fork` | `:915` | `exact_session_fork_supported` |
| model-route presentation | `:916-921` | daemon caps contain it |
| `runtime_commands`, `background_tasks`, `swarm_control`, **`swarm_mutations_v1`**, `swarm_live_events`, `overnight_v1`, `schedules_cron_v1`, `skills_install_v1`, `mcp_control`, `telegram_control`, `config_features`, `doctor` | `:922-940` | all gated on `runtime_commands_supported` (`:938`) |
| `telegram_remote` | `:941` | `telegram_remote_supported` |
| `session_tools` | `:942` | `session_tools_supported` |

**Correction to an earlier audit pass:** `swarm_mutations_v1` **is** advertised, at `lib.rs:927`. A previous pass reported "exact search returned zero matches" and concluded the capability could never be true. That search was faulty. VS Code's gating on it (`rayucode-app/vscode/host/runtime/featureRouters.ts:3971, 3992, 4094, 4125, 4146, 4230, 4273, 4313`) is correct. The gap is on the Desktop side, which never reads capability strings at all — see the Desktop audit, §1 P2.

### Consumer mismatch

| Consumer | Reads capability strings? | Evidence |
|---|---|---|
| VS Code host | yes, via `hasCapability` | `featureRouters.ts:2777-2779` |
| VS Code webview | yes, via `operationAvailable` | `webview/src/lib/operation-result.ts:39-50` |
| Desktop | **no** — `CapabilitiesPayload` is `{ commands, permission_modes, features }` | `rayucode-app/src/lib/ipc-client.ts:138-142` |

---

## 4. Release reproducibility

| Evidence | Detail |
|---|---|
| `rayucode-app/engine.json:3` | `"version": "latest"`; no `bundledVersion` key. |
| `rayucode-app/scripts/sync-engine.mjs:185-191` | `isLatestEngineSelector(version)` routes to `runLatestSync`. |
| `rayucode-app/scripts/sync-engine.mjs:219-230` | `resolveLatestEngineVersion({ repo })`, then writes `sync-meta.json` with `resolved: "latest"`. |
| `rayucode-app/scripts/stage-rayu-binary.mjs:164-170` | Same resolution for the Rust sidecar. |
| `rayucode-app/.github/workflows/ci.yml:31, 70` | Both jobs run `node scripts/sync-engine.mjs --remote`. |
| `rayucode-v2/AGENTS.md` | States clients "pin an engine release in `engine.json`". |

Resolution is **fail-closed**: `resolveLatestEngineVersion` calls `assertReleaseIsComplete` (`scripts/lib/engine-release.mjs:225-230`), and `stage-rayu-binary.mjs:184-198` verifies `SHA256SUMS` and aborts on mismatch. So this is **safe but not reproducible** — two builds of the same commit can bundle different engine releases, and the resolved tag is not recorded in `engine.json`.

`scripts/use-latest-engine.mjs --pin` writes a concrete tag via `writeEngineVersion` (`scripts/lib/engine-release.mjs:253-259`), which refuses an invalid tag. The mechanism to pin exists and is not in use.

---

## 5. Protocol census (`rayucode-v2` @ `d9083a0`)

Counts from complete `awk` range extraction over each enum body.

| Enum | Variants (incl. `Unknown`) | Source |
|---|---:|---|
| `ApiRequest` | 59 | `crates/rayucode-harness-api/src/requests.rs` |
| `ApiEvent` | 65 | `crates/rayucode-harness-api/src/events.rs` |
| `RuntimeCommand` | 37 | `crates/rayucode-harness-api/src/runtime_commands.rs` |
| Curated slash commands | 35 | `crates/rayucode-harness-api-server/src/capabilities.rs` (`curated_commands`) |
| `PermissionMode::ALL` | 5 | `crates/rayucode-harness-api/src/requests.rs:487-493` |
| `API_VERSION` | `1.20` | `crates/rayucode-harness-api/src/lib.rs:67, 78` |

### Curated slash commands (35)

`compact` · `effort` · `model` · `clear` · `fork` · `rewind` · `rename` · `save` · `mode` · `orchestrator` · `review` · `judge` · `context` · `cache` · `info` · `skills` · `memory` · `mcp` · `agents` · `swarm` · `subagent` · `subagent-model` · `autoreview` · `autojudge` · `background` · `doctor` · `features` · `refresh-models` · `fast` · `transport` · `overnight` · `schedules` · `ambient` · `telegram` · `search`

### Permission modes (5)

`default` (Ask, `is_default: true`) · `accept_edits` (Auto-edit) · `plan` (Plan) · `full_manage` (Full Manage) · `orchestrator` (Orchestrator) — labels and descriptions at `capabilities.rs` `curated_permission_modes`.

### Contract notes verified

- `ApiRequest::ForkSession` documents `up_to_message_index` / `up_to_message_id` as an **inclusive 0-based boundary** (`requests.rs:122-129`). Both consumers honour it.
- `ApiRequest::GlobalRuntimeCommand` exists and is dispatched by app-core; consumers use it for global reads so no phantom session is created.
- Swarm runtime subcommands include at least `spawn`, `stop`, `dm`, `broadcast`, `label` / `set_label`, `salvage`, `approve_plan` / `reject_plan` (`crates/rayucode-app-core/src/server/runtime_commands.rs`, `parse_swarm_spawn_args` at `:651`).

---

## 6. Proposed additive fix (not approved, not implemented)

Recorded so the audit is actionable. **No engine code was changed.**

Add three arms to `classify_exact` in `crates/rayucode-app-core/src/tool/permission_gate.rs`:

| Tool | Proposed class | Rationale |
|---|---|---|
| `read_word` | `ReadOnly` (alongside `read_excel` at `:58`) | Reads a file, mutates nothing. |
| `read_powerpoint` | `ReadOnly` (alongside `read_excel` at `:58`) | Reads a file, mutates nothing. |
| `write_word` | `Edit` (alongside `write_excel` at `:81`) | Bounded document write, same shape as `write_excel`. |

This needs **no protocol change**, no new capability, and no `API_VERSION_MINOR` bump — it only changes classification. It matches the app repo's handoff (`rayucode-app/docs/superpowers/plans/2026-12-01-engine-office-permissions-handoff.md`).

Contract checklist for whoever implements it (`rayucode-v2/AGENTS.md`):

1. **Products affected:** CLI/TUI, Desktop, VS Code — name them in the commit body.
2. **Protocol:** additive only; no new fields, no capability gate, no schema snapshot change expected.
3. **Shared TS packages:** `npm run check:ts` in `rayucode-v2`.
4. **CLI flags:** unchanged.
5. **Service calls:** unchanged.
6. **Release:** all 6 targets, `SHA256SUMS`, `engine-released` dispatch intact.
7. **Follow-up:** `rayucode-app` needs an `engine.json` decision (pin or bump) — see §4.

Existing tests that will need updating, because they assert the current (wrong) classification: `permission_gate.rs:924-1012` (`tool_classification_covers_all_four_classes`) and `:1013-1076` (`plan_mode_hides_and_blocks_edit_and_command_tools`). Adding `read_word` / `read_powerpoint` to the read-only arm and `write_word` to the edit arm changes what those tests assert.

---

## 7. Open decisions

1. **Engine pin.** Should `rayucode-app/engine.json` be pinned to a tag, and which? Currently `latest`; `scripts/use-latest-engine.mjs --pin` can do it.
2. **Office permission fix.** Implement §6 in `rayucode-v2` (additive, no protocol change), or leave audit-only?
3. **Translate fallback table.** Should `infer_permission_risk_tier` in `translate.rs` be brought in line with `assess_tool_risk_tier`, or deleted as unreachable? It is currently dead on the normal path.

## 8. Assumptions

- This document records findings and a proposal. No engine code was changed.
- `rayucode-v2` `main` is the reference. If a consumer resolves a different release, §1 and §3 must be re-checked against that tag.
