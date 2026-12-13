/**
 * Schema parity for frames shared by the TypeScript and Rust SDKs.
 *
 * The SDK is hand-written, so the realistic failure mode is the Rust surface
 * growing a variant that TypeScript never learns about. This test reads the
 * Rust source directly and fails the moment the two drift, which is the only
 * check that catches an additive change nobody remembered to mirror.
 */

import { test } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import {
  API_VERSION_MAJOR,
  API_VERSION_MINOR,
  KNOWN_EVENT_KINDS,
  KNOWN_PERMISSION_MODES,
  KNOWN_REQUEST_KINDS,
  KNOWN_RUNTIME_COMMANDS,
} from "../dist/index.js";

const here = path.dirname(fileURLToPath(import.meta.url));
const rustCrate = path.resolve(here, "../../../crates/rayucode-harness-api/src");

function snakeCase(variant: string): string {
  return variant.replace(/([a-z0-9])([A-Z])/g, "$1_$2").toLowerCase();
}

/** Variant names of the top-level enum in a Rust file, minus `Unknown`. */
function enumVariants(file: string, enumName: string): string[] {
  const source = fs.readFileSync(path.join(rustCrate, file), "utf8");
  const start = source.indexOf(`pub enum ${enumName} {`);
  assert.notEqual(start, -1, `enum ${enumName} not found in ${file}`);
  // Stop at the enum's closing brace (column 0) so later enums in the same
  // file, such as ErrorCode, cannot leak into the comparison.
  const rest = source.slice(start);
  const end = rest.indexOf("\n}");
  const body = end === -1 ? rest : rest.slice(0, end);
  const variants: string[] = [];
  // Variants are at one indent level inside the enum body.
  for (const line of body.split("\n")) {
    const match = /^ {4}([A-Z][A-Za-z0-9]*)\s*[{(,]/.exec(line);
    if (match && match[1] !== "Unknown") variants.push(snakeCase(match[1]));
  }
  return variants;
}

test("request tags match the Rust ApiRequest enum", () => {
  const rust = enumVariants("requests.rs", "ApiRequest").sort();
  assert.deepEqual([...KNOWN_REQUEST_KINDS].sort(), rust);
});

test("event tags match the Rust ApiEvent enum", () => {
  const rust = enumVariants("events.rs", "ApiEvent").sort();
  assert.deepEqual([...KNOWN_EVENT_KINDS].sort(), rust);
});

test("runtime commands match the Rust RuntimeCommand enum", () => {
  const rust = enumVariants("runtime_commands.rs", "RuntimeCommand").sort();
  assert.deepEqual([...KNOWN_RUNTIME_COMMANDS].sort(), rust);
});

test("permission modes match the Rust PermissionMode enum", () => {
  const rust = enumVariants("requests.rs", "PermissionMode").sort();
  assert.deepEqual([...KNOWN_PERMISSION_MODES].sort(), rust);
});

test("permission_request risk_tier and permission_mode_changed match the Rust schema", () => {
  const rustEvents = fs.readFileSync(path.join(rustCrate, "events.rs"), "utf8");
  const typescript = fs.readFileSync(path.resolve(here, "../src/protocol.ts"), "utf8");
  assert.match(rustEvents, /PermissionRequest\s*{[\s\S]*?risk_tier:\s*Option<String>/);
  assert.match(typescript, /ev:\s*"permission_request"[\s\S]*?risk_tier\?:\s*string/);
  assert.match(rustEvents, /PermissionModeChanged\s*{[\s\S]*?mode:\s*crate::PermissionMode/);
  assert.match(typescript, /ev:\s*"permission_mode_changed"[\s\S]*?mode:\s*PermissionMode/);
});

test("send_message no_reply field matches the Rust schema", () => {
  const rust = fs.readFileSync(path.join(rustCrate, "requests.rs"), "utf8");
  const typescript = fs.readFileSync(path.resolve(here, "../src/protocol.ts"), "utf8");
  assert.match(rust, /SendMessage\s*{[\s\S]*?no_reply:\s*bool/);
  assert.match(typescript, /req:\s*"send_message"[\s\S]*?no_reply\?:\s*boolean/);
});

test("protocol major version matches the Rust constant", () => {
  const source = fs.readFileSync(path.join(rustCrate, "lib.rs"), "utf8");
  const match = /API_VERSION_MAJOR: u32 = (\d+)/.exec(source);
  assert.ok(match, "API_VERSION_MAJOR not found");
  assert.equal(API_VERSION_MAJOR, Number(match![1]));
});

test("protocol minor version matches the Rust constant", () => {
  const source = fs.readFileSync(path.join(rustCrate, "lib.rs"), "utf8");
  const match = /API_VERSION_MINOR: u32 = (\d+)/.exec(source);
  assert.ok(match, "API_VERSION_MINOR not found");
  assert.equal(API_VERSION_MINOR, Number(match![1]));
});

test("v1.21 shared-engine fields match the Rust schema", () => {
  const rustReqs = fs.readFileSync(path.join(rustCrate, "requests.rs"), "utf8");
  const rustEvents = fs.readFileSync(path.join(rustCrate, "events.rs"), "utf8");
  const typescript = fs.readFileSync(path.resolve(here, "../src/protocol.ts"), "utf8");
  assert.match(rustReqs, /Hello\s*{[\s\S]*?product:\s*Option<String>/);
  assert.match(typescript, /req:\s*"hello"[\s\S]*?product\?:\s*string/);
  assert.match(rustReqs, /UpgradeRuntime\s*{[\s\S]*?candidate:\s*String/);
  assert.match(typescript, /req:\s*"upgrade_runtime"[\s\S]*?candidate:\s*string/);
  assert.match(rustEvents, /pub\s+active_products:\s*Vec<String>/);
  assert.match(typescript, /active_products\?:\s*string\[\]/);
  assert.match(rustEvents, /PeerUserMessage\s*{[\s\S]*?product:\s*Option<String>/);
  assert.match(typescript, /ev:\s*"peer_user_message"[\s\S]*?product\?:\s*string/);
  assert.match(rustEvents, /UpgradeRuntimeResult\s*{[\s\S]*?status:\s*String/);
  assert.match(typescript, /ev:\s*"upgrade_runtime_result"[\s\S]*?status:\s*string/);
});

test("socket path rules match the Rust resolver", () => {
  const source = fs.readFileSync(path.join(rustCrate, "sockets.rs"), "utf8");
  const storage = fs.readFileSync(path.resolve(rustCrate, "../../rayucode-storage/src/lib.rs"), "utf8");
  const sdk = fs.readFileSync(path.resolve(here, "../src/sockets.ts"), "utf8");
  assert.match(source, /runtime_dir_path as runtime_dir/);
  assert.match(source, /shared_runtime_dir_path as shared_runtime_dir/);
  for (const key of ["RAYU_RUNTIME_DIR", "XDG_RUNTIME_DIR"]) {
    assert.ok(storage.includes(key), `${key} missing from Rust runtime directory resolver`);
    assert.ok(sdk.includes(key), `${key} missing from SDK resolver`);
  }
  for (const key of ["RAYU_API_SOCKET", "RAYU_SOCKET"]) {
    assert.ok(source.includes(key), `${key} missing from Rust socket resolver`);
    assert.ok(sdk.includes(key), `${key} missing from SDK resolver`);
  }
  assert.ok(source.includes("rayu-api.sock") && sdk.includes("rayu-api.sock"));
});
