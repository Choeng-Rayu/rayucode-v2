# RayuCode CLI QA Audit

Status: verified findings only. No entry appears here without either a reproduction
command or a cited code path. Items that could not be substantiated were removed
rather than softened.

## Scope and method

Audited surface: the `rayu` CLI/TUI entry points.

- Argument parsing and command contract: `src/cli/args.rs`, `src/cli/args/*`
- Startup sequencing and dispatch: `src/main.rs`, `src/cli/startup.rs`, `src/cli/dispatch.rs`
- Provider, auth and credential commands: `src/cli/provider_init.rs`, `src/cli/login*`,
  `src/cli/auth_import.rs`, `src/cli/provider_doctor.rs`
- Session lifecycle and replay: `src/cli/tui_launch.rs`, `src/cli/commands.rs`
- SSH and cloud transfer: `src/cli/ssh.rs`, `src/cli/ssh_transport.rs`, `src/cli/cloud_*`
- Daemon, debug, ACP, api-bridge: `src/cli/debug.rs`, `src/cli/acp*`, `crates/rayucode-app-core/src/server/*`
- Output contracts and config persistence: `src/cli/output.rs`, `src/cli/commands/provider_setup.rs`

Evidence tags:

- `code-path` — proven by reading the cited code; no runtime needed.
- `repro` — proven by running a command.
- `needs decision` — a behavioral question, explicitly **not** recorded as a bug.

Runtime reproduction policy: never against the shared daemon. Use an isolated socket.

```bash
cargo build --profile selfdev
./target/selfdev/rayu --socket /run/user/1000/rayu-qa.sock <args>
```

Rationale: `logging::info` writes to a log file rather than showing output, so throwaway
diagnostics must use `eprintln!` and be removed.

---

## P0 — non-terminating process, unbounded memory

### P0-1 `rayu replay --fps 0` never terminates and grows memory until the OOM killer fires

Evidence: `code-path`

- `src/cli/args.rs:544-546` declares `fps: u32` with `default_value = "60"` and **no**
  `value_parser`, so `0` parses successfully.
- `crates/rayucode-tui/src/tui/app/run_shell.rs:1233` computes
  `frame_duration_ms = 1000.0 / fps as f64`, which is `inf` when `fps == 0`.
- `run_shell.rs:1258` guards with `while sim_time_ms <= total_duration_ms + frame_duration_ms`.
  With `frame_duration_ms == inf` the right side is `inf`, and `sim_time_ms <= inf` is true
  for every finite or infinite value, so the loop cannot exit.
- `run_shell.rs:1273-1277`: once `sim_time_ms` becomes `inf`, `inf >= next_frame_at` stays
  true, so a full `ratatui::buffer::Buffer` clone is pushed on **every** iteration.

Result: an unkillable render loop that allocates a screen buffer per pass.

Contrast that proves the omission is an oversight rather than policy:
`crates/rayucode-tui/src/swarm_compose.rs:26` clamps the same input with `let fps = fps.max(1);`.

Suggested fix: add `value_parser = clap::value_parser!(u32).range(1..)` to `fps`, and
defensively clamp in `run_headless_replay` the way `swarm_compose.rs` already does.

Regression test: a parse test asserting `Args::try_parse_from(["rayu","replay","s","--fps","0"]).is_err()`,
plus a unit test that `run_headless_replay` terminates for `fps = 0` after the fix.

### P0-2 `rayu replay --speed 0` never terminates

Evidence: `code-path`

- `src/cli/args.rs:520-522` declares `speed: f64` with `default_value = "1.0"`, no validation.
- `run_shell.rs:1238` computes `total_duration_ms` as the sum of `delay_ms / speed`, and
  `:1244` computes the event schedule the same way. With `speed == 0.0` any nonzero event
  delay yields `inf`, so `total_duration_ms` is `inf`.
- The `:1258` guard then never fails, and `sim_time_ms` advances by a finite
  `frame_duration_ms` each pass, so the loop runs forever while `frames` grows.

Precondition, stated so the claim is precise: this requires at least one replay event with a
nonzero delay. If every delay is zero, `0.0 / 0.0` is `NaN`, the guard is false immediately, and
the command exits. `NaN` is silently produced because `args.rs` does not reject it.

Suggested fix: reject `speed <= 0.0` and non-finite values at the clap boundary.

---

## P1 — credential persistence and config data loss

### P1-1 `provider add` stores the API key before the config is validated, leaving an orphan secret

Evidence: `code-path`

In `src/cli/commands/provider_setup.rs`, execution order is:

1. `:148-154` — `save_named_api_key(file_name, env_key, key)` writes the secret to the
   provider env file.
2. `:192-199` — read and parse the existing config.
3. `:217-222` — validate that the assembled config parses as TOML.
4. `:227` — write the config.

Any failure at steps 2-4 leaves the secret on disk referencing a profile that does not exist.
Nothing removes it.

Suggested fix: validate the assembled config first, then persist the secret, then write the
config; or write the secret and roll it back on a later failure.

Regression test: force a config-parse failure and assert the env file was not created.

### P1-2 A non-UTF-8 `config.toml` is replaced wholesale

Evidence: `code-path`

- `provider_setup.rs:193` is `std::fs::read_to_string(&config_path).unwrap_or_default()`,
  so any read error silently becomes the empty string.
- `parse_config_or_default` (`:260-266`) maps an empty string to `Config::default()`.
- `:227` then writes a new file containing only the new profile.

Narrowed scope: a permission error would usually fail the later write too. The reliable
data-loss window is *read fails, write succeeds*, which is the invalid-UTF-8 case — the file is
readable but not decodable, and gets replaced with no warning.

Suggested fix: distinguish "missing" from "unreadable". Only a missing file may default;
an existing unreadable file must abort with the path and the OS error.

Regression test: write invalid UTF-8 bytes, run the command, assert it errors and the original
bytes are unchanged.

### P1-3 `provider add --api-key-stdin` blocks on a terminal and reads without a bound

Evidence: `code-path`

- `provider_setup.rs:315-323` is a bare `std::io::stdin().read_to_string(&mut input)`.
- There is no `IsTerminal` check, so typing the command interactively blocks until the user
  sends EOF.
- There is no size cap, so an unbounded stream is buffered into memory.

The correct pattern already exists in the same crate: `src/cli/auth_import.rs:19-69` checks
`stdin.is_terminal()`, enforces a 30-second `poll` deadline, and enforces `MAX_TRANSFER_BYTES`.

Suggested fix: reuse that reader.

### P1-4 `provider add --overwrite` cannot update a profile whose header has a trailing comment

Evidence: `code-path`

- `provider_setup.rs:555-558` defines `is_toml_header` as
  `trimmed.starts_with('[') && trimmed.ends_with(']')`. A line such as
  `[providers.my-api] # shared gateway` fails that test.
- `remove_named_provider_sections` (`:517-532`) therefore never clears `skip`, and the old table
  survives.
- `append_profile_section` (`:420`) then appends a second `[providers.my-api]`.
- `:217-222` rejects the duplicate table.

Net effect: no file corruption — the write happens after validation — but `--overwrite` fails
permanently with the misleading message "generated provider config for 'x' was not valid TOML",
and the user has no CLI path to fix an existing profile.

Suggested fix: strip a trailing comment before the header test, or operate on a parsed document
instead of line text.

Regression test: a config containing `[providers.my-api] # note`, then `--overwrite`, then assert
exactly one table exists.

---

## P2 — inconsistent flag semantics

### P2-1 `--quiet` and `--trace` are skipped for `mcp`, `telegram` and `auth import`

Evidence: `code-path`

`src/cli/startup.rs:67-84` early-returns into `dispatch::run_main` for those three commands.
That path honours `--cwd` at `:77-79` but never reaches `parse_and_prepare_args`, which is the
only place where:

- `output::set_quiet_enabled(args.quiet)` runs (`:241`);
- `RAYU_TRACE` is exported (`:250-252`).

So `rayu --quiet mcp list` is not quiet, and `rayu --trace auth import` does not trace. The
inconsistency with `--cwd` on the same path is the evidence that the omission was accidental.

Suggested fix: apply quiet and trace in the early-return branch too, or hoist both into a
helper both paths call.

### P2-2 `--auto-update` cannot be turned off from the command line, and its help text is misleading

Evidence: `code-path`

- `src/cli/args.rs:68-70` is `#[arg(long, global = true, default_value = "true")] auto_update: bool`.
- `bool` fields in clap use the `SetTrue` action, so no input produces `false`.
- No `--no-auto-update` flag exists anywhere in the repository.
- `startup.rs:449-451` reads it directly, so the value seen is always `true`.

The corroboration that this is a known gap: both tests that need `false` mutate the parsed
struct instead of parsing an argument — `startup.rs:980-984` and
`dispatch_tests.rs:444-468`.

Correction to a common misreading: auto-update is *not* undisableable overall.
`crates/rayucode-app-core/src/update.rs:108-116` gates it on the `RAYU_NO_AUTO_UPDATE`
environment variable, and `check_and_maybe_update` (`:1291-1296`) returns early when that
gate is closed. The defect is narrower: the documented CLI flag is a no-op.

Suggested fix: replace with a real pair — `--auto-update` / `--no-auto-update` using
`clap::ArgAction::Set` over `Option<bool>`, or keep the env var and delete the dead flag.

### P2-3 `print_centered` mis-measures any line containing a non-SGR escape sequence

Evidence: `code-path`, untested

`src/cli/output.rs:50-68` skips escape sequences by entering a "skip until `m`" state on `ESC`.
That models only SGR colour codes. For a CSI sequence such as `\x1b[2K` the trailing `K` never
equals `m`, so the rest of the line is discarded and counted as zero width, and the line is
padded as if it were empty.

This affects the update and restart banners that call `print_centered`
(`src/cli/hot_exec.rs:150-213`, `:422-448`). There is no unit test for `unicode_display_width`.

Suggested fix: parse CSI/OSC terminators properly (`m`, `K`, `H`, and `ST` for OSC), or strip
with an existing escape-aware width helper.

---

## P3 — silently ignored options

### P3-1 `rayu replay --swarm` ignores `--timeline`, and `--export` silently wins over `--video`

Evidence: `code-path`

In `src/cli/tui_launch.rs`:

- `:341-401` is the entire `swarm` branch. It never reads `timeline_path`; that read happens only
  in the non-swarm path at `:459`. So `--swarm --timeline file.json` is accepted and ignored.
- Inside the swarm branch, `--export` returns at `:355` before `video_output` is examined at
  `:358`. So `--swarm --export --video` emits JSON and never renders a video, with no warning.

Suggested fix: reject `--timeline` with `--swarm` at the clap layer (`requires`/`conflicts_with`),
and reject `--export` combined with `--video`.

---

## Needs product decision (not bugs)

These are behavioral questions. They are recorded here so they are not lost, and deliberately
not filed as defects.

1. **Should `--quiet` suppress stdout?** The help text at `args.rs:76-78` says "Suppress
   non-error CLI/status output for scripting and wrappers", but `quiet_enabled()` is consulted
   in only three places: `output.rs:11-33` (stderr helpers), `model_listing.rs:12`, and
   `dispatch.rs:832`. Commands such as `rayu --quiet version` and
   `rayu --quiet account status` still print to stdout via `println!`
   (`report_info.rs:453-461`, `account.rs:50-81`). Either the help text or the implementation
   is wrong; the choice is a contract decision, not a code-reading conclusion.

2. **Should `--cols 0` / `--rows 0` be rejected?** `args.rs` accepts them with no range check;
   `run_shell.rs:1229` passes them to `TestBackend::new(width, height)` and `video_export.rs:261-262`
   multiplies them into the pixel dimensions. The failure mode was not reproduced during this
   audit, so it is listed as a question rather than a finding.

3. **Is `Command::Debug`'s `--socket` intended to be independent of the global `--socket`?**
   `args.rs:370-372` gives the subcommand its own `socket` field while `args.rs:113-114` declares
   a global one. `args/tests.rs:1209-1257` documents that clap binds the global first in the
   analogous `api-bridge` case. Tracing the global path
   (`startup.rs:254` → `server::set_socket_path` → `server::debug_socket_path_for`,
   `crates/rayucode-app-core/src/server/socket.rs:74-85`) resolves the correct `-debug.sock`, so
   this may work correctly today. It has **no parse test**. Listed here because it is
   unverified, not because it is broken.

4. **Does `rayu --resume run hi` bind `--resume` to `run`?** `args.rs:80-82` uses
   `num_args = 0..=1, default_missing_value = ""` on a global option. If the optional value is
   greedy, the subcommand could be consumed as the session id. This was not reproduced and is
   therefore not filed.

---

## Retracted after verification

Recorded so they are not re-reported. Each was a plausible-looking hypothesis that failed
verification.

1. **"ACP `.expect()` calls panic on malformed provider data."** False.
   `src/cli/acp.rs:338` and `:440` both operate on values constructed by the `json!({...})`
   macro in the immediately preceding lines, which always yield an object. These expectations
   cannot fail.

2. **"`rayu server promote <version>` allows path traversal."** False.
   `crates/rayucode-build-support/src/lib.rs:731-739` rejects empty strings, strings with
   surrounding whitespace, `.`, `..`, and any string containing `/`, `\` or `:` before the value
   ever reaches `version_binary_path`.

3. **"Auto-update cannot be disabled."** Incorrect as stated. `RAYU_NO_AUTO_UPDATE` disables it
   (`crates/rayucode-app-core/src/update.rs:108-116`), and the SDK and terminal-launch paths set
   it deliberately (`crates/rayucode-sdk/src/launch.rs:252`). The surviving defect is P2-2,
   which is only about the CLI flag.

---

## Checked clean

Areas examined where the code correctly defends the boundary:

- Provider profile names: `validate_profile_name` (`provider_setup.rs:268-290`) restricts to
  ASCII alphanumerics, `-` and `_`; `ensure_profile_name_not_reserved` (`:292-313`) blocks
  built-in ids.
- Env file and env key names: `is_safe_env_file_name` / `is_safe_env_key_name`
  (`crates/rayucode-provider-metadata/src/lib.rs:276-284`) are enforced at every load and save
  site, including `crates/rayucode-provider-env/src/lib.rs:93,152,185,217,243` and
  `src/cli/commands/provider_setup.rs:370,385`.
- SSH host and remote binary validation: `SshOptions::new`
  (`src/cli/ssh_transport.rs:191-219`) rejects leading `-`, control characters, and hosts
  containing anything outside `[A-Za-z0-9_.:-[]%]`.
- Remote command quoting: `ssh_transport.rs:228-246` shell-quotes the binary, socket and cwd
  with the `'\''` idiom and passes the host after `--`.
- ACP session ids used as filenames: `validate_session_id_for_fs`
  (`src/cli/acp/sessions.rs:28-41`) rejects empty, `.`, `..`, `/`, `\`, NUL and `..`.
- Promote version labels: validated as described above.
- Debug command authorization: `debug_command_authorized`
  (`crates/rayucode-app-core/src/server/debug.rs:38-42`) requires general debug control except
  for an explicit allowlist of production commands.
- Credential import reader: `src/cli/auth_import.rs:19-69` checks for a TTY, bounds the read by
  time and size, and never accepts a credential from argv.

---

## Suggested fix order

1. P0-1 and P0-2 — a single command can wedge a machine. Add the clap range validators and the
   defensive clamp.
2. P1-2 and P1-1 — silent user config loss and orphaned secrets. Both are ordering bugs with
   small fixes.
3. P1-3 — interactive hang on a documented workflow.
4. P1-4, P2-1, P2-2, P2-3, P3-1 — correctness and consistency; each carries its own regression
   test.
