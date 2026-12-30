#!/usr/bin/env python3
"""Controlled multi-platform debug artifact cleanup for NNRemote.

Stdlib-only, default --dry-run, fail-closed on active builds and unsafe paths.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import stat
import subprocess
import sys
import time
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Callable, Iterable, Sequence

MIB = 1024 * 1024
GIB = 1024 * MIB

DEFAULT_BUDGETS = {
    "debug_bytes": 6 * GIB,
    "debug_hard_bytes": 10 * GIB,
    "target_bytes": 14 * GIB,
    "orphan_object_bytes": 500 * MIB,
    "object_max_age_sec": 24 * 3600,
    "object_batch_window_sec": 60,
    "incremental_max_age_sec": 3 * 24 * 3600,
}

NATIVE_BUILD_CACHE_DIRS = (
    "apps/macos/.build",
    "apps/ios/.build",
    "apps/ios/.build-ios",
    "apps/android/app/build",
    "apps/android/.gradle",
)

DIST_DIRS = (
    "apps/macos/dist",
    "apps/windows/dist",
)

PROTECTED_REPO_PREFIXES = (
    ".git",
    ".github",
    ".nnremote-dev",
    "crates",
    "assets",
    "deploy",
    "docs",
    "apps/macos/Sources",
    "apps/macos/Tests",
    "apps/ios/Sources",
    "apps/ios/Resources",
    "apps/android/app/src",
    "apps/android/local.properties",
    "apps/windows/src",
    "apps/windows/nn-win-platform",
    "apps/windows/installer",
    "apps/windows/resources",
)

ACTIVE_BUILD_EXECUTABLES = frozenset({
    "cargo",
    "rustc",
    "swift",
    "swiftc",
    "xcodebuild",
    "gradle",
    "dsymutil",
})
ACTIVE_BUILD_SCRIPT_RE = re.compile(
    r"(?:^|[/\s])(?:build|build-ios|package-app|build-android)\.sh\b"
)
RCGU_OBJECT_RE = re.compile(r"^([A-Za-z0-9_]+)(?:-([0-9a-f]{16}))?\..+\.rcgu\.o$")
HASHED_BINARY_RE = re.compile(r"^([A-Za-z0-9_]+)-([0-9a-f]{16})(?:\.exe)?$")
HASHED_STATICLIB_RE = re.compile(r"^(lib[A-Za-z0-9_]+)-([0-9a-f]{16})\.a$")
INCREMENTAL_DIR_RE = re.compile(r"^([A-Za-z0-9_]+)-([a-z0-9]+)$")
BUILD_DIR_RE = re.compile(r"^([A-Za-z0-9_-]+)-([0-9a-f]{16})$")
RESERVED_TARGET_SUBDIRS = frozenset({
    "debug",
    "release",
    "dev-debug",
    "doc",
    "package",
    "tmp",
})


@dataclass(frozen=True)
class CleanupAction:
    kind: str  # "remove-file" | "remove-dir" | "cargo-clean"
    category: str
    path: str
    rel_path: str
    bytes: int
    reason: str
    profile: str | None = None


def format_bytes(num_bytes: int) -> str:
    if num_bytes <= 0:
        return "0 B"
    if num_bytes >= GIB:
        return f"{num_bytes / GIB:.2f} GiB"
    if num_bytes >= MIB:
        return f"{num_bytes / MIB:.1f} MiB"
    if num_bytes >= 1024:
        return f"{num_bytes / 1024:.1f} KiB"
    return f"{num_bytes} B"


def _disk_bytes(st: os.stat_result) -> int:
    if st.st_size == 0:
        return 0
    blocks = getattr(st, "st_blocks", 0)
    if blocks and blocks > 0:
        return blocks * 512
    return st.st_size


def _is_inside(parent: str, target: str) -> bool:
    return target == parent or target.startswith(parent + os.sep)


def _ordinary_dir(path: str, label: str) -> os.stat_result | None:
    try:
        st = os.lstat(path)
    except FileNotFoundError:
        return None
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISDIR(st.st_mode):
        raise RuntimeError(f"{label} is a symlink or non-directory: {path}")
    return st


def assert_workspace_root(root_dir: str | Path) -> str:
    abs_root = os.path.abspath(str(root_dir))
    try:
        st = os.lstat(abs_root)
    except FileNotFoundError as exc:
        raise RuntimeError(f"Workspace root does not exist: {abs_root}") from exc
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISDIR(st.st_mode):
        raise RuntimeError(f"Workspace root must be an ordinary directory: {abs_root}")
    real_root = os.path.realpath(abs_root)
    cargo_toml = os.path.join(real_root, "Cargo.toml")
    try:
        mst = os.lstat(cargo_toml)
    except FileNotFoundError as exc:
        raise RuntimeError(f"Not a Rust workspace root (missing Cargo.toml): {real_root}") from exc
    if stat.S_ISLNK(mst.st_mode) or not stat.S_ISREG(mst.st_mode):
        raise RuntimeError(f"Cargo.toml must be an ordinary file: {cargo_toml}")
    return real_root


def assert_safe_workspace_deletion_target(
    workspace_root: str | Path, target_path: str | Path
) -> tuple[str, str, os.stat_result | None]:
    """Ensure target stays strictly inside workspace_root with no symlink escape or protected hit."""
    resolved_root = os.path.abspath(str(workspace_root))
    real_root = os.path.realpath(resolved_root)
    resolved_target = os.path.abspath(str(target_path))
    base_root = real_root if _is_inside(real_root, resolved_target) else resolved_root
    if not _is_inside(base_root, resolved_target) or resolved_target == base_root:
        raise RuntimeError(f"Refusing path outside workspace: {target_path}")
    rel = os.path.relpath(resolved_target, base_root)
    rel_posix = rel.replace(os.sep, "/")
    if not rel_posix or rel_posix.startswith("..") or rel_posix.startswith("/"):
        raise RuntimeError(f"Refusing invalid relative path: {target_path}")
    canonical_target = os.path.join(real_root, *rel_posix.split("/"))
    for prefix in PROTECTED_REPO_PREFIXES:
        if rel_posix == prefix or rel_posix.startswith(prefix + "/"):
            raise RuntimeError(f"Refusing protected path: {rel_posix}")
    parent_dir = os.path.dirname(canonical_target)
    parent_real = os.path.realpath(parent_dir)
    if not _is_inside(real_root, parent_real):
        raise RuntimeError(f"Parent directory escapes workspace: {rel_posix}")
    expected_parent_rel = os.path.relpath(parent_dir, real_root).replace(os.sep, "/")
    actual_parent_rel = os.path.relpath(parent_real, real_root).replace(os.sep, "/")
    if expected_parent_rel != actual_parent_rel:
        raise RuntimeError(f"Parent path contains symlink: {rel_posix}")
    try:
        st = os.lstat(canonical_target)
    except FileNotFoundError:
        st = None
    if st is not None and stat.S_ISLNK(st.st_mode):
        raise RuntimeError(f"Refusing to delete symlink: {rel_posix}")
    return canonical_target, rel_posix, st


def parse_active_build_processes(
    ps_output: str, current_pid: int | None = None
) -> list[dict[str, object]]:
    pid_self = os.getpid() if current_pid is None else current_pid
    rows: list[tuple[int, int, str]] = []
    for raw in ps_output.splitlines():
        line = raw.strip()
        if not line:
            continue
        m = re.match(r"^(\d+)\s+(\d+)\s+(.+)$", line)
        if not m:
            continue
        rows.append((int(m.group(1)), int(m.group(2)), m.group(3)))
    by_pid = {pid: (ppid, cmd) for pid, ppid, cmd in rows}
    excluded = {pid_self}
    cursor = pid_self
    for _ in range(64):
        if cursor not in by_pid:
            break
        ppid, _ = by_pid[cursor]
        if ppid <= 1 or ppid in excluded:
            break
        excluded.add(ppid)
        cursor = ppid
    active: list[dict[str, object]] = []
    for pid, _ppid, cmd in rows:
        if pid in excluded:
            continue
        if "clean-debug-artifacts.py" in cmd or "test_clean_debug_artifacts.py" in cmd:
            continue
        tokens = cmd.strip().split()
        exe = os.path.basename(tokens[0]).lower() if tokens else ""
        if exe in ACTIVE_BUILD_EXECUTABLES or ACTIVE_BUILD_SCRIPT_RE.search(cmd):
            active.append({"pid": pid, "command": cmd[:160]})
    return active


def detect_active_build_processes(
    current_pid: int | None = None,
) -> list[dict[str, object]]:
    if os.name == "nt":
        return []
    proc = subprocess.run(
        ["/bin/ps", "-axo", "pid=,ppid=,command="],
        capture_output=True,
        text=True,
        timeout=10,
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError("Failed to inspect active build processes (fail-closed)")
    return parse_active_build_processes(proc.stdout, current_pid=current_pid)


def measure_tree(
    target_path: str, seen_inodes: set[tuple[int, int]] | None = None
) -> tuple[int, int, float]:
    """Return (dedup_disk_bytes, file_count, latest_file_mtime_sec) without following symlinks."""
    if seen_inodes is None:
        seen_inodes = set()
    try:
        st = os.lstat(target_path)
    except FileNotFoundError:
        return (0, 0, 0.0)
    if stat.S_ISLNK(st.st_mode):
        return (0, 0, 0.0)
    if stat.S_ISREG(st.st_mode):
        key = (st.st_dev, st.st_ino)
        size = 0 if key in seen_inodes else _disk_bytes(st)
        seen_inodes.add(key)
        return (size, 1, st.st_mtime)
    if not stat.S_ISDIR(st.st_mode):
        return (0, 0, st.st_mtime)

    total_bytes = 0
    total_files = 0
    latest_file_mtime = 0.0
    stack = [target_path]
    while stack:
        current = stack.pop()
        try:
            with os.scandir(current) as it:
                for entry in it:
                    try:
                        est = entry.stat(follow_symlinks=False)
                    except FileNotFoundError:
                        continue
                    if stat.S_ISLNK(est.st_mode):
                        continue
                    if stat.S_ISDIR(est.st_mode):
                        stack.append(entry.path)
                    elif stat.S_ISREG(est.st_mode):
                        total_files += 1
                        if est.st_mtime > latest_file_mtime:
                            latest_file_mtime = est.st_mtime
                        key = (est.st_dev, est.st_ino)
                        if key not in seen_inodes:
                            seen_inodes.add(key)
                            total_bytes += _disk_bytes(est)
        except FileNotFoundError:
            continue
    return (total_bytes, total_files, latest_file_mtime if total_files > 0 else st.st_mtime)


def is_dev_debug_disabled(real_root: str) -> bool:
    cargo_toml = os.path.join(real_root, "Cargo.toml")
    try:
        text = Path(cargo_toml).read_text(encoding="utf-8")
    except OSError:
        return False
    in_dev = False
    for raw in text.splitlines():
        line = raw.split("#", 1)[0].strip()
        if not line:
            continue
        if line.startswith("["):
            in_dev = line == "[profile.dev]"
            continue
        if in_dev and re.match(r'^debug\s*=\s*(?:0|false|"none")$', line):
            return True
    return False


def discover_profile_dirs(real_root: str, profile_dir_name: str) -> list[str]:
    """Return host target/<profile_dir_name> plus any cross-target target/<triple>/<profile_dir_name>."""
    target_root = os.path.join(real_root, "target")
    if _ordinary_dir(target_root, "target") is None:
        return []
    found: list[str] = []
    host_dir = os.path.join(target_root, profile_dir_name)
    if _ordinary_dir(host_dir, f"target/{profile_dir_name}") is not None:
        found.append(host_dir)
    for entry in sorted(os.scandir(target_root), key=lambda e: e.name):
        if entry.is_symlink() or not entry.is_dir():
            continue
        if entry.name in RESERVED_TARGET_SUBDIRS or entry.name.startswith("."):
            continue
        cross_dir = os.path.join(entry.path, profile_dir_name)
        if _ordinary_dir(cross_dir, f"target/{entry.name}/{profile_dir_name}") is not None:
            found.append(cross_dir)
    return found


def collect_workspace_stats(real_root: str) -> dict[str, int]:
    target_root = os.path.join(real_root, "target")
    target_bytes, _, _ = measure_tree(target_root)

    debug_dirs = discover_profile_dirs(real_root, "debug")
    dev_debug_dirs = discover_profile_dirs(real_root, "dev-debug")
    release_dirs = discover_profile_dirs(real_root, "release")

    seen_debug: set[tuple[int, int]] = set()
    debug_bytes = 0
    orphan_obj_bytes = 0
    orphan_obj_files = 0
    seen_obj: set[tuple[int, int]] = set()
    for d in debug_dirs:
        b, _, _ = measure_tree(d, seen_debug)
        debug_bytes += b
        deps = os.path.join(d, "deps")
        if _ordinary_dir(deps, deps) is None:
            continue
        with os.scandir(deps) as it:
            for entry in it:
                if entry.is_symlink() or not entry.is_file() or not RCGU_OBJECT_RE.match(entry.name):
                    continue
                try:
                    st = entry.stat(follow_symlinks=False)
                except FileNotFoundError:
                    continue
                orphan_obj_files += 1
                key = (st.st_dev, st.st_ino)
                if key not in seen_obj:
                    seen_obj.add(key)
                    orphan_obj_bytes += _disk_bytes(st)

    seen_dev_debug: set[tuple[int, int]] = set()
    dev_debug_bytes = sum(measure_tree(d, seen_dev_debug)[0] for d in dev_debug_dirs)

    seen_release: set[tuple[int, int]] = set()
    release_bytes = sum(measure_tree(d, seen_release)[0] for d in release_dirs)

    native_cache_bytes = sum(
        measure_tree(os.path.join(real_root, rel))[0] for rel in NATIVE_BUILD_CACHE_DIRS
    )
    dist_bytes = sum(measure_tree(os.path.join(real_root, rel))[0] for rel in DIST_DIRS)

    return {
        "target_bytes": target_bytes,
        "debug_bytes": debug_bytes,
        "dev_debug_bytes": dev_debug_bytes,
        "release_bytes": release_bytes,
        "orphan_object_bytes": orphan_obj_bytes,
        "orphan_object_files": orphan_obj_files,
        "native_cache_bytes": native_cache_bytes,
        "dist_bytes": dist_bytes,
        "debug_profile_dirs": len(debug_dirs),
    }


def evaluate_budget_status(
    stats: dict[str, int], budgets: dict[str, int] = DEFAULT_BUDGETS
) -> dict[str, object]:
    reasons: list[str] = []
    recommended_level: int | None = None
    non_debug_bytes = max(0, stats["target_bytes"] - stats["debug_bytes"])

    if stats["target_bytes"] > budgets["target_bytes"]:
        reasons.append(
            f"target/ uses {format_bytes(stats['target_bytes'])} (> {format_bytes(budgets['target_bytes'])})"
        )
        recommended_level = 3 if non_debug_bytes >= budgets["debug_bytes"] else 2
    if stats["debug_bytes"] > budgets["debug_hard_bytes"]:
        reasons.append(
            f"debug targets use {format_bytes(stats['debug_bytes'])} (> L2 {format_bytes(budgets['debug_hard_bytes'])})"
        )
        recommended_level = recommended_level or 2
    elif stats["debug_bytes"] > budgets["debug_bytes"]:
        reasons.append(
            f"debug targets use {format_bytes(stats['debug_bytes'])} (> L1 {format_bytes(budgets['debug_bytes'])})"
        )
        recommended_level = recommended_level or 1
    if stats["orphan_object_bytes"] > budgets["orphan_object_bytes"]:
        reasons.append(
            f"deps/*.rcgu.o uses {format_bytes(stats['orphan_object_bytes'])} (> {format_bytes(budgets['orphan_object_bytes'])})"
        )
        recommended_level = recommended_level or 1

    return {
        "exceeded": len(reasons) > 0,
        "recommended_level": recommended_level,
        "reasons": reasons,
    }


def _plan_level1_for_debug_dir(
    real_root: str,
    debug_dir: str,
    now_sec: float,
    budgets: dict[str, int],
    dev_debug_disabled: bool,
    counted_rcgu_inodes: set[tuple[int, int]],
) -> list[CleanupAction]:
    actions: list[CleanupAction] = []
    deps_dir = os.path.join(debug_dir, "deps")
    inc_dir = os.path.join(debug_dir, "incremental")
    build_dir = os.path.join(debug_dir, "build")

    if _ordinary_dir(deps_dir, deps_dir) is not None:
        entries = list(os.scandir(deps_dir))
        entry_names = {e.name for e in entries}
        rcgu_by_crate: dict[str, dict[str, list[tuple[str, str, float, int, tuple[int, int]]]]] = {}
        bins_by_crate: dict[str, list[tuple[str, str, str, str, float, int]]] = {}
        staticlibs_by_crate: dict[str, list[tuple[str, str, str, float, int]]] = {}

        for entry in entries:
            if entry.is_symlink() or not entry.is_file():
                continue
            try:
                st = entry.stat(follow_symlinks=False)
            except FileNotFoundError:
                continue
            rel_path = os.path.relpath(entry.path, real_root).replace(os.sep, "/")

            m_rcgu = RCGU_OBJECT_RE.match(entry.name)
            if m_rcgu:
                crate = m_rcgu.group(1)
                hkey = m_rcgu.group(2) or ""
                rcgu_by_crate.setdefault(crate, {}).setdefault(hkey, []).append(
                    (entry.path, rel_path, st.st_mtime, _disk_bytes(st), (st.st_dev, st.st_ino))
                )
                continue

            m_lib = HASHED_STATICLIB_RE.match(entry.name)
            if m_lib:
                crate = m_lib.group(1)
                staticlibs_by_crate.setdefault(crate, []).append(
                    (entry.name, entry.path, rel_path, st.st_mtime, _disk_bytes(st))
                )
                continue

            m_bin = HASHED_BINARY_RE.match(entry.name)
            if m_bin and (entry.name.endswith(".exe") or (st.st_mode & 0o111) != 0):
                crate = m_bin.group(1)
                stem = f"{m_bin.group(1)}-{m_bin.group(2)}"
                bins_by_crate.setdefault(crate, []).append(
                    (entry.name, stem, entry.path, rel_path, st.st_mtime, _disk_bytes(st))
                )

        for by_hash in rcgu_by_crate.values():
            newest_hash = max(by_hash, key=lambda h: max(item[2] for item in by_hash[h]))
            for hkey, files in by_hash.items():
                group_max = max(item[2] for item in files)
                for path, rel_path, mtime, nbytes, ikey in files:
                    is_stale = (
                        dev_debug_disabled
                        or hkey != newest_hash
                        or (group_max - mtime) > budgets["object_batch_window_sec"]
                        or (now_sec - mtime) > budgets["object_max_age_sec"]
                    )
                    if not is_stale:
                        continue
                    counted = 0 if ikey in counted_rcgu_inodes else nbytes
                    counted_rcgu_inodes.add(ikey)
                    actions.append(
                        CleanupAction(
                            kind="remove-file",
                            category="orphan-rcgu-o",
                            path=path,
                            rel_path=rel_path,
                            bytes=counted,
                            reason="legacy .rcgu.o with debug=0"
                            if dev_debug_disabled
                            else "stale orphan .rcgu.o",
                        )
                    )

        for items in staticlibs_by_crate.values():
            if len(items) <= 1:
                continue
            items.sort(key=lambda x: (x[3], x[0]), reverse=True)
            for _name, path, rel_path, _mtime, nbytes in items[1:]:
                actions.append(
                    CleanupAction(
                        kind="remove-file",
                        category="stale-staticlib",
                        path=path,
                        rel_path=rel_path,
                        bytes=nbytes,
                        reason="superseded staticlib hash",
                    )
                )

        for items in bins_by_crate.values():
            if len(items) <= 1:
                continue
            items.sort(key=lambda x: (x[4], x[0]), reverse=True)
            for _name, stem, path, rel_path, _mtime, nbytes in items[1:]:
                actions.append(
                    CleanupAction(
                        kind="remove-file",
                        category="stale-test-binary",
                        path=path,
                        rel_path=rel_path,
                        bytes=nbytes,
                        reason="superseded executable hash",
                    )
                )
                dep_name = f"{stem}.d"
                if dep_name in entry_names:
                    dep_path = os.path.join(deps_dir, dep_name)
                    try:
                        dst = os.lstat(dep_path)
                    except FileNotFoundError:
                        dst = None
                    if dst is not None and stat.S_ISREG(dst.st_mode):
                        actions.append(
                            CleanupAction(
                                kind="remove-file",
                                category="stale-test-binary",
                                path=dep_path,
                                rel_path=os.path.relpath(dep_path, real_root).replace(os.sep, "/"),
                                bytes=_disk_bytes(dst),
                                reason="companion .d for superseded binary",
                            )
                        )
                dsym_name = f"{stem}.dSYM"
                if dsym_name in entry_names:
                    dsym_path = os.path.join(deps_dir, dsym_name)
                    if _ordinary_dir(dsym_path, dsym_name) is not None:
                        dsym_bytes, _, _ = measure_tree(dsym_path)
                        actions.append(
                            CleanupAction(
                                kind="remove-dir",
                                category="stale-test-binary",
                                path=dsym_path,
                                rel_path=os.path.relpath(dsym_path, real_root).replace(os.sep, "/"),
                                bytes=dsym_bytes,
                                reason="companion .dSYM for superseded binary",
                            )
                        )

    if _ordinary_dir(inc_dir, inc_dir) is not None:
        by_crate: dict[str, list[tuple[str, str, str, int, float]]] = {}
        for entry in os.scandir(inc_dir):
            if entry.is_symlink() or not entry.is_dir():
                continue
            m = INCREMENTAL_DIR_RE.match(entry.name)
            if not m:
                continue
            nbytes, _, latest_mtime = measure_tree(entry.path)
            rel_path = os.path.relpath(entry.path, real_root).replace(os.sep, "/")
            by_crate.setdefault(m.group(1), []).append(
                (entry.name, entry.path, rel_path, nbytes, latest_mtime)
            )
        for dirs in by_crate.values():
            dirs.sort(key=lambda x: (x[4], x[0]), reverse=True)
            for idx, (_name, path, rel_path, nbytes, latest_mtime) in enumerate(dirs):
                expired = (now_sec - latest_mtime) > budgets["incremental_max_age_sec"]
                if idx == 0 and not expired:
                    continue
                actions.append(
                    CleanupAction(
                        kind="remove-dir",
                        category="stale-incremental",
                        path=path,
                        rel_path=rel_path,
                        bytes=nbytes,
                        reason="duplicate incremental dir" if idx > 0 else "expired incremental dir (>3d)",
                    )
                )

    if _ordinary_dir(build_dir, build_dir) is not None:
        by_crate_b: dict[str, list[tuple[str, str, str, int, float]]] = {}
        for entry in os.scandir(build_dir):
            if entry.is_symlink() or not entry.is_dir():
                continue
            m = BUILD_DIR_RE.match(entry.name)
            if not m:
                continue
            nbytes, _, latest_mtime = measure_tree(entry.path)
            rel_path = os.path.relpath(entry.path, real_root).replace(os.sep, "/")
            by_crate_b.setdefault(m.group(1), []).append(
                (entry.name, entry.path, rel_path, nbytes, latest_mtime)
            )
        for dirs in by_crate_b.values():
            if len(dirs) <= 1:
                continue
            dirs.sort(key=lambda x: (x[4], x[0]), reverse=True)
            for _name, path, rel_path, nbytes, _latest_mtime in dirs[1:]:
                actions.append(
                    CleanupAction(
                        kind="remove-dir",
                        category="stale-build-script",
                        path=path,
                        rel_path=rel_path,
                        bytes=nbytes,
                        reason="superseded build-script hash",
                    )
                )

    return actions


def plan_debug_cleanup(
    root_dir: str | Path,
    level: int = 1,
    include_dist: bool = False,
    now_sec: float | None = None,
    budgets: dict[str, int] = DEFAULT_BUDGETS,
) -> dict[str, object]:
    if level not in (1, 2, 3):
        raise ValueError(f"Invalid level: {level} (expected 1, 2, or 3)")
    if include_dist and level != 3:
        raise ValueError("--include-dist is only allowed with --level=3")
    real_root = assert_workspace_root(root_dir)
    now = time.time() if now_sec is None else now_sec
    stats = collect_workspace_stats(real_root)
    dev_disabled = is_dev_debug_disabled(real_root)
    budget = evaluate_budget_status(stats, budgets)
    actions: list[CleanupAction] = []
    hints: list[str] = []

    if level == 1:
        counted_rcgu: set[tuple[int, int]] = set()
        for debug_dir in discover_profile_dirs(real_root, "debug"):
            actions.extend(
                _plan_level1_for_debug_dir(
                    real_root, debug_dir, now, budgets, dev_disabled, counted_rcgu
                )
            )
    elif level == 2:
        host_debug = os.path.join(real_root, "target", "debug")
        if _ordinary_dir(host_debug, "target/debug") is not None:
            host_bytes, _, _ = measure_tree(host_debug)
            actions.append(
                CleanupAction(
                    kind="cargo-clean",
                    category="cargo-dev",
                    profile="dev",
                    path=host_debug,
                    rel_path="target/debug",
                    bytes=host_bytes,
                    reason="cargo clean --locked --profile dev (preserves release)",
                )
            )
        for debug_dir in discover_profile_dirs(real_root, "debug"):
            if os.path.abspath(debug_dir) == os.path.abspath(host_debug):
                continue
            rel_path = os.path.relpath(debug_dir, real_root).replace(os.sep, "/")
            nbytes, _, _ = measure_tree(debug_dir)
            actions.append(
                CleanupAction(
                    kind="remove-dir",
                    category="cargo-cross-dev",
                    path=debug_dir,
                    rel_path=rel_path,
                    bytes=nbytes,
                    reason="cross-target debug dir (cargo clean --profile dev only cleans host)",
                )
            )
        host_dev_debug = os.path.join(real_root, "target", "dev-debug")
        if _ordinary_dir(host_dev_debug, "target/dev-debug") is not None:
            dd_bytes, _, _ = measure_tree(host_dev_debug)
            actions.append(
                CleanupAction(
                    kind="cargo-clean",
                    category="cargo-dev-debug",
                    profile="dev-debug",
                    path=host_dev_debug,
                    rel_path="target/dev-debug",
                    bytes=dd_bytes,
                    reason="cargo clean --locked --profile dev-debug",
                )
            )
        for dd_dir in discover_profile_dirs(real_root, "dev-debug"):
            if os.path.abspath(dd_dir) == os.path.abspath(host_dev_debug):
                continue
            rel_path = os.path.relpath(dd_dir, real_root).replace(os.sep, "/")
            nbytes, _, _ = measure_tree(dd_dir)
            actions.append(
                CleanupAction(
                    kind="remove-dir",
                    category="cargo-cross-dev-debug",
                    path=dd_dir,
                    rel_path=rel_path,
                    bytes=nbytes,
                    reason="cross-target dev-debug dir",
                )
            )
    else:
        target_root = os.path.join(real_root, "target")
        if _ordinary_dir(target_root, "target") is not None:
            actions.append(
                CleanupAction(
                    kind="cargo-clean",
                    category="cargo-all",
                    profile=None,
                    path=target_root,
                    rel_path="target",
                    bytes=stats["target_bytes"],
                    reason="cargo clean --locked (all profiles and targets)",
                )
            )
        for rel in NATIVE_BUILD_CACHE_DIRS:
            full = os.path.join(real_root, rel)
            if _ordinary_dir(full, rel) is not None:
                nbytes, _, _ = measure_tree(full)
                actions.append(
                    CleanupAction(
                        kind="remove-dir",
                        category="native-build-cache",
                        path=full,
                        rel_path=rel,
                        bytes=nbytes,
                        reason="regenerable Swift/iOS/Android build cache",
                    )
                )
        if include_dist:
            for rel in DIST_DIRS:
                full = os.path.join(real_root, rel)
                if _ordinary_dir(full, rel) is not None:
                    nbytes, _, _ = measure_tree(full)
                    actions.append(
                        CleanupAction(
                            kind="remove-dir",
                            category="packaged-dist",
                            path=full,
                            rel_path=rel,
                            bytes=nbytes,
                            reason="packaged dist removed via --include-dist",
                        )
                    )

    if stats["native_cache_bytes"] > 0 and level < 3:
        hints.append(
            f"Native Swift/iOS/Android build caches use {format_bytes(stats['native_cache_bytes'])} (cleaned in --level=3)."
        )
    if stats["dist_bytes"] > 0 and not (level == 3 and include_dist):
        hints.append(
            f"Packaged app dist dirs use {format_bytes(stats['dist_bytes'])} (preserved; pass --level=3 --include-dist to remove)."
        )

    for action in actions:
        assert_safe_workspace_deletion_target(real_root, action.path)
    actions.sort(key=lambda item: item.rel_path)

    return {
        "root": real_root,
        "level": level,
        "dev_debug_disabled": dev_disabled,
        "stats": stats,
        "budget": budget,
        "actions": actions,
        "total_reclaim_bytes": sum(a.bytes for a in actions),
        "hints": hints,
    }


def default_run_cargo_clean(root: str, profile: str | None) -> None:
    args = ["cargo", "clean", "--locked"]
    if profile:
        args.extend(["--profile", profile])
    proc = subprocess.run(
        args,
        cwd=root,
        capture_output=True,
        text=True,
        timeout=300,
        check=False,
    )
    if proc.returncode != 0:
        detail = (proc.stderr or proc.stdout).strip()[:240]
        raise RuntimeError(f"{' '.join(args)} failed: {detail}")


def run_debug_cleanup(
    root_dir: str | Path,
    level: int = 1,
    apply: bool = False,
    check_budget: bool = False,
    include_dist: bool = False,
    now_sec: float | None = None,
    budgets: dict[str, int] = DEFAULT_BUDGETS,
    detect_processes: Callable[[], list[dict[str, object]]] = detect_active_build_processes,
    run_cargo_clean: Callable[[str, str | None], None] = default_run_cargo_clean,
) -> dict[str, object]:
    plan = plan_debug_cleanup(
        root_dir=root_dir,
        level=level,
        include_dist=include_dist,
        now_sec=now_sec,
        budgets=budgets,
    )
    active = detect_processes()

    if check_budget:
        return {**plan, "mode": "check-budget", "active_processes": active, "executed_actions": 0, "after_stats": plan["stats"]}
    if not apply:
        return {**plan, "mode": "dry-run", "active_processes": active, "executed_actions": 0, "after_stats": plan["stats"]}
    if active:
        summary = "; ".join(f"PID {p['pid']}: {p['command']}" for p in active)
        raise RuntimeError(f"Active build process detected, aborting cleanup (fail-closed): {summary}")

    executed = 0
    for action in plan["actions"]:
        canonical, _rel, st = assert_safe_workspace_deletion_target(plan["root"], action.path)
        if st is None:
            continue
        if action.kind == "cargo-clean":
            run_cargo_clean(plan["root"], action.profile)
            executed += 1
        elif action.kind == "remove-file":
            try:
                os.unlink(canonical)
            except FileNotFoundError:
                pass
            executed += 1
        elif action.kind == "remove-dir":
            shutil.rmtree(canonical)
            executed += 1
            if action.category in ("cargo-cross-dev", "cargo-cross-dev-debug"):
                parent = os.path.dirname(canonical)
                try:
                    os.rmdir(parent)
                except OSError:
                    pass

    after_stats = collect_workspace_stats(plan["root"])
    return {
        **plan,
        "mode": "apply",
        "active_processes": active,
        "executed_actions": executed,
        "after_stats": after_stats,
    }


def _summarize_categories(actions: Iterable[CleanupAction]) -> list[tuple[str, int, int]]:
    totals: dict[str, list[int]] = {}
    for a in actions:
        cur = totals.setdefault(a.category, [0, 0])
        cur[0] += 1
        cur[1] += a.bytes
    return sorted(((k, v[0], v[1]) for k, v in totals.items()), key=lambda item: -item[2])


def format_text_report(result: dict[str, object]) -> str:
    stats = result["stats"]
    budget = result["budget"]
    mode_labels = {
        "apply": "APPLIED",
        "check-budget": "BUDGET CHECK (read-only)",
        "dry-run": "DRY RUN (no files deleted)",
    }
    lines = [
        f"NNRemote Debug Artifact Cleanup — L{result['level']} ({mode_labels[result['mode']]})",
        (
            f"Current: target={format_bytes(stats['target_bytes'])} | "
            f"debug({stats['debug_profile_dirs']} dirs)={format_bytes(stats['debug_bytes'])} | "
            f"release={format_bytes(stats['release_bytes'])} | "
            f"deps/*.rcgu.o={format_bytes(stats['orphan_object_bytes'])} ({stats['orphan_object_files']} files)"
        ),
    ]
    if budget["exceeded"]:
        lines.append("Budget warning: " + "; ".join(budget["reasons"]))
        lines.append(
            f"Recommended: python3 scripts/clean-debug-artifacts.py --level={budget['recommended_level']} --apply"
        )
    else:
        lines.append("Budget status: OK (within thresholds).")

    if result["active_processes"]:
        lines.append(
            f"Warning: {len(result['active_processes'])} active build process(es) detected (--apply will abort)."
        )

    if result["mode"] != "check-budget":
        cats = _summarize_categories(result["actions"])
        if not cats:
            lines.append(f"L{result['level']}: nothing to clean.")
        else:
            lines.append(
                f"L{result['level']}: {len(result['actions'])} item(s), est. reclaim {format_bytes(result['total_reclaim_bytes'])}:"
            )
            for cat, cnt, nbytes in cats:
                lines.append(f"  - {cat}: {cnt} item(s) ({format_bytes(nbytes)})")

    if result["mode"] == "apply":
        after = result["after_stats"]
        lines.append(
            f"After: target={format_bytes(after['target_bytes'])} | "
            f"debug={format_bytes(after['debug_bytes'])} | "
            f"release={format_bytes(after['release_bytes'])}"
        )

    for hint in result["hints"]:
        lines.append(f"Note: {hint}")
    return "\n".join(lines) + "\n"


def parse_cli_args(argv: Sequence[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Clean stale Rust/Swift/Android debug artifacts safely (default: --dry-run)."
    )
    parser.add_argument(
        "--level",
        type=int,
        choices=(1, 2, 3),
        default=1,
        help="1=safe prune (default), 2=cargo clean --profile dev (keeps release), 3=deep reset",
    )
    parser.add_argument("--dry-run", action="store_true", help="Preview only (default)")
    parser.add_argument("--apply", action="store_true", help="Execute deletions (fail-closed on active builds)")
    parser.add_argument("--check-budget", action="store_true", help="Read-only budget check (exit 2 if exceeded)")
    parser.add_argument("--include-dist", action="store_true", help="L3 only: also delete apps/*/dist")
    parser.add_argument("--json", action="store_true", help="Output JSON summary")
    args = parser.parse_args(argv)
    if args.apply and args.dry_run:
        parser.error("--apply and --dry-run cannot be used together")
    if args.apply and args.check_budget:
        parser.error("--check-budget is read-only and cannot be used with --apply")
    if args.include_dist and args.level != 3:
        parser.error("--include-dist is only allowed with --level=3")
    return args


def main(argv: Sequence[str] | None = None, root_dir: Path | None = None) -> int:
    args = parse_cli_args(sys.argv[1:] if argv is None else argv)
    repo_root = Path(__file__).resolve().parent.parent if root_dir is None else root_dir
    try:
        result = run_debug_cleanup(
            root_dir=repo_root,
            level=args.level,
            apply=args.apply,
            check_budget=args.check_budget,
            include_dist=args.include_dist,
        )
    except Exception as exc:  # noqa: BLE001
        sys.stderr.write(f"Error: {exc}\n")
        return 1

    if args.json:
        payload = {
            **result,
            "actions": [asdict(a) for a in result["actions"]] if len(result["actions"]) <= 50 else len(result["actions"]),
        }
        sys.stdout.write(json.dumps(payload, indent=2) + "\n")
    else:
        sys.stdout.write(format_text_report(result))

    if args.check_budget and result["budget"]["exceeded"]:
        return 2
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
