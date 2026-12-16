/**
 * Harness API v1.22: unified single subagent default capability and mixed-version
 * compatibility (both older daemons without `decision`/`source` and newer
 * daemons returning full `SubagentModelDecision` metadata).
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

test("parseSubagentModelSnapshot reads full v1.22 decision and legacy conflict metadata", () => {
  const parsed = parseSubagentModelSnapshot({
    scope: "session",
    overrides: { swarm: "rayu:session-d", review: "claude:opus" },
    global: { swarm: "rayu:global-c" },
    decision: {
      model: "session-d",
      provider_key: "rayu",
      route_api_method: "rayu",
      effort: "low",
      profile_name: null,
      source: "session_override",
      source_label: "session override",
      fallback_reason: null,
      fallback_summary: null,
    },
    legacy_conflict: {
      canonical: "rayu:session-d",
      legacy: "old-pin",
    },
  });

  assert.equal(parsed.session_choice, "rayu:session-d");
  assert.equal(parsed.global_choice, "rayu:global-c");
  assert.deepEqual(parsed.legacy_conflict, {
    canonical: "rayu:session-d",
    legacy: "old-pin",
  });
  assert.equal(parsed.decision?.model, "session-d");
  assert.equal(parsed.decision?.source, "session_override");
  assert.equal(parsed.decision?.source_label, "session override");
  assert.equal(parsed.decision?.fallback_reason, null);
});

test("parseSubagentModelSnapshot degrades cleanly for older daemons omitting decision/source", () => {
  const olderSubagentPayload = parseSubagentModelSnapshot({
    subagent_model: "gpt-5.4",
    global_subagent_model: "claude:sonnet",
  });
  assert.equal(olderSubagentPayload.decision, null);
  assert.equal(olderSubagentPayload.legacy_conflict, null);
  assert.equal(olderSubagentPayload.session_choice, "gpt-5.4");
  assert.equal(olderSubagentPayload.global_choice, "claude:sonnet");

  const partialDecision = parseSubagentModelSnapshot({
    subagent_decision: {
      model: "worker-b",
    },
  });
  assert.equal(partialDecision.decision?.model, "worker-b");
  assert.equal(partialDecision.decision?.source, "unknown");
  assert.equal(partialDecision.decision?.source_label, "unknown");
  assert.equal(partialDecision.decision?.fallback_reason, null);
});
