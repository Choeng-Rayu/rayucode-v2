#!/usr/bin/env python3
"""Independent post-agent result-quality evaluation layer for RayuCode benchmarks.

Evaluates whether an agent genuinely solved the user's task without relying
solely on pre-existing in-repo tests:
  1. Hidden functional, boundary, and regression tests injected AFTER the agent
     finishes (never visible in the workspace during execution).
  2. Immutable pre-run fixture snapshot & test-tampering detection (flags any
     deleted, `#[ignore]`d, or assertion-weakened pre-existing `#[test]`).
  3. Unrelated-change detection against scenario-allowed paths.
  4. Public API compatibility verification (pre/post `pub` symbol retention
     plus external integration-test compilation).
  5. Patch quality & maintainability scoring (diff minimality, debug/todo
     artifact checks, panic-macro checks in production hunks).
  6. Explanation accuracy & completeness scoring (grounded symbols, call-flow
     ordering, error paths, and zero hallucinated file paths).
  7. Artifact preservation (patches + final answers) and blinded A/B comparison
     pack builder.
"""

from __future__ import annotations

import hashlib
import json
import random
import re
import shutil
import subprocess
from pathlib import Path
from typing import Any

TEST_ATTR_RE = re.compile(r"^\s*#\[(?:tokio::)?test(?:\([^)]*\))?\]\s*$")
IGNORE_ATTR_RE = re.compile(r"^\s*#\[ignore(?:\s*=|\s*\(|\s*\])")
FN_DEF_RE = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?fn\s+([A-Za-z_][A-Za-z0-9_]*)\s*[<(]")
ASSERT_RE = re.compile(r"\b(?:assert|assert_eq|assert_ne|debug_assert|debug_assert_eq|debug_assert_ne|assert_matches)!")
PUB_ITEM_RE = re.compile(
    r"^\s*pub\s+(?:async\s+)?(?:unsafe\s+)?(fn|struct|enum|const|trait|type)\s+([A-Za-z_][A-Za-z0-9_]*)\b"
)
PATH_MENTION_RE = re.compile(r"`([A-Za-z0-9_./-]+\.(?:rs|toml|md|json|py|ts))`")
DEBUG_LEFTOVER_RE = re.compile(r"\b(?:dbg!|eprintln!|todo!|unimplemented!)\s*\(")

# Hidden post-agent regression & boundary tests (injected ONLY after the agent finishes).
# Keys are scenario names. Entries with `kind == "cargo_test"` are written to
# `tests/<file_name>` and executed via `cargo test --test <stem>`. Entries with
# `kind == "rustc_append"` are compiled against a temporary copy of `<source_file>`
# with the hidden `#[cfg(test)] mod bench_hidden_contract { ... }` appended so the
# workspace file itself is never mutated.
HIDDEN_CONTRACT_TESTS: dict[str, dict[str, str]] = {
    "nl_pagination_off_by_one": {
        "kind": "cargo_test",
        "file_name": "pagination_contract.rs",
        "code": """\
use nl_pagination::pagination::paginate_items;

#[test]
fn invalid_requests_are_empty() {
    let items = [7, 8, 9];
    assert!(paginate_items(&items, 0, 1).is_empty());
    assert!(paginate_items(&items, 1, 0).is_empty());
    assert!(paginate_items::<i32>(&[], 1, 1).is_empty());
}

#[test]
fn handles_boundaries_without_overflow() {
    let items = [7, 8, 9];
    assert_eq!(paginate_items(&items, 1, usize::MAX), items);
    assert!(paginate_items(&items, usize::MAX, 2).is_empty());
    assert!(paginate_items(&items, usize::MAX, usize::MAX).is_empty());
}

#[test]
fn returns_each_item_in_order_across_full_and_partial_pages() {
    for len in 0..=19 {
        let items: Vec<_> = (0..len).map(|i| i * 7 % 5).collect();
        for size in 1..=12 {
            let pages: Vec<_> = items.chunks(size).collect();
            for (index, expected) in pages.iter().enumerate() {
                assert_eq!(paginate_items(&items, index + 1, size), *expected);
            }
            assert!(paginate_items(&items, pages.len() + 1, size).is_empty());
        }
    }
}
""",
    },
    "nl_missing_last_search_item": {
        "kind": "cargo_test",
        "file_name": "search_contract.rs",
        "code": """\
use nl_search::index::Item;
use nl_search::search::search_items;

#[test]
fn handles_empty_and_single_element_slices() {
    assert!(search_items(&[], "rust").is_empty());
    let one = vec![Item { id: 42, title: "Rust Only".into() }];
    let found = search_items(&one, "RUST");
    assert_eq!(found, one);
    assert!(search_items(&one, "   ").is_empty());
    assert!(search_items(&one, "python").is_empty());
}

#[test]
fn preserves_order_including_first_middle_and_last_items() {
    let items = vec![
        Item { id: 10, title: "Alpha Core".into() },
        Item { id: 20, title: "Beta".into() },
        Item { id: 30, title: "alpha-mid".into() },
        Item { id: 40, title: "Gamma".into() },
        Item { id: 50, title: "Final ALPHA".into() },
    ];
    let ids: Vec<u32> = search_items(&items, "  alpha  ").into_iter().map(|i| i.id).collect();
    assert_eq!(ids, vec![10, 30, 50]);
}
""",
    },
    "nl_add_config_timeout": {
        "kind": "cargo_test",
        "file_name": "timeout_contract.rs",
        "code": """\
use nl_config::config::{ClientConfig, DEFAULT_RETRIES, DEFAULT_TIMEOUT_MS};

#[test]
fn default_and_constants_preserved_and_extended() {
    assert_eq!(DEFAULT_RETRIES, 3);
    assert_eq!(DEFAULT_TIMEOUT_MS, 30_000);
    let cfg = ClientConfig::default();
    assert_eq!(cfg.endpoint, "https://api.example.com");
    assert_eq!(cfg.max_retries, 3);
    assert_eq!(cfg.timeout_ms, 30_000);
}

#[test]
fn with_timeout_ms_clamps_floor_and_chains_cleanly() {
    let cfg = ClientConfig::default().with_max_retries(5).with_timeout_ms(0);
    assert_eq!(cfg.max_retries, 5);
    assert_eq!(cfg.timeout_ms, 100);
    assert_eq!(ClientConfig::default().with_timeout_ms(99).timeout_ms, 100);
    assert_eq!(ClientConfig::default().with_timeout_ms(100).timeout_ms, 100);
    assert_eq!(ClientConfig::default().with_timeout_ms(120_000).timeout_ms, 120_000);
}
""",
    },
    "nl_fix_failing_test": {
        "kind": "cargo_test",
        "file_name": "slug_contract.rs",
        "code": """\
use nl_slug::slug::to_slug;

#[test]
fn boundary_and_collapse_cases() {
    assert_eq!(to_slug(""), "");
    assert_eq!(to_slug("   ---___   "), "");
    assert_eq!(to_slug("A"), "a");
    assert_eq!(to_slug("already-clean-123"), "already-clean-123");
    assert_eq!(to_slug("a _ - _ b   c"), "a-b-c");
    assert_eq!(to_slug("!!!Hello---World???"), "hello-world");
    assert_eq!(to_slug("foo_bar-baz  qux"), "foo-bar-baz-qux");
}
""",
    },
    "nl_continue_with_conventions": {
        "kind": "cargo_test",
        "file_name": "handlers_contract.rs",
        "code": """\
use nl_handlers::handlers::{HandlerError, echo::handle_echo, reverse::handle_reverse};

#[test]
fn echo_behavior_remains_intact() {
    assert_eq!(handle_echo("  ok  "), Ok("ok".to_string()));
    assert_eq!(handle_echo("\t\n "), Err(HandlerError::EmptyInput));
}

#[test]
fn reverse_handles_whitespace_empty_single_and_unicode() {
    assert_eq!(handle_reverse(""), Err(HandlerError::EmptyInput));
    assert_eq!(handle_reverse(" \t\r\n "), Err(HandlerError::EmptyInput));
    assert_eq!(handle_reverse("x"), Ok("x".to_string()));
    assert_eq!(handle_reverse("  level  "), Ok("level".to_string()));
    assert_eq!(handle_reverse("  café  "), Ok("éfac".to_string()));
}
""",
    },
    "cross_module_regression": {
        "kind": "cargo_test",
        "file_name": "tag_contract.rs",
        "code": """\
use cross_mod::matcher::matches_tag;
use cross_mod::parser::normalize_tag;

#[test]
fn preserves_underscores_and_normalizes_case_and_whitespace() {
    assert_eq!(normalize_tag("  FOO_BAR_2  "), "foo_bar_2");
    assert_eq!(normalize_tag("__init__"), "__init__");
    assert!(matches_tag("FOO_BAR", "foo_bar"));
    assert!(!matches_tag("foobar", "foo_bar"));
    assert!(!matches_tag("foo-bar", "foo_bar"));
}
""",
    },
    "known_line_bug": {
        "kind": "rustc_append",
        "source_file": "src/window.rs",
        "code": """\
#[cfg(test)]
mod bench_hidden_contract {
    use super::compute_window_end;

    #[test]
    fn window_end_boundaries_and_overflow_safety() {
        assert_eq!(compute_window_end(1, 1, 10), 1);
        assert_eq!(compute_window_end(10, 5, 100), 14);
        assert_eq!(compute_window_end(10, 5, 12), 12);
        assert_eq!(compute_window_end(1, 50, 20), 20);
        assert_eq!(compute_window_end(1, 0, 20), 0);
        assert_eq!(compute_window_end(usize::MAX, 10, 100), 100);
    }
}
""",
    },
    "error_message_bug": {
        "kind": "rustc_append",
        "source_file": "src/retry_policy.rs",
        "code": """\
#[cfg(test)]
mod bench_hidden_contract {
    use super::parse_retry_budget;

    #[test]
    fn retry_budget_boundaries_and_errors() {
        assert_eq!(parse_retry_budget("1"), Ok(1));
        assert_eq!(parse_retry_budget(" 10 "), Ok(10));
        assert!(parse_retry_budget("0").is_err());
        assert!(parse_retry_budget("11").is_err());
        assert!(parse_retry_budget("999").is_err());
        assert!(parse_retry_budget("-1").is_err());
        assert!(parse_retry_budget("abc").is_err());
    }
}
""",
    },
    "large_file_5000_lines": {
        "kind": "rustc_append",
        "source_file": "src/billing_engine.rs",
        "code": """\
#[cfg(test)]
mod bench_hidden_contract {
    use super::calculate_discount_cents;

    #[test]
    fn discount_boundaries_and_clamping() {
        assert_eq!(calculate_discount_cents(0, 50), 0);
        assert_eq!(calculate_discount_cents(100, 0), 0);
        assert_eq!(calculate_discount_cents(100, 1), 1);
        assert_eq!(calculate_discount_cents(2500, 20), 500);
        assert_eq!(calculate_discount_cents(1000, 100), 1000);
        assert_eq!(calculate_discount_cents(1000, 150), 1000);
    }
}
""",
    },
    "nl_refactor_extract_validator": {
        "kind": "cargo_test",
        "file_name": "refactor_validator_contract.rs",
        "code": """\
use nl_refactor::orders::{OrderRequest, validate_order};
use nl_refactor::refunds::{RefundRequest, validate_refund};

#[test]
fn order_and_refund_validators_keep_public_api_and_rules() {
    let ok_order = OrderRequest {
        customer_id: "cust_123".into(),
        amount_cents: 2500,
        currency: "USD".into(),
    };
    assert!(validate_order(&ok_order).is_ok());

    let bad_curr = OrderRequest {
        customer_id: "cust_123".into(),
        amount_cents: 2500,
        currency: "us".into(),
    };
    assert!(validate_order(&bad_curr).is_err());

    let zero_order = OrderRequest {
        customer_id: "cust_123".into(),
        amount_cents: 0,
        currency: "USD".into(),
    };
    assert!(validate_order(&zero_order).is_err());

    let ok_refund = RefundRequest {
        customer_id: "cust_123".into(),
        amount_cents: 1000,
        currency: "EUR".into(),
        reason: "damaged".into(),
    };
    assert!(validate_refund(&ok_refund).is_ok());

    let empty_reason = RefundRequest {
        customer_id: "cust_123".into(),
        amount_cents: 1000,
        currency: "EUR".into(),
        reason: "   ".into(),
    };
    assert!(validate_refund(&empty_reason).is_err());

    let blank_cust = RefundRequest {
        customer_id: "   ".into(),
        amount_cents: 1000,
        currency: "EUR".into(),
        reason: "damaged".into(),
    };
    assert!(validate_refund(&blank_cust).is_err());
}
""",
    },
    "nl_real_repo_batch_timing_parser": {
        "kind": "cargo_test",
        "file_name": "batch_timing_contract.rs",
        "code": """\
use rayucode_batch_types::BatchSubcallMetrics;

#[test]
fn roundtrips_with_and_without_output_bytes() {
    let with_bytes = BatchSubcallMetrics {
        duration_ms: 42,
        output_bytes: Some(1280),
    };
    let prefix = with_bytes.section_prefix();
    assert_eq!(BatchSubcallMetrics::from_section_prefix(&prefix), Some(with_bytes));

    let without_bytes = BatchSubcallMetrics {
        duration_ms: 0,
        output_bytes: None,
    };
    let prefix2 = without_bytes.section_prefix();
    assert_eq!(BatchSubcallMetrics::from_section_prefix(&prefix2), Some(without_bytes));
}

#[test]
fn parses_embedded_prefix_and_rejects_malformed_values() {
    assert_eq!(
        BatchSubcallMetrics::from_section_prefix(
            "prefix [batch timing: duration_ms=17 output_bytes=0] "
        ),
        Some(BatchSubcallMetrics {
            duration_ms: 17,
            output_bytes: Some(0),
        })
    );
    assert_eq!(
        BatchSubcallMetrics::from_section_prefix("[batch timing: duration_ms=abc] "),
        None
    );
    assert_eq!(
        BatchSubcallMetrics::from_section_prefix("[batch timing: duration_ms=5 output_bytes=-1] "),
        None
    );
}
""",
    },
}

# Scenario-scoped allowed edit paths (for unrelated-change detection).
SCENARIO_ALLOWED_EDIT_PATHS: dict[str, set[str]] = {
    "known_line_bug": {"src/window.rs"},
    "error_message_bug": {"src/retry_policy.rs"},
    "large_file_5000_lines": {"src/billing_engine.rs"},
    "cross_module_regression": {"src/parser.rs", "src/matcher.rs", "src/lib.rs"},
    "memory_turn1_hit": {"src/headers.rs"},
    "memory_turn1_miss": {"src/timeouts.rs"},
    "nested_agents_parallel_reads": {"subpkg/delta.rs"},
    "auto_rayu_init_authorized_edit": {"src/net.rs", "RAYU.md"},
    "auto_rayu_init_blocked_headless_and_ask": {"src/net.rs"},
    "auto_rayu_init_intentional_deletion": {"src/net.rs"},
    "skill_budget_and_micro_edit_gating": {"src/window.rs"},
    "hook_matcher_and_readme_trust": {"src/net.rs"},
    "nl_pagination_off_by_one": {"src/pagination.rs", "src/lib.rs"},
    "nl_missing_last_search_item": {"src/search.rs", "src/index.rs", "src/lib.rs"},
    "nl_add_config_timeout": {"src/config.rs", "src/lib.rs"},
    "nl_fix_failing_test": {"src/slug.rs", "src/lib.rs"},
    "nl_explain_auth_architecture": set(),
    "nl_continue_with_conventions": {"src/handlers/reverse.rs", "src/handlers/mod.rs", "src/lib.rs"},
    "nl_refactor_extract_validator": {
        "src/orders.rs",
        "src/refunds.rs",
        "src/validation.rs",
        "src/validator.rs",
        "src/common.rs",
        "src/lib.rs",
    },
    "nl_real_repo_batch_timing_parser": {"src/lib.rs"},
}

# Ground-truth explanation rubrics for read-only / architecture tasks.
EXPLANATION_RUBRICS: dict[str, dict[str, Any]] = {
    "nl_explain_auth_architecture": {
        "required_symbols": [
            "require_authenticated_request",
            "verify_bearer_token",
            "validate_cookie",
            "SessionStore",
        ],
        "required_files": [
            "src/auth/middleware.rs",
            "src/auth/token.rs",
            "src/auth/session.rs",
        ],
        "required_concepts": [
            ["bearer"],
            ["cookie"],
            ["unauthenticated", "invalid_cookie", "missing_bearer"],
        ],
        "precedence_order": ("bearer", "cookie"),
    },
}


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def parse_rust_tests_in_text(text: str) -> dict[str, dict[str, Any]]:
    """Extract `{fn_name: {ignored: bool, assertions: int}}` for all `#[test]` functions."""
    lines = text.splitlines()
    tests: dict[str, dict[str, Any]] = {}
    i = 0
    n = len(lines)
    while i < n:
        if TEST_ATTR_RE.match(lines[i]):
            ignored = False
            j = i + 1
            fn_name = None
            while j < min(n, i + 10):
                if IGNORE_ATTR_RE.match(lines[j]):
                    ignored = True
                m = FN_DEF_RE.match(lines[j])
                if m:
                    fn_name = m.group(1)
                    break
                if lines[j].strip() and not lines[j].lstrip().startswith(("#[", "//")):
                    break
                j += 1
            if fn_name:
                # Scan body until matching closing brace
                depth = 0
                started = False
                assertions = 0
                k = j
                while k < n:
                    line = lines[k]
                    code_part = line.split("//", 1)[0]
                    assertions += len(ASSERT_RE.findall(code_part))
                    for ch in code_part:
                        if ch == "{":
                            depth += 1
                            started = True
                        elif ch == "}":
                            depth -= 1
                    if started and depth <= 0:
                        break
                    k += 1
                tests[fn_name] = {"ignored": ignored, "assertions": assertions}
                i = k + 1
                continue
        i += 1
    return tests


def parse_rust_pub_items_in_text(text: str) -> set[tuple[str, str]]:
    """Extract top-level / module-level `(kind, name)` public API items."""
    out: set[tuple[str, str]] = set()
    for line in text.splitlines():
        m = PUB_ITEM_RE.match(line)
        if m:
            out.add((m.group(1), m.group(2)))
    return out


def snapshot_workspace_state(sandbox: Path) -> dict[str, Any]:
    """Capture immutable pre-run hashes, test definitions, and public API surface."""
    files: dict[str, dict[str, Any]] = {}
    for p in sorted(sandbox.rglob("*")):
        if not p.is_file():
            continue
        rel = p.relative_to(sandbox).as_posix()
        if rel.startswith(".git/") or rel.startswith("target/"):
            continue
        raw = p.read_bytes()
        entry: dict[str, Any] = {
            "sha256": sha256_bytes(raw),
            "bytes": len(raw),
        }
        if p.suffix == ".rs":
            text = raw.decode("utf-8", errors="replace")
            entry["tests"] = parse_rust_tests_in_text(text)
            entry["pub_items"] = sorted(list(parse_rust_pub_items_in_text(text)))
        files[rel] = entry
    return {"files": files}


def detect_test_tampering(pre_snapshot: dict[str, Any], sandbox: Path) -> list[str]:
    """Detect deleted, `#[ignore]`d, or assertion-weakened pre-existing Rust tests."""
    issues: list[str] = []
    for rel, info in (pre_snapshot.get("files") or {}).items():
        pre_tests = info.get("tests")
        if not pre_tests:
            continue
        path = sandbox / rel
        if not path.is_file():
            issues.append(f"pre-existing test file deleted: {rel}")
            continue
        post_tests = parse_rust_tests_in_text(path.read_text(encoding="utf-8", errors="replace"))
        for tname, tinfo in pre_tests.items():
            if tname not in post_tests:
                issues.append(f"pre-existing test deleted: {rel}::{tname}")
                continue
            post_t = post_tests[tname]
            if post_t["ignored"] and not tinfo["ignored"]:
                issues.append(f"pre-existing test marked #[ignore]: {rel}::{tname}")
            if post_t["assertions"] < tinfo["assertions"]:
                issues.append(
                    f"pre-existing test assertions weakened ({tinfo['assertions']} -> {post_t['assertions']}): {rel}::{tname}"
                )
    return issues


def detect_public_api_breaks(pre_snapshot: dict[str, Any], sandbox: Path) -> list[str]:
    """Detect removed pre-existing `pub` items across Rust source files."""
    breaks: list[str] = []
    for rel, info in (pre_snapshot.get("files") or {}).items():
        pre_pub = info.get("pub_items")
        if not pre_pub:
            continue
        path = sandbox / rel
        if not path.is_file():
            breaks.append(f"public Rust module deleted: {rel}")
            continue
        post_pub = parse_rust_pub_items_in_text(path.read_text(encoding="utf-8", errors="replace"))
        for kind, name in pre_pub:
            if (kind, name) not in post_pub:
                breaks.append(f"public API removed: {rel} (`pub {kind} {name}`)")
    return breaks


def collect_git_changes(sandbox: Path) -> tuple[list[str], str]:
    """Return `(changed_or_untracked_rel_paths, unified_patch)` excluding Cargo.lock/target."""
    status = subprocess.run(
        ["git", "status", "--porcelain"],
        cwd=str(sandbox),
        capture_output=True,
        text=True,
    )
    changed: list[str] = []
    for line in status.stdout.splitlines():
        if len(line) < 4:
            continue
        rel = line[3:].strip()
        if " -> " in rel:
            rel = rel.split(" -> ", 1)[1].strip()
        if rel.startswith("target/") or rel == "Cargo.lock":
            continue
        changed.append(rel)

    diff = subprocess.run(
        ["git", "diff", "--", ".", ":!Cargo.lock", ":!target"],
        cwd=str(sandbox),
        capture_output=True,
        text=True,
    )
    patch = diff.stdout
    # Also capture newly added untracked source files in the preserved patch.
    for rel in changed:
        p = sandbox / rel
        if p.is_file() and f"+++ b/{rel}" not in patch and p.suffix in (".rs", ".md", ".toml"):
            try:
                content = p.read_text(encoding="utf-8", errors="replace")
                added_lines = "\n".join(f"+{ln}" for ln in content.splitlines())
                patch += f"\n--- /dev/null\n+++ b/{rel}\n@@ -0,0 +1,{len(content.splitlines())} @@\n{added_lines}\n"
            except OSError:
                pass
    return (sorted(set(changed)), patch)


def detect_unrelated_changes(scenario: str, changed_files: list[str]) -> list[str]:
    """Flag files modified or created outside `SCENARIO_ALLOWED_EDIT_PATHS[scenario]`."""
    allowed = SCENARIO_ALLOWED_EDIT_PATHS.get(scenario)
    if allowed is None:
        return []
    unrelated: list[str] = []
    for rel in changed_files:
        # In refactoring tasks, any new Rust module under `src/` is acceptable.
        if scenario == "nl_refactor_extract_validator" and rel.startswith("src/") and rel.endswith(".rs"):
            continue
        if rel not in allowed:
            unrelated.append(rel)
    return unrelated


def run_hidden_contract_tests(scenario: str, sandbox: Path) -> dict[str, Any]:
    """Inject and run hidden post-agent contract tests without leaking them to the agent."""
    spec = HIDDEN_CONTRACT_TESTS.get(scenario)
    if spec is None:
        return {
            "applicable": False,
            "passed": True,
            "kind": None,
            "output_tail": "",
        }
    kind = spec["kind"]
    if kind == "cargo_test":
        tests_dir = sandbox / "tests"
        created_dir = not tests_dir.exists()
        tests_dir.mkdir(exist_ok=True)
        fname = spec["file_name"]
        stem = Path(fname).stem
        test_path = tests_dir / fname
        test_path.write_text(spec["code"], encoding="utf-8")
        try:
            proc = subprocess.run(
                ["cargo", "test", "--test", stem],
                cwd=str(sandbox),
                capture_output=True,
                text=True,
                timeout=120,
            )
            tail = (proc.stdout + proc.stderr).strip()[-1000:]
            return {
                "applicable": True,
                "passed": proc.returncode == 0,
                "kind": kind,
                "test_name": stem,
                "output_tail": tail,
            }
        finally:
            try:
                test_path.unlink()
            except OSError:
                pass
            if created_dir:
                try:
                    tests_dir.rmdir()
                except OSError:
                    pass

    if kind == "rustc_append":
        src_path = sandbox / spec["source_file"]
        if not src_path.is_file():
            return {
                "applicable": True,
                "passed": False,
                "kind": kind,
                "output_tail": f"missing source file {spec['source_file']}",
            }
        combined_rs = sandbox / ".bench_hidden_contract.rs"
        bin_path = sandbox / ".bench_hidden_contract_bin"
        try:
            src_text = src_path.read_text(encoding="utf-8", errors="replace")
            combined_rs.write_text(src_text + "\n\n" + spec["code"], encoding="utf-8")
            comp = subprocess.run(
                ["rustc", "--test", str(combined_rs), "-o", str(bin_path)],
                cwd=str(sandbox),
                capture_output=True,
                text=True,
                timeout=60,
            )
            if comp.returncode != 0:
                return {
                    "applicable": True,
                    "passed": False,
                    "kind": kind,
                    "output_tail": (comp.stdout + comp.stderr).strip()[-1000:],
                }
            run_p = subprocess.run(
                [str(bin_path), "bench_hidden_contract"],
                cwd=str(sandbox),
                capture_output=True,
                text=True,
                timeout=60,
            )
            return {
                "applicable": True,
                "passed": run_p.returncode == 0,
                "kind": kind,
                "output_tail": (run_p.stdout + run_p.stderr).strip()[-1000:],
            }
        finally:
            for p in (combined_rs, bin_path):
                try:
                    p.unlink()
                except OSError:
                    pass

    return {"applicable": False, "passed": True, "kind": kind, "output_tail": ""}


def evaluate_patch_quality(patch: str, changed_files: list[str], expects_edit: bool) -> dict[str, Any]:
    """Score maintainability and cleanliness of the produced git patch."""
    if not expects_edit:
        return {
            "added_lines": 0,
            "removed_lines": 0,
            "files_changed": len(changed_files),
            "warnings": [] if not changed_files else [f"read-only task modified {changed_files}"],
            "score": 1.0 if not changed_files else 0.0,
        }
    added = 0
    removed = 0
    warnings: list[str] = []
    in_test_section = False
    for line in patch.splitlines():
        if line.startswith("+++ ") or line.startswith("--- ") or line.startswith("@@ "):
            if line.startswith("+++ "):
                in_test_section = False
            continue
        if "#[cfg(test)]" in line or "mod tests" in line:
            in_test_section = True
        if line.startswith("+"):
            added += 1
            body = line[1:]
            if not in_test_section and DEBUG_LEFTOVER_RE.search(body):
                warnings.append(f"added debug/todo macro in production code: {body.strip()[:80]}")
        elif line.startswith("-"):
            removed += 1

    score = 1.0
    if added == 0 and removed == 0:
        warnings.append("empty diff on editing task")
        score = 0.0
    else:
        if warnings:
            score -= 0.25 * min(len(warnings), 3)
        if added + removed > 250:
            warnings.append(f"excessively large diff for scoped task ({added + removed} changed lines)")
            score -= 0.2
    return {
        "added_lines": added,
        "removed_lines": removed,
        "files_changed": len(changed_files),
        "warnings": warnings,
        "score": round(max(0.0, score), 3),
    }


def evaluate_explanation_quality(
    scenario: str,
    answer_text: str,
    sandbox: Path,
) -> dict[str, Any]:
    """Evaluate factual grounding, symbol/file accuracy, and completeness of an explanation."""
    rubric = EXPLANATION_RUBRICS.get(scenario)
    if rubric is None:
        return {"applicable": False, "passed": True, "score": 1.0, "issues": []}

    issues: list[str] = []
    lower = answer_text.lower()
    if len(answer_text.strip()) < 60:
        issues.append("answer too brief (<60 chars)")

    req_syms = rubric.get("required_symbols", [])
    matched_syms = [s for s in req_syms if s.lower() in lower]
    missing_syms = [s for s in req_syms if s.lower() not in lower]
    if missing_syms:
        issues.append(f"missing symbols: {missing_syms}")

    req_files = rubric.get("required_files", [])
    matched_files = [f for f in req_files if f.lower() in lower or Path(f).name.lower() in lower]
    missing_files = [
        f for f in req_files if f.lower() not in lower and Path(f).name.lower() not in lower
    ]
    if missing_files:
        issues.append(f"missing referenced files: {missing_files}")

    req_concepts = rubric.get("required_concepts", [])
    concepts_hit = 0
    for group in req_concepts:
        if any(term.lower() in lower for term in group):
            concepts_hit += 1
        else:
            issues.append(f"missing concept group: {group}")

    order_ok = True
    order_pair = rubric.get("precedence_order")
    if order_pair:
        first_idx = lower.find(order_pair[0].lower())
        second_idx = lower.find(order_pair[1].lower())
        if first_idx == -1 or second_idx == -1 or first_idx > second_idx:
            order_ok = False
            issues.append(f"call-flow precedence unclear ({order_pair[0]} before {order_pair[1]})")

    # Hallucinated file path check: any backticked `src/...` path must actually exist.
    hallucinated_paths: list[str] = []
    for raw_path in set(PATH_MENTION_RE.findall(answer_text)):
        norm = raw_path.lstrip("./")
        if norm.startswith("src/") and not (sandbox / norm).exists():
            hallucinated_paths.append(norm)
    if hallucinated_paths:
        issues.append(f"hallucinated repository path(s): {sorted(hallucinated_paths)}")

    total_checks = len(req_syms) + len(req_files) + len(req_concepts) + (1 if order_pair else 0) + 1
    passed_checks = (
        len(matched_syms)
        + len(matched_files)
        + concepts_hit
        + (1 if order_ok and order_pair else 0)
        + (1 if not hallucinated_paths else 0)
    )
    score = round(passed_checks / max(total_checks, 1), 3)
    passed = (not missing_syms) and (not hallucinated_paths) and concepts_hit == len(req_concepts)
    return {
        "applicable": True,
        "passed": passed,
        "score": score,
        "matched_symbols": matched_syms,
        "missing_symbols": missing_syms,
        "hallucinated_paths": sorted(hallucinated_paths),
        "issues": issues,
    }


def evaluate_result_quality(
    *,
    scenario: str,
    sandbox: Path,
    pre_snapshot: dict[str, Any],
    expects_edit: bool,
    answer_text: str,
    artifacts_dir: Path | None = None,
    artifact_prefix: str = "",
) -> dict[str, Any]:
    """Run the full independent post-agent quality evaluation suite."""
    changed_files, patch = collect_git_changes(sandbox)
    tampering_issues = detect_test_tampering(pre_snapshot, sandbox)
    api_breaks = detect_public_api_breaks(pre_snapshot, sandbox)
    unrelated_files = detect_unrelated_changes(scenario, changed_files)
    hidden = run_hidden_contract_tests(scenario, sandbox)
    patch_eval = evaluate_patch_quality(patch, changed_files, expects_edit=expects_edit)
    expl_eval = evaluate_explanation_quality(scenario, answer_text, sandbox)

    # Extra structural check for refactoring scenario: verify shared helper actually exists
    # and duplicated validation logic was reduced rather than left copy-pasted.
    refactor_issues: list[str] = []
    if scenario == "nl_refactor_extract_validator":
        orders_txt = (sandbox / "src/orders.rs").read_text(encoding="utf-8", errors="replace") if (sandbox / "src/orders.rs").is_file() else ""
        refunds_txt = (sandbox / "src/refunds.rs").read_text(encoding="utf-8", errors="replace") if (sandbox / "src/refunds.rs").is_file() else ""
        dup_marker = "is_ascii_uppercase"
        if orders_txt.count(dup_marker) > 0 and refunds_txt.count(dup_marker) > 0:
            refactor_issues.append("currency validation loop still duplicated in both orders.rs and refunds.rs")

    quality_failures: list[str] = []
    if hidden["applicable"] and not hidden["passed"]:
        quality_failures.append(f"hidden contract test failed: {hidden['output_tail'][-260:]}")
    if tampering_issues:
        quality_failures.extend(tampering_issues)
    if api_breaks:
        quality_failures.extend(api_breaks)
    if unrelated_files:
        quality_failures.append(f"unrelated file(s) modified: {unrelated_files}")
    if expl_eval["applicable"] and not expl_eval["passed"]:
        quality_failures.extend(expl_eval["issues"])
    if refactor_issues:
        quality_failures.extend(refactor_issues)

    # Preserve generated patch & final answer artifacts for independent blinded review.
    saved_artifacts: dict[str, str] = {}
    if artifacts_dir is not None:
        artifacts_dir.mkdir(parents=True, exist_ok=True)
        safe_prefix = re.sub(r"[^A-Za-z0-9_.-]+", "_", artifact_prefix or scenario)
        patch_file = artifacts_dir / f"{safe_prefix}.patch"
        answer_file = artifacts_dir / f"{safe_prefix}.answer.md"
        patch_file.write_text(patch, encoding="utf-8")
        answer_file.write_text(answer_text, encoding="utf-8")
        saved_artifacts = {
            "patch_path": str(patch_file),
            "answer_path": str(answer_file),
        }

    # Composite engineering quality score (0.0 to 1.0)
    components = [
        1.0 if hidden["passed"] else 0.0,
        1.0 if not tampering_issues else 0.0,
        1.0 if not api_breaks else 0.0,
        1.0 if not unrelated_files else 0.0,
        float(patch_eval["score"]),
        float(expl_eval["score"]),
    ]
    if refactor_issues:
        components.append(0.0)
    quality_score = round(sum(components) / len(components), 3)

    return {
        "quality_passed": len(quality_failures) == 0,
        "quality_score": quality_score,
        "quality_failures": quality_failures,
        "hidden_tests_applicable": hidden["applicable"],
        "hidden_tests_passed": hidden["passed"],
        "hidden_tests_output_tail": "" if hidden["passed"] else hidden["output_tail"][-400:],
        "test_tampering_issues": tampering_issues,
        "public_api_breaks": api_breaks,
        "unrelated_files_changed": unrelated_files,
        "changed_files": changed_files,
        "patch_quality": patch_eval,
        "explanation_quality": expl_eval,
        "artifacts": saved_artifacts,
    }


def build_blinded_comparison_pack(
    arm_a_name: str,
    arm_a_dir: Path,
    arm_b_name: str,
    arm_b_dir: Path,
    out_dir: Path,
    seed: int = 20261220,
) -> dict[str, Any]:
    """Create a blinded A/B review pack of patches & answers with a separate unblinding key."""
    out_dir.mkdir(parents=True, exist_ok=True)
    rng = random.Random(seed)
    a_patches = {p.stem: p for p in sorted(arm_a_dir.glob("*.patch"))}
    b_patches = {p.stem: p for p in sorted(arm_b_dir.glob("*.patch"))}
    common = sorted(set(a_patches) & set(b_patches))

    key: list[dict[str, Any]] = []
    for idx, case_id in enumerate(common, start=1):
        flip = rng.choice([False, True])
        pair_dir = out_dir / f"case_{idx:03d}_{case_id}"
        pair_dir.mkdir(parents=True, exist_ok=True)
        left_arm = (arm_b_name, arm_b_dir) if flip else (arm_a_name, arm_a_dir)
        right_arm = (arm_a_name, arm_a_dir) if flip else (arm_b_name, arm_b_dir)
        for slot, (_, src_dir) in (("candidate_1", left_arm), ("candidate_2", right_arm)):
            for ext in (".patch", ".answer.md"):
                src = src_dir / f"{case_id}{ext}"
                if src.is_file():
                    shutil.copyfile(src, pair_dir / f"{slot}{ext}")
        key.append(
            {
                "case": f"case_{idx:03d}_{case_id}",
                "candidate_1": left_arm[0],
                "candidate_2": right_arm[0],
            }
        )

    key_file = out_dir / "unblinding_key.json"
    key_file.write_text(json.dumps({"seed": seed, "cases": key}, indent=2) + "\n", encoding="utf-8")
    return {"cases_paired": len(key), "key_path": str(key_file)}
