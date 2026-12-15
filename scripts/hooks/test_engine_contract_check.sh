#!/usr/bin/env bash
# Tests for scripts/hooks/engine-contract-check.sh. Run: bash scripts/hooks/test_engine_contract_check.sh
set -u

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)
hook="$here/engine-contract-check.sh"
repo=$(cd "$here/../.." && pwd -P)
state=$(mktemp -d)
trap 'rm -rf "$state"' EXIT

fail=0
n=0

run_hook() { # tool paths [session]
  XDG_RUNTIME_DIR="$state" RAYU_HOOK_TOOL_NAME="$1" RAYU_HOOK_TOUCHED_PATHS="$2" \
    RAYU_HOOK_SESSION_ID="${3:-s$RANDOM$RANDOM}" RAYU_HOOK_CWD="$repo" bash "$hook" </dev/null
}

expect_contains() { # name output needle
  n=$((n + 1))
  if [[ "$2" == *"$3"* ]]; then echo "ok   $1"; else echo "FAIL $1: missing '$3'"; echo "$2" | sed 's/^/     /'; fail=1; fi
}
expect_empty() { # name output
  n=$((n + 1))
  if [ -z "$2" ]; then echo "ok   $1"; else echo "FAIL $1: expected no output"; echo "$2" | sed 's/^/     /'; fail=1; fi
}

out=$(run_hook edit "$repo/crates/rayucode-harness-api/src/events.rs")
expect_contains "protocol edit names products" "$out" "RayuCode Desktop and RayuCode for VS Code"
expect_contains "protocol edit lists checks" "$out" "cargo test -p rayucode-harness-api"

out=$(run_hook write "sdk/typescript/src/protocol.ts")
expect_contains "relative TS path resolved via cwd" "$out" "pnpm --dir sdk/typescript run check"

out=$(run_hook apply_patch "$repo/crates/rayucode-base/src/rayu/api.rs")
expect_contains "service edit names gateway" "$out" "rayu-gateway-rust"

out=$(run_hook edit "$repo/.github/workflows/release.yml")
expect_contains "release edit" "$out" "SHA256SUMS"

out=$(run_hook edit "$repo/src/cli/args.rs")
expect_contains "cli args edit" "$out" "rayu api-bridge"

out=$(run_hook edit "$repo/README.md")
expect_empty "unrelated file is silent" "$out"

out=$(run_hook edit "/some/other/repo/crates/rayucode-harness-api/src/lib.rs")
expect_empty "other repository is silent" "$out"

out=$(run_hook read "$repo/crates/rayucode-harness-api/src/lib.rs")
expect_empty "read tool is silent" "$out"

out=$(run_hook edit "")
expect_empty "no paths is silent" "$out"

first=$(run_hook edit "$repo/crates/rayucode-harness-api/src/events.rs" same)
second=$(run_hook edit "$repo/crates/rayucode-harness-api/src/events.rs" same)
expect_contains "first call has full checklist" "$first" "Gate new behavior behind Capabilities"
n=$((n + 1))
if [ ${#second} -lt ${#first} ] && [[ "$second" != *"Gate new behavior"* ]]; then
  echo "ok   repeat call is shorter"
else
  echo "FAIL repeat call is shorter"; fail=1
fi

n=$((n + 1))
XDG_RUNTIME_DIR="$state" RAYU_HOOK_TOOL_NAME=edit RAYU_HOOK_TOUCHED_PATHS="$repo/crates/rayucode-sdk/x" \
  RAYU_HOOK_SESSION_ID='../../evil id' bash "$hook" </dev/null >/dev/null
code=$?
if [ $code -eq 0 ] && [ -z "$(find "$state" -maxdepth 2 -path '*evil*' -not -path "$state/rayu-engine-contract/*")" ]; then
  echo "ok   hostile session id stays inside state dir, exit 0"
else
  echo "FAIL hostile session id"; fail=1
fi

n=$((n + 1))
start=$(date +%s%N)
run_hook edit "$repo/crates/rayucode-harness-api/src/lib.rs" >/dev/null
ms=$(( ($(date +%s%N) - start) / 1000000 ))
if [ $ms -lt 1000 ]; then echo "ok   runs in ${ms}ms"; else echo "FAIL slow: ${ms}ms"; fail=1; fi

echo "$n checks, $([ $fail = 0 ] && echo all passed || echo FAILURES)"
exit $fail
