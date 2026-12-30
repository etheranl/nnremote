"""Unit tests for scripts/clean-debug-artifacts.py."""

from __future__ import annotations

import importlib.util
import os
import shutil
import tempfile
import unittest
from pathlib import Path

MODULE_PATH = Path(__file__).resolve().parent / "clean-debug-artifacts.py"
SPEC = importlib.util.spec_from_file_location("clean_debug_artifacts", MODULE_PATH)
assert SPEC and SPEC.loader
MOD = importlib.util.module_from_spec(SPEC)
import sys
sys.modules[SPEC.name] = MOD
SPEC.loader.exec_module(MOD)


def _write_aged(path: Path, content: bytes, mtime_sec: float, mode: int | None = None) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(content)
    if mode is not None:
        os.chmod(path, mode)
    os.utime(path, (mtime_sec, mtime_sec))


class CleanDebugArtifactsTests(unittest.TestCase):
    def _make_repo(self, cargo_toml: str = "[workspace]\nmembers = []\n") -> tuple[Path, Path]:
        base = Path(tempfile.mkdtemp(prefix="nnremote-clean-test-"))
        self.addCleanup(lambda: shutil.rmtree(base, ignore_errors=True))
        root = base / "repo"
        root.mkdir()
        (root / "Cargo.toml").write_text(cargo_toml, encoding="utf-8")
        return base, root

    def test_cli_arg_validation(self) -> None:
        args = MOD.parse_cli_args(["--level=2", "--apply"])
        self.assertEqual(args.level, 2)
        self.assertTrue(args.apply)
        with self.assertRaises(SystemExit):
            MOD.parse_cli_args(["--apply", "--dry-run"])
        with self.assertRaises(SystemExit):
            MOD.parse_cli_args(["--apply", "--check-budget"])
        with self.assertRaises(SystemExit):
            MOD.parse_cli_args(["--level=2", "--include-dist"])

    def test_active_process_detection(self) -> None:
        sample = "\n".join([
            "  100   1 /bin/zsh",
            "  200 100 python3 scripts/clean-debug-artifacts.py --apply",
            "  300   1 /home/dev/.rustup/bin/rust-analyzer",
            "  400 300 /home/dev/.cargo/bin/cargo test --workspace",
            "  500   1 /usr/bin/swift build --package-path apps/macos",
            "  600   1 /bin/bash ./apps/ios/build-ios.sh aarch64-apple-ios-sim debug",
        ])
        hits = MOD.parse_active_build_processes(sample, current_pid=200)
        self.assertEqual([h["pid"] for h in hits], [400, 500, 600])

    def test_safe_target_blocks_escapes_protected_and_symlinks(self) -> None:
        base, root = self._make_repo()
        outside = base / "outside.txt"
        outside.write_text("keep", encoding="utf-8")

        for rel in (".git", ".nnremote-dev/host", "crates/nn-core", "apps/macos/Sources", "apps/android/local.properties"):
            p = root / rel
            p.parent.mkdir(parents=True, exist_ok=True)
            if rel.endswith(".properties"):
                p.write_text("sdk.dir=/tmp\n", encoding="utf-8")
            else:
                p.mkdir(exist_ok=True)
            with self.assertRaises(RuntimeError):
                MOD.assert_safe_workspace_deletion_target(root, p)

        with self.assertRaises(RuntimeError):
            MOD.assert_safe_workspace_deletion_target(root, outside)

        link = root / "target/debug/deps/escape.o"
        link.parent.mkdir(parents=True, exist_ok=True)
        os.symlink(outside, link)
        with self.assertRaises(RuntimeError):
            MOD.assert_safe_workspace_deletion_target(root, link)

    def test_l1_prunes_multi_target_rcgu_staticlib_binary_inc_and_build(self) -> None:
        now = 1_800_000_000.0
        _, root = self._make_repo()

        # Host debug + iOS sim debug
        host_deps = root / "target/debug/deps"
        ios_deps = root / "target/aarch64-apple-ios-sim/debug/deps"
        host_inc = root / "target/debug/incremental"
        host_build = root / "target/debug/build"
        release_lib = root / "target/release/libnn_core.a"

        keep_o = host_deps / "nn_core-1111111111111111.cgu0.rcgu.o"
        stale_o = host_deps / "nn_core-1111111111111111.cgu1.rcgu.o"
        old_ios_o = ios_deps / "nn_core-0000000000000000.cgu0.rcgu.o"
        _write_aged(keep_o, b"x" * 4096, now - 10)
        _write_aged(stale_o, b"x" * 4096, now - 600)
        _write_aged(old_ios_o, b"x" * 4096, now - 30 * 3600)

        # Duplicate hashed staticlibs (keep newest, delete older)
        new_a = host_deps / "libnn_core-aaaaaaaaaaaaaaaa.a"
        old_a = host_deps / "libnn_core-bbbbbbbbbbbbbbbb.a"
        _write_aged(new_a, b"new-a", now - 10)
        _write_aged(old_a, b"old-a", now - 100)

        # Duplicate test binaries
        new_bin = host_deps / "nn_core-aaaaaaaaaaaaaaaa"
        old_bin = host_deps / "nn_core-bbbbbbbbbbbbbbbb"
        old_dep = host_deps / "nn_core-bbbbbbbbbbbbbbbb.d"
        _write_aged(new_bin, b"nb", now - 10, 0o755)
        _write_aged(old_bin, b"ob", now - 100, 0o755)
        _write_aged(old_dep, b"od", now - 100)

        # Incremental & build dirs
        _write_aged(host_inc / "nn_core-aaa111/s-1/dep.bin", b"new", now - 60)
        _write_aged(host_inc / "nn_core-bbb222/s-1/dep.bin", b"dup", now - 120)
        _write_aged(host_inc / "old_crate-ccc333/s-1/dep.bin", b"exp", now - 5 * 24 * 3600)
        _write_aged(host_build / "ring-1111111111111111/out/lib.a", b"n", now - 60)
        _write_aged(host_build / "ring-0000000000000000/out/lib.a", b"o", now - 600)
        _write_aged(release_lib, b"rel", now - 600)

        # Dry run touches nothing
        dry = MOD.run_debug_cleanup(root, level=1, apply=False, now_sec=now, detect_processes=lambda: [])
        self.assertEqual(dry["mode"], "dry-run")
        self.assertTrue(stale_o.exists())
        self.assertTrue(old_a.exists())

        # Apply cleans stale artifacts while preserving latest hot cache & release
        MOD.run_debug_cleanup(root, level=1, apply=True, now_sec=now, detect_processes=lambda: [])
        self.assertTrue(keep_o.exists())
        self.assertFalse(stale_o.exists())
        self.assertFalse(old_ios_o.exists())
        self.assertTrue(new_a.exists())
        self.assertFalse(old_a.exists())
        self.assertTrue(new_bin.exists())
        self.assertFalse(old_bin.exists())
        self.assertFalse(old_dep.exists())
        self.assertTrue((host_inc / "nn_core-aaa111").exists())
        self.assertFalse((host_inc / "nn_core-bbb222").exists())
        self.assertFalse((host_inc / "old_crate-ccc333").exists())
        self.assertTrue((host_build / "ring-1111111111111111").exists())
        self.assertFalse((host_build / "ring-0000000000000000").exists())
        self.assertTrue(release_lib.exists())

    def test_l1_clears_all_rcgu_when_dev_debug_is_zero(self) -> None:
        now = 1_800_000_000.0
        _, root = self._make_repo("[workspace]\n\n[profile.dev]\ndebug = 0\n")
        obj = root / "target/debug/deps/nn_core-1111111111111111.cgu0.rcgu.o"
        _write_aged(obj, b"o", now - 5)
        plan = MOD.plan_debug_cleanup(root, level=1, now_sec=now)
        self.assertTrue(plan["dev_debug_disabled"])
        self.assertEqual([a.rel_path for a in plan["actions"]], ["target/debug/deps/nn_core-1111111111111111.cgu0.rcgu.o"])

    def test_apply_aborts_when_active_build_detected(self) -> None:
        now = 1_800_000_000.0
        _, root = self._make_repo("[workspace]\n\n[profile.dev]\ndebug = 0\n")
        obj = root / "target/debug/deps/nn_core-1111111111111111.cgu0.rcgu.o"
        _write_aged(obj, b"o", now - 5)
        with self.assertRaises(RuntimeError):
            MOD.run_debug_cleanup(
                root,
                level=1,
                apply=True,
                now_sec=now,
                detect_processes=lambda: [{"pid": 9999, "command": "cargo build"}],
            )
        self.assertTrue(obj.exists())

    def test_l2_and_l3_preserve_release_dist_and_nnremote_dev(self) -> None:
        now = 1_800_000_000.0
        _, root = self._make_repo()
        _write_aged(root / "target/debug/nn-cli", b"d", now)
        _write_aged(root / "target/aarch64-apple-ios-sim/debug/libnn_core.a", b"i", now)
        _write_aged(root / "target/aarch64-apple-ios-sim/release/libnn_core.a", b"ir", now)
        _write_aged(root / "target/x86_64-pc-windows-msvc/debug/nn-cli.exe", b"w", now)
        _write_aged(root / "target/release/nn-cli", b"r", now)
        _write_aged(root / "apps/macos/.build/out/bin", b"s", now)
        _write_aged(root / "apps/macos/dist/NNRemote.app/bin", b"app", now)
        _write_aged(root / ".nnremote-dev/host/id", b"keep", now)

        calls: list[str | None] = []

        def fake_cargo(r: str, profile: str | None) -> None:
            calls.append(profile)
            if profile == "dev":
                shutil.rmtree(Path(r) / "target/debug", ignore_errors=True)
            elif profile is None:
                shutil.rmtree(Path(r) / "target", ignore_errors=True)

        MOD.run_debug_cleanup(root, level=2, apply=True, detect_processes=lambda: [], run_cargo_clean=fake_cargo)
        self.assertEqual(calls, ["dev"])
        self.assertFalse((root / "target/debug").exists())
        self.assertFalse((root / "target/aarch64-apple-ios-sim/debug").exists())
        self.assertTrue((root / "target/aarch64-apple-ios-sim/release/libnn_core.a").exists())
        self.assertFalse((root / "target/x86_64-pc-windows-msvc").exists())
        self.assertTrue((root / "target/release/nn-cli").exists())
        self.assertTrue((root / "apps/macos/.build/out/bin").exists())
        self.assertTrue((root / "apps/macos/dist/NNRemote.app/bin").exists())
        self.assertTrue((root / ".nnremote-dev/host/id").exists())

        MOD.run_debug_cleanup(root, level=3, apply=True, include_dist=False, detect_processes=lambda: [], run_cargo_clean=fake_cargo)
        self.assertEqual(calls, ["dev", None])
        self.assertFalse((root / "target").exists())
        self.assertFalse((root / "apps/macos/.build").exists())
        self.assertTrue((root / "apps/macos/dist/NNRemote.app/bin").exists())
        self.assertTrue((root / ".nnremote-dev/host/id").exists())

    def test_budget_recommendations(self) -> None:
        self.assertFalse(
            MOD.evaluate_budget_status({"target_bytes": 5 * MOD.GIB, "debug_bytes": 4 * MOD.GIB, "orphan_object_bytes": 0})["exceeded"]
        )
        self.assertEqual(
            MOD.evaluate_budget_status({"target_bytes": 8 * MOD.GIB, "debug_bytes": 7 * MOD.GIB, "orphan_object_bytes": 0})["recommended_level"],
            1,
        )
        self.assertEqual(
            MOD.evaluate_budget_status({"target_bytes": 16 * MOD.GIB, "debug_bytes": 15 * MOD.GIB, "orphan_object_bytes": 0})["recommended_level"],
            2,
        )
        self.assertEqual(
            MOD.evaluate_budget_status({"target_bytes": 16 * MOD.GIB, "debug_bytes": 8 * MOD.GIB, "orphan_object_bytes": 0})["recommended_level"],
            3,
        )


if __name__ == "__main__":
    unittest.main()
