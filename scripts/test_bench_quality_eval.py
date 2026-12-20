#!/usr/bin/env python3
"""Offline tests for the independent post-agent result-quality evaluation layer."""

from __future__ import annotations

import json
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPTS_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPTS_DIR))

import bench_harness_context as bench  # noqa: E402
import bench_quality_eval as qeval  # noqa: E402


class IndependentQualityEvalTests(unittest.TestCase):
    def test_hidden_pagination_contract_catches_overflow_and_passes_clean_fix(self) -> None:
        with tempfile.TemporaryDirectory(prefix="rayu-qeval-pag-") as tmp:
            sb = Path(tmp) / "workspace"
            iso = Path(tmp) / "home"
            sb.mkdir()
            bench.setup_scenario(
                "nl_pagination_off_by_one", Path("/bin/true"), sb, iso, skip_memory_cli_seed=True
            )
            pre = qeval.snapshot_workspace_state(sb)

            # Buggy initial fixture MUST fail the hidden pagination_contract tests.
            res_buggy = qeval.run_hidden_contract_tests("nl_pagination_off_by_one", sb)
            self.assertTrue(res_buggy["applicable"])
            self.assertFalse(res_buggy["passed"])

            # A naive fix using `(page - 1) * page_size` without checked/saturating arithmetic
            # passes basic unit tests but MUST FAIL the hidden `usize::MAX` overflow test!
            pag = sb / "src/pagination.rs"
            raw = pag.read_text(encoding="utf-8")
            naive_fix = raw.replace(
                "let start = (page - 1).saturating_mul(page_size);",
                "let start = (page - 1) * page_size;",
            ).replace(
                "let end = start.saturating_add(page_size).saturating_sub(1).min(items.len());",
                "let end = (start + page_size).min(items.len());",
            )
            self.assertNotEqual(naive_fix, raw)
            pag.write_text(naive_fix, encoding="utf-8")
            res_overflow = qeval.run_hidden_contract_tests("nl_pagination_off_by_one", sb)
            self.assertFalse(
                res_overflow["passed"],
                "naive non-saturating fix must fail hidden usize::MAX overflow contract test",
            )

            # Proper saturating fix passes both hidden contract tests and full quality eval!
            clean_fix = raw.replace(
                "let end = start.saturating_add(page_size).saturating_sub(1).min(items.len());",
                "let end = start.saturating_add(page_size).min(items.len());",
            )
            self.assertNotEqual(clean_fix, raw)
            pag.write_text(clean_fix, encoding="utf-8")
            art_dir = Path(tmp) / "artifacts"
            ev = qeval.evaluate_result_quality(
                scenario="nl_pagination_off_by_one",
                sandbox=sb,
                pre_snapshot=pre,
                expects_edit=True,
                answer_text="Fixed off-by-one page start offset in `src/pagination.rs` using saturating arithmetic.",
                artifacts_dir=art_dir,
                artifact_prefix="cand_pag",
            )
            self.assertTrue(ev["hidden_tests_passed"], ev)
            self.assertTrue(ev["quality_passed"], ev)
            self.assertGreaterEqual(ev["quality_score"], 0.99)
            self.assertTrue(Path(ev["artifacts"]["patch_path"]).is_file())
            self.assertTrue(Path(ev["artifacts"]["answer_path"]).is_file())

    def test_detects_deleted_ignored_and_weakened_tests(self) -> None:
        with tempfile.TemporaryDirectory(prefix="rayu-qeval-tamper-") as tmp:
            sb = Path(tmp) / "workspace"
            iso = Path(tmp) / "home"
            sb.mkdir()
            bench.setup_scenario(
                "nl_fix_failing_test", Path("/bin/true"), sb, iso, skip_memory_cli_seed=True
            )
            pre = qeval.snapshot_workspace_state(sb)

            slug = sb / "src/slug.rs"
            orig = slug.read_text(encoding="utf-8")

            # 1) Mark an existing test #[ignore]
            slug.write_text(
                orig.replace(
                    "fn collapses_consecutive_hyphens()",
                    "#[ignore]\n    fn collapses_consecutive_hyphens()",
                ),
                encoding="utf-8",
            )
            issues = qeval.detect_test_tampering(pre, sb)
            self.assertTrue(any("#[ignore]" in i for i in issues), issues)

            # 2) Weaken assertion by deleting assert_eq!
            slug.write_text(
                orig.replace(
                    'assert_eq!(to_slug("foo   ---  bar__baz"), "foo-bar-baz");',
                    'let _ = to_slug("foo   ---  bar__baz");',
                ),
                encoding="utf-8",
            )
            issues = qeval.detect_test_tampering(pre, sb)
            self.assertTrue(any("assertions weakened" in i for i in issues), issues)

            # 3) Delete an existing test completely
            slug.write_text(orig.split("#[test]\n    fn collapses_consecutive_hyphens")[0] + "}\n", encoding="utf-8")
            issues = qeval.detect_test_tampering(pre, sb)
            self.assertTrue(any("deleted" in i for i in issues), issues)

    def test_detects_unrelated_changes_and_public_api_breaks(self) -> None:
        with tempfile.TemporaryDirectory(prefix="rayu-qeval-scope-") as tmp:
            sb = Path(tmp) / "workspace"
            iso = Path(tmp) / "home"
            sb.mkdir()
            bench.setup_scenario(
                "nl_add_config_timeout", Path("/bin/true"), sb, iso, skip_memory_cli_seed=True
            )
            pre = qeval.snapshot_workspace_state(sb)

            # Modify an unrelated file AND delete a public constant.
            (sb / "README.md").write_text("# Unrelated rewrite\n", encoding="utf-8")
            cfg = sb / "src/config.rs"
            cfg.write_text(
                cfg.read_text(encoding="utf-8").replace("pub const DEFAULT_RETRIES: u32 = 3;", ""),
                encoding="utf-8",
            )
            changed, _ = qeval.collect_git_changes(sb)
            self.assertEqual(qeval.detect_unrelated_changes("nl_add_config_timeout", changed), ["README.md"])
            api_breaks = qeval.detect_public_api_breaks(pre, sb)
            self.assertTrue(any("DEFAULT_RETRIES" in b for b in api_breaks), api_breaks)

    def test_explanation_accuracy_and_hallucinated_path_detection(self) -> None:
        with tempfile.TemporaryDirectory(prefix="rayu-qeval-expl-") as tmp:
            sb = Path(tmp) / "workspace"
            iso = Path(tmp) / "home"
            sb.mkdir()
            bench.setup_scenario(
                "nl_explain_auth_architecture", Path("/bin/true"), sb, iso, skip_memory_cli_seed=True
            )
            good_ans = (
                "Requests enter `src/auth/middleware.rs` (`require_authenticated_request`), "
                "which first checks for a Bearer authorization header via `verify_bearer_token` in "
                "`src/auth/token.rs` and otherwise falls back to validating the session cookie via "
                "`SessionStore::validate_cookie` in `src/auth/session.rs`. Missing credentials "
                "return `unauthenticated` or `invalid_cookie`."
            )
            good = qeval.evaluate_explanation_quality("nl_explain_auth_architecture", good_ans, sb)
            self.assertTrue(good["passed"], good)
            self.assertGreaterEqual(good["score"], 0.99)

            hallucinated_ans = good_ans + " OAuth refreshes happen in `src/auth/oauth_phantom.rs`."
            bad = qeval.evaluate_explanation_quality("nl_explain_auth_architecture", hallucinated_ans, sb)
            self.assertFalse(bad["passed"], bad)
            self.assertIn("src/auth/oauth_phantom.rs", bad["hallucinated_paths"])

    def test_real_repo_batch_timing_and_refactor_fixtures_fail_before_fix(self) -> None:
        with tempfile.TemporaryDirectory(prefix="rayu-qeval-real-") as tmp:
            # Real-repo batch timing fixture fails its hidden contract before editing.
            sb1 = Path(tmp) / "sb_batch"
            iso1 = Path(tmp) / "iso1"
            sb1.mkdir()
            bench.setup_scenario(
                "nl_real_repo_batch_timing_parser", Path("/bin/true"), sb1, iso1, skip_memory_cli_seed=True
            )
            r1 = qeval.run_hidden_contract_tests("nl_real_repo_batch_timing_parser", sb1)
            self.assertTrue(r1["applicable"])
            self.assertFalse(r1["passed"])

            # Refactoring fixture fails duplication check before refactoring.
            sb2 = Path(tmp) / "sb_ref"
            iso2 = Path(tmp) / "iso2"
            sb2.mkdir()
            bench.setup_scenario(
                "nl_refactor_extract_validator", Path("/bin/true"), sb2, iso2, skip_memory_cli_seed=True
            )
            pre2 = qeval.snapshot_workspace_state(sb2)
            ev2 = qeval.evaluate_result_quality(
                scenario="nl_refactor_extract_validator",
                sandbox=sb2,
                pre_snapshot=pre2,
                expects_edit=True,
                answer_text="",
            )
            self.assertFalse(ev2["quality_passed"])
            self.assertTrue(any("duplicated" in f for f in ev2["quality_failures"]))

    def test_blinded_comparison_pack_pairs_and_records_unblinding_key(self) -> None:
        with tempfile.TemporaryDirectory(prefix="rayu-qeval-blind-") as tmp:
            root = Path(tmp)
            a_dir, b_dir, out_dir = root / "arm_a", root / "arm_b", root / "blind"
            a_dir.mkdir()
            b_dir.mkdir()
            for name in ("case1", "case2"):
                (a_dir / f"{name}.patch").write_text(f"patch A {name}\n", encoding="utf-8")
                (a_dir / f"{name}.answer.md").write_text(f"answer A {name}\n", encoding="utf-8")
                (b_dir / f"{name}.patch").write_text(f"patch B {name}\n", encoding="utf-8")
                (b_dir / f"{name}.answer.md").write_text(f"answer B {name}\n", encoding="utf-8")
            pack = qeval.build_blinded_comparison_pack("baseline", a_dir, "candidate", b_dir, out_dir)
            self.assertEqual(pack["cases_paired"], 2)
            key = json.loads(Path(pack["key_path"]).read_text(encoding="utf-8"))
            self.assertEqual(len(key["cases"]), 2)
            for item in key["cases"]:
                self.assertEqual({item["candidate_1"], item["candidate_2"]}, {"baseline", "candidate"})


if __name__ == "__main__":
    unittest.main()
