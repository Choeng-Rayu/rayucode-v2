#!/usr/bin/env bash
set -euo pipefail

repo_dir=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/bin" "$tmp/home" "$tmp/install"

cat > "$tmp/bin/uname" <<'EOF'
#!/usr/bin/env bash
case "${1:-}" in
  -s) printf '%s\n' "${TEST_UNAME_S:-Linux}" ;;
  -m) printf '%s\n' "${TEST_UNAME_M:-x86_64}" ;;
  *) printf '%s\n' "${TEST_UNAME_S:-Linux}" ;;
esac
EOF

cat > "$tmp/bin/curl" <<'EOF'
#!/usr/bin/env bash
output=""
payload=""
url=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    -o) output="$2"; shift 2 ;;
    --data) payload="$2"; shift 2 ;;
    http*) url="$1"; shift ;;
    *) shift ;;
  esac
done
[ -z "${DOWNLOAD_URL_LOG:-}" ] || printf '%s\n' "$url" >> "$DOWNLOAD_URL_LOG"
case "$url" in
  *telemetry.example.invalid*) printf '%s\n' "$payload" >> "$INSTALL_TELEMETRY_LOG" ;;
  *releases/latest/version)
    [ "${FAIL_RELEASE:-0}" != "1" ] || exit 22
    [ "${FAIL_METADATA_RELEASE:-0}" != "1" ] || exit 22
    printf 'v1.2.3\n'
    ;;
  *releases/v1.2.3/download-bases)
    printf 'https://mirror.invalid/releases/v1.2.3\n'
    printf 'https://github.com/Choeng-Rayu/rayucode-v2/releases/download/v1.2.3\n'
    ;;
  *releases/v1.2.3/SHA256SUMS)
    if [ "${METADATA_CHECKSUM_HTML:-0}" = "1" ]; then
      printf '<!doctype html><title>fallback page</title>\n'
      exit 0
    fi
    checksum='8d57abb57a0dae3ff23c8f0df1f51951b7772822e0d560e860d6f68c24ef6d3d'
    [ "${BAD_CHECKSUM:-0}" != "1" ] || checksum='aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa'
    printf '%s  %s\n' "$checksum" "${TEST_CHECKSUM_ASSET:-rayu-linux-x86_64.tar.gz}"
    ;;
  *github.com*/releases/download/v1.2.3/SHA256SUMS)
    checksum='8d57abb57a0dae3ff23c8f0df1f51951b7772822e0d560e860d6f68c24ef6d3d'
    [ "${BAD_CHECKSUM:-0}" != "1" ] || checksum='aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa'
    printf '%s  %s\n' "$checksum" "${TEST_CHECKSUM_ASSET:-rayu-linux-x86_64.tar.gz}"
    ;;
  *github.com*/releases/latest)
    [ "${FAIL_RELEASE:-0}" != "1" ] || exit 22
    [ "${FAIL_GITHUB_RELEASE:-0}" != "1" ] || exit 22
    printf 'https://github.com/Choeng-Rayu/rayucode-v2/releases/tag/v1.2.3'
    ;;
  *mirror.invalid*) exit 22 ;;
  *github.com*/releases/download/*)
    [ -n "$output" ] || exit 2
    printf 'fake archive' > "$output"
    ;;
  *) exit 2 ;;
esac
EOF

cat > "$tmp/bin/tar" <<'EOF'
#!/usr/bin/env bash
dest=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    -C) dest="$2"; shift 2 ;;
    *) shift ;;
  esac
done
artifact="${TEST_ARCHIVE_ARTIFACT:-rayu-linux-x86_64}"
cat > "$dest/$artifact" <<'BIN'
#!/usr/bin/env bash
if [ "${1:-}" = "--version" ]; then printf 'rayu 1.2.3\n'; fi
if [ "${1:-}" = "setup-hotkey" ] && [ -n "${HOTKEY_SETUP_LOG:-}" ]; then
  printf '%s\n' "$*" >> "$HOTKEY_SETUP_LOG"
fi
BIN
chmod +x "$dest/$artifact"
if [ "${TEST_ARCHIVE_NOTICES:-0}" = "1" ]; then
  for name in LICENSE THIRD_PARTY_NOTICES dependency-inventory.json; do
    printf '%s\n' "$name" > "$dest/$name"
  done
fi
EOF
chmod +x "$tmp/bin/uname" "$tmp/bin/curl" "$tmp/bin/tar"

conversion_id="11111111-2222-4333-8444-555555555555"
telemetry_log="$tmp/telemetry.jsonl"
hotkey_setup_log="$tmp/hotkey-setup.log"
PATH="$tmp/bin:$PATH" \
HOME="$tmp/home" \
RAYU_HOME="$tmp/home/.rayu" \
RAYU_INSTALL_DIR="$tmp/install" \
RAYU_INSTALL_CONVERSION_ID="$conversion_id" \
RAYU_TELEMETRY=1 \
RAYU_TELEMETRY_URL="https://telemetry.example.invalid" \
RAYU_SKIP_SERVER_RELOAD=1 \
TEST_ARCHIVE_NOTICES=1 \
INSTALL_TELEMETRY_LOG="$telemetry_log" \
HOTKEY_SETUP_LOG="$hotkey_setup_log" \
bash "$repo_dir/scripts/install.sh" >/dev/null

test "$(cat "$tmp/home/.rayu/install_conversion_id")" = "$conversion_id"
test -L "$tmp/install/rayucode"
for name in LICENSE THIRD_PARTY_NOTICES dependency-inventory.json; do
  test "$(cat "$tmp/home/.rayu/builds/versions/1.2.3/$name")" = "$name"
done
grep -q '"stage":"installer_start".*"outcome":"success"' "$telemetry_log"
grep -q '"stage":"installer_finish".*"outcome":"success"' "$telemetry_log"
test "$(cat "$hotkey_setup_log")" = "setup-hotkey"

# RayuCode Desktop and the VS Code extension used to make builds/stable itself a
# link to versions/<version>. Linking stable/rayu through it replaced the program
# with a link to itself, and the "successful" install could not start. The second
# run starts from that broken state.
app_builds="$tmp/home-app-first/.rayu/builds"
mkdir -p "$app_builds/versions/1.2.3"
printf 'engine from the app\n' > "$app_builds/versions/1.2.3/rayu"
ln -s versions/1.2.3 "$app_builds/stable"
for run in "app installed the same version" "program is already a link to itself"; do
  PATH="$tmp/bin:$PATH" \
  HOME="$tmp/home-app-first" \
  RAYU_HOME="$tmp/home-app-first/.rayu" \
  RAYU_INSTALL_DIR="$tmp/install-app-first" \
  RAYU_SKIP_SERVER_RELOAD=1 \
  RAYU_NO_TELEMETRY=1 \
  bash "$repo_dir/scripts/install.sh" >/dev/null
  if [ -L "$app_builds/stable" ] || [ -L "$app_builds/versions/1.2.3/rayu" ] ||
    [ "$("$tmp/install-app-first/rayu" --version 2>&1)" != "rayu 1.2.3" ]; then
    echo "installed rayu does not start: $run" >&2
    exit 1
  fi
  rm -rf "$app_builds/stable" "$app_builds/versions/1.2.3/rayu"
  ln -s versions/1.2.3 "$app_builds/stable"
  ln -s "$app_builds/versions/1.2.3/rayu" "$app_builds/versions/1.2.3/rayu"
done

# If GitHub's release page is blocked, the static rayucode.com version endpoint
# must keep the complete install path working.
PATH="$tmp/bin:$PATH" \
HOME="$tmp/home-metadata-fallback" \
RAYU_HOME="$tmp/home-metadata-fallback/.rayu" \
RAYU_INSTALL_DIR="$tmp/install-metadata-fallback" \
RAYU_SKIP_SERVER_RELOAD=1 \
RAYU_NO_TELEMETRY=1 \
FAIL_GITHUB_RELEASE=1 \
bash "$repo_dir/scripts/install.sh" >/dev/null
test -x "$tmp/install-metadata-fallback/rayu"
test -x "$tmp/install-metadata-fallback/rayucode"

# A static host may return its HTML fallback with HTTP 200 for a missing path.
# Treat that as invalid metadata and continue to GitHub's checksum file.
PATH="$tmp/bin:$PATH" \
HOME="$tmp/home-checksum-fallback" \
RAYU_HOME="$tmp/home-checksum-fallback/.rayu" \
RAYU_INSTALL_DIR="$tmp/install-checksum-fallback" \
RAYU_SKIP_SERVER_RELOAD=1 \
RAYU_NO_TELEMETRY=1 \
METADATA_CHECKSUM_HTML=1 \
bash "$repo_dir/scripts/install.sh" >/dev/null
test -x "$tmp/install-checksum-fallback/rayu"
test -x "$tmp/install-checksum-fallback/rayucode"

# Git for Windows can be x64-emulated on Windows ARM64. In that case uname -m
# reports x86_64 while PROCESSOR_ARCHITEW6432 exposes the native ARM64 OS.
windows_url_log="$tmp/windows-arm64-urls.log"
PATH="$tmp/bin:$PATH" \
HOME="$tmp/home-windows-arm64" \
LOCALAPPDATA="$tmp/localappdata-windows-arm64" \
RAYU_HOME="$tmp/home-windows-arm64/.rayu" \
RAYU_INSTALL_DIR="$tmp/install-windows-arm64" \
RAYU_SKIP_SERVER_RELOAD=1 \
RAYU_NO_TELEMETRY=1 \
TEST_UNAME_S=MINGW64_NT-10.0 \
TEST_UNAME_M=x86_64 \
PROCESSOR_ARCHITECTURE=AMD64 \
PROCESSOR_ARCHITEW6432=ARM64 \
TEST_ARCHIVE_ARTIFACT=rayu-windows-aarch64.exe \
TEST_CHECKSUM_ASSET=rayu-windows-aarch64.tar.gz \
DOWNLOAD_URL_LOG="$windows_url_log" \
bash "$repo_dir/scripts/install.sh" >/dev/null
grep -q '/rayu-windows-aarch64.tar.gz$' "$windows_url_log"
test -x "$tmp/install-windows-arm64/rayu.exe"
test -x "$tmp/install-windows-arm64/rayucode.exe"

failure_log="$tmp/failure.jsonl"
if PATH="$tmp/bin:$PATH" \
  HOME="$tmp/home-failure" \
  RAYU_HOME="$tmp/home-failure/.rayu" \
  RAYU_INSTALL_DIR="$tmp/install-failure" \
  RAYU_INSTALL_CONVERSION_ID="$conversion_id" \
  RAYU_TELEMETRY=1 \
  RAYU_TELEMETRY_URL="https://telemetry.example.invalid" \
  RAYU_SKIP_SERVER_RELOAD=1 \
  INSTALL_TELEMETRY_LOG="$failure_log" \
  FAIL_RELEASE=1 \
  bash "$repo_dir/scripts/install.sh" >/dev/null 2>&1; then
  echo "expected release lookup failure" >&2
  exit 1
fi
grep -q '"stage":"installer_finish".*"outcome":"failure".*"failure_stage":"release_lookup"' "$failure_log"

checksum_failure_log="$tmp/checksum-failure.jsonl"
if PATH="$tmp/bin:$PATH" \
  HOME="$tmp/home-checksum-failure" \
  RAYU_HOME="$tmp/home-checksum-failure/.rayu" \
  RAYU_INSTALL_DIR="$tmp/install-checksum-failure" \
  RAYU_INSTALL_CONVERSION_ID="$conversion_id" \
  RAYU_TELEMETRY=1 \
  RAYU_TELEMETRY_URL="https://telemetry.example.invalid" \
  RAYU_SKIP_SERVER_RELOAD=1 \
  INSTALL_TELEMETRY_LOG="$checksum_failure_log" \
  BAD_CHECKSUM=1 \
  bash "$repo_dir/scripts/install.sh" >/dev/null 2>&1; then
  echo "expected checksum verification failure" >&2
  exit 1
fi
grep -q '"stage":"installer_finish".*"outcome":"failure".*"failure_stage":"artifact_verification"' "$checksum_failure_log"

if grep -q 'api.github.com' "$windows_url_log"; then
  echo "installer must not depend on the rate-limited unauthenticated GitHub API" >&2
  exit 1
fi

default_off_log="$tmp/default-off.jsonl"
PATH="$tmp/bin:$PATH" \
HOME="$tmp/home-default-off" \
RAYU_HOME="$tmp/home-default-off/.rayu" \
RAYU_INSTALL_DIR="$tmp/install-default-off" \
RAYU_INSTALL_CONVERSION_ID="$conversion_id" \
RAYU_SKIP_SERVER_RELOAD=1 \
INSTALL_TELEMETRY_LOG="$default_off_log" \
bash "$repo_dir/scripts/install.sh" >/dev/null
test ! -e "$default_off_log"

privacy_log="$tmp/privacy.jsonl"
PATH="$tmp/bin:$PATH" \
HOME="$tmp/home-private" \
RAYU_HOME="$tmp/home-private/.rayu" \
RAYU_INSTALL_DIR="$tmp/install-private" \
RAYU_INSTALL_CONVERSION_ID="$conversion_id" \
RAYU_TELEMETRY=1 \
RAYU_TELEMETRY_URL="https://telemetry.example.invalid" \
RAYU_SKIP_SERVER_RELOAD=1 \
RAYU_NO_TELEMETRY=1 \
INSTALL_TELEMETRY_LOG="$privacy_log" \
bash "$repo_dir/scripts/install.sh" >/dev/null
test ! -e "$privacy_log"
test ! -e "$tmp/home-private/.rayu/install_conversion_id"

# Termux regression: after installing glibc-repo, install.sh must explicitly refresh
# APT lists (`apt-get update`) before installing `glibc` + `gcc-libs-glibc` so Termux
# `pkg`'s 20-minute cache TTL does not cause `Unable to locate package glibc`.
termux_prefix="$tmp/termux-usr"
termux_bin="$tmp/termux-bin"
termux_log="$tmp/termux-pkg.log"
mkdir -p "$termux_prefix/etc/apt/sources.list.d" "$termux_bin"
cat > "$termux_bin/pkg" <<'EOF'
#!/usr/bin/env bash
printf 'pkg %s\n' "$*" >> "$TERMUX_TEST_LOG"
if [ "${TERMUX_FAIL_GLIBC_REPO:-0}" = "1" ] && printf '%s' "$*" | grep -q 'glibc-repo'; then
  echo "E: Unable to locate package glibc-repo" >&2
  exit 100
fi
if printf '%s' "$*" | grep -q 'glibc-repo'; then
  printf 'deb https://packages-cf.termux.dev/apt/termux-glibc/ glibc stable\n' > "$PREFIX/etc/apt/sources.list.d/glibc.list"
fi
EOF
cat > "$termux_bin/apt-get" <<'EOF'
#!/usr/bin/env bash
printf 'apt-get %s\n' "$*" >> "$TERMUX_TEST_LOG"
if [ "${1:-}" = "update" ]; then
  [ -f "$PREFIX/etc/apt/sources.list.d/glibc.list" ] && : > "$PREFIX/.glibc-indexed"
  exit 0
fi
if [ "${1:-}" = "install" ]; then
  if [ ! -f "$PREFIX/.glibc-indexed" ]; then
    echo "Error: Unable to locate package glibc" >&2
    exit 100
  fi
  mkdir -p "$PREFIX/glibc/lib"
  printf '#!/usr/bin/env bash\nexit 0\n' > "$PREFIX/glibc/lib/ld-linux-aarch64.so.1"
  chmod +x "$PREFIX/glibc/lib/ld-linux-aarch64.so.1"
  : > "$PREFIX/glibc/lib/libgcc_s.so.1"
fi
EOF
cat > "$termux_bin/patchelf" <<'EOF'
#!/usr/bin/env bash
printf 'patchelf %s\n' "$*" >> "$TERMUX_TEST_LOG"
EOF
chmod +x "$termux_bin/pkg" "$termux_bin/apt-get" "$termux_bin/patchelf"

PATH="$termux_bin:$tmp/bin:$PATH" \
HOME="$tmp/home-termux" \
PREFIX="$termux_prefix" \
TERMUX_VERSION="0.118.1" \
TERMUX_TEST_LOG="$termux_log" \
TEST_UNAME_S="Linux" \
TEST_UNAME_M="aarch64" \
TEST_CHECKSUM_ASSET="rayu-linux-aarch64.tar.gz" \
TEST_ARCHIVE_ARTIFACT="rayu-linux-aarch64" \
RAYU_HOME="$tmp/home-termux/.rayu" \
RAYU_INSTALL_DIR="$tmp/install-termux" \
RAYU_SKIP_SERVER_RELOAD=1 \
bash "$repo_dir/scripts/install.sh" >/dev/null

grep -q '^pkg install -y glibc-repo$' "$termux_log"
grep -q '^apt-get update$' "$termux_log"
grep -q '^apt-get install -y .*glibc gcc-libs-glibc patchelf$' "$termux_log"
grep -q '^patchelf --set-interpreter ' "$termux_log"

# Termux Play Store / missing glibc-repo regression: error must surface the cause and
# instruct users to install official F-Droid/GitHub Termux and include `apt update`.
termux_fail_prefix="$tmp/termux-fail-usr"
termux_fail_log="$tmp/termux-fail.log"
termux_fail_stderr="$tmp/termux-fail.err"
mkdir -p "$termux_fail_prefix/etc/apt/sources.list.d"
if PATH="$termux_bin:$tmp/bin:$PATH" \
  HOME="$tmp/home-termux-fail" \
  PREFIX="$termux_fail_prefix" \
  TERMUX_VERSION="0.118.1" \
  TERMUX_TEST_LOG="$termux_fail_log" \
  TERMUX_FAIL_GLIBC_REPO=1 \
  TEST_UNAME_S="Linux" \
  TEST_UNAME_M="aarch64" \
  TEST_CHECKSUM_ASSET="rayu-linux-aarch64.tar.gz" \
  TEST_ARCHIVE_ARTIFACT="rayu-linux-aarch64" \
  RAYU_HOME="$tmp/home-termux-fail/.rayu" \
  RAYU_INSTALL_DIR="$tmp/install-termux-fail" \
  RAYU_SKIP_SERVER_RELOAD=1 \
  bash "$repo_dir/scripts/install.sh" >/dev/null 2>"$termux_fail_stderr"; then
  echo "expected Termux missing glibc-repo install to fail" >&2
  exit 1
fi
grep -q 'Google Play Store' "$termux_fail_stderr"
grep -q 'apt update' "$termux_fail_stderr"

echo "installer conversion telemetry tests passed"
