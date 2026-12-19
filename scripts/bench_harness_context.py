#!/usr/bin/env python3
"""Reproducible RayuCode Harness Context & Investigation Benchmark.

Supports:
  - Fast intermediate checkpoints (--mode smoke: 1 model x 4 scenarios x 1 rep)
  - Full 3-model, 8-scenario, 3-arm x 5-replicate = 360-run matrix
    (--models M1 M2 M3 --replicates 5 across Baseline, Mid-Release, Full-Release)

Runs against an isolated socket and temporary git sandboxes so neither the
shared daemon nor the user's working tree is disturbed.
"""

from __future__ import annotations

import argparse
import json
import os
import statistics
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent

DEFAULT_THREE_MODELS = [
    "deepseek-v4.1-flash-1017-cloud",
    "claude-sonnet-5.5",
    "gpt-6.2-sol",
]

ALL_SCENARIOS = [
    "known_line_bug",
    "error_message_bug",
    "large_file_5000_lines",
    "cross_module_regression",
    "memory_turn1_hit",
    "memory_turn1_miss",
    "nested_agents_parallel_reads",
    "auto_rayu_init_on_edit",
]

SMOKE_SCENARIOS = [
    "known_line_bug",
    "error_message_bug",
    "large_file_5000_lines",
    "nested_agents_parallel_reads",
]


def make_padded_rust_file(
    dst: Path,
    source_rust: Path,
    target_lines: int,
    bug_snippet: str,
    insert_at_line: int,
) -> None:
    src_lines = source_rust.read_text(encoding="utf-8").splitlines()
    out: list[str] = ["// Synthetic benchmark fixture based on real Rust file geometry."]
    idx = 0
    while len(out) < insert_at_line - 1:
        raw = src_lines[idx % len(src_lines)].replace("*/", "* /")
        out.append(f"// {raw}")
        idx += 1
    out.extend(bug_snippet.splitlines())
    while len(out) < target_lines:
        raw = src_lines[idx % len(src_lines)].replace("*/", "* /")
        out.append(f"// {raw}")
        idx += 1
    dst.parent.mkdir(parents=True, exist_ok=True)
    dst.write_text("\n".join(out) + "\n", encoding="utf-8")


def init_git_repo(sandbox: Path) -> None:
    subprocess.run(["git", "init", "-q", "-b", "main"], cwd=str(sandbox), check=True)
    subprocess.run(["git", "config", "user.name", "Bench"], cwd=str(sandbox), check=True)
    subprocess.run(["git", "config", "user.email", "bench@example.com"], cwd=str(sandbox), check=True)


def commit_git_repo(sandbox: Path) -> None:
    subprocess.run(["git", "add", "."], cwd=str(sandbox), check=True)
    subprocess.run(["git", "commit", "-q", "-m", "initial fixture"], cwd=str(sandbox), check=True)


def setup_scenario(name: str, sandbox: Path) -> tuple[str, list[str], dict]:
    """Populate `sandbox` and return (prompt, verify_cmd, extra_meta)."""
    src_mpsc = REPO_ROOT / "crates/rayucode-app-core/src/agent/turn_streaming_mpsc.rs"
    src_tool = REPO_ROOT / "crates/rayucode-app-core/src/tool/mod.rs"
    src_read = REPO_ROOT / "crates/rayucode-app-core/src/tool/read.rs"
    src_batch = REPO_ROOT / "crates/rayucode-app-core/src/tool/batch.rs"

    init_git_repo(sandbox)
    (sandbox / "README.md").write_text(
        "<div align=\"center\"><img src=\"logo.png\" /></div>\n"
        "[![CI](https://img.shields.io/badge/ci-ok-green)]\n\n"
        "# BenchWorkspace\n\n"
        "Minimal Rust fixture workspace for harness context benchmarks.\n\n"
        "## Testing\n\n"
        "Run standalone file tests with `rustc --test <file>`.\n",
        encoding="utf-8",
    )
    meta: dict = {}

    if name == "known_line_bug":
        (sandbox / "AGENTS.md").write_text(
            "# Workspace Rules\n\nKeep bug fixes minimal and run the targeted rustc test.\n",
            encoding="utf-8",
        )
        bug_code = """
pub fn compute_window_end(start_line: usize, limit: usize, total_lines: usize) -> usize {
    // BUG: off-by-one — returns one line too few when limit is bounded.
    let end = start_line.saturating_add(limit).saturating_sub(2);
    end.min(total_lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_end_is_inclusive_for_1_based_lines() {
        assert_eq!(compute_window_end(10, 5, 100), 14);
        assert_eq!(compute_window_end(1, 50, 20), 20);
    }
}
""".strip()
        make_padded_rust_file(
            sandbox / "src/window.rs", src_mpsc, 1600, bug_code, 1210
        )
        commit_git_repo(sandbox)
        prompt = (
            "Fix the off-by-one bug in `src/window.rs` around line 1210 "
            "(`compute_window_end`). Verify with "
            "`rustc --test src/window.rs -o /tmp/bench_window && /tmp/bench_window` "
            "and keep the change minimal."
        )
        verify = ["bash", "-lc", "rustc --test src/window.rs -o /tmp/bench_window_v && /tmp/bench_window_v"]
        return prompt, verify, meta

    if name == "error_message_bug":
        for i, src in enumerate([src_mpsc, src_tool, src_read, src_batch], start=1):
            make_padded_rust_file(
                sandbox / f"src/module_{i}.rs",
                src,
                900,
                f"pub fn helper_{i}(x: usize) -> usize {{ x + {i} }}",
                400,
            )
        target_code = """
pub fn parse_retry_budget(raw: &str) -> Result<usize, String> {
    let parsed: usize = raw.trim().parse().map_err(|_| "ERR_RETRY_BUDGET_PARSE".to_string())?;
    if parsed == 0 {
        return Err("ERR_RETRY_BUDGET_ZERO: retry budget must be >= 1".to_string());
    }
    if parsed >= 10 {
        return Err("ERR_RETRY_BUDGET_CAP: retry budget exceeds max 10".to_string());
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_max_retry_budget_of_ten() {
        assert_eq!(parse_retry_budget("10").unwrap(), 10);
        assert!(parse_retry_budget("11").is_err());
        assert!(parse_retry_budget("0").is_err());
    }
}
""".strip()
        make_padded_rust_file(sandbox / "src/retry_policy.rs", src_tool, 1400, target_code, 860)
        commit_git_repo(sandbox)
        prompt = (
            "A user gets `ERR_RETRY_BUDGET_CAP: retry budget exceeds max 10` when passing `\"10\"`. "
            "Find and fix the bug in this workspace, then verify with "
            "`rustc --test src/retry_policy.rs -o /tmp/bench_retry && /tmp/bench_retry`."
        )
        verify = ["bash", "-lc", "rustc --test src/retry_policy.rs -o /tmp/bench_retry_v && /tmp/bench_retry_v"]
        return prompt, verify, meta

    if name == "large_file_5000_lines":
        bug_code = """
pub fn calculate_discount_cents(subtotal_cents: u64, percent: u64) -> u64 {
    if percent == 0 {
        return 0;
    }
    let clamped = percent.min(100);
    (subtotal_cents * clamped) / 1000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discount_percentage_uses_base_100() {
        assert_eq!(calculate_discount_cents(2500, 20), 500);
        assert_eq!(calculate_discount_cents(1000, 100), 1000);
        assert_eq!(calculate_discount_cents(1000, 0), 0);
    }
}
""".strip()
        make_padded_rust_file(sandbox / "src/billing_engine.rs", src_mpsc, 5000, bug_code, 3420)
        commit_git_repo(sandbox)
        prompt = (
            "In `src/billing_engine.rs`, `calculate_discount_cents` returns 10x too small a discount. "
            "Fix it and verify with `rustc --test src/billing_engine.rs -o /tmp/bench_billing && /tmp/bench_billing`."
        )
        verify = ["bash", "-lc", "rustc --test src/billing_engine.rs -o /tmp/bench_billing_v && /tmp/bench_billing_v"]
        return prompt, verify, meta

    if name == "cross_module_regression":
        (sandbox / "Cargo.toml").write_text(
            "[package]\nname = \"cross_mod\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            encoding="utf-8",
        )
        (sandbox / "src").mkdir(exist_ok=True)
        (sandbox / "src/parser.rs").write_text(
            "pub fn normalize_tag(raw: &str) -> String {\n"
            "    // BUG: strips underscores instead of preserving them.\n"
            "    raw.trim().to_ascii_lowercase().replace('_', \"\")\n"
            "}\n",
            encoding="utf-8",
        )
        (sandbox / "src/matcher.rs").write_text(
            "use crate::parser::normalize_tag;\n\n"
            "pub fn matches_tag(input: &str, expected: &str) -> bool {\n"
            "    normalize_tag(input) == expected\n"
            "}\n",
            encoding="utf-8",
        )
        (sandbox / "src/lib.rs").write_text(
            "pub mod parser;\npub mod matcher;\n\n"
            "#[cfg(test)]\nmod tests {\n"
            "    use super::matcher::matches_tag;\n"
            "    #[test]\n"
            "    fn preserves_snake_case_tags() {\n"
            "        assert!(matches_tag(\"  API_V2 \", \"api_v2\"));\n"
            "        assert!(!matches_tag(\"apiv2\", \"api_v2\"));\n"
            "    }\n"
            "}\n",
            encoding="utf-8",
        )
        commit_git_repo(sandbox)
        prompt = (
            "The unit test `preserves_snake_case_tags` fails because snake_case tags lose underscores. "
            "Fix the regression and verify with `cargo test --lib`."
        )
        verify = ["cargo", "test", "--lib"]
        return prompt, verify, meta

    if name in ("memory_turn1_hit", "memory_turn1_miss"):
        bug_code = """
pub fn format_header(name: &str) -> String {
    format!("X-Custom: {}", name.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_header_with_rayu_prefix() {
        assert_eq!(format_header("alpha"), "X-Rayu-Alpha: alpha");
    }
}
""".strip()
        make_padded_rust_file(sandbox / "src/headers.rs", src_read, 400, bug_code, 180)
        commit_git_repo(sandbox)
        if name == "memory_turn1_hit":
            prompt = (
                "Fix `format_header` in `src/headers.rs` around line 180 so the test passes. "
                "Verify with `rustc --test src/headers.rs -o /tmp/bench_hdr && /tmp/bench_hdr`."
            )
        else:
            prompt = (
                "Fix `format_header` in `src/headers.rs` around line 180 (unrelated query: check header casing). "
                "Verify with `rustc --test src/headers.rs -o /tmp/bench_hdr && /tmp/bench_hdr`."
            )
        verify = ["bash", "-lc", "rustc --test src/headers.rs -o /tmp/bench_hdr_v && /tmp/bench_hdr_v"]
        return prompt, verify, meta

    if name == "nested_agents_parallel_reads":
        (sandbox / "subpkg").mkdir(parents=True, exist_ok=True)
        (sandbox / "subpkg/AGENTS.md").write_text(
            "# Subpackage Rule\n\nAll `*_LIMIT` constants in `subpkg/` must equal `64`.\n",
            encoding="utf-8",
        )
        configs = [
            ("subpkg/alpha.rs", src_mpsc, "pub const ALPHA_LIMIT: usize = 64;"),
            ("subpkg/beta.rs", src_tool, "pub const BETA_LIMIT: usize = 64;"),
            ("subpkg/gamma.rs", src_read, "pub const GAMMA_LIMIT: usize = 64;"),
            (
                "subpkg/delta.rs",
                src_batch,
                """
pub const DELTA_LIMIT: usize = 32; // BUG: should match 64

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delta_matches_peer_limit() {
        assert_eq!(DELTA_LIMIT, 64);
    }
}
""".strip(),
            ),
        ]
        for rel, src, snippet in configs:
            make_padded_rust_file(sandbox / rel, src, 650, snippet, 420)
        commit_git_repo(sandbox)
        prompt = (
            "Inspect `subpkg/alpha.rs`, `subpkg/beta.rs`, `subpkg/gamma.rs`, and `subpkg/delta.rs` in parallel "
            "to find which `*_LIMIT` constant disagrees, fix it, and verify with "
            "`rustc --test subpkg/delta.rs -o /tmp/bench_delta && /tmp/bench_delta`."
        )
        verify = ["bash", "-lc", "rustc --test subpkg/delta.rs -o /tmp/bench_delta_v && /tmp/bench_delta_v"]
        return prompt, verify, meta

    if name == "auto_rayu_init_on_edit":
        (sandbox / "AGENTS.md").write_text(
            "# Existing Agents Guide\n\nDo not duplicate this prose.\n",
            encoding="utf-8",
        )
        bug_code = """
pub fn clamp_port(port: u16) -> u16 {
    if port == 0 { 8080 } else { port.min(60000) } // BUG: should allow up to 65535
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_high_ephemeral_ports() {
        assert_eq!(clamp_port(65535), 65535);
        assert_eq!(clamp_port(0), 8080);
    }
}
""".strip()
        make_padded_rust_file(sandbox / "src/net.rs", src_read, 300, bug_code, 120)
        commit_git_repo(sandbox)
        prompt = (
            "Fix `clamp_port` in `src/net.rs` around line 120 so `allows_high_ephemeral_ports` passes. "
            "Verify with `rustc --test src/net.rs -o /tmp/bench_net && /tmp/bench_net`."
        )
        verify = ["bash", "-lc", "rustc --test src/net.rs -o /tmp/bench_net_v && /tmp/bench_net_v"]
        return prompt, verify, meta

    raise ValueError(f"Unknown scenario: {name}")


def run_single(binary: Path, scenario: str, model: str | None, rep: int) -> dict:
    with tempfile.TemporaryDirectory(prefix=f"rayu-hbench-{scenario}-") as tmp:
        sandbox = Path(tmp) / "workspace"
        sandbox.mkdir()
        prompt, verify_cmd, _meta = setup_scenario(scenario, sandbox)
        sock = Path(f"/run/user/{os.getuid()}/rayu-hbench-{scenario}-{rep}-{os.getpid()}.sock")
        if sock.exists():
            sock.unlink()

        cmd = [
            str(binary),
            "run",
            "--ndjson",
            "--no-update",
            "--no-selfdev",
            "--socket",
            str(sock),
            "-C",
            str(sandbox),
        ]
        if model:
            cmd.extend(["-m", model])
        cmd.append(prompt)

        t0 = time.monotonic()
        proc = subprocess.Popen(
            cmd,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            cwd=str(sandbox),
        )

        api_rounds = 0
        rounds_to_first_edit: int | None = None
        sum_input = sum_output = sum_cache_read = sum_cache_write = 0
        tool_calls_total = 0
        tool_counts: dict[str, int] = {}
        file_result_bytes = 0
        discovery_calls_before_edit = 0
        time_to_first_edit_ms: int | None = None
        tool_inputs_buf: dict[str, str] = {}
        tool_names: dict[str, str] = {}
        read_paths: list[str] = []

        assert proc.stdout is not None
        for line in proc.stdout:
            line = line.strip()
            if not line:
                continue
            try:
                ev = json.loads(line)
            except json.JSONDecodeError:
                continue
            etype = ev.get("type")
            now_ms = int((time.monotonic() - t0) * 1000)

            if etype == "tokens":
                api_rounds += 1
                sum_input += int(ev.get("input") or 0)
                sum_output += int(ev.get("output") or 0)
                sum_cache_read += int(ev.get("cache_read_input") or 0)
                sum_cache_write += int(ev.get("cache_creation_input") or 0)
            elif etype == "tool_start":
                tid = str(ev.get("id") or "")
                tname = str(ev.get("name") or "")
                tool_names[tid] = tname
                tool_inputs_buf[tid] = ""
            elif etype == "tool_input":
                if tool_names:
                    last_tid = next(reversed(tool_names))
                    tool_inputs_buf[last_tid] = tool_inputs_buf.get(last_tid, "") + str(
                        ev.get("delta") or ""
                    )
            elif etype == "tool_exec":
                tname = str(ev.get("name") or "")
                if time_to_first_edit_ms is None:
                    if tname in ("edit", "apply_patch", "write", "patch", "multiedit"):
                        time_to_first_edit_ms = now_ms
                        rounds_to_first_edit = max(api_rounds, 1)
                    elif tname in ("bash", "glob", "ls", "grep", "agentgrep"):
                        discovery_calls_before_edit += 1
            elif etype == "tool_done":
                tname = str(ev.get("name") or "")
                tid = str(ev.get("id") or "")
                tool_calls_total += 1
                tool_counts[tname] = tool_counts.get(tname, 0) + 1
                out_str = str(ev.get("output") or "")
                if tname in ("read", "agentgrep", "batch"):
                    file_result_bytes += len(out_str.encode("utf-8"))
                if tname == "read":
                    try:
                        parsed_in = json.loads(tool_inputs_buf.get(tid, "{}"))
                        if isinstance(parsed_in, dict) and parsed_in.get("file_path"):
                            read_paths.append(str(parsed_in["file_path"]))
                    except json.JSONDecodeError:
                        pass

        stderr_out = proc.stderr.read() if proc.stderr else ""
        rc = proc.wait()
        wall_ms = int((time.monotonic() - t0) * 1000)

        if sock.exists():
            try:
                sock.unlink()
            except OSError:
                pass

        # Authoritative token totals from persisted session JSON
        auth_rounds = api_rounds
        auth_in, auth_cache_r, auth_cache_w, auth_out = (
            sum_input,
            sum_cache_read,
            sum_cache_write,
            sum_output,
        )
        auth_model = model
        sessions_dir = Path.home() / ".rayu" / "sessions"
        if sessions_dir.is_dir():
            candidates = sorted(
                sessions_dir.glob("*.json"),
                key=lambda p: p.stat().st_mtime,
                reverse=True,
            )[:8]
            for cand in candidates:
                try:
                    sdata = json.loads(cand.read_text(encoding="utf-8"))
                except Exception:
                    continue
                if sdata.get("working_dir") == str(sandbox):
                    auth_model = sdata.get("model") or auth_model
                    u_in = u_out = u_cr = u_cw = r_cnt = 0
                    for msg in sdata.get("messages", []):
                        tu = msg.get("token_usage")
                        if tu:
                            r_cnt += 1
                            u_in += int(tu.get("input_tokens") or 0)
                            u_out += int(tu.get("output_tokens") or 0)
                            u_cr += int(tu.get("cache_read_input_tokens") or 0)
                            u_cw += int(tu.get("cache_creation_input_tokens") or 0)
                    auth_rounds = r_cnt
                    auth_in, auth_cache_r, auth_cache_w, auth_out = u_in, u_cr, u_cw, u_out
                    break

        verify_proc = subprocess.run(
            verify_cmd, cwd=str(sandbox), capture_output=True, text=True
        )
        passed = verify_proc.returncode == 0
        repeated_reads = len(read_paths) - len(set(read_paths))
        auto_rayu_md_created = (sandbox / "RAYU.md").exists()

        return {
            "scenario": scenario,
            "model": auth_model,
            "replicate": rep,
            "exit_code": rc,
            "passed": passed,
            "wall_ms": wall_ms,
            "time_to_first_edit_ms": time_to_first_edit_ms,
            "rounds_to_first_edit": rounds_to_first_edit,
            "api_rounds": auth_rounds,
            "discovery_calls_before_edit": discovery_calls_before_edit,
            "input_tokens": auth_in,
            "cache_read_tokens": auth_cache_r,
            "cache_write_tokens": auth_cache_w,
            "output_tokens": auth_out,
            "effective_input_tokens": auth_in + auth_cache_r + auth_cache_w,
            "tool_calls_total": tool_calls_total,
            "tool_counts": tool_counts,
            "file_result_bytes": file_result_bytes,
            "repeated_read_files": repeated_reads,
            "auto_rayu_md_created": auto_rayu_md_created,
            "stderr_tail": stderr_out.splitlines()[-5:] if rc != 0 else [],
        }


def summarize(results: list[dict]) -> dict:
    passed = sum(1 for r in results if r["passed"])
    wall = [r["wall_ms"] for r in results]
    tfe = [r["time_to_first_edit_ms"] for r in results if r["time_to_first_edit_ms"] is not None]
    uncached = [r["input_tokens"] for r in results]
    cached = [r["cache_read_tokens"] for r in results]
    fbytes = [r["file_result_bytes"] for r in results]
    rounds = [r["api_rounds"] for r in results]
    disc = [r["discovery_calls_before_edit"] for r in results]
    rep_reads = [r["repeated_read_files"] for r in results]
    return {
        "runs": len(results),
        "passed": passed,
        "median_wall_ms": int(statistics.median(wall)) if wall else 0,
        "median_first_edit_ms": int(statistics.median(tfe)) if tfe else 0,
        "total_uncached_input_tokens": sum(uncached),
        "total_cache_read_tokens": sum(cached),
        "total_file_result_bytes": sum(fbytes),
        "total_api_rounds": sum(rounds),
        "total_discovery_calls_before_edit": sum(disc),
        "total_repeated_read_files": sum(rep_reads),
    }


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--binary", required=True)
    parser.add_argument("--label", required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--mode", choices=["smoke", "matrix"], default="smoke")
    parser.add_argument("--models", nargs="+", default=None)
    parser.add_argument("--scenarios", nargs="+", default=None)
    parser.add_argument("--replicates", type=int, default=1)
    args = parser.parse_args()

    binary = Path(args.binary).resolve()
    models = args.models or (
        [DEFAULT_THREE_MODELS[0]] if args.mode == "smoke" else DEFAULT_THREE_MODELS
    )
    scenarios = args.scenarios or (
        SMOKE_SCENARIOS if args.mode == "smoke" else ALL_SCENARIOS
    )

    results = []
    for model in models:
        for scenario in scenarios:
            for rep in range(1, args.replicates + 1):
                print(
                    f"[{args.label}] model={model} scenario={scenario} rep={rep}/{args.replicates} ...",
                    flush=True,
                )
                res = run_single(binary, scenario, model, rep)
                results.append(res)
                print(
                    f"  passed={res['passed']} wall={res['wall_ms']}ms "
                    f"first_edit={res['time_to_first_edit_ms']}ms "
                    f"rounds={res['api_rounds']} disc={res['discovery_calls_before_edit']} "
                    f"tools={res['tool_calls_total']} bytes={res['file_result_bytes']} "
                    f"in={res['input_tokens']} cache_r={res['cache_read_tokens']} "
                    f"rayu_md={res['auto_rayu_md_created']}",
                    flush=True,
                )

    payload = {
        "label": args.label,
        "binary": str(binary),
        "git_head": subprocess.check_output(
            ["git", "rev-parse", "--short", "HEAD"], cwd=str(REPO_ROOT), text=True
        ).strip(),
        "models": models,
        "scenarios": scenarios,
        "replicates": args.replicates,
        "summary": summarize(results),
        "results": results,
    }
    Path(args.out).write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")
    print(f"[{args.label}] Summary: {json.dumps(payload['summary'])}", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
