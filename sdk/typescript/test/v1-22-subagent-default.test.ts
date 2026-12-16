/**
 * Harness API v1.22: unified single subagent default capability and mixed-version
 * compatibility (both older daemons without `decision`/`source` and newer
 * daemons returning exact Rust `RuntimeCommand::SubagentModel` and
 * `RuntimeCommand::Agents` payloads).
 */

import { test } from "node:test";
import assert from "node:assert/strict";
import {
  API_VERSION_MINOR,
  KNOWN_RUNTIME_COMMANDS,
  SUBAGENT_DEFAULT_CAPABILITY,
  parseSubagentModelSnapshot,
} from "../dist/index.js";

test("v1.22 exports subagent_default_v1 capability and reuses existing runtime commands", () => {
  assert.ok(API_VERSION_MINOR >= 22);
  assert.equal(SUBAGENT_DEFAULT_CAPABILITY, "subagent_default_v1");
  assert.ok(KNOWN_RUNTIME_COMMANDS.includes("agents"));
  assert.ok(KNOWN_RUNTIME_COMMANDS.includes("subagent_model"));
  assert.ok(KNOWN_RUNTIME_COMMANDS.includes("subagent"));
});

test("parseSubagentModelSnapshot parses exact Rust RuntimeCommand::SubagentModel payload", () => {
  const parsed = parseSubagentModelSnapshot({
    scope: "session",
    model: "rayu:session-d",
    configured_default: "rayu:global-c",
    inherit_model: "main-a",
    effective_model: "rayu:session-d",
    source: "session_override",
    source_label: "session override",
    fallback_reason: null,
    rayu_default_subagent_model: "worker-b",
    legacy_conflict: {
      canonical: "rayu:session-d",
      legacy: "old-pin",
    },
    decision: {
      model: "session-d",
      provider_key: "rayu",
      route_api_method: "rayu",
      effort: "low",
      profile_name: null,
      source: "session_override",
      fallback_reason: null,
      inherited_parent: false,
      legacy_conflict: {
        canonical: "rayu:session-d",
        legacy: "old-pin",
      },
    },
    overrides: { swarm: "rayu:session-d", review: "claude:opus" },
  });

  assert.equal(parsed.session_choice, "rayu:session-d");
  assert.equal(parsed.global_choice, "rayu:global-c");
  assert.equal(parsed.effective_model, "rayu:session-d");
  assert.equal(parsed.rayu_default_subagent_model, "worker-b");
  assert.equal(parsed.decision_error, null);
  assert.deepEqual(parsed.legacy_conflict, {
    canonical: "rayu:session-d",
    legacy: "old-pin",
  });
  assert.equal(parsed.decision?.model, "session-d");
  assert.equal(parsed.decision?.source, "session_override");
  assert.equal(parsed.decision?.source_label, "session override");
  assert.equal(parsed.decision?.fallback_reason, null);
  assert.equal(parsed.decision?.inherited_parent, false);
});

test("parseSubagentModelSnapshot parses exact Rust RuntimeCommand::Agents payload", () => {
  const parsed = parseSubagentModelSnapshot({
    scope: "session",
    defaults: {
      swarm: "rayu:global-c",
      review: "claude:opus",
    },
    overrides: {},
    effective: {
      swarm: "rayu:global-c",
    },
    subagent_model: null,
    subagent_decision: {
      model: "global-c",
      provider_key: "rayu",
      route_api_method: "rayu",
      effort: "low",
      profile_name: null,
      source: "global_config",
      fallback_reason: null,
      inherited_parent: false,
    },
    rayu_default_subagent_model: "worker-b",
    legacy_conflict: null,
    inherit_model: "main-a",
  });

  assert.equal(parsed.session_choice, null);
  assert.equal(parsed.global_choice, "rayu:global-c");
  assert.equal(parsed.effective_model, "rayu:global-c");
  assert.equal(parsed.rayu_default_subagent_model, "worker-b");
  assert.equal(parsed.decision_error, null);
  assert.equal(parsed.decision?.source, "global_config");
  assert.equal(parsed.decision?.source_label, "global default");
  assert.equal(parsed.decision?.inherited_parent, false);

  // Sessionless global `/agents` snapshot keeps `session_choice: null`.
  const globalOnly = parseSubagentModelSnapshot({
    scope: "global",
    defaults: { swarm: "rayu:global-c" },
    overrides: {},
    subagent_model: "rayu:global-c",
    subagent_decision: {
      model: "global-c",
      provider_key: "rayu",
      route_api_method: "rayu",
      effort: "low",
      profile_name: null,
      source: "global_config",
      fallback_reason: null,
      inherited_parent: false,
    },
  });
  assert.equal(globalOnly.session_choice, null);
  assert.equal(globalOnly.global_choice, "rayu:global-c");
});

test("parseSubagentModelSnapshot surfaces decision errors cleanly without fabricating a decision", () => {
  const agentsErr = parseSubagentModelSnapshot({
    scope: "session",
    defaults: { swarm: null },
    overrides: { swarm: "profile:missing" },
    subagent_decision: { error: "Unknown agent profile 'missing'" },
  });
  assert.equal(agentsErr.decision, null);
  assert.equal(agentsErr.decision_error, "Unknown agent profile 'missing'");
  assert.equal(agentsErr.session_choice, "profile:missing");

  const subagentErr = parseSubagentModelSnapshot({
    scope: "session",
    model: "profile:missing",
    configured_default: "rayu:global-c",
    effective_model: "profile:missing",
    decision_error: "Unknown agent profile 'missing'",
    overrides: { swarm: "profile:missing" },
  });
  assert.equal(subagentErr.decision, null);
  assert.equal(subagentErr.decision_error, "Unknown agent profile 'missing'");
  assert.equal(subagentErr.global_choice, "rayu:global-c");
});

test("parseSubagentModelSnapshot degrades cleanly for older daemons omitting decision/source", () => {
  const olderSubagentPayload = parseSubagentModelSnapshot({
    subagent_model: "gpt-5.4",
    global_subagent_model: "claude:sonnet",
  });
  assert.equal(olderSubagentPayload.decision, null);
  assert.equal(olderSubagentPayload.decision_error, null);
  assert.equal(olderSubagentPayload.legacy_conflict, null);
  assert.equal(olderSubagentPayload.session_choice, "gpt-5.4");
  assert.equal(olderSubagentPayload.global_choice, "claude:sonnet");

  const rayuAdminFallback = parseSubagentModelSnapshot({
    scope: "session",
    overrides: {},
    subagent_decision: {
      model: "main-a",
      provider_key: "rayu",
      route_api_method: "rayu",
      effort: "low",
      profile_name: null,
      source: "inherit_parent",
      fallback_reason: "rayu_catalog_cold",
      inherited_parent: true,
    },
  });
  assert.equal(rayuAdminFallback.decision?.source, "inherit_parent");
  assert.equal(rayuAdminFallback.decision?.source_label, "inherit main model");
  assert.equal(rayuAdminFallback.decision?.fallback_reason, "rayu_catalog_cold");
  assert.equal(
    rayuAdminFallback.decision?.fallback_summary,
    "Rayu model catalog not yet loaded",
  );
  assert.equal(rayuAdminFallback.decision?.inherited_parent, true);
});
