/**
 * Harness API v1.17: per-product isolation.
 *
 * Only the Rayu account sign-in and the runtime sockets are per product.
 * Sessions, skills, MCP and configuration stay in the shared `~/.rayu`.
 */

import { test } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import {
  API_VERSION_MINOR,
  PRODUCT_ISOLATION_CAPABILITY,
  apiSocketPath,
  inheritCredentialsForProduct,
  parseProduct,
  productFromCapabilities,
  runtimeDir,
} from "../dist/index.js";

test("v1.17 advertises product isolation", () => {
  assert.equal(API_VERSION_MINOR, 17);
  assert.equal(PRODUCT_ISOLATION_CAPABILITY, "product_isolation");
  assert.equal(productFromCapabilities(["sessions", "product:vscode"]), "vscode");
  assert.equal(productFromCapabilities(["sessions"]), undefined);
});

test("product ids and legacy aliases parse to canonical products", () => {
  assert.equal(parseProduct("cli"), "cli");
  assert.equal(parseProduct("rayucode"), "vscode");
  assert.equal(parseProduct(" Studio "), "desktop");
  assert.equal(parseProduct("api"), undefined);
});

test("each product gets its own runtime dir; the CLI keeps the top level", () => {
  const saved = { ...process.env };
  try {
    delete process.env.RAYU_RUNTIME_DIR;
    delete process.env.RAYU_API_SOCKET;
    delete process.env.RAYU_PRODUCT;
    process.env.XDG_RUNTIME_DIR = "/run/user/1000";
    assert.equal(runtimeDir(), "/run/user/1000");
    assert.equal(runtimeDir("cli"), "/run/user/1000");
    assert.equal(runtimeDir("vscode"), path.join("/run/user/1000", "rayu-vscode"));
    assert.equal(apiSocketPath("desktop"), path.join("/run/user/1000", "rayu-desktop", "rayu-api.sock"));
    process.env.RAYU_PRODUCT = "desktop";
    assert.equal(runtimeDir(), path.join("/run/user/1000", "rayu-desktop"));
    process.env.RAYU_RUNTIME_DIR = "/explicit";
    assert.equal(runtimeDir("vscode"), "/explicit", "an explicit runtime dir wins verbatim");
  } finally {
    process.env = saved;
  }
});

test("non-CLI products never inherit the CLI's Rayu sign-in", () => {
  const from = fs.mkdtempSync(path.join(os.tmpdir(), "rayu-from-"));
  const to = fs.mkdtempSync(path.join(os.tmpdir(), "rayu-to-"));
  try {
    fs.writeFileSync(path.join(from, "rayu-auth.json"), "{}");
    fs.writeFileSync(path.join(from, "auth.json"), "{}");
    fs.mkdirSync(path.join(from, "auth"));
    fs.writeFileSync(path.join(from, "auth", "desktop.json"), "{}");

    const desktop = inheritCredentialsForProduct(from, to, "desktop");
    assert.ok(!desktop.includes("rayu-auth.json"));
    assert.ok(desktop.includes("auth/desktop.json"));
    assert.ok(desktop.includes("auth.json"), "provider credentials stay shared");
    assert.equal(fs.existsSync(path.join(to, "rayu-auth.json")), false);
    assert.equal(fs.realpathSync(path.join(to, "auth", "desktop.json")), fs.realpathSync(path.join(from, "auth", "desktop.json")));
  } finally {
    fs.rmSync(from, { recursive: true, force: true });
    fs.rmSync(to, { recursive: true, force: true });
  }
});
