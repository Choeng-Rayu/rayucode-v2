#!/usr/bin/env bash
# Rayu post_tool_feedback hook: multi-product engine contract reminder.
#
# When an agent edits a file on an engine contract surface (harness protocol,
# shared TS packages, CLI flags clients spawn, Rayu service calls, release
# pipeline), print a short checklist naming the affected products (CLI/TUI,
# RayuCode Desktop, RayuCode for VS Code) and the checks to run. Stdout is
# appended to the tool result the model sees. Prints nothing otherwise.
#
# Install (hooks are global, this script ignores paths outside its own repo):
#   # ~/.rayu/config.toml
#   [hooks]
#   post_tool_feedback = ["/abs/path/to/rayucode-v2/scripts/hooks/engine-contract-check.sh"]
#
# Contract details: docs/ECOSYSTEM.md. Always exits 0 and stays fast.

set -u

case "${RAYU_HOOK_TOOL_NAME:-}" in
  write|edit|multiedit|apply_patch|replace|patch) ;;
  *) exit 0 ;;
esac

script_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")" 2>/dev/null && pwd -P) || exit 0
repo_root=${ENGINE_CONTRACT_REPO_ROOT:-$(cd "$script_dir/../.." 2>/dev/null && pwd -P)} || exit 0
[ -d "$repo_root/crates/rayucode-harness-api" ] || exit 0

protocol=0 ts=0 cli=0 services=0 release=0

while IFS= read -r path; do
  [ -n "$path" ] || continue
  case "$path" in
    /*) ;;
    *) path="${RAYU_HOOK_CWD:-$PWD}/$path" ;;
  esac
  case "$path" in
    "$repo_root"/*) rel=${path#"$repo_root"/} ;;
    *) continue ;;
  esac
  case "$rel" in
    crates/rayucode-harness-api/*|crates/rayucode-harness-api-server/*|\
    crates/rayucode-protocol/*|crates/rayucode-sdk/*)
      protocol=1 ;;
    sdk/typescript/*|packages/session-core/*|packages/ui/*|packages/acp-client/*)
      ts=1 ;;
    src/cli/args.rs|src/cli/args/*|crates/rayucode-app-core/src/server/*)
      cli=1 ;;
    crates/rayucode-base/src/rayu/*|crates/rayucode-provider-rayu-runtime/*)
      services=1 ;;
    .github/workflows/release.yml|packaging/*|scripts/install*.sh|scripts/install.ps1)
      release=1 ;;
  esac
done <<<"${RAYU_HOOK_TOUCHED_PATHS:-}"

[ $((protocol + ts + cli + services + release)) -gt 0 ] || exit 0

# Print the full checklist once per session per group, then a one-line reminder.
state_dir="${XDG_RUNTIME_DIR:-${TMPDIR:-/tmp}}/rayu-engine-contract"
session=${RAYU_HOOK_SESSION_ID:-nosession}
session=${session//[^A-Za-z0-9_.-]/_}
mkdir -p "$state_dir" 2>/dev/null
first_time() {
  local marker="$state_dir/$session.$1"
  [ -e "$marker" ] && return 1
  : >"$marker" 2>/dev/null
  return 0
}

out=""
add() { out+="$1"$'\n'; }

add "Engine contract: this edit ships to CLI/TUI, RayuCode Desktop and RayuCode for VS Code (clients pin engine.json in rayucode-app and may run older or newer). See docs/ECOSYSTEM.md."

if [ $protocol = 1 ]; then
  if first_time protocol; then
    add "- Protocol (harness-api/server/protocol/sdk): additive only. New fields Option or #[serde(default)], tolerate unknown fields/variants, no renames or removals."
    add "  Bump API_VERSION_MINOR in crates/rayucode-harness-api/src/lib.rs and sdk/typescript/src/protocol.ts together. Gate new behavior behind Capabilities."
    add "  Run: cargo test -p rayucode-harness-api -p rayucode-harness-api-server"
  else
    add "- Protocol: additive only, version bump, Capabilities flag, harness-api tests."
  fi
  if git -C "$repo_root" rev-parse --git-dir >/dev/null 2>&1 &&
     ! git -C "$repo_root" diff HEAD -- crates/rayucode-harness-api/src/lib.rs 2>/dev/null | grep -q '^+.*API_VERSION_MINOR'; then
    add "  Note: API_VERSION_MINOR is unchanged versus HEAD. Bump it if this change adds to ApiRequest/ApiEvent/RuntimeCommand/Capabilities."
  fi
fi

if [ $ts = 1 ]; then
  if first_time ts; then
    add "- Shared TS packages (sdk/typescript, packages/session-core, packages/ui, packages/acp-client): consumed by Desktop and VS Code. Keep /browser free of Node builtins; UI follows DESIGN.md tokens (--rc-* / rc-* in packages/ui)."
    add "  Run: pnpm --dir sdk/typescript run check && pnpm --dir packages/session-core run check && pnpm --dir packages/ui run check && pnpm --dir packages/acp-client run check (or npm --prefix <pkg> run check). After release, rayucode-app: pnpm sync:engine && pnpm build:engine && pnpm verify && pnpm verify:vscode"
  else
    add "- Shared TS packages: run per-package checks (pnpm --dir sdk/typescript run check, etc.), then the rayucode-app follow-up."
  fi
fi

if [ $cli = 1 ]; then
  if first_time cli; then
    add "- CLI/daemon surface: Desktop and VS Code spawn rayu api-bridge / rayu serve with flags. Add flags, never rename or remove them."
    add "  Run: cargo test -p rayucode --lib cli:: and check rayu api-bridge --help"
  else
    add "- CLI surface: keep spawned flags stable."
  fi
fi

if [ $services = 1 ]; then
  if first_time services; then
    add "- Rayu services: rayu-backend (RAYU_API_URL, /me, /me/entitlements, /cli/token, /cli/refresh), rayu-gateway-rust (RAYU_GATEWAY_URL, /v1/credits, /v1/models, /anthropic/v1/messages), rayu-web (RAYU_WEB_URL)."
    add "  Bearer tokens only to validated bases (https, or http on loopback). Keep x-rayu-client. Shape changes need backend/gateway coordination."
    add "  Run: cargo test -p rayucode-provider-rayu-runtime && cargo test -p rayucode-base --lib rayu::"
  else
    add "- Rayu services: validated bases only, coordinate shape changes, run rayu tests."
  fi
fi

if [ $release = 1 ]; then
  if first_time release; then
    add "- Release pipeline: Desktop stages and VS Code downloads these binaries. Keep all 6 targets, SHA256SUMS and the engine-released dispatch. Validate with a preview release."
  else
    add "- Release pipeline: keep targets, SHA256SUMS, dispatch."
  fi
fi

if first_time footer; then
  add "Before finishing: state which products are affected and whether rayucode-app needs an engine.json bump, in the commit body."
fi

printf '%s' "$out"
exit 0
