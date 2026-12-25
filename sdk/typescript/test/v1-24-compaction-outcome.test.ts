/**
 * Harness API v1.24: a compaction reports how it ended (`compaction_outcome_v1`).
 */

import { test } from "node:test";
import assert from "node:assert/strict";
import {
  API_VERSION_MINOR,
  COMPACTION_OUTCOME_CAPABILITY,
  KNOWN_EVENT_KINDS,
} from "../dist/index.js";

test("v1.24 exports the compaction_ended event and its capability", () => {
  assert.ok(API_VERSION_MINOR >= 24);
  assert.equal(COMPACTION_OUTCOME_CAPABILITY, "compaction_outcome_v1");
  assert.ok(KNOWN_EVENT_KINDS.includes("compaction_ended"));
});
