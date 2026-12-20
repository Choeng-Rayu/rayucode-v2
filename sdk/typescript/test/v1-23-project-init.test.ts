/**
 * Harness API v1.23: explicit deterministic project `/init` (`project_init_v1`)
 * capability and `RuntimeCommand` parity with Rust.
 */

import { test } from "node:test";
import assert from "node:assert/strict";
import {
  API_VERSION_MINOR,
  KNOWN_RUNTIME_COMMANDS,
  PROJECT_INIT_CAPABILITY,
} from "../dist/index.js";

test("v1.23 exports project_init_v1 capability and init runtime command", () => {
  assert.ok(API_VERSION_MINOR >= 23);
  assert.equal(PROJECT_INIT_CAPABILITY, "project_init_v1");
  assert.ok(KNOWN_RUNTIME_COMMANDS.includes("init"));
});
