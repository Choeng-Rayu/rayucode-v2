import { test } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { inheritCredentials, userAppConfigDir, userRayuHome } from "../dist/index.js";

test("platform runtime packages map to npm platform conventions", async () => {
  const { platformBinaryPackage } = await import("../dist/index.js");
  assert.equal(platformBinaryPackage("linux", "x64"), "@rayu-dev/rayucode-linux-x64");
  assert.equal(platformBinaryPackage("darwin", "arm64"), "@rayu-dev/rayucode-darwin-arm64");
  assert.equal(platformBinaryPackage("win32", "x64"), "@rayu-dev/rayucode-win32-x64");
  assert.equal(platformBinaryPackage("freebsd", "x64"), undefined);
});

/**
 * Cleanup must never follow a symlink out of the instance home.
 *
 * Current inheritance links files only, but cleanup must also be safe against a
 * legacy, corrupted, or attacker-injected directory link. Following that link
 * would delete the user's logins while "removing a temp directory", so this
 * test actually builds the hostile shape and checks the target survives.
 */
test("removing an instance home never follows links to real credentials", async () => {
  const instance = fs.mkdtempSync(path.join(os.tmpdir(), "rayu-sdk-instance-"));
  const precious = fs.mkdtempSync(path.join(os.tmpdir(), "rayu-precious-test-"));
  fs.mkdirSync(precious, { recursive: true });
  fs.writeFileSync(path.join(precious, "auth.json"), '{"token":"keep me"}');

  fs.mkdirSync(path.join(instance, "external"), { recursive: true });
  fs.symlinkSync(precious, path.join(instance, "external", "linked-home"));
  fs.symlinkSync(path.join(precious, "auth.json"), path.join(instance, "auth.json"));
  fs.writeFileSync(path.join(instance, "own-state.json"), "{}");

  // Exercise the same routine `close()` uses on an ephemeral instance.
  const { removeInstanceHomeForTest } = await import("../dist/launch.js");
  removeInstanceHomeForTest(instance);

  assert.ok(!fs.existsSync(instance), "the instance home should be gone");
  assert.ok(
    fs.existsSync(path.join(precious, "auth.json")),
    "the user's real credentials must survive instance cleanup",
  );
  assert.equal(
    fs.readFileSync(path.join(precious, "auth.json"), "utf8"),
    '{"token":"keep me"}',
    "the user's credentials must be untouched, not merely present",
  );

  fs.rmSync(precious, { recursive: true, force: true });
});

test("cleanup refuses arbitrary directories even when asked directly", async () => {
  const arbitrary = fs.mkdtempSync(path.join(os.tmpdir(), "not-a-rayu-instance-"));
  fs.writeFileSync(path.join(arbitrary, "keep"), "safe");

  const { removeInstanceHomeForTest } = await import("../dist/launch.js");
  removeInstanceHomeForTest(arbitrary);

  assert.equal(fs.readFileSync(path.join(arbitrary, "keep"), "utf8"), "safe");
  fs.rmSync(arbitrary, { recursive: true, force: true });
});

test("daemon shutdown lookup waits for a delayed registry entry", async () => {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), "rayu-daemon-race-test-"));
  const runtimeDir = path.join(home, "run");
  fs.mkdirSync(runtimeDir);
  const { waitForDaemonPidForTest } = await import("../dist/launch.js");

  const lookup = waitForDaemonPidForTest(home, runtimeDir, 1000);
  setTimeout(() => {
    fs.writeFileSync(
      path.join(home, "servers.json"),
      JSON.stringify({ instance: { socket: path.join(runtimeDir, "rayu.sock"), pid: 4242 } }),
    );
  }, 100);

  assert.equal(await lookup, 4242);
  fs.rmSync(home, { recursive: true, force: true });
});

/** Inheriting must share rotating credentials, not copy them. */
test("rotating credentials are shared so token refresh stays coherent", () => {
  const sandbox = fs.mkdtempSync(path.join(os.tmpdir(), "rayu-inherit-test-"));
  const from = path.join(sandbox, "user");
  const to = path.join(sandbox, "instance");
  fs.mkdirSync(from, { recursive: true });
  fs.writeFileSync(path.join(from, "auth.json"), '{"refresh":"v1"}');
  fs.writeFileSync(path.join(from, "config.toml"), "[auth]\n");
  // Derived failure state must never be inherited: a stale rejection record
  // makes a fresh instance refuse to refresh credentials that work.
  fs.writeFileSync(path.join(from, "auth-refresh-state.json"), '{"claude":{"rejected":1}}');

  const inherited = inheritCredentials(from, to);

  assert.ok(
    fs.lstatSync(path.join(to, "auth.json")).isSymbolicLink(),
    "auth.json must be shared, since refresh tokens rotate and copies diverge",
  );
  assert.ok(
    !fs.lstatSync(path.join(to, "config.toml")).isSymbolicLink(),
    "config.toml must be copied so the instance can edit its own settings",
  );
  assert.ok(
    !fs.existsSync(path.join(to, "auth-refresh-state.json")),
    "derived auth failure state must not be inherited",
  );
  assert.ok(inherited.includes("auth.json"));

  // A rotation on either side must be visible to the other.
  fs.writeFileSync(path.join(from, "auth.json"), '{"refresh":"v2"}');
  assert.equal(fs.readFileSync(path.join(to, "auth.json"), "utf8"), '{"refresh":"v2"}');

  fs.rmSync(sandbox, { recursive: true, force: true });
});

test("rayu-auth.json is inherited as a shared symlink for rayu provider logins", () => {
  const sandbox = fs.mkdtempSync(path.join(os.tmpdir(), "rayu-auth-inherit-test-"));
  const from = path.join(sandbox, "user");
  const to = path.join(sandbox, "instance");
  fs.mkdirSync(from, { recursive: true });
  fs.writeFileSync(path.join(from, "rayu-auth.json"), '{"access_token":"tok_v1"}');

  try {
    const inherited = inheritCredentials(from, to);
    assert.ok(inherited.includes("rayu-auth.json"));
    assert.ok(
      fs.lstatSync(path.join(to, "rayu-auth.json")).isSymbolicLink(),
      "rayu-auth.json must be symlinked so rotating rayu gateway tokens stay coherent",
    );
    fs.writeFileSync(path.join(from, "rayu-auth.json"), '{"access_token":"tok_v2"}');
    assert.equal(
      fs.readFileSync(path.join(to, "rayu-auth.json"), "utf8"),
      '{"access_token":"tok_v2"}',
    );
  } finally {
    fs.rmSync(sandbox, { recursive: true, force: true });
  }
});

test("credential inheritance refuses to use the user's home as the instance home", () => {
  const home = fs.mkdtempSync(path.join(os.tmpdir(), "rayu-same-home-test-"));
  const auth = path.join(home, "auth.json");
  fs.writeFileSync(auth, '{"token":"must survive"}');

  assert.throws(
    () => inheritCredentials(home, home),
    (error: { code?: string }) => error.code === "invalid_instance_home",
  );
  assert.equal(fs.readFileSync(auth, "utf8"), '{"token":"must survive"}');
  fs.rmSync(home, { recursive: true, force: true });
});

test("login inheritance creates file links, never credential directory links", () => {
  const sandbox = fs.mkdtempSync(path.join(os.tmpdir(), "rayu-inherit-shape-test-"));
  const oldHome = process.env.HOME;
  const oldXdg = process.env.XDG_CONFIG_HOME;
  const oldAppData = process.env.APPDATA;
  const home = path.join(sandbox, "home");
  const config = path.join(sandbox, "config");
  const from = path.join(home, ".rayu");
  const to = path.join(sandbox, "instance");
  fs.mkdirSync(path.join(home, ".claude"), { recursive: true });
  fs.mkdirSync(from, { recursive: true });
  fs.writeFileSync(path.join(home, ".claude", ".credentials.json"), "{}");
  const legacyTarget = path.join(sandbox, "legacy-linked-config");
  fs.mkdirSync(legacyTarget);
  fs.writeFileSync(path.join(legacyTarget, "precious"), "untouched");
  fs.mkdirSync(to);
  fs.symlinkSync(legacyTarget, path.join(to, "config"));

  try {
    process.env.HOME = home;
    process.env.XDG_CONFIG_HOME = config;
    process.env.APPDATA = config;
    const appConfig = userAppConfigDir();
    fs.mkdirSync(appConfig, { recursive: true });
    fs.writeFileSync(path.join(appConfig, "n.env"), "TOKEN=test");
    fs.writeFileSync(path.join(appConfig, "usage.json"), "{}");
    const inherited = inheritCredentials(from, to);

    assert.ok(inherited.includes("config/rayucode/n.env"));
    assert.ok(inherited.includes("external/.claude/.credentials.json"));
    assert.ok(fs.lstatSync(path.join(to, "config", "rayucode", "n.env")).isSymbolicLink());
    assert.ok(
      fs.lstatSync(path.join(to, "external", ".claude", ".credentials.json")).isSymbolicLink(),
    );
    assert.ok(!fs.lstatSync(path.join(to, "config", "rayucode")).isSymbolicLink());
    assert.ok(!fs.lstatSync(path.join(to, "external", ".claude")).isSymbolicLink());
    assert.ok(!fs.existsSync(path.join(to, "config", "rayucode", "usage.json")));
    assert.equal(
      fs.readFileSync(path.join(legacyTarget, "precious"), "utf8"),
      "untouched",
      "migrating an old directory link must not modify its target",
    );
  } finally {
    if (oldHome === undefined) delete process.env.HOME;
    else process.env.HOME = oldHome;
    if (oldXdg === undefined) delete process.env.XDG_CONFIG_HOME;
    else process.env.XDG_CONFIG_HOME = oldXdg;
    if (oldAppData === undefined) delete process.env.APPDATA;
    else process.env.APPDATA = oldAppData;
    fs.rmSync(sandbox, { recursive: true, force: true });
  }
});

test("the user's rayu home is resolved independently of an instance", () => {
  assert.ok(userRayuHome().length > 0);
  assert.ok(path.isAbsolute(userRayuHome()));
});

/**
 * A missing rayu is the most likely first-run failure, so it must be an
 * ordinary catchable error.
 *
 * Node treats an unlistened "error" event on a child process as a fatal throw
 * from inside child_process, so without a listener this killed the caller's
 * process with a raw `spawn ENOENT` stack that no `try`/`catch` could reach.
 * The failing path also has to clean up after itself: the instance home is
 * created before the spawn, so an error path that returns early leaks it.
 */
test("a missing rayu binary is catchable, and leaks nothing", async () => {
  const { RayucodeClient, HarnessError } = await import("../dist/index.js");
  const root = os.tmpdir();
  const before = fs
    .readdirSync(root)
    .filter((name) => name.startsWith("rayu-sdk-instance-")).length;

  await assert.rejects(
    () =>
      RayucodeClient.launch({
        binary: "rayu-definitely-not-installed",
        startupTimeoutMs: 5000,
      }),
    (error: InstanceType<typeof HarnessError>) => {
      assert.equal(error.name, "HarnessError");
      assert.equal(error.code, "rayu_not_found");
      assert.match(error.message, /not installed, or not on PATH/);
      return true;
    },
  );

  const after = fs
    .readdirSync(root)
    .filter((name) => name.startsWith("rayu-sdk-instance-")).length;
  assert.equal(after, before, "a failed launch must not leave an instance home behind");
});

test(
  "swarmModel reaches the launched runtime and overrides the generic environment",
  { skip: process.platform === "win32" },
  async () => {
    const { launchInstance } = await import("../dist/launch.js");
    const sandbox = fs.mkdtempSync(path.join(os.tmpdir(), "rayu-sdk-swarm-model-test-"));
    const binary = path.join(sandbox, "capture-env");
    const captured = path.join(sandbox, "swarm-model.txt");
    fs.writeFileSync(
      binary,
      "#!/bin/sh\nprintf '%s' \"$RAYU_SWARM_MODEL\" > \"$CAPTURE_PATH\"\nexit 1\n",
      { mode: 0o700 },
    );

    await assert.rejects(() =>
      launchInstance({
        binary,
        rayuHome: path.join(sandbox, "instance"),
        inheritLogins: false,
        startupTimeoutMs: 2000,
        env: { CAPTURE_PATH: captured, RAYU_SWARM_MODEL: "unwanted-model" },
        swarmModel: "inherit",
      }),
    );

    assert.equal(fs.readFileSync(captured, "utf8"), "inherit");
    fs.rmSync(sandbox, { recursive: true, force: true });
  },
);

test(
  "wakeMode reaches the launched runtime and overrides the generic environment",
  { skip: process.platform === "win32" },
  async () => {
    const { launchInstance } = await import("../dist/launch.js");
    const sandbox = fs.mkdtempSync(path.join(os.tmpdir(), "rayu-sdk-wake-mode-test-"));
    const binary = path.join(sandbox, "capture-env");
    const captured = path.join(sandbox, "wake-mode.txt");
    fs.writeFileSync(binary, "#!/bin/sh\nprintf '%s' \"$RAYU_WAKE_MODE\" > \"$CAPTURE_PATH\"\nexit 1\n", { mode: 0o700 });
    await assert.rejects(() => launchInstance({
      binary,
      rayuHome: path.join(sandbox, "instance"),
      inheritLogins: false,
      startupTimeoutMs: 2000,
      env: { CAPTURE_PATH: captured, RAYU_WAKE_MODE: "internal" },
      wakeMode: "external",
    }));
    assert.equal(fs.readFileSync(captured, "utf8"), "external");
    fs.rmSync(sandbox, { recursive: true, force: true });
  },
);

test(
  "private instances opt out of auto-update, which would restart them mid-session",
  { skip: process.platform === "win32" },
  async () => {
    const { launchInstance } = await import("../dist/launch.js");
    const sandbox = fs.mkdtempSync(path.join(os.tmpdir(), "rayu-sdk-auto-update-test-"));
    const binary = path.join(sandbox, "capture-env");
    const captured = path.join(sandbox, "auto-update.txt");
    fs.writeFileSync(
      binary,
      "#!/bin/sh\nprintf '%s|%s' \"${RAYU_NO_AUTO_UPDATE-unset}\" \"$*\" > \"$CAPTURE_PATH\"\nexit 1\n",
      { mode: 0o700 },
    );

    await assert.rejects(() =>
      launchInstance({
        binary,
        rayuHome: path.join(sandbox, "instance"),
        inheritLogins: false,
        startupTimeoutMs: 2000,
        env: { CAPTURE_PATH: captured },
      }),
    );

    assert.equal(
      fs.readFileSync(captured, "utf8"),
      `1|--no-update api-bridge --api-socket ${path.join(sandbox, "instance", "run", "rayu-api.sock")}`,
    );
    fs.rmSync(sandbox, { recursive: true, force: true });
  },
);

test(
  "launchInstance adopts an already-live socket on a persistent home instead of unlinking it",
  { skip: process.platform === "win32" },
  async () => {
    const net = await import("node:net");
    const { launchInstance } = await import("../dist/launch.js");
    const sandbox = fs.mkdtempSync(path.join(os.tmpdir(), "rayu-sdk-live-adopt-"));
    const home = path.join(sandbox, "instance");
    const runDir = path.join(home, "run");
    fs.mkdirSync(runDir, { recursive: true });
    const socketPath = path.join(runDir, "rayu-api.sock");
    const server = net.createServer();
    await new Promise<void>((resolve) => server.listen(socketPath, resolve));
    const spawnMarker = path.join(sandbox, "spawned");
    const binary = path.join(sandbox, "fake-rayu");
    fs.writeFileSync(binary, `#!/bin/sh\necho spawned > "${spawnMarker}"\nexit 1\n`, {
      mode: 0o700,
    });

    try {
      const instance = await launchInstance({
        binary,
        rayuHome: home,
        inheritLogins: false,
        startupTimeoutMs: 2000,
      });
      assert.equal(instance.socketPath, socketPath);
      assert.equal(
        fs.existsSync(spawnMarker),
        false,
        "must not spawn a second bridge or unlink a live socket",
      );
      assert.equal(fs.existsSync(socketPath), true);
      await instance.shutdown();
      assert.equal(fs.existsSync(socketPath), true, "adopted shutdown must not kill external bridge");
    } finally {
      await new Promise<void>((resolve) => server.close(() => resolve()));
      fs.rmSync(sandbox, { recursive: true, force: true });
    }
  },
);

test(
  "launchInstance reclaims an orphaned dead-socket bridge lock holder and retries cleanly",
  { skip: process.platform === "win32" },
  async () => {
    const { spawn } = await import("node:child_process");
    const { launchInstance } = await import("../dist/launch.js");
    const sandbox = fs.mkdtempSync(path.join(os.tmpdir(), "rayu-sdk-orphan-lock-"));
    const home = path.join(sandbox, "instance");
    const runDir = path.join(home, "run");
    fs.mkdirSync(runDir, { recursive: true });
    const socketPath = path.join(runDir, "rayu-api.sock");
    const lockPath = path.join(runDir, "rayu-api.lock");

    // Spawn a dummy process holding the exact `--api-socket <socketPath>` argv
    // and write its PID into rayu-api.lock (simulating an orphaned dead-socket bridge).
    const orphanScript = path.join(sandbox, "orphan.mjs");
    fs.writeFileSync(
      orphanScript,
      `setInterval(() => {}, 1000);\n`,
      { mode: 0o700 },
    );
    const orphan = spawn(
      process.execPath,
      [orphanScript, "api-bridge", "--api-socket", socketPath],
      { stdio: "ignore" },
    );
    assert.ok(orphan.pid, "orphan process should start");
    fs.writeFileSync(lockPath, `${orphan.pid}\n`);

    // Fake rayu binary: if orphan is still alive, exit 0 with the real bridge
    // stderr ("another bridge already owns ...; exiting"); once orphan is gone,
    // bind a real Unix listener at `socketPath`.
    const binary = path.join(sandbox, "fake-rayu.mjs");
    fs.writeFileSync(
      binary,
      `#!${process.execPath}
import fs from "node:fs";
import net from "node:net";
const orphanPid = ${orphan.pid};
const socketPath = ${JSON.stringify(socketPath)};
let orphanAlive = false;
try { process.kill(orphanPid, 0); orphanAlive = true; } catch {}
if (orphanAlive) {
  process.stderr.write("Starting server...\\nharness API bridge: another bridge already owns " + socketPath + "; exiting\\n");
  process.exit(0);
}
const server = net.createServer();
server.listen(socketPath);
process.on("SIGTERM", () => server.close(() => process.exit(0)));
`,
      { mode: 0o700 },
    );

    try {
      const instance = await launchInstance({
        binary,
        rayuHome: home,
        inheritLogins: false,
        startupTimeoutMs: 5000,
      });
      assert.equal(instance.socketPath, socketPath);
      let orphanStillAlive = false;
      try {
        process.kill(orphan.pid, 0);
        orphanStillAlive = true;
      } catch {}
      assert.equal(orphanStillAlive, false, "orphaned lock holder must be terminated");
      await instance.shutdown();
    } finally {
      try {
        orphan.kill("SIGKILL");
      } catch {}
      fs.rmSync(sandbox, { recursive: true, force: true });
    }
  },
);

test("RayucodeClient.close caches shutdown promise so repeated close calls await completion", async () => {
  const { RayucodeClient } = await import("../dist/index.js");
  let resolveShutdown!: () => void;
  let shutdownCalls = 0;
  let shutdownFinished = false;
  const fakeTransport = {
    write: () => {},
    onData: () => {},
    onClose: () => {},
    close: () => {},
  };
  const client = new (RayucodeClient as unknown as new (
    t: typeof fakeTransport,
    reqTimeout: number,
    name: string,
  ) => InstanceType<typeof RayucodeClient>)(fakeTransport, 1000, "test");
  (client as unknown as { instance?: { shutdown: () => Promise<void> } }).instance = {
    shutdown: () => {
      shutdownCalls += 1;
      return new Promise<void>((resolve) => {
        resolveShutdown = () => {
          shutdownFinished = true;
          resolve();
        };
      });
    },
  };

  // First caller fires close() unawaited (like SessionSocketPool.closeAll),
  // second caller awaits close() (like RayuDaemonClient.shutdown).
  const first = client.close();
  const second = client.close();
  assert.equal(shutdownCalls, 1);
  assert.equal(shutdownFinished, false);

  let secondResolved = false;
  const secondDone = second.then(() => {
    secondResolved = true;
  });
  await Promise.resolve();
  assert.equal(
    secondResolved,
    false,
    "second close() caller must wait for instance.shutdown() instead of resolving immediately",
  );

  resolveShutdown();
  await Promise.all([first, secondDone]);
  assert.equal(secondResolved, true);
  assert.equal(shutdownFinished, true);
});

test("hasActiveTelegramLink detects linked and unexpired pending links and ignores expired or missing ones", async () => {
  const { hasActiveTelegramLink } = await import("../dist/launch.js");
  const home = fs.mkdtempSync(path.join(os.tmpdir(), "rayu-tg-keepalive-test-"));
  const file = path.join(home, "telegram-remote.json");
  try {
    assert.equal(hasActiveTelegramLink(home), false);

    // Linked to an owner chat -> keep daemon alive.
    fs.writeFileSync(file, JSON.stringify({ owner: 842910443, pending_until: null }));
    assert.equal(hasActiveTelegramLink(home), true);

    // Unexpired pending pairing -> keep daemon alive.
    fs.writeFileSync(
      file,
      JSON.stringify({ owner: null, pending_until: Math.floor(Date.now() / 1000) + 300 }),
    );
    assert.equal(hasActiveTelegramLink(home), true);

    // Expired pending pairing -> safe to stop daemon.
    fs.writeFileSync(
      file,
      JSON.stringify({ owner: null, pending_until: Math.floor(Date.now() / 1000) - 60 }),
    );
    assert.equal(hasActiveTelegramLink(home), false);

    // Malformed JSON -> fail-safe false.
    fs.writeFileSync(file, "{bad json");
    assert.equal(hasActiveTelegramLink(home), false);
  } finally {
    fs.rmSync(home, { recursive: true, force: true });
  }
});
