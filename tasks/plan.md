# One default model for RayuCode subagents

**Status — proposed implementation.** This plan covers the system admin, the two catalog APIs, the Rust engine, CLI/TUI, Desktop and VS Code. [Implementation checklist](todo.md)

## Product behavior

An administrator selects one hosted chat model in **System Admin → Models → Default subagent model**. A new Rayu worker uses that model automatically when the caller can use it. Users can override it once, for the current session, or globally. The coordinator decides what to delegate and how to divide the work. It cannot silently change the chosen model.

Remove Fast, Balanced and Capable from the admin editor, badges, worker picker, prompt and routing decisions. There is no replacement tier list. Main chat model selection, subscription plans, pricing, and independent Review, Judge, Memory and Ambient settings retain their existing behavior.

| Entry point | Proposed behavior |
|---|---|
| `/subagent-model` | Open the quick model picker. Show the effective model and its source. |
| `/agent` | Open advanced settings. The Subagent Model row opens the same picker. Keep optional profiles, other role settings and delegation instructions here. |
| `/agents` | Preserve the existing spelling and arguments as an alias. |
| `/subagent <task>` | Launch immediately using the shared policy. Explicit human `--model` or `--model profile:NAME` applies to one run. |
| `/swarm-prompt` | Keep the shortcut for coordinator instructions. Editing this prompt never changes the model policy. |

The picker has **Use default**, **Inherit main model**, and the existing available model routes. At session scope, Use default clears the session selection and displays the global choice or Rayu default it will use. At global scope it clears the user's global pin. Inherit always means the current parent model and its credentials, even if a global pin exists. Show the resolved source before saving. Never copy the admin's current model ID into user preferences.

## Resolve once, at spawn

Use a single Rust resolver for both pickers, status commands, native and runtime launches, swarm spawns and the separate swarm task runner. Its result includes the model, provider and auth route, effort, profile identity if any, decision source, and any fallback reason.

1. Honor an explicit **human** one-run choice, including an explicitly requested profile.
2. Apply the session's worker choice. Read the canonical swarm role override first, with the legacy session field as a compatibility fallback.
3. Apply the user's global worker choice, respecting the existing environment override.
4. For a Rayu-hosted coordinator, use the eligible admin default from the current product and credential's catalog. Resolve it as a Rayu route even when another provider has a model with the same name.
5. If the admin setting is absent or inaccessible, inherit the parent route and show the reason. A coordinator using another provider retains that provider unless the user explicitly selects another route. If a user's explicit pin is invalid or inaccessible, give an actionable error and retain the preference. Never silently switch providers or billing routes.

**One example.** The main model is A and the admin selects B. Manual and delegated workers use B. A user pins C globally and selects D for one session. Both launch paths use D in that session and C elsewhere. Clearing the session choice restores C. Clearing the global choice restores B. When the admin changes B to E, unpinned workers use E after catalog refresh. Existing workers and resumed workers keep their original route.

### Correct two existing inconsistencies

- Manual launches in `server/client_actions.rs` and TUI `app/commands.rs` prefill a fallback and send it as an explicit choice. Runtime launches in `server/runtime_commands.rs` consult the role map. Pass intent through to the resolver and keep a missing choice absent. Resolve a profile once so its effort is preserved.
- Today the coordinator can pass a raw model or profile that beats the default. Update `swarm_prompt.md`, the swarm tool schema and `list_models` together. Enforce the policy again on the server for cached prompts, old clients and alternative task routes. Derive user intent from an authenticated user action, never from an agent-supplied flag. Preserve permissions, access checks, allowlists and existing role-specific restrictions. A suggested profile cannot override the worker model. Keep profile-based routing available when the user selects it.

Make `agent_model_overrides["swarm"]` authoritative for new writes through either command. When legacy settings conflict, the explicit role override wins and the UI identifies the conflict. Migrate a legacy-only pin on the next edit. Clear or synchronize the legacy value in the same operation, including persisted session metadata, so reset and resume cannot resurrect a stale pin. Preserve legacy request names and return compatible snapshots to older clients. Treat `default` as clear and `inherit` as an explicit choice in the new UI. Translate legacy reset requests at the old boundary.

## Admin and catalog contract

The two services share Postgres. Store one nullable `app_settings.default_subagent_model_id` referencing `hosted_models.id` with `ON DELETE SET NULL`. This avoids competing per-model tags and keeps the assignment stable across renames. Start unset and let the admin explicitly choose the rollout model. Do not infer it from old tags or sort order.

Proposed admin endpoints are `GET` and `PATCH /admin/subagent-default`. The write body is `{"modelId": 42}` or `{"modelId": null}` to clear. Require admin authorization, validate an enabled tool-capable hosted chat model, record old and new IDs in the audit log, and refresh the catalog snapshot. Display an unavailable selection when a model is later disabled. Provide a clear action. Keep unrelated credit settings out of this form.

Publish one optional field beside the existing catalog payload in both responses.

```json
{ "defaultSubagentModel": "example-model-b" }
```

| Route | Publication rule |
|---|---|
| Backend `GET /me/entitlements` | Resolve the assigned ID against the caller's usable models, including effective team and access-policy decisions. |
| Gateway `GET /v1/models` and its chat view | Use the current entitlement snapshot and the visible chat models after API-key allowlist filtering. Apply the same check on the JWT fallback path. |

Publish the public model code only if enabled, tool-capable and usable. Otherwise omit the field without revealing a restricted model name. A successful refresh with the field absent clears a previous default. Network, authentication or malformed-response failures preserve the last good catalog within its existing endpoint, product and credential scope. Sign-out, account switches and known revocations must never reuse an unrelated or denied selection. A gateway denial remains authoritative.

The Rust provider parses and caches the new field with the model list. Use normal prefetch, explicit refresh and long-lived session updates. No synchronous catalog fetch per spawn. Display a fallback reason when the catalog is cold. An explicit refresh bypasses the normal TTL.

## Rollout and compatibility

1. Add the nullable setting and audited admin API. Deploy both catalog readers before changing the UI. Keep old database columns through the rollback window.
2. Publish the new field on both endpoints. During mixed versions, keep the legacy response shape for old consumers only. If a default is eligible, derive all three legacy keys from that same code. Otherwise publish an empty legacy map. New engines ignore those keys. Remove the adapter when supported old clients no longer require it.
3. Release the engine and TUI together. Keep existing requests and runtime commands. If adding typed wire fields, make them optional, gate new behavior by capability, bump the Rust and TypeScript protocol minor together and refresh schema snapshots. Preserve all six release targets, checksums and app dispatch.
4. Update Desktop and VS Code in `rayucode-app`, sync the engine release through `engine.json` and retain a fallback for older daemons. Replace duplicate Swarm and Default Subagent Model controls with one setting. Retain the other four roles.
5. Retire per-model tag writes, tier badges and legacy response adapters after the compatibility window. Drop obsolete columns in a separate migration. Roll back by clearing the new assignment or reverting the affected release while the old schema is available.

**Claude integration.** Today's tier mapping feeds the Claude bridge. Keep external family aliases separate from Rayu's worker policy. Pass the eligible worker default to the Claude Code launcher's dedicated subagent setting, respecting an explicit user choice. Preserve the selected main model, existing Claude Desktop alias behavior and older bridge response compatibility. Avoid mapping all main model aliases to the worker default.

**Release gate.** With admin B, main A and user C, the two authenticated catalog routes, both commands, manual launches and autonomous spawns must agree. Exercise this with cold and refreshed caches, a restricted API key, a busy coordinator, mixed app versions and session resume. Verify the actual worker route as well as the displayed setting.
