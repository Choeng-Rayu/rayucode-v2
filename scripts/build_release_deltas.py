#!/usr/bin/env python3
"""Generate zstd full archives and incremental binary delta patches for releases.

For each `rayu-<platform>.tar.gz` in the staging directory:
1. Repacks the uncompressed tar stream into `rayu-zst-<platform>.tar.zst`
   (smaller than gzip and significantly faster to decompress).
2. When a previous release archive for the same platform is available, builds a
   zstd `--patch-from <prev_payload_binary>` delta archive targeting the new
   uncompressed tar stream:
       `rayu-delta-<platform>-from-<prev_ver>-<base_sha16>.tar.zst`
   The delta is round-trip verified against the uncompressed tar SHA-256 and
   retained only when it is meaningfully smaller than the full `.tar.zst`.

Naming note:
- Both `rayu-zst-*` and `rayu-delta-*` start with `rayu-` so existing
  `sha256sum rayu-*` and `gh release upload staging/rayu-*` steps include them.
- Neither starts with `rayu-<platform>` (e.g. `rayu-linux-x86_64`), so older
  installed `rayu` binaries using `name.starts_with(asset_name)` never pick
  a zstd or delta asset by mistake.
"""

from __future__ import annotations

import argparse
import gzip
import hashlib
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path

PLATFORMS = (
    "linux-x86_64",
    "linux-aarch64",
    "macos-aarch64",
    "macos-x86_64",
    "windows-x86_64",
    "windows-aarch64",
)

PLATFORM_ARCHIVE_RE = re.compile(r"^rayu-(.+)\.tar\.gz$")


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(4 * 1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def gunzip_to_tar(tar_gz: Path, out_tar: Path) -> str:
    digest = hashlib.sha256()
    with gzip.open(tar_gz, "rb") as src, out_tar.open("wb") as dst:
        for chunk in iter(lambda: src.read(4 * 1024 * 1024), b""):
            digest.update(chunk)
            dst.write(chunk)
    return digest.hexdigest()


def extract_payload_binary(tar_gz: Path, platform: str, dest: Path) -> Path | None:
    """Extract the main executable payload binary from a platform `.tar.gz`.

    Matches the file installed inside `~/.rayu/builds/versions/<ver>/`:
    - `linux-x86_64`: `rayu-linux-x86_64.bin` (falls back to `rayu-linux-x86_64`)
    - `windows-*`: `rayu-<platform>.exe`
    - other unix: `rayu-<platform>`
    """
    preferred_names = []
    if platform == "linux-x86_64":
        preferred_names.append(f"rayu-{platform}.bin")
    if platform.startswith("windows-"):
        preferred_names.append(f"rayu-{platform}.exe")
    else:
        preferred_names.append(f"rayu-{platform}")

    with tarfile.open(tar_gz, "r:gz") as archive:
        members_by_name = {
            m.name.removeprefix("./"): m for m in archive.getmembers() if m.isfile()
        }
        chosen = None
        for candidate in preferred_names:
            if candidate in members_by_name:
                chosen = members_by_name[candidate]
                break
        if chosen is None:
            return None
        extracted = archive.extractfile(chosen)
        if extracted is None:
            return None
        with extracted, dest.open("wb") as out:
            shutil.copyfileobj(extracted, out, length=4 * 1024 * 1024)
    return dest


def download_previous_archive(
    repo: str, prev_tag: str, asset_name: str, out_dir: Path
) -> Path | None:
    dest = out_dir / asset_name
    if dest.exists():
        return dest
    cmd = [
        "gh",
        "release",
        "download",
        prev_tag,
        "--repo",
        repo,
        "--pattern",
        asset_name,
        "--dir",
        str(out_dir),
    ]
    result = subprocess.run(cmd, capture_output=True, text=True)
    if result.returncode != 0 or not dest.is_file():
        print(
            f"[delta] skipping {asset_name} from {prev_tag}: "
            f"{(result.stderr or result.stdout).strip() or f'exit {result.returncode}'}",
            file=sys.stderr,
        )
        return None
    return dest


def verify_delta_roundtrip(
    base_binary: Path, delta_path: Path, expected_tar_sha256: str, window_log: int
) -> bool:
    proc = subprocess.Popen(
        [
            "zstd",
            "-q",
            "-d",
            f"--long={window_log}",
            "--patch-from",
            str(base_binary),
            str(delta_path),
            "--stdout",
        ],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    digest = hashlib.sha256()
    assert proc.stdout is not None
    for chunk in iter(lambda: proc.stdout.read(4 * 1024 * 1024), b""):
        digest.update(chunk)
    proc.stdout.close()
    stderr = proc.stderr.read().decode("utf-8", errors="replace") if proc.stderr else ""
    if proc.stderr is not None:
        proc.stderr.close()
    rc = proc.wait()
    if rc != 0:
        print(
            f"[delta] verification decode failed for {delta_path.name}: {stderr.strip()}",
            file=sys.stderr,
        )
        return False
    actual = digest.hexdigest()
    if actual != expected_tar_sha256:
        print(
            f"[delta] verification SHA-256 mismatch for {delta_path.name}: "
            f"expected {expected_tar_sha256}, got {actual}",
            file=sys.stderr,
        )
        return False
    return True


def build_for_staging(
    staging: Path,
    repo: str | None,
    prev_tag: str | None,
    prev_dir: Path | None,
    zstd_level: int,
    delta_level: int,
    window_log: int,
    max_delta_ratio: float,
) -> dict[str, list[Path]]:
    if not shutil.which("zstd"):
        raise RuntimeError("zstd binary not found in PATH")

    created: dict[str, list[Path]] = {"zst": [], "delta": []}
    prev_tag_clean = prev_tag.strip() if prev_tag and prev_tag.strip() else ""
    prev_ver = prev_tag_clean.lstrip("v")

    with tempfile.TemporaryDirectory(prefix="rayu-deltas-") as tmp_str:
        tmp = Path(tmp_str)
        dl_dir = tmp / "prev"
        dl_dir.mkdir(parents=True, exist_ok=True)

        for tar_gz in sorted(staging.glob("rayu-*.tar.gz")):
            match = PLATFORM_ARCHIVE_RE.match(tar_gz.name)
            if not match:
                continue
            platform = match.group(1)
            if platform not in PLATFORMS:
                continue

            new_tar = tmp / f"rayu-{platform}.tar"
            new_tar_sha = gunzip_to_tar(tar_gz, new_tar)

            full_zst = staging / f"rayu-zst-{platform}.tar.zst"
            subprocess.run(
                [
                    "zstd",
                    "-q",
                    "-f",
                    "--check",
                    "-T0",
                    f"-{zstd_level}",
                    str(new_tar),
                    "-o",
                    str(full_zst),
                ],
                check=True,
            )
            gz_size = tar_gz.stat().st_size
            zst_size = full_zst.stat().st_size
            print(
                f"[zst]   {full_zst.name}: {zst_size / 1048576:.2f} MiB "
                f"(vs {gz_size / 1048576:.2f} MiB .tar.gz, "
                f"{(1.0 - zst_size / max(gz_size, 1)) * 100:.1f}% smaller)"
            )
            created["zst"].append(full_zst)

            if not prev_ver:
                new_tar.unlink(missing_ok=True)
                continue

            prev_archive: Path | None = None
            if prev_dir is not None:
                candidate = prev_dir / tar_gz.name
                if candidate.is_file():
                    prev_archive = candidate
            elif repo:
                prev_archive = download_previous_archive(
                    repo, prev_tag_clean, tar_gz.name, dl_dir
                )

            if prev_archive is None:
                new_tar.unlink(missing_ok=True)
                continue

            prev_bin = tmp / f"prev-{platform}.bin"
            if extract_payload_binary(prev_archive, platform, prev_bin) is None:
                print(
                    f"[delta] could not locate payload binary in {prev_archive.name}; skipping",
                    file=sys.stderr,
                )
                new_tar.unlink(missing_ok=True)
                continue

            base_sha16 = sha256_file(prev_bin)[:16]
            delta_name = f"rayu-delta-{platform}-from-{prev_ver}-{base_sha16}.tar.zst"
            delta_path = staging / delta_name
            try:
                subprocess.run(
                    [
                        "zstd",
                        "-q",
                        "-f",
                        "--check",
                        f"--long={window_log}",
                        "--patch-from",
                        str(prev_bin),
                        "-T0",
                        f"-{delta_level}",
                        str(new_tar),
                        "-o",
                        str(delta_path),
                    ],
                    check=True,
                )
                delta_size = delta_path.stat().st_size
                if delta_size >= int(zst_size * max_delta_ratio):
                    print(
                        f"[delta] {delta_name}: {delta_size / 1048576:.2f} MiB "
                        f"(>= {max_delta_ratio:.0%} of full .tar.zst); omitting"
                    )
                    delta_path.unlink(missing_ok=True)
                elif not verify_delta_roundtrip(
                    prev_bin, delta_path, new_tar_sha, window_log
                ):
                    delta_path.unlink(missing_ok=True)
                else:
                    print(
                        f"[delta] {delta_name}: {delta_size / 1048576:.2f} MiB "
                        f"({(1.0 - delta_size / max(gz_size, 1)) * 100:.1f}% smaller than .tar.gz, "
                        f"{(1.0 - delta_size / max(zst_size, 1)) * 100:.1f}% smaller than .tar.zst)"
                    )
                    created["delta"].append(delta_path)
            except subprocess.CalledProcessError as exc:
                print(
                    f"[delta] failed generating {delta_name} (exit {exc.returncode}); skipping",
                    file=sys.stderr,
                )
                delta_path.unlink(missing_ok=True)
            finally:
                prev_bin.unlink(missing_ok=True)
                new_tar.unlink(missing_ok=True)

    return created


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--staging", type=Path, required=True)
    parser.add_argument("--repo", default=os.environ.get("GITHUB_REPOSITORY"))
    parser.add_argument("--prev-tag", default=os.environ.get("PREV_TAG", ""))
    parser.add_argument("--prev-dir", type=Path, default=None)
    parser.add_argument("--zstd-level", type=int, default=12)
    parser.add_argument("--delta-level", type=int, default=9)
    parser.add_argument("--window-log", type=int, default=28)
    parser.add_argument("--max-delta-ratio", type=float, default=0.85)
    args = parser.parse_args()

    build_for_staging(
        staging=args.staging,
        repo=args.repo,
        prev_tag=args.prev_tag,
        prev_dir=args.prev_dir,
        zstd_level=args.zstd_level,
        delta_level=args.delta_level,
        window_log=args.window_log,
        max_delta_ratio=args.max_delta_ratio,
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
