/**
 * Socket path resolution, mirroring `rayucode-harness-api::sockets`.
 *
 * The bridge and every client must resolve the same directory or nothing can
 * connect, so the rules here follow the Rust module exactly.
 */

import os from "node:os";
import path from "node:path";
import fs from "node:fs";
import { createHash } from "node:crypto";

/**
 * A RayuCode product. Each signs in to its own Rayu account session on the
 * shared daemon. Mirrors `rayucode_core::product::Product`.
 */
export type RayuProduct = "cli" | "vscode" | "desktop";

/** Canonical product for a raw id or legacy alias (`rayucode`, `studio`). */
export function parseProduct(raw: string | undefined | null): RayuProduct | undefined {
  switch ((raw ?? "").trim().toLowerCase()) {
    case "cli":
    case "tui":
      return "cli";
    case "vscode":
    case "rayucode":
    case "vs-code":
      return "vscode";
    case "desktop":
    case "studio":
      return "desktop";
    default:
      return undefined;
  }
}

/** Runtime subdirectory holding a product's sockets; none for the CLI. */
export function productRuntimeSubdir(product: RayuProduct | undefined): string | undefined {
  if (product === "vscode") return "rayu-vscode";
  if (product === "desktop") return "rayu-desktop";
  return undefined;
}

/**
 * Runtime directory holding the daemon and API sockets for `product`
 * (default: `RAYU_PRODUCT`, else the CLI). `RAYU_RUNTIME_DIR` wins verbatim.
 */
export function runtimeDir(product?: RayuProduct): string {
  const explicit = process.env.RAYU_RUNTIME_DIR;
  if (explicit) return explicit;
  const base = baseRuntimeDir();
  const subdir = productRuntimeSubdir(product ?? parseProduct(process.env.RAYU_PRODUCT));
  return subdir ? path.join(base, subdir) : base;
}

function windowsTempDir(): string {
  // Match Rust `std::env::temp_dir()` (Win32 `GetTempPathW`): TMP first, then
  // TEMP, then USERPROFILE, before falling back to Node's `os.tmpdir()` (which
  // checks TEMP before TMP and would diverge when TEMP != TMP).
  const candidate =
    process.env.TMP?.trim() ||
    process.env.TEMP?.trim() ||
    process.env.USERPROFILE?.trim();
  if (candidate) {
    return candidate.replace(/[\\/]+$/, (m, offset) =>
      offset === 2 && /^[A-Za-z]:/.test(candidate) ? "\\" : "",
    );
  }
  return os.tmpdir();
}

function baseRuntimeDir(): string {
  const xdg = process.env.XDG_RUNTIME_DIR;
  if (xdg) return xdg;
  if (process.platform === "linux" && process.geteuid) {
    const uid = process.geteuid();
    const dir = `/run/user/${uid}`;
    try {
      const stat = fs.lstatSync(dir);
      if (stat.isDirectory() && stat.uid === uid && (stat.mode & 0o077) === 0) return dir;
    } catch {
      // The session directory may be absent or unavailable.
    }
  }
  if (process.platform === "darwin" && process.env.TMPDIR) {
    return process.env.TMPDIR;
  }
  const tmpDir = process.platform === "win32" ? windowsTempDir() : os.tmpdir();
  return path.join(tmpDir, `rayu-${userDiscriminator()}`);
}

function userDiscriminator(): string {
  if (process.geteuid) return String(process.geteuid());
  const raw = process.env.USERNAME ?? process.env.USER;
  return sanitize(raw ?? "user");
}

function sanitize(raw: string): string {
  const out = raw
    .split("")
    .filter((ch) => /[A-Za-z0-9\-_]/.test(ch))
    .slice(0, 64)
    .join("");
  return out === "" ? "user" : out;
}

/**
 * Endpoint the SDK dials for a given socket path.
 *
 * On Unix that is the path itself. On Windows there is no socket file: the
 * bridge publishes a named pipe whose name is derived from the path, so a
 * client that dialled the path would find nothing there. This mirrors
 * `rayucode-transport`'s derivation exactly, and the two are pinned together by a
 * test on each side.
 */
export function transportEndpoint(socketPath: string): string {
  if (process.platform !== "win32") return socketPath;

  // Same rule as the Rust side: a readable stem for diagnosis, plus a hash of
  // the normalized path so two different paths never collide.
  const stem =
    (path.parse(socketPath).name.match(/[A-Za-z0-9\-_]/g) ?? []).join("").slice(0, 32) || "rayu";
  const normalized = socketPath.replace(/\\/g, "/").toLowerCase();
  const hash = createHash("sha256").update(normalized).digest("hex").slice(0, 16);
  return `\\\\.\\pipe\\${stem}-${hash}`;
}

/**
 * Canonical shared runtime directory holding the unified daemon and API
 * sockets across CLI, Desktop, and VS Code (v1.21+). `RAYU_RUNTIME_DIR` wins
 * verbatim.
 */
export function sharedRuntimeDir(): string {
  return runtimeDir("cli");
}

/**
 * Path of the unified shared harness API socket across CLI, Desktop, and
 * VS Code. `RAYU_API_SOCKET` overrides.
 */
export function sharedApiSocketPath(): string {
  return process.env.RAYU_API_SOCKET ?? path.join(sharedRuntimeDir(), "rayu-api.sock");
}

/** Path of the unified shared internal daemon socket. `RAYU_SOCKET` overrides. */
export function sharedLegacySocketPath(): string {
  return process.env.RAYU_SOCKET ?? path.join(sharedRuntimeDir(), "rayu.sock");
}

/**
 * Path of the versioned harness API socket for `product` (default:
 * `RAYU_PRODUCT`, else the CLI). `RAYU_API_SOCKET` overrides.
 */
export function apiSocketPath(product?: RayuProduct): string {
  return process.env.RAYU_API_SOCKET ?? path.join(runtimeDir(product), "rayu-api.sock");
}

/** Path of the internal daemon socket. `RAYU_SOCKET` overrides. */
export function legacySocketPath(product?: RayuProduct): string {
  return process.env.RAYU_SOCKET ?? path.join(runtimeDir(product), "rayu.sock");
}
