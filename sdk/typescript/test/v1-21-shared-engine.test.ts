/**
 * Harness API v1.21: unified shared engine, per-connection product identity,
 * multi-UI session presence, peer user messages, and idle-only upgrade_runtime.
 */

import { test } from "node:test";
import assert from "node:assert/strict";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import fs from "node:fs";
import {
  API_VERSION_MINOR,
  MULTI_PRODUCT_SESSIONS_CAPABILITY,
  NdjsonDecoder,
  RayucodeClient,
  SHARED_DAEMON_CAPABILITY,
  UPGRADE_RUNTIME_CAPABILITY,
  sharedApiSocketPath,
  sharedLegacySocketPath,
  sharedRuntimeDir,
} from "../dist/index.js";

test("v1.21 exports shared-engine capability constants", () => {
  assert.ok(API_VERSION_MINOR >= 21);
  assert.equal(SHARED_DAEMON_CAPABILITY, "shared_daemon_v1");
  assert.equal(MULTI_PRODUCT_SESSIONS_CAPABILITY, "multi_product_sessions");
  assert.equal(UPGRADE_RUNTIME_CAPABILITY, "upgrade_runtime_v1");
});

test("shared socket resolvers ignore RAYU_PRODUCT and honor explicit overrides", () => {
  const saved = { ...process.env };
  try {
    delete process.env.RAYU_RUNTIME_DIR;
    delete process.env.RAYU_API_SOCKET;
    delete process.env.RAYU_SOCKET;
    process.env.XDG_RUNTIME_DIR = "/run/user/1000";
    process.env.RAYU_PRODUCT = "desktop";

    assert.equal(sharedRuntimeDir(), "/run/user/1000");
    assert.equal(sharedApiSocketPath(), path.join("/run/user/1000", "rayu-api.sock"));
    assert.equal(sharedLegacySocketPath(), path.join("/run/user/1000", "rayu.sock"));

    process.env.RAYU_RUNTIME_DIR = "";
    assert.equal(sharedRuntimeDir(), "/run/user/1000");

    process.env.RAYU_RUNTIME_DIR = "/custom-runtime";
    assert.equal(sharedRuntimeDir(), "/custom-runtime");
    assert.equal(sharedApiSocketPath(), path.join("/custom-runtime", "rayu-api.sock"));

    process.env.RAYU_API_SOCKET = "/explicit/api.sock";
    process.env.RAYU_SOCKET = "/explicit/daemon.sock";
    assert.equal(sharedApiSocketPath(), "/explicit/api.sock");
    assert.equal(sharedLegacySocketPath(), "/explicit/daemon.sock");
  } finally {
    process.env = saved;
  }
});

test("Unix runtime fallback uses the effective UID even when the login name differs", { skip: !process.geteuid }, (t) => {
  const saved = { ...process.env };
  const temp = fs.mkdtempSync(path.join(os.tmpdir(), "rayu-sdk-runtime-"));
  t.mock.method(fs, "lstatSync", () => { throw new Error("No login runtime directory"); });
  try {
    delete process.env.RAYU_RUNTIME_DIR;
    delete process.env.XDG_RUNTIME_DIR;
    delete process.env.RAYU_API_SOCKET;
    delete process.env.UID;
    process.env.USER = "different-login-name";
    if (process.platform === "darwin") delete process.env.TMPDIR;
    else process.env.TMPDIR = temp;
    assert.equal(sharedApiSocketPath(), path.join(os.tmpdir(), `rayu-${process.geteuid!()}`, "rayu-api.sock"));
  } finally {
    process.env = saved;
    fs.rmSync(temp, { recursive: true, force: true });
  }
});

test("Linux GUI without XDG_RUNTIME_DIR finds the CLI's private login directory", { skip: process.platform !== "linux" }, (t) => {
  const saved = { ...process.env };
  const uid = process.geteuid!();
  const dir = `/run/user/${uid}`;
  t.mock.method(fs, "lstatSync", (resolved: string) => {
    assert.equal(resolved, dir);
    return { isDirectory: () => true, uid, mode: 0o40700 };
  });
  try {
    delete process.env.RAYU_RUNTIME_DIR;
    delete process.env.XDG_RUNTIME_DIR;
    delete process.env.RAYU_API_SOCKET;
    assert.equal(sharedApiSocketPath(), path.join(dir, "rayu-api.sock"));
  } finally {
    process.env = saved;
  }
});

test("connect sends Hello.product, receives PeerUserMessage + active_products, and calls upgradeRuntime", async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "rayu-sdk-v121-"));
  const socketPath = path.join(dir, "rayu-api.sock");
  let seenHello: Record<string, unknown> | undefined;
  let seenUpgradeCandidate: string | undefined;

  const server = net.createServer((socket) => {
    const decoder = new NdjsonDecoder();
    socket.on("data", (chunk) => {
      for (const raw of decoder.push(chunk)) {
        const req = raw as Record<string, unknown>;
        const send = (frame: Record<string, unknown>) => socket.write(`${JSON.stringify(frame)}\n`);
        if (req.req === "hello") {
          seenHello = req;
          send({
            v: 1,
            reply_to: req.id,
            ev: "hello_ok",
            version: 1,
            server: "rayu/0.70.0",
            capabilities: [
              "sessions",
              "product_isolation",
              `product:${String(req.product ?? "cli")}`,
              SHARED_DAEMON_CAPABILITY,
              MULTI_PRODUCT_SESSIONS_CAPABILITY,
              UPGRADE_RUNTIME_CAPABILITY,
            ],
          });
        } else if (req.req === "list_sessions") {
          send({
            v: 1,
            reply_to: req.id,
            ev: "sessions",
            sessions: [
              {
                session_id: "sess-1",
                status: "idle",
                user_connected: true,
                active_products: ["desktop", "vscode"],
              },
            ],
          });
        } else if (req.req === "upgrade_runtime") {
          seenUpgradeCandidate = String(req.candidate ?? "");
          send({
            v: 1,
            reply_to: req.id,
            ev: "upgrade_runtime_result",
            status: "busy",
            message: "active turn in vscode",
          });
        } else if (req.req === "attach_session") {
          send({
            v: 1,
            reply_to: req.id,
            ev: "attached",
            session: {
              session_id: "sess-1",
              status: "idle",
              user_connected: true,
              active_products: ["desktop", "vscode"],
            },
          });
          send({
            v: 1,
            ev: "peer_user_message",
            session_id: "sess-1",
            content: "hello from vscode",
            product: "vscode",
          });
        }
      }
    });
  });

  await new Promise<void>((resolve) => server.listen(socketPath, resolve));
  try {
    const client = await RayucodeClient.connect({
      socketPath,
      clientName: "rayu-desktop/test",
      product: "desktop",
    });
    try {
      assert.equal(seenHello?.product, "desktop");
      assert.ok(client.capabilities.includes("product:desktop"));
      assert.ok(client.capabilities.includes(SHARED_DAEMON_CAPABILITY));

      const sessions = await client.listSessions();
      assert.equal(sessions.length, 1);
      assert.deepEqual(sessions[0].active_products, ["desktop", "vscode"]);

      const upgradeRes = await client.upgradeRuntime("/home/user/.rayu/builds/versions/0.71.0/rayu");
      assert.equal(seenUpgradeCandidate, "/home/user/.rayu/builds/versions/0.71.0/rayu");
      assert.equal(upgradeRes.status, "busy");
      assert.equal(upgradeRes.message, "active turn in vscode");

      const peerEvents: Array<{ content: string; product?: string }> = [];
      const stream = client.events("sess-1");
      const firstEvent = stream.next();
      await client.attachSession("sess-1");
      const next = await firstEvent;
      assert.equal(next.done, false);
      if (next.value && next.value.ev === "peer_user_message") {
        peerEvents.push({ content: next.value.content, product: next.value.product });
      }
      await stream.return?.();
      assert.deepEqual(peerEvents, [{ content: "hello from vscode", product: "vscode" }]);
    } finally {
      client.close();
    }
  } finally {
    await new Promise<void>((resolve) => server.close(() => resolve()));
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
