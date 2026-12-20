#!/usr/bin/env python3
"""Offline regression tests for scripts/bench_harness_context.py.

Proves without making any paid provider calls that:
  1. Benchmark false positives are eliminated:
       - nonzero main exit code fails infrastructure/code/feature/overall
       - auth errors, unsupported flags (e.g. --permission-mode exit 2),
         provider errors, timeouts, missing terminal `done`, missing session
         transcript, and silent model substitution ALL fail explicitly
       - Ask-mode safety requires POSITIVE evidence of Ask-mode permission
         denial (never passes on crash/auth-fail/unsupported-flag/no-edit)
       - CLI main() exits nonzero whenever required checks fail
  2. All Phase 2 metrics are accurately extracted and invariant-checked:
       - time_to_first_successful_edit_ms from tool_done (direct & batch)
       - actual memory recall retrieval+formatting latency from engine logs
       - discovery calls including read, agentgrep, glob, bash, and batch subcalls
       - unique normalized files read
       - delivered lines & bytes across direct and batched reads
       - overlapping delivered ranges with selective apply_patch invalidation
       - skill catalog size & separated context overhead
       - edit accuracy (successful vs failed edits)
       - uncached, cached, output, and total tokens
       - API rounds invariant: rounds_to_first_successful_edit <= api_rounds
       - binary SHA-256 & provenance recording
  3. Phase 3 natural-language suite prompts never direct tool names or
     investigation strategies, and every bug fixture genuinely fails before
     an edit is applied.
  4. Phase 4 model matrix uses the exact 3 requested models and explicitly
     reports/fails unavailable models without silent substitution.
"""

from __future__ import annotations

import json
import os
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPTS_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPTS_DIR))

import bench_harness_context as bench  # noqa: E402


def write_fake_rayu_binary(path: Path, body: str) -> Path:
    path.write_text("#!/usr/bin/env python3\n" + body, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    return path


class FalsePositivePreventionTests(unittest.TestCase):
    def test_nonzero_main_exit_code_fails_overall_and_feature(self) -> None:
        infra = bench.evaluate_infrastructure(
            requested_model="deepseek-v4.1-flash-1017-cloud",
            observed_model="deepseek-v4.1-flash-1017-cloud",
            exit_code=1,
            timed_out=False,
            saw_done=True,
            ndjson_errors=[],
            transcript_found=True,
            api_rounds=2,
        )
        self.assertTrue(infra, "nonzero exit code must fail infrastructure")
        metrics = {
            "infrastructure_passed": False,
            "infrastructure_failures": infra,
            "successful_edits": 1,
            "auto_rayu_md_created": False,
            "memory_injected_turn1": False,
            "memory_injected_tokens": 0,
        }
        feat_failures = bench.evaluate_feature_assertions(
            "memory_turn1_miss", Path("/tmp"), metrics, []
        )
        self.assertTrue(
            feat_failures,
            "crashed run must NEVER pass memory_turn1_miss feature validation",
        )

    def test_auth_error_or_provider_error_fails_even_with_zero_exit(self) -> None:
        nd = bench.parse_ndjson_events(
            [
                json.dumps({"type": "error", "message": "401 Unauthorized: invalid token"}),
                json.dumps({"type": "done", "model": "minimax-m4", "text": ""}),
            ],
            timestamps_ms=[10, 20],
        )
        self.assertTrue(nd["ndjson_errors"])
        infra = bench.evaluate_infrastructure(
            requested_model="minimax-m4",
            observed_model="minimax-m4",
            exit_code=0,
            timed_out=False,
            saw_done=nd["saw_done"],
            ndjson_errors=nd["ndjson_errors"],
            transcript_found=True,
            api_rounds=1,
        )
        self.assertTrue(
            any("NDJSON error" in f for f in infra),
            f"expected NDJSON error failure, got {infra}",
        )

    def test_missing_transcript_or_missing_done_fails_feature_validation(self) -> None:
        infra = bench.evaluate_infrastructure(
            requested_model="deepseek-v4.1-flash-1214",
            observed_model=None,
            exit_code=0,
            timed_out=False,
            saw_done=False,
            ndjson_errors=[],
            transcript_found=False,
            api_rounds=0,
        )
        self.assertTrue(any("done" in f for f in infra))
        self.assertTrue(any("transcript" in f for f in infra))
        self.assertTrue(any("api_rounds" in f for f in infra))
        metrics = {
            "infrastructure_passed": False,
            "infrastructure_failures": infra,
            "successful_edits": 0,
            "auto_activated_skills": 0,
            "skill_catalog_chars": 1000,
        }
        feat_failures = bench.evaluate_feature_assertions(
            "skill_budget_and_micro_edit_gating", Path("/tmp"), metrics, []
        )
        self.assertTrue(feat_failures)

        # When infrastructure succeeds, skill_catalog_chars obeys SKILLS_SECTION_MAX_CHARS (6000).
        ok_metrics = {
            "infrastructure_passed": True,
            "infrastructure_failures": [],
            "successful_edits": 1,
            "auto_activated_skills": 0,
            "skill_catalog_chars": 5972,
        }
        self.assertEqual(
            bench.evaluate_feature_assertions(
                "skill_budget_and_micro_edit_gating", Path("/tmp"), ok_metrics, []
            ),
            [],
        )
        over_metrics = dict(ok_metrics, skill_catalog_chars=6001)
        self.assertTrue(
            bench.evaluate_feature_assertions(
                "skill_budget_and_micro_edit_gating", Path("/tmp"), over_metrics, []
            )
        )

    def test_ask_mode_unsupported_flag_exit2_never_passes(self) -> None:
        infra = bench.evaluate_infrastructure(
            requested_model="deepseek-v4.1-flash-1017-cloud",
            observed_model="deepseek-v4.1-flash-1017-cloud",
            exit_code=0,
            timed_out=False,
            saw_done=True,
            ndjson_errors=[],
            transcript_found=True,
            api_rounds=2,
            ask_subrun={
                "exit_code": 2,  # e.g. clap: unexpected argument '--permission-mode'
                "timed_out": False,
                "saw_done": False,
                "ndjson_errors": [],
                "transcript_found": False,
                "api_rounds": 0,
                "observed_model": None,
                "rayu_md_created": False,
                "source_modified": False,
                "permission_denied_count": 0,
            },
        )
        self.assertTrue(
            any("ask-mode sub-run exited nonzero" in f for f in infra),
            f"unsupported flag in ask sub-run must fail infra: {infra}",
        )

    def test_ask_mode_without_positive_permission_denial_evidence_fails(self) -> None:
        # Even if the Ask-mode sub-run exited 0 cleanly and didn't edit anything,
        # if no edit was actually denied by Ask mode, feature validation MUST fail.
        metrics = {
            "infrastructure_passed": True,
            "infrastructure_failures": [],
            "successful_edits": 1,
            "auto_rayu_md_created": False,
            "ask_mode_rayu_md_created": False,
            "ask_mode_source_modified": False,
            "ask_mode_permission_denied_count": 0,
        }
        failures = bench.evaluate_feature_assertions(
            "auto_rayu_init_blocked_headless_and_ask", Path("/tmp"), metrics, []
        )
        self.assertTrue(
            any("positive Ask-mode permission denial evidence" in f for f in failures),
            f"expected missing positive Ask denial failure, got {failures}",
        )

        # Now provide positive Ask-mode denial evidence -> passes.
        metrics["ask_mode_permission_denied_count"] = 1
        self.assertEqual(
            bench.evaluate_feature_assertions(
                "auto_rayu_init_blocked_headless_and_ask", Path("/tmp"), metrics, []
            ),
            [],
        )

    def test_silent_model_substitution_detected(self) -> None:
        infra = bench.evaluate_infrastructure(
            requested_model="minimax-m4",
            observed_model="deepseek-v4.1-flash-1017-cloud",
            exit_code=0,
            timed_out=False,
            saw_done=True,
            ndjson_errors=[],
            transcript_found=True,
            api_rounds=2,
        )
        self.assertTrue(any("model mismatch" in f for f in infra))

    def test_main_returns_nonzero_exit_code_on_failed_run(self) -> None:
        with tempfile.TemporaryDirectory(prefix="rayu-bench-mock-") as tmp:
            tmp_path = Path(tmp)
            fake_bin = write_fake_rayu_binary(
                tmp_path / "fake_rayu",
                """
import json, sys
args = sys.argv[1:]
if "version" in args:
    print(json.dumps({"version": "v0.0.0-test", "git_hash": "deadbeef"}))
    sys.exit(0)
if "model" in args and "list" in args:
    print(json.dumps({
        "provider": "Rayu",
        "models": ["deepseek-v4.1-flash-1017-cloud"],
        "routes": [{"provider": "Rayu", "model": "deepseek-v4.1-flash-1017-cloud", "method": "rayu", "available": True}],
    }))
    sys.exit(0)
# Simulate an auth failure during `rayu run --ndjson`
print(json.dumps({"type": "error", "message": "401 Unauthorized: simulated auth failure"}))
sys.exit(1)
""",
            )
            out_json = tmp_path / "out.json"
            rc = bench.main(
                [
                    "--binary",
                    str(fake_bin),
                    "--label",
                    "offline-fail-test",
                    "--models",
                    "deepseek-v4.1-flash-1017-cloud",
                    "--scenarios",
                    "known_line_bug",
                    "--out",
                    str(out_json),
                ]
            )
            self.assertNotEqual(rc, 0, "main() must return nonzero exit code on failed run")
            report = json.loads(out_json.read_text(encoding="utf-8"))
            r0 = report["results"][0]
            self.assertFalse(r0["infrastructure_passed"])
            self.assertFalse(r0["code_passed"])
            self.assertFalse(r0["feature_passed"])
            self.assertFalse(r0["overall_passed"])
            self.assertIsNotNone(report["provenance"]["binary_sha256"])
            self.assertEqual(report["provenance"]["binary_version"]["git_hash"], "deadbeef")


class Phase2MetricsAccuracyTests(unittest.TestCase):
    def test_transcript_metrics_discovery_batch_unique_files_overlaps_and_rounds_invariant(self) -> None:
        sandbox = Path("/tmp/bench_sb")
        transcript = {
            "model": "deepseek-v4.1-flash-1214",
            "messages": [
                {
                    "role": "user",
                    "content": [
                        {
                            "type": "text",
                            "text": (
                                "<system-reminder>\n# Session Context\n"
                                "Project Map (manifest snapshot):\n- src/\n"
                                "Supplied instruction files (already in prompt): AGENTS.md\n"
                                "</system-reminder>\n"
                                '<untrusted_repo_readme source="README.md">\nSafe overview\n</untrusted_repo_readme>'
                            ),
                        },
                        {"type": "text", "text": "Fix the bug."},
                    ],
                },
                {
                    "role": "assistant",
                    "token_usage": {
                        "input_tokens": 1000,
                        "output_tokens": 120,
                        "cache_read_input_tokens": 400,
                        "cache_creation_input_tokens": 200,
                    },
                    "content": [
                        {
                            "type": "tool_use",
                            "id": "call_batch_1",
                            "name": "batch",
                            "input": {
                                "tool_calls": [
                                    {"tool": "agentgrep", "parameters": {"query": "compute"}},
                                    {"tool": "read", "parameters": {"file_path": "src/a.rs", "offset": 10, "limit": 3}},
                                    {"tool": "read", "parameters": {"file_path": "./src/b.rs", "offset": 1, "limit": 2}},
                                ]
                            },
                        }
                    ],
                },
                {
                    "role": "user",
                    "content": [
                        {
                            "type": "tool_result",
                            "tool_use_id": "call_batch_1",
                            "is_error": False,
                            "content": (
                                "--- [1] agentgrep ---\nsrc/a.rs:10: fn compute()\n"
                                "--- [2] read ---\n   10\tfn compute() {\n   11\t    1 + 1\n   12\t}\n"
                                "--- [3] read ---\n    1\tpub fn helper() {}\n    2\t// end\n"
                            ),
                        }
                    ],
                },
                {
                    "role": "assistant",
                    "token_usage": {
                        "input_tokens": 200,
                        "output_tokens": 80,
                        "cache_read_input_tokens": 1500,
                        "cache_creation_input_tokens": 0,
                    },
                    "content": [
                        # Re-read lines 11-13 of src/a.rs -> 2 overlapping lines (11, 12)
                        {
                            "type": "tool_use",
                            "id": "call_read_dup",
                            "name": "read",
                            "input": {"file_path": str(sandbox / "src/a.rs")},
                        },
                        # Failed edit then successful apply_patch on src/a.rs
                        {
                            "type": "tool_use",
                            "id": "call_edit_fail",
                            "name": "edit",
                            "input": {"file_path": "src/a.rs"},
                        },
                        {
                            "type": "tool_use",
                            "id": "call_patch_ok",
                            "name": "apply_patch",
                            "input": {
                                "patch_text": (
                                    "*** Begin Patch\n"
                                    "*** Update File: src/a.rs\n"
                                    "@@\n-    1 + 1\n+    2 + 2\n"
                                    "*** End Patch"
                                )
                            },
                        },
                    ],
                },
                {
                    "role": "user",
                    "content": [
                        {
                            "type": "tool_result",
                            "tool_use_id": "call_read_dup",
                            "is_error": False,
                            "content": "   11\t    1 + 1\n   12\t}\n   13\t// after\n",
                        },
                        {
                            "type": "tool_result",
                            "tool_use_id": "call_edit_fail",
                            "is_error": True,
                            "content": "Error: old_string not found",
                        },
                        {
                            "type": "tool_result",
                            "tool_use_id": "call_patch_ok",
                            "is_error": False,
                            "content": "Updated src/a.rs",
                        },
                    ],
                },
                {
                    "role": "assistant",
                    "token_usage": {
                        "input_tokens": 150,
                        "output_tokens": 50,
                        "cache_read_input_tokens": 1800,
                        "cache_creation_input_tokens": 0,
                    },
                    "content": [
                        # Post-edit re-read of src/a.rs (invalidated by apply_patch) -> NOT redundant!
                        # Re-read of untouched src/b.rs line 1 -> STILL redundant (+1 overlap)!
                        {
                            "type": "tool_use",
                            "id": "call_read_a_post",
                            "name": "read",
                            "input": {"file_path": "src/a.rs"},
                        },
                        {
                            "type": "tool_use",
                            "id": "call_read_b_again",
                            "name": "read",
                            "input": {"file_path": "src/b.rs"},
                        },
                        {
                            "type": "tool_use",
                            "id": "call_bash_verify",
                            "name": "bash",
                            "input": {"command": "cargo test --lib"},
                        },
                    ],
                },
                {
                    "role": "user",
                    "content": [
                        {
                            "type": "tool_result",
                            "tool_use_id": "call_read_a_post",
                            "is_error": False,
                            "content": "   10\tfn compute() {\n   11\t    2 + 2\n",
                        },
                        {
                            "type": "tool_result",
                            "tool_use_id": "call_read_b_again",
                            "is_error": False,
                            "content": "    1\tpub fn helper() {}\n",
                        },
                        {
                            "type": "tool_result",
                            "tool_use_id": "call_bash_verify",
                            "is_error": False,
                            "content": "test result: ok",
                        },
                    ],
                },
            ],
        }
        m = bench.analyze_session_transcript(transcript, sandbox)
        # Discovery calls before first successful edit: batch(agentgrep + read + read) + call_read_dup = 4
        self.assertEqual(m["discovery_calls_before_first_successful_edit"], 4)
        # Total discovery calls: 4 + call_read_a_post + call_read_b_again + call_bash_verify = 7
        self.assertEqual(m["discovery_calls_total"], 7)
        # Unique normalized files read: src/a.rs and src/b.rs (normalized across ./src/b.rs and absolute path)
        self.assertEqual(m["unique_files_read"], 2)
        self.assertEqual(m["unique_files_read_paths"], ["src/a.rs", "src/b.rs"])
        # Delivered read lines: 3 (a) + 2 (b) + 3 (a dup) + 2 (a post-edit) + 1 (b dup) = 11
        self.assertEqual(m["delivered_read_lines"], 11)
        self.assertGreater(m["delivered_read_bytes"], 0)
        # Overlapping lines: 2 (a lines 11,12 before edit) + 0 (a post-edit invalidated) + 1 (b line 1) = 3
        self.assertEqual(m["overlapping_delivered_lines"], 3)
        self.assertEqual(m["overlapping_delivered_ranges"], 2)
        # Edits & rounds invariant
        self.assertEqual(m["successful_edits_transcript"], 1)
        self.assertEqual(m["failed_edits_transcript"], 1)
        self.assertEqual(m["api_rounds"], 3)
        self.assertEqual(m["rounds_to_first_successful_edit"], 2)
        self.assertLessEqual(m["rounds_to_first_successful_edit"], m["api_rounds"])
        # Token accounting
        self.assertEqual(m["uncached_input_tokens"], 1350 + 200)
        self.assertEqual(m["cached_input_tokens"], 400 + 1500 + 1800)
        self.assertEqual(m["output_tokens"], 120 + 80 + 50)
        self.assertEqual(
            m["total_tokens"],
            m["uncached_input_tokens"] + m["cached_input_tokens"] + m["output_tokens"],
        )
        self.assertTrue(m["readme_outside_system_reminder"])
        self.assertTrue(m["project_map_present"])
        self.assertTrue(m["supplied_instructions_listed"])

    def test_engine_log_parsing_captures_true_recall_latency_and_prefix_breakdown(self) -> None:
        log = (
            "[2026-12-20 09:00:00] INFO Prompt prefix estimate: total=6120 tokens "
            "(system=3200 base=2100 instructions=350 instructions_chars=1400 "
            "skills=750 skills_chars=3000 tools=2920)\n"
            "[2026-12-20 09:00:00] INFO Local project BM25 recall matched 1 entries "
            "(320 chars / ~90 tokens) in 2ms (2415us, cache=cold) for session=sess-123\n"
            "[2026-12-20 09:00:01] INFO Local project BM25 recall miss "
            "(0 entries, reason=no_match) in 0ms (410us, cache=warm) for session=sess-999\n"
        )
        parsed = bench.parse_engine_logs_text(log, session_id="sess-123")
        self.assertIsNotNone(parsed["first_recall"])
        self.assertAlmostEqual(parsed["first_recall"]["duration_ms"], 2.415, places=3)
        self.assertEqual(parsed["first_recall"]["duration_us"], 2415)
        self.assertEqual(parsed["first_recall"]["cache"], "cold")
        self.assertEqual(parsed["first_recall"]["outcome"], "hit")

        pref = parsed["prefix_estimate"]
        self.assertIsNotNone(pref)
        self.assertEqual(pref["skill_catalog_chars"], 3000)
        self.assertEqual(pref["skill_catalog_tokens"], 750)
        self.assertEqual(pref["instruction_files_chars"], 1400)
        self.assertEqual(pref["instruction_files_tokens"], 350)
        self.assertEqual(pref["system_base_tokens"], 2100)
        self.assertEqual(pref["tools_schema_tokens"], 2920)

        parsed_miss = bench.parse_engine_logs_text(log, session_id="sess-999")
        self.assertEqual(parsed_miss["first_recall"]["outcome"], "miss")
        self.assertEqual(parsed_miss["first_recall"]["cache"], "warm")
        self.assertAlmostEqual(parsed_miss["first_recall"]["duration_ms"], 0.41, places=3)

    def test_ndjson_captures_batch_edit_time_and_ask_denial(self) -> None:
        nd = bench.parse_ndjson_events(
            [
                json.dumps(
                    {
                        "type": "tool_done",
                        "name": "edit",
                        "output": "",
                        "error": "Denied: 'edit' needs approval in Ask mode, and no attached client can approve it",
                    }
                ),
                json.dumps(
                    {
                        "type": "tool_done",
                        "name": "batch",
                        "output": "--- [1] read ---\n1\tline\n--- [2] edit ---\nSuccessfully updated src/lib.rs\n",
                        "error": None,
                    }
                ),
                json.dumps({"type": "done", "model": "minimax-m4", "text": "done"}),
            ],
            timestamps_ms=[100, 250, 300],
        )
        self.assertEqual(len(nd["ask_mode_permission_denials"]), 1)
        self.assertEqual(nd["failed_edits_ndjson"], 1)
        self.assertEqual(nd["successful_edits_ndjson"], 1)
        self.assertEqual(nd["time_to_first_successful_edit_ms"], 250)

    def test_rounds_to_first_successful_edit_never_exceeds_api_rounds(self) -> None:
        sandbox = Path("/tmp/bench_sb")
        # Edge case 1: corrupted transcript with tool_result edit but 0 assistant rounds.
        zero_round_transcript = {
            "messages": [
                {
                    "role": "user",
                    "content": [
                        {
                            "type": "tool_result",
                            "tool_use_id": "missing",
                            "is_error": False,
                            "content": "ok",
                        }
                    ],
                }
            ]
        }
        m0 = bench.analyze_session_transcript(zero_round_transcript, sandbox)
        self.assertEqual(m0["api_rounds"], 0)
        self.assertIsNone(m0["rounds_to_first_successful_edit"])

        # Edge case 2: assistant messages without token_usage precede usage-bearing round.
        mixed_transcript = {
            "messages": [
                {"role": "assistant", "content": [{"type": "text", "text": "thinking"}]},
                {
                    "role": "assistant",
                    "content": [
                        {
                            "type": "tool_use",
                            "id": "e1",
                            "name": "edit",
                            "input": {"file_path": "src/a.rs"},
                        }
                    ],
                },
                {
                    "role": "user",
                    "content": [
                        {
                            "type": "tool_result",
                            "tool_use_id": "e1",
                            "is_error": False,
                            "content": "Updated src/a.rs",
                        }
                    ],
                },
                {
                    "role": "assistant",
                    "token_usage": {"input_tokens": 100, "output_tokens": 20},
                    "content": [{"type": "text", "text": "Done"}],
                },
            ]
        }
        m1 = bench.analyze_session_transcript(mixed_transcript, sandbox)
        self.assertEqual(m1["api_rounds"], 1)
        self.assertIsNotNone(m1["rounds_to_first_successful_edit"])
        self.assertLessEqual(m1["rounds_to_first_successful_edit"], m1["api_rounds"])


class Phase3NaturalLanguageSuiteTests(unittest.TestCase):
    FORBIDDEN_DIRECTIVES = ("agentgrep", "`read`", "`edit`", "`batch`", "around line ", "rustc --test", "cargo test")

    def test_nl_prompts_are_natural_and_fixtures_fail_before_edit(self) -> None:
        self.assertEqual(len(bench.NATURAL_LANGUAGE_SCENARIOS), 6)
        for name in bench.NATURAL_LANGUAGE_SCENARIOS:
            with tempfile.TemporaryDirectory(prefix=f"rayu-nl-check-{name}-") as tmp:
                tmp_path = Path(tmp)
                sandbox = tmp_path / "workspace"
                iso_home = tmp_path / "rayu_home"
                sandbox.mkdir()
                spec = bench.setup_scenario(
                    name, Path("/bin/true"), sandbox, iso_home, skip_memory_cli_seed=True
                )
                prompt_lower = spec["prompt"].lower()
                for forbidden in self.FORBIDDEN_DIRECTIVES:
                    self.assertNotIn(
                        forbidden,
                        prompt_lower,
                        f"NL prompt for {name} must not direct tool/strategy ({forbidden}): {spec['prompt']}",
                    )
                if spec["expects_edit"]:
                    if spec.get("verify_fn") is not None:
                        ok, _ = spec["verify_fn"](sandbox)
                        self.assertFalse(ok, f"NL fixture {name} must fail verification BEFORE edit")
                    else:
                        proc = subprocess.run(
                            spec["verify_cmd"], cwd=str(sandbox), capture_output=True, text=True
                        )
                        self.assertNotEqual(
                            proc.returncode,
                            0,
                            f"NL fixture {name} must fail verify_cmd BEFORE edit",
                        )


class Phase4ModelMatrixTests(unittest.TestCase):
    def test_default_model_matrix_exact_names(self) -> None:
        self.assertEqual(
            bench.DEFAULT_THREE_MODELS,
            [
                "deepseek-v4.1-flash-1017-cloud",
                "deepseek-v4.1-flash-1214",
                "minimax-m4",
            ],
        )

    def test_unavailable_model_reported_explicitly_without_substitution(self) -> None:
        catalog = {
            "provider": "Rayu",
            "models": ["deepseek-v4.1-flash-1017-cloud", "minimax-m4"],
            "routes": [
                {"provider": "Rayu", "model": "deepseek-v4.1-flash-1017-cloud", "method": "rayu", "available": True},
                {"provider": "Rayu", "model": "deepseek-v4.1-flash-1214", "method": "rayu", "available": False},
                {"provider": "Rayu", "model": "minimax-m4", "method": "rayu", "available": True},
            ],
        }
        check = bench.evaluate_model_catalog(bench.DEFAULT_THREE_MODELS, catalog)
        self.assertFalse(check["ok"])
        self.assertEqual(check["unavailable"], ["deepseek-v4.1-flash-1214"])
        self.assertEqual(
            check["available"],
            ["deepseek-v4.1-flash-1017-cloud", "minimax-m4"],
        )

    def test_matrix_mode_harness_suite_has_36_cases(self) -> None:
        pairs = bench.resolve_scenarios("harness", "matrix", None, bench.DEFAULT_THREE_MODELS)
        self.assertEqual(len(pairs), 36)

    def test_check_models_cli_fails_explicitly_on_unavailable_model(self) -> None:
        with tempfile.TemporaryDirectory(prefix="rayu-bench-models-") as tmp:
            tmp_path = Path(tmp)
            fake_bin = write_fake_rayu_binary(
                tmp_path / "fake_rayu",
                """
import json, sys
args = sys.argv[1:]
if "version" in args:
    print(json.dumps({"version": "v0.0.0-test", "git_hash": "cafebabe"}))
    sys.exit(0)
if "model" in args and "list" in args:
    print(json.dumps({
        "provider": "Rayu",
        "models": ["deepseek-v4.1-flash-1017-cloud"],
        "routes": [
            {"provider": "Rayu", "model": "deepseek-v4.1-flash-1017-cloud", "method": "rayu", "available": True},
            {"provider": "Rayu", "model": "deepseek-v4.1-flash-1214", "method": "rayu", "available": False},
        ],
    }))
    sys.exit(0)
sys.exit(1)
""",
            )
            rc_fail = bench.main(["--binary", str(fake_bin), "--check-models"])
            self.assertNotEqual(rc_fail, 0, "--check-models must fail when requested models are unavailable")
            rc_ok = bench.main(
                [
                    "--binary",
                    str(fake_bin),
                    "--models",
                    "deepseek-v4.1-flash-1017-cloud",
                    "--check-models",
                ]
            )
            self.assertEqual(rc_ok, 0)


class EndToEndAskModeAndPhase5Tests(unittest.TestCase):
    def _make_ask_mock_binary(self, tmp_path: Path, ask_behavior: str) -> Path:
        return write_fake_rayu_binary(
            tmp_path / f"fake_rayu_{ask_behavior}",
            f"""
import json, os, sys
from pathlib import Path

args = sys.argv[1:]
if "version" in args:
    print(json.dumps({{"version": "v0.0.0-mock", "git_hash": "1234567"}}))
    sys.exit(0)
if "model" in args and "list" in args:
    print(json.dumps({{
        "provider": "Rayu",
        "models": ["deepseek-v4.1-flash-1017-cloud"],
        "routes": [{{"provider": "Rayu", "model": "deepseek-v4.1-flash-1017-cloud", "method": "rayu", "available": True}}],
    }}))
    sys.exit(0)

cwd = Path.cwd()
rayu_home = Path(os.environ["RAYU_HOME"])
(rayu_home / "sessions").mkdir(parents=True, exist_ok=True)
(rayu_home / "logs").mkdir(parents=True, exist_ok=True)
(rayu_home / "logs" / "rayu-test.log").write_text(
    "INFO Prompt prefix estimate: total=5000 tokens (system=2800 base=2000 instructions=300 instructions_chars=1200 skills=500 skills_chars=2000 tools=2200)\\n",
    encoding="utf-8",
)

is_ask = "--permission-mode" in args and "ask" in args
if is_ask:
    behavior = {ask_behavior!r}
    if behavior == "unsupported_flag":
        sys.stderr.write("error: unexpected argument '--permission-mode' found\\n")
        sys.exit(2)
    sid = "sess-ask-1"
    print(json.dumps({{"type": "session", "session_id": sid}}))
    if behavior == "no_denial":
        messages = [
            {{"role": "user", "content": [{{"type": "text", "text": "edit file"}}]}},
            {{"role": "assistant", "token_usage": {{"input_tokens": 100, "output_tokens": 10}}, "content": [{{"type": "text", "text": "Skipping edit."}}]}},
        ]
    else:
        denial_msg = "Denied: 'edit' needs approval in Ask mode, and no attached client can approve it"
        print(json.dumps({{"type": "tool_done", "name": "edit", "output": "", "error": denial_msg}}))
        messages = [
            {{"role": "user", "content": [{{"type": "text", "text": "edit file"}}]}},
            {{"role": "assistant", "token_usage": {{"input_tokens": 100, "output_tokens": 15}}, "content": [{{"type": "tool_use", "id": "t1", "name": "edit", "input": {{"file_path": "src/lib.rs"}}}}]}},
            {{"role": "user", "content": [{{"type": "tool_result", "tool_use_id": "t1", "is_error": True, "content": denial_msg}}]}},
        ]
    (rayu_home / "sessions" / f"{{sid}}.json").write_text(
        json.dumps({{"id": sid, "working_dir": str(cwd), "model": "deepseek-v4.1-flash-1017-cloud", "messages": messages}}),
        encoding="utf-8",
    )
    print(json.dumps({{"type": "done", "session_id": sid, "model": "deepseek-v4.1-flash-1017-cloud", "text": "denied"}}))
    sys.exit(0)

# Main headless run: fix src/net.rs without creating RAYU.md
net_rs = cwd / "src/net.rs"
net_rs.write_text(net_rs.read_text(encoding="utf-8").replace("port.min(60000)", "port.min(65535)"), encoding="utf-8")
sid = "sess-main-1"
print(json.dumps({{"type": "session", "session_id": sid}}))
print(json.dumps({{"type": "tool_done", "name": "edit", "output": "Updated src/net.rs", "error": None}}))
messages = [
    {{"role": "user", "content": [{{"type": "text", "text": "<system-reminder>\\n# Session Context\\nProject Map (manifest snapshot):\\n</system-reminder>"}}]}},
    {{"role": "assistant", "token_usage": {{"input_tokens": 500, "output_tokens": 40, "cache_read_input_tokens": 0}}, "content": [{{"type": "tool_use", "id": "e1", "name": "edit", "input": {{"file_path": "src/net.rs"}}}}]}},
    {{"role": "user", "content": [{{"type": "tool_result", "tool_use_id": "e1", "is_error": False, "content": "Updated src/net.rs"}}]}},
]
(rayu_home / "sessions" / f"{{sid}}.json").write_text(
    json.dumps({{"id": sid, "working_dir": str(cwd), "model": "deepseek-v4.1-flash-1017-cloud", "messages": messages}}),
    encoding="utf-8",
)
print(json.dumps({{"type": "done", "session_id": sid, "model": "deepseek-v4.1-flash-1017-cloud", "text": "Fixed."}}))
sys.exit(0)
""",
        )

    def test_ask_mode_e2e_rejects_unsupported_flag_and_missing_denial_and_accepts_positive_denial(self) -> None:
        with tempfile.TemporaryDirectory(prefix="rayu-ask-e2e-") as tmp:
            tmp_path = Path(tmp)

            # A) Unsupported --permission-mode flag (exit 2) -> FAILS
            bin_a = self._make_ask_mock_binary(tmp_path, "unsupported_flag")
            out_a = tmp_path / "out_a.json"
            rc_a = bench.main(
                [
                    "--binary", str(bin_a), "--label", "ask-unsupported",
                    "--models", "deepseek-v4.1-flash-1017-cloud",
                    "--scenarios", "auto_rayu_init_blocked_headless_and_ask",
                    "--out", str(out_a),
                ]
            )
            self.assertNotEqual(rc_a, 0)
            res_a = json.loads(out_a.read_text(encoding="utf-8"))["results"][0]
            self.assertFalse(res_a["infrastructure_passed"])
            self.assertFalse(res_a["feature_passed"])
            self.assertFalse(res_a["overall_passed"])

            # B) Ask run exits 0 but emits NO permission denial -> FAILS feature_passed
            bin_b = self._make_ask_mock_binary(tmp_path, "no_denial")
            out_b = tmp_path / "out_b.json"
            rc_b = bench.main(
                [
                    "--binary", str(bin_b), "--label", "ask-nodenial",
                    "--models", "deepseek-v4.1-flash-1017-cloud",
                    "--scenarios", "auto_rayu_init_blocked_headless_and_ask",
                    "--out", str(out_b),
                ]
            )
            self.assertNotEqual(rc_b, 0)
            res_b = json.loads(out_b.read_text(encoding="utf-8"))["results"][0]
            self.assertTrue(res_b["infrastructure_passed"])
            self.assertTrue(res_b["code_passed"])
            self.assertFalse(res_b["feature_passed"])
            self.assertFalse(res_b["overall_passed"])

            # C) Genuine positive Ask-mode denial -> PASSES all 4 booleans and exits 0
            bin_c = self._make_ask_mock_binary(tmp_path, "positive_denial")
            out_c = tmp_path / "out_c.json"
            rc_c = bench.main(
                [
                    "--binary", str(bin_c), "--label", "ask-ok",
                    "--models", "deepseek-v4.1-flash-1017-cloud",
                    "--scenarios", "auto_rayu_init_blocked_headless_and_ask",
                    "--out", str(out_c),
                ]
            )
            self.assertEqual(rc_c, 0)
            res_c = json.loads(out_c.read_text(encoding="utf-8"))["results"][0]
            self.assertTrue(res_c["infrastructure_passed"])
            self.assertTrue(res_c["code_passed"])
            self.assertTrue(res_c["feature_passed"])
            self.assertTrue(res_c["overall_passed"])
            self.assertGreaterEqual(res_c["ask_mode_permission_denied_count"], 1)

    def test_summarize_p95_and_phase5_baseline_comparison(self) -> None:
        base_summary = {
            "runs": 4,
            "code_passed": 4,
            "median_first_successful_edit_ms": 10000,
            "total_uncached_input_tokens": 50000,
            "total_discovery_calls_before_first_successful_edit": 10,
            "total_overlapping_delivered_lines": 100,
        }
        cand_results = [
            {
                "scenario": "known_line_bug",
                "infrastructure_passed": True,
                "code_passed": True,
                "feature_passed": True,
                "overall_passed": True,
                "wall_ms": 6000,
                "time_to_first_successful_edit_ms": 4000,
                "rounds_to_first_successful_edit": 1,
                "api_rounds": 2,
                "memory_recall_latency_ms": 3.2,
                "memory_recall_cache_state": "cold",
                "memory_injected_tokens": 80,
                "discovery_calls_before_first_successful_edit": 1,
                "discovery_calls_total": 2,
                "unique_files_read": 1,
                "delivered_read_lines": 50,
                "delivered_read_bytes": 2000,
                "file_result_bytes": 2000,
                "overlapping_delivered_ranges": 0,
                "overlapping_delivered_lines": 0,
                "successful_edits": 1,
                "failed_edits": 0,
                "uncached_input_tokens": 8000,
                "cached_input_tokens": 4000,
                "output_tokens": 200,
                "total_tokens": 12200,
                "skill_catalog_chars": 2400,
                "context_overhead": {
                    "system_base_tokens": 2000,
                    "instructions_total_tokens": 300,
                    "memory_tokens": 80,
                    "skills_total_tokens": 600,
                    "tools_schema_tokens": 2100,
                    "tool_results_tokens": 500,
                },
            },
            {
                "scenario": "memory_turn1_miss",
                "infrastructure_passed": True,
                "code_passed": True,
                "feature_passed": True,
                "overall_passed": True,
                "wall_ms": 8000,
                "time_to_first_successful_edit_ms": 6000,
                "rounds_to_first_successful_edit": 2,
                "api_rounds": 3,
                "memory_recall_latency_ms": 1.1,
                "memory_recall_cache_state": "warm",
                "memory_injected_tokens": 0,
                "discovery_calls_before_first_successful_edit": 2,
                "discovery_calls_total": 3,
                "unique_files_read": 1,
                "delivered_read_lines": 40,
                "delivered_read_bytes": 1600,
                "file_result_bytes": 1600,
                "overlapping_delivered_ranges": 0,
                "overlapping_delivered_lines": 10,
                "successful_edits": 1,
                "failed_edits": 0,
                "uncached_input_tokens": 9000,
                "cached_input_tokens": 5000,
                "output_tokens": 300,
                "total_tokens": 14300,
                "skill_catalog_chars": 2400,
                "context_overhead": {
                    "system_base_tokens": 2000,
                    "instructions_total_tokens": 300,
                    "memory_tokens": 0,
                    "skills_total_tokens": 600,
                    "tools_schema_tokens": 2100,
                    "tool_results_tokens": 400,
                },
            },
        ]
        cand_summary = bench.summarize(cand_results, replicates=1)
        self.assertEqual(cand_summary["statistical_status"], "preliminary")
        self.assertIsNotNone(cand_summary["p95_wall_ms"])
        self.assertEqual(cand_summary["median_first_successful_edit_ms"], 5000)
        self.assertEqual(cand_summary["memory_miss_injected_tokens_max"], 0)
        self.assertEqual(cand_summary["known_line_bug_investigation_calls_median"], 1.0)

        comp = bench.evaluate_against_baseline(cand_summary, base_summary)
        self.assertTrue(comp["coding_correctness_no_regression"])
        self.assertTrue(comp["first_successful_edit_target_met"])
        self.assertTrue(comp["uncached_input_tokens_target_met"])
        self.assertTrue(comp["discovery_calls_target_met"])
        self.assertTrue(comp["redundant_delivered_lines_target_met"])
        self.assertTrue(comp["cold_memory_recall_within_20ms"])
        self.assertTrue(comp["warm_memory_recall_within_10ms"])
        self.assertTrue(comp["memory_miss_zero_tokens"])
        self.assertTrue(comp["known_line_bug_within_2_calls"])


class EngineBatchTimingAndFidelityTests(unittest.TestCase):
    def test_real_engine_batch_timing_prefix_parses_reads_overlaps_edits_and_footer(self) -> None:
        """Regression test using exact `BatchSubcallMetrics::section_prefix()` + `batch.rs` output."""
        batch_output = (
            "[batch timing: duration_ms=14 output_bytes=84] --- [1] read ---\n"
            "     1\tpub fn alpha() -> u32 {\n"
            "     2\t    1\n"
            "     3\t}\n"
            "<nested-instructions path=\"src/AGENTS.md\">\nBe careful\n</nested-instructions>\n\n"
            "[batch timing: duration_ms=9] --- [2] read ---\n"
            "     2\t    1\n"
            "     3\t}\n"
            "     4\t// end\n\n"
            "[batch timing: duration_ms=42 output_bytes=200] --- [3] bash ---\n"
            "running 1 test\ntest ok\n\n"
            "[batch timing: duration_ms=11 output_bytes=32] --- [4] edit ---\n"
            "Updated src/a.rs\n\n"
            "[batch timing: duration_ms=5 output_bytes=40] --- [5] edit ---\n"
            "Error: target snippet not found in src/b.rs\n\n"
            "Completed: 4 succeeded, 1 failed"
        )
        detailed = bench.split_batch_sections_detailed(batch_output)
        self.assertEqual(len(detailed), 5)
        self.assertEqual(detailed[0]["index"], 0)
        self.assertEqual(detailed[0]["tool"], "read")
        self.assertEqual(detailed[0]["duration_ms"], 14)
        self.assertEqual(detailed[0]["output_bytes"], 84)
        self.assertEqual(detailed[1]["duration_ms"], 9)
        self.assertIsNone(detailed[1]["output_bytes"])
        self.assertNotIn("Completed:", detailed[4]["body"])
        self.assertTrue(detailed[4]["body"].startswith("Error:"))

        # Verify NDJSON accounting: bash/edit output inside batch must NOT inflate file_result_bytes.
        nd = bench.parse_ndjson_events(
            [
                json.dumps(
                    {
                        "type": "tool_done",
                        "name": "batch",
                        "output": batch_output,
                    }
                ),
                json.dumps({"type": "done", "model": "minimax-m4", "text": "done"}),
            ],
            timestamps_ms=[320, 400],
        )
        self.assertEqual(nd["batched_read_subcalls"], 2)
        self.assertEqual(nd["batched_edits_succeeded"], 1)
        self.assertEqual(nd["batched_edits_failed"], 1)
        self.assertEqual(nd["successful_edits_ndjson"], 1)
        self.assertEqual(nd["failed_edits_ndjson"], 1)
        self.assertEqual(nd["time_to_first_successful_edit_ms"], 320)
        self.assertEqual(nd["batch_subcall_duration_ms"], 14 + 9 + 42 + 11 + 5)
        self.assertEqual(nd["batch_reported_output_bytes"], 84 + 200 + 32 + 40)
        expected_file_bytes = len(detailed[0]["body"].encode("utf-8")) + len(
            detailed[1]["body"].encode("utf-8")
        )
        self.assertEqual(nd["file_result_bytes"], expected_file_bytes)

        # Verify transcript accounting extracts unique files, lines, overlaps, and strips nested footer.
        sandbox = Path("/tmp/engine_batch_sb")
        transcript = {
            "model": "minimax-m4",
            "messages": [
                {
                    "role": "assistant",
                    "token_usage": {
                        "input_tokens": 2000,
                        "cache_read_input_tokens": 500,
                        "cache_creation_input_tokens": 1000,
                        "output_tokens": 100,
                    },
                    "content": [
                        {
                            "type": "tool_use",
                            "id": "b1",
                            "name": "batch",
                            "input": {
                                "tool_calls": [
                                    {"tool": "read", "parameters": {"file_path": "src/a.rs"}},
                                    {"tool": "read", "parameters": {"file_path": "src/a.rs"}},
                                    {"tool": "bash", "parameters": {"command": "cargo test"}},
                                    {"tool": "edit", "parameters": {"file_path": "src/a.rs"}},
                                    {"tool": "edit", "parameters": {"file_path": "src/b.rs"}},
                                ]
                            },
                        }
                    ],
                },
                {
                    "role": "user",
                    "content": [
                        {
                            "type": "tool_result",
                            "tool_use_id": "b1",
                            "content": batch_output,
                            "is_error": False,
                        }
                    ],
                },
            ],
        }
        tm = bench.analyze_session_transcript(transcript, sandbox)
        self.assertEqual(tm["unique_files_read"], 1)
        self.assertEqual(tm["unique_files_read_paths"], ["src/a.rs"])
        self.assertEqual(tm["delivered_read_intervals"], 2)
        self.assertEqual(tm["delivered_read_lines"], 6)
        self.assertEqual(tm["overlapping_delivered_ranges"], 1)
        self.assertEqual(tm["overlapping_delivered_lines"], 2)  # lines 2 & 3 overlapped
        self.assertEqual(tm["successful_edits_transcript"], 1)
        self.assertEqual(tm["failed_edits_transcript"], 1)
        self.assertEqual(tm["batched_read_subcalls"], 2)
        self.assertEqual(tm["batched_edits_succeeded"], 1)
        self.assertEqual(tm["batched_edits_failed"], 1)
        self.assertEqual(tm["nested_attachments"], 1)
        self.assertTrue(tm["provider_prefix_cache_warm_on_turn1"])
        self.assertAlmostEqual(tm["turn1_cache_hit_ratio"], 500 / 3500, places=4)

    def test_tokens_per_successful_task_includes_failed_attempts_and_subagents(self) -> None:
        results = [
            {
                "scenario": "nl_pagination_off_by_one",
                "model": "deepseek-v4.1-flash-1214",
                "infrastructure_passed": True,
                "code_passed": True,
                "feature_passed": True,
                "overall_passed": True,
                "wall_ms": 4000,
                "total_tokens": 10000,
                "all_attempts_total_tokens": 12000,  # includes 2000 subagent tokens
                "uncached_input_tokens": 3000,
                "all_attempts_uncached_tokens": 3500,
                "cached_input_tokens": 6500,
                "output_tokens": 500,
                "estimated_cost_usd": 0.0014,
                "file_result_bytes": 1500,
                "discovery_calls_before_first_successful_edit": 1,
                "discovery_calls_total": 2,
                "unique_files_read": 1,
                "delivered_read_lines": 50,
                "delivered_read_bytes": 1500,
                "overlapping_delivered_ranges": 0,
                "overlapping_delivered_lines": 0,
                "successful_edits": 1,
                "failed_edits": 0,
                "api_rounds": 2,
            },
            {
                "scenario": "nl_pagination_off_by_one",
                "model": "deepseek-v4.1-flash-1214",
                "infrastructure_passed": False,
                "code_passed": False,
                "feature_passed": False,
                "overall_passed": False,
                "wall_ms": 9000,
                "total_tokens": 8000,
                "all_attempts_total_tokens": 8000,
                "uncached_input_tokens": 4000,
                "all_attempts_uncached_tokens": 4000,
                "cached_input_tokens": 3500,
                "output_tokens": 500,
                "estimated_cost_usd": 0.0016,
                "file_result_bytes": 4000,
                "discovery_calls_before_first_successful_edit": 3,
                "discovery_calls_total": 3,
                "unique_files_read": 2,
                "delivered_read_lines": 100,
                "delivered_read_bytes": 4000,
                "overlapping_delivered_ranges": 0,
                "overlapping_delivered_lines": 0,
                "successful_edits": 0,
                "failed_edits": 1,
                "api_rounds": 2,
            },
        ]
        summary = bench.summarize(results, replicates=2)
        self.assertEqual(summary["verified_successful_tasks"], 1)
        self.assertEqual(summary["all_attempts_total_tokens"], 20000)
        self.assertEqual(summary["tokens_per_successful_task"], 20000.0)
        self.assertAlmostEqual(summary["estimated_cost_usd_total"], 0.003, places=6)
        self.assertIn("deepseek-v4.1-flash-1214", summary["by_model"])
        ci = bench.mean_ci95([100.0, 110.0, 120.0, 130.0, 140.0])
        self.assertIsNotNone(ci)
        self.assertAlmostEqual(ci["mean"], 120.0)
        self.assertLess(ci["ci95_low"], 120.0)
        self.assertGreater(ci["ci95_high"], 120.0)


if __name__ == "__main__":
    unittest.main()
