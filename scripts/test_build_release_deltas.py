#!/usr/bin/env python3
"""Unit tests for scripts/build_release_deltas.py."""

from __future__ import annotations

import hashlib
import io
import os
import random
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import build_release_deltas as mod  # noqa: E402


def make_tar_gz(path: Path, files: dict[str, bytes]) -> None:
    with tarfile.open(path, "w:gz") as archive:
        for name, data in files.items():
            info = tarfile.TarInfo(name=name)
            info.size = len(data)
            info.mode = 0o755 if name.startswith("rayu") else 0o644
            archive.addfile(info, io.BytesIO(data))


class BuildReleaseDeltasTest(unittest.TestCase):
    def test_generates_zst_and_verified_delta_for_linux_and_windows(self) -> None:
        # Build realistic 512 KiB incompressible payloads where 98% of bytes are
        # shared with a small patch in the middle.
        rng = random.Random(42)
        shared_prefix = rng.randbytes(256 * 1024)
        shared_suffix = rng.randbytes(256 * 1024)
        old_payload = shared_prefix + rng.randbytes(4096) + shared_suffix
        new_payload = shared_prefix + rng.randbytes(4096) + shared_suffix
        notice = b"MIT License\n"

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            prev_dir = root / "prev"
            staging = root / "staging"
            prev_dir.mkdir()
            staging.mkdir()

            # Linux x86_64 uses wrapper + .bin payload
            make_tar_gz(
                prev_dir / "rayu-linux-x86_64.tar.gz",
                {
                    "rayu-linux-x86_64": b"#!/bin/sh\nexec rayu-linux-x86_64.bin \"$@\"\n",
                    "rayu-linux-x86_64.bin": old_payload,
                    "LICENSE": notice,
                },
            )
            make_tar_gz(
                staging / "rayu-linux-x86_64.tar.gz",
                {
                    "rayu-linux-x86_64": b"#!/bin/sh\nexec rayu-linux-x86_64.bin \"$@\"\n",
                    "rayu-linux-x86_64.bin": new_payload,
                    "LICENSE": notice,
                },
            )
            # Windows uses .exe payload
            make_tar_gz(
                prev_dir / "rayu-windows-x86_64.tar.gz",
                {"rayu-windows-x86_64.exe": old_payload, "LICENSE": notice},
            )
            make_tar_gz(
                staging / "rayu-windows-x86_64.tar.gz",
                {"rayu-windows-x86_64.exe": new_payload, "LICENSE": notice},
            )

            created = mod.build_for_staging(
                staging=staging,
                repo=None,
                prev_tag="v3.0.59",
                prev_dir=prev_dir,
                zstd_level=6,
                delta_level=6,
                window_log=22,
                max_delta_ratio=0.85,
            )

            zst_names = sorted(p.name for p in created["zst"])
            self.assertEqual(
                zst_names,
                [
                    "rayu-zst-linux-x86_64.tar.zst",
                    "rayu-zst-windows-x86_64.tar.zst",
                ],
            )
            base_sha16 = hashlib.sha256(old_payload).hexdigest()[:16]
            delta_names = sorted(p.name for p in created["delta"])
            self.assertEqual(
                delta_names,
                [
                    f"rayu-delta-linux-x86_64-from-3.0.59-{base_sha16}.tar.zst",
                    f"rayu-delta-windows-x86_64-from-3.0.59-{base_sha16}.tar.zst",
                ],
            )

            # Backward-compatibility check: neither zst nor delta names may
            # start with legacy `get_asset_name()` prefixes.
            legacy_prefixes = (
                "rayu-linux-x86_64",
                "rayu-linux-aarch64",
                "rayu-macos-x86_64",
                "rayu-macos-aarch64",
                "rayu-windows-x86_64.exe",
                "rayu-windows-aarch64.exe",
            )
            for path in created["zst"] + created["delta"]:
                self.assertTrue(path.name.startswith("rayu-"))
                for prefix in legacy_prefixes:
                    self.assertFalse(
                        path.name.startswith(prefix),
                        f"{path.name} must not match legacy prefix {prefix}",
                    )

            # Delta must be drastically smaller than full .tar.zst
            linux_zst = staging / "rayu-zst-linux-x86_64.tar.zst"
            linux_delta = (
                staging / f"rayu-delta-linux-x86_64-from-3.0.59-{base_sha16}.tar.zst"
            )
            self.assertLess(linux_delta.stat().st_size, linux_zst.stat().st_size // 5)

            # Decompressing delta with old_payload must reproduce the exact new tar!
            base_file = root / "base.bin"
            base_file.write_bytes(old_payload)
            reconstructed = subprocess.check_output(
                [
                    "zstd",
                    "-q",
                    "-d",
                    "--long=22",
                    "--patch-from",
                    str(base_file),
                    str(linux_delta),
                    "--stdout",
                ]
            )
            with tarfile.open(fileobj=io.BytesIO(reconstructed), mode="r:") as tar:
                self.assertEqual(
                    tar.extractfile("rayu-linux-x86_64.bin").read(), new_payload
                )
                self.assertEqual(tar.extractfile("LICENSE").read(), notice)

    def test_omits_delta_when_not_smaller_than_threshold(self) -> None:
        # Completely random bytes have no overlap with the base binary.
        old_payload = os.urandom(128 * 1024)
        new_payload = os.urandom(128 * 1024)

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            prev_dir = root / "prev"
            staging = root / "staging"
            prev_dir.mkdir()
            staging.mkdir()

            make_tar_gz(
                prev_dir / "rayu-macos-aarch64.tar.gz",
                {"rayu-macos-aarch64": old_payload},
            )
            make_tar_gz(
                staging / "rayu-macos-aarch64.tar.gz",
                {"rayu-macos-aarch64": new_payload},
            )

            created = mod.build_for_staging(
                staging=staging,
                repo=None,
                prev_tag="v3.0.59",
                prev_dir=prev_dir,
                zstd_level=6,
                delta_level=6,
                window_log=22,
                max_delta_ratio=0.85,
            )
            self.assertEqual(len(created["zst"]), 1)
            self.assertEqual(created["delta"], [])
            self.assertEqual(list(staging.glob("rayu-delta-*")), [])


if __name__ == "__main__":
    unittest.main()
