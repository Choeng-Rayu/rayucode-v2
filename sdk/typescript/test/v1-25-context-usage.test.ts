/**
 * Harness API v1.25: what fills the context, and when it is compacted
 * (`context_usage_v1`).
 */

import { test } from "node:test";
import assert from "node:assert/strict";
import {
  API_VERSION_MINOR,
  CONTEXT_USAGE_CAPABILITY,
  KNOWN_RUNTIME_COMMANDS,
  RayucodeClient,
} from "../dist/index.js";
import { startMockHarness } from "./mock-harness.ts";

test("v1.25 exports the autocompact command and its capability", () => {
  assert.ok(API_VERSION_MINOR >= 25);
  assert.equal(CONTEXT_USAGE_CAPABILITY, "context_usage_v1");
  assert.ok(KNOWN_RUNTIME_COMMANDS.includes("autocompact"));
});

test("v1.25 sends the sizes and the instructions of the user", async () => {
  const requests: Array<Record<string, unknown>> = [];
  const usage = { model: "opus", window: 1_000_000, used: 55_000, measured: true, parts: [] };
  const mock = await startMockHarness({
    capabilities: ["sessions", "runtime_commands", CONTEXT_USAGE_CAPABILITY],
    onRequest(req, send) {
      if (req.req !== "runtime_command" && req.req !== "compact") return;
      const { id, v: _v, ...request } = req;
      requests.push(request);
      const reply = { v: 1, reply_to: id, session_id: "s1" };
      send(
        req.req === "compact"
          ? { ...reply, ev: "compacted", message: "started" }
          : {
              ...reply,
              ev: "runtime_command_result",
              command: req.command,
              data: { context_usage: usage },
              message: "",
            },
      );
    },
  });
  const client = await RayucodeClient.connect({ socketPath: mock.socketPath });
  try {
    assert.deepEqual(await client.contextUsage("s1"), usage);
    await client.autoCompact("s1");
    await client.autoCompact("s1", 300_000);
    await client.autoCompact("s1", "auto");
    await client.compact("s1");
    await client.compact("s1", "keep the API schema");
  } finally {
    client.close();
    await mock.close();
  }
  const command = (command: string, args: string[]) => ({
    req: "runtime_command",
    session_id: "s1",
    command,
    args,
  });
  assert.deepEqual(requests, [
    command("context", ["usage"]),
    command("autocompact", []),
    command("autocompact", ["300000"]),
    command("autocompact", ["auto"]),
    { req: "compact", session_id: "s1" },
    { req: "compact", session_id: "s1", instructions: "keep the API schema" },
  ]);
});
