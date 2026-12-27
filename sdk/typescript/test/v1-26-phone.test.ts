/**
 * Harness API v1.26: the RayuCode phone app is paired with this computer by the
 * runtime command `phone` (`phone_v1`).
 */

import { test } from "node:test";
import assert from "node:assert/strict";
import {
  API_VERSION_MINOR,
  KNOWN_RUNTIME_COMMANDS,
  PHONE_CAPABILITY,
  RayucodeClient,
} from "../dist/index.js";
import type { PhoneStatus } from "../dist/index.js";
import { startMockHarness } from "./mock-harness.ts";

test("v1.26 exports the phone command and its capability", () => {
  assert.ok(API_VERSION_MINOR >= 26);
  assert.equal(PHONE_CAPABILITY, "phone_v1");
  assert.ok(KNOWN_RUNTIME_COMMANDS.includes("phone"));
});

test("v1.26 pairs a phone without a session", async () => {
  const status: PhoneStatus = {
    on: true,
    name: "Dara's Mac",
    port: 47820,
    addresses: ["192.168.0.7"],
    asking: { name: "Galaxy S24", number: "4821", expires_at_ms: 1798360990000 },
    phones: [],
  };
  const requests: Array<Record<string, unknown>> = [];
  const mock = await startMockHarness({
    capabilities: ["sessions", "global_runtime_commands", PHONE_CAPABILITY],
    onRequest(req, send) {
      if (req.req !== "global_runtime_command") return;
      const { id, v: _v, ...request } = req;
      requests.push(request);
      send({
        v: 1,
        reply_to: id,
        ev: "runtime_command_result",
        session_id: "",
        command: "phone",
        data: status,
        message: "",
      });
    },
  });
  const client = await RayucodeClient.connect({ socketPath: mock.socketPath });
  try {
    assert.ok(client.supports(PHONE_CAPABILITY));
    const { data } = await client.globalRuntimeCommand("phone");
    const { asking } = data as PhoneStatus;
    assert.deepEqual(data, status);
    await client.globalRuntimeCommand("phone", ["confirm", asking!.number, "default"]);
  } finally {
    client.close();
    await mock.close();
  }
  const request = (args: string[]) => ({ req: "global_runtime_command", command: "phone", args });
  assert.deepEqual(requests, [request([]), request(["confirm", "4821", "default"])]);
});
