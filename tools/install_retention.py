#!/usr/bin/env python3
"""Retention of official ICARUS dedicated-server installs (Steam app 2089300), by the owner's rule (F-1297).

An *install* is a directory holding ``steamapps/appmanifest_2089300.acf``, either ``icarus-server-<digits>/``
at the root of the primary checkout or ``work/<case>/official/``; its build id is read from that app manifest.
``icarus-orig/`` and ``icarus-client-orig/`` are outside the rule and are never discovered. The rule orders
builds numerically against the pin, ``config/release.toml`` ``build_id`` as accepted on ``origin/main``:

* complete: the pinned build and the two highest retained builds below it (``COMPLETE_CAP``);
* reduced: the next ``REDUCED_CAP`` builds below those keep only ``KEPT`` (executable, PDB, app manifest and
  version file), in place;
* removed: every older build;
* a build newer than the pin (a fetched release awaiting its pin move) is outside the caps and left alone.

Two installs of one build are both reported; the rule applies to the build. A tree is ``reduced`` when nothing
but ``KEPT`` files and their parent directories remain in it, else ``complete``.

``status`` prints every install, its state and what the rule says it should be, and exits 1 while the caps are
exceeded (an install holds more than its build may keep). ``propose --out DIR`` writes ``DIR/rows.tsv``, one
exact path per row to remove (``action``, ``method``, ``allocated_bytes``, ``path``; never a glob), the totals in
``DIR/summary.json`` and, per install to be reduced, ``DIR/kept-<build>-<tree>.sha256``: the kept files in the
``sha256sum`` format ``tools/sha256_manifest.py`` reads, paths relative to the repository root. It changes
nothing else.

``apply --manifest TSV --authorization TEXT`` rechecks each row immediately before removing it and skips a
row whose recheck fails: the path exists, is no symlink and has no symlinked parent; it lies outside the
excluded roots, inside a discovered install, on the install's file system, and, for a reduction, is neither a
kept file nor a parent of one; its allocated size is within ``SIZE_TOLERANCE`` of the row; it does not equal, contain or lie
inside a path ``memory protected-paths`` protects (``tools/work_gc.py`` ``protected_paths``, which adds the
manifest pins the scratch guards honour); no visible process has its working directory, executable, an open
file or a command-line argument under the install (``tools/work_gc.py`` ``live_paths``); nothing under the
install changed within ``SETTLE_HOURS`` (directories this run emptied excepted); the kept files of an install
being reduced are present; and the row is still one ``propose`` would write now. A file is removed with
``rm``, a directory with ``rm -rf --one-file-system``. Every row gets one line in ``work/.gc/log.jsonl``
(``date``, ``path``, ``authorization``, ``result``, ``recheck``) and its full recheck in a receipt beside the
manifest (``--receipt`` to choose), where an ``attempt`` line is made durable before each removal.

The protected-paths check is how the evidence procedure is enforced (``.agents/rules/storage.md``, "Server
installs"): a build's complete-install manifest record protects every file it lists until a record pinning
the kept files supersedes it on ``origin/main``. A removal receipt (``sha256_manifest.REMOVAL_RECEIPTS``)
releases nothing, since its entries stay pinned lexically.

Usage::

    python3 tools/install_retention.py status [--json]
    python3 tools/install_retention.py propose --out work/<case>/proposal/
    python3 tools/install_retention.py apply --manifest work/<case>/proposal/rows.tsv --authorization "..."
"""

from __future__ import annotations

import argparse
from collections.abc import Callable, Iterable, Sequence
from dataclasses import dataclass, field
from datetime import UTC, datetime
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import time
import tomllib
from typing import TypeIs

if __package__ in (None, ""):
    sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from tools import work_gc  # noqa: E402
from tools.memory import paths  # noqa: E402
from tools.memory.gitio import GitError, git  # noqa: E402
from tools.release_watch import APP_ID, manifest_build  # noqa: E402

# ---------------------------------------------------------------------------
# Policy (F-1297). Changing these is a deliberate, reviewed act.
# ---------------------------------------------------------------------------

ACF = f"steamapps/appmanifest_{APP_ID}.acf"
KEPT: tuple[str, ...] = (
    "Icarus/Binaries/Win64/IcarusServer-Win64-Shipping.exe",
    "Icarus/Binaries/Win64/IcarusServer-Win64-Shipping.pdb",
    ACF,
    "Icarus/Config/version.json",
)
COMPLETE_CAP = 3
REDUCED_CAP = 5
EXCLUDED_ROOTS: tuple[str, ...] = ("icarus-orig", "icarus-client-orig")
ROOT_INSTALL = re.compile(r"icarus-server-[0-9]+")
CASE_INSTALL = "official"
SETTLE_HOURS = work_gc.SETTLE_HOURS
SIZE_TOLERANCE = 0.05
PIN_REF = "origin/main"
PIN_FILE = "config/release.toml"
HEADER = ("action", "method", "allocated_bytes", "path")

COMPLETE, REDUCED, REMOVED, NEWER = "complete", "reduced", "removed", "newer-than-pin"
REDUCE, REMOVE = "reduce", "remove"
RM, RM_RF = "rm", "rm-rf"
COMMANDS: dict[str, tuple[str, ...]] = {RM: ("rm", "--"), RM_RF: ("rm", "-rf", "--one-file-system", "--")}
GIB = 1024**3


class RetentionError(RuntimeError):
    """The rule cannot be evaluated (unreadable pin, app manifest or proposal); nothing is changed."""


@dataclass(frozen=True)
class Install:
    path: Path
    build: int


@dataclass(frozen=True)
class Row:
    action: str
    method: str
    allocated: int
    path: Path

    def key(self) -> tuple[str, str, Path]:
        return self.action, self.method, self.path

    def tsv(self) -> str:
        return f"{self.action}\t{self.method}\t{self.allocated}\t{self.path}"


@dataclass
class Measure:
    """Allocated bytes under a path, each inode once, and every regular file's ``(device, inode)`` with its link count."""

    allocated: int = 0
    newest: float = 0.0
    files: list[tuple[tuple[int, int], int, int]] = field(default_factory=list)

    def shared(self) -> tuple[int, int]:
        """Files with other hard links, and their allocated bytes."""
        found = [(inode, blocks) for inode, links, blocks in self.files if links > 1]
        return len(found), sum(blocks for _inode, blocks in dict(found).items())


def measure(path: Path, *, ignore: frozenset[Path] | None = None) -> Measure:
    """``Measure`` of ``path``, never following symlinks; ``ignore`` names directories whose own mtime is skipped."""
    result = Measure()
    seen: set[tuple[int, int]] = set()

    def add(entry: Path) -> os.stat_result | None:
        try:
            info = entry.lstat()
        except OSError:
            return None
        inode = (info.st_dev, info.st_ino)
        blocks = info.st_blocks * 512
        if inode not in seen:
            seen.add(inode)
            result.allocated += blocks
        if stat.S_ISREG(info.st_mode):
            result.files.append((inode, info.st_nlink, blocks))
        if ignore is None or entry not in ignore:
            result.newest = max(result.newest, info.st_mtime)
        return info

    info = add(path)
    if info is not None and stat.S_ISDIR(info.st_mode):
        for parent, dirs, files in os.walk(path, followlinks=False):
            for name in (*dirs, *files):
                _ = add(Path(parent) / name)
    return result


def gib(size: int) -> str:
    return f"{size / GIB:,.2f} GiB"


# ---------------------------------------------------------------------------
# The rule
# ---------------------------------------------------------------------------


def is_table(value: object) -> TypeIs[dict[object, object]]:
    return isinstance(value, dict)


def pin_build(text: str) -> int:
    """``[release] build_id`` of a release profile's text."""
    try:
        document = tomllib.loads(text)
    except tomllib.TOMLDecodeError as error:
        raise RetentionError(f"release profile is not TOML: {error}") from error
    release: object = document.get("release")
    build = release.get("build_id") if is_table(release) else None
    if not isinstance(build, int) or isinstance(build, bool) or build <= 0:
        raise RetentionError("release profile has no positive integer [release] build_id")
    return build


def accepted_pin(root: Path) -> int:
    """The pin as accepted: ``config/release.toml`` in ``origin/main`` of the primary checkout ``root``."""
    try:
        return pin_build(git(root, "show", f"{PIN_REF}:{PIN_FILE}").decode("utf-8"))
    except (GitError, UnicodeDecodeError) as error:
        raise RetentionError(f"cannot read {PIN_REF}:{PIN_FILE}: {error}") from error


def targets(builds: Iterable[int], pin: int) -> dict[int, str]:
    """What the rule keeps of each build: ``COMPLETE``, ``REDUCED``, ``REMOVED`` or ``NEWER``."""
    distinct = set(builds)
    result = {build: NEWER for build in distinct if build > pin}
    if pin in distinct:
        result[pin] = COMPLETE
    below = sorted((build for build in distinct if build < pin), reverse=True)
    for index, build in enumerate(below):
        if index < COMPLETE_CAP - 1:
            result[build] = COMPLETE
        elif index < COMPLETE_CAP - 1 + REDUCED_CAP:
            result[build] = REDUCED
        else:
            result[build] = REMOVED
    return result


def read_build(install: Path) -> int:
    acf = install / ACF
    if acf.is_symlink() or not acf.is_file():
        raise RetentionError(f"{acf}: not a regular file")
    try:
        return manifest_build(acf.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, ValueError) as error:
        raise RetentionError(f"{acf}: {error}") from error


def discover(root: Path) -> tuple[list[Install], list[str]]:
    """Installs under the primary checkout ``root``, sorted by path, and notices about near misses."""
    found: list[Install] = []
    notices: list[str] = []
    candidates = [entry for entry in sorted(root.iterdir()) if ROOT_INSTALL.fullmatch(entry.name)]
    work = root / work_gc.WORK
    if work.is_dir():
        candidates += [case / CASE_INSTALL for case in sorted(work.iterdir())
                       if case.name != work_gc.LOG_DIR and (case / CASE_INSTALL).is_dir() and not case.is_symlink()]
    for candidate in candidates:
        rel = candidate.relative_to(root).as_posix()
        if candidate.is_symlink() or not candidate.is_dir():
            notices.append(f"{rel}: symlink or not a directory; not an install under this rule")
        elif not (candidate / ACF).exists() and not (candidate / ACF).is_symlink():
            notices.append(f"{rel}: no {ACF}; not an install under this rule, handle it by hand")
        else:
            build = read_build(candidate)
            if ROOT_INSTALL.fullmatch(candidate.name) and candidate.name != f"icarus-server-{build}":
                notices.append(f"{rel}: its app manifest says build {build}")
            found.append(Install(candidate, build))
    return found, notices


def kept_paths(install: Install) -> tuple[Path, ...]:
    return tuple(install.path / rel for rel in KEPT)


def reduction_rows(install: Install, notices: list[str] | None = None) -> list[Row]:
    """Every entry of ``install`` that is neither a kept file nor a parent of one, outermost first."""
    kept = set(kept_paths(install))
    parents = {parent for path in kept for parent in path.parents if work_gc.is_within(parent, install.path)}
    rows: list[Row] = []

    def visit(directory: Path) -> None:
        for entry in sorted(directory.iterdir()):
            if entry in kept or entry in parents:
                if entry in parents and entry.is_dir() and not entry.is_symlink():
                    visit(entry)
                elif entry in kept and (entry.is_symlink() or not entry.is_file()) and notices is not None:
                    notices.append(f"{entry}: kept path is not a regular file; left alone")
                elif entry in parents and notices is not None:
                    notices.append(f"{entry}: parent of a kept file is not a directory; left alone")
                continue
            if entry.is_symlink():
                if notices is not None:
                    notices.append(f"{entry}: symlink inside an install; not listed, handle it by hand")
                continue
            if "\t" in str(entry) or len(str(entry).splitlines()) != 1:
                raise RetentionError(f"{entry!r}: name cannot be written to a TSV row")
            method = RM_RF if entry.is_dir() else RM
            rows.append(Row(REDUCE, method, measure(entry).allocated, entry))

    visit(install.path)
    return rows


def install_rows(install: Install, target: str, notices: list[str] | None = None) -> list[Row]:
    if target == REMOVED:
        return [Row(REMOVE, RM_RF, measure(install.path).allocated, install.path)]
    if target == REDUCED:
        return reduction_rows(install, notices)
    return []


@dataclass
class Entry:
    install: Install
    state: str
    target: str
    measure: Measure
    rows: list[Row]

    @property
    def exceeds(self) -> bool:
        """The install holds more than its build may keep."""
        return bool(self.rows)


@dataclass
class Plan:
    root: Path
    pin: int
    entries: list[Entry]
    notices: list[str]

    @property
    def rows(self) -> list[Row]:
        return [row for entry in self.entries for row in entry.rows]

    def exceeded(self) -> bool:
        return any(entry.exceeds for entry in self.entries)


def plan(root: Path, pin: int, *, measured: bool = True) -> Plan:
    installs, notices = discover(root)
    rule = targets((install.build for install in installs), pin)
    if pin not in rule:
        notices.append(f"the pinned build {pin} has no install")
    entries: list[Entry] = []
    for install in installs:
        target = rule[install.build]
        rows = install_rows(install, target, notices)
        remaining = rows if target == REDUCED else reduction_rows(install)
        state = COMPLETE if remaining else REDUCED
        if state == REDUCED and target == COMPLETE:
            notices.append(f"{install.path.relative_to(root)}: build {install.build} should be complete but is reduced; it cannot be restored from Steam (F-1296)")
        if state == REDUCED:
            missing = [rel for rel in KEPT if not (install.path / rel).is_file()]
            if missing:
                notices.append(f"{install.path.relative_to(root)}: reduced, missing kept {', '.join(missing)}")
        entries.append(Entry(install, state, target, measure(install.path) if measured else Measure(), rows))
    builds: dict[int, list[Entry]] = {}
    for entry in entries:
        builds.setdefault(entry.install.build, []).append(entry)
    for build, same in sorted(builds.items()):
        if len(same) > 1:
            notices.append(f"build {build} has {len(same)} installs: " + ", ".join(entry.install.path.relative_to(root).as_posix() for entry in same))
    if measured:
        for entry in entries:
            count, size = entry.measure.shared()
            if count:
                notices.append(f"{entry.install.path.relative_to(root)}: {count} files ({gib(size)}) have other hard links")
    return Plan(root, pin, entries, notices)


# ---------------------------------------------------------------------------
# Reports
# ---------------------------------------------------------------------------


def target_label(entry: Entry, pin: int) -> str:
    if entry.install.build == pin:
        return "complete (pinned)"
    return {COMPLETE: "complete", REDUCED: "reduced", REMOVED: "removed", NEWER: "left alone (newer than the pin)"}[entry.target]


def render_status(report: Plan) -> list[str]:
    lines = [f"pin: {report.pin} ({PIN_REF}:{PIN_FILE} unless --pin)", f"{'build':>10}  {'state':<9}  {'rule says':<32}  {'allocated':>11}  install"]
    for entry in sorted(report.entries, key=lambda item: (-item.install.build, item.install.path)):
        flag = "  <- exceeds" if entry.exceeds else ""
        lines.append(f"{entry.install.build:>10}  {entry.state:<9}  {target_label(entry, report.pin):<32}  "
                     + f"{gib(entry.measure.allocated):>11}  {entry.install.path.relative_to(report.root).as_posix()}{flag}")
    complete = {entry.install.build for entry in report.entries if entry.state == COMPLETE and entry.target != NEWER}
    reduced = {entry.install.build for entry in report.entries if entry.state == REDUCED and entry.target != NEWER}
    lines.append(f"complete builds at or below the pin: {len(complete)} (cap {COMPLETE_CAP}); reduced builds: {len(reduced)} (cap {REDUCED_CAP})")
    rows = report.rows
    lines.append(f"to remove now: {len(rows)} path(s), {gib(sum(row.allocated for row in rows))} allocated" if rows else "within the caps")
    lines.extend(f"notice: {notice}" for notice in report.notices)
    return lines


def status_json(report: Plan) -> dict[str, object]:
    return {
        "pin": report.pin,
        "exceeded": report.exceeded(),
        "installs": [{
            "path": entry.install.path.relative_to(report.root).as_posix(), "build": entry.install.build, "state": entry.state,
            "target": entry.target, "pinned": entry.install.build == report.pin, "allocated_bytes": entry.measure.allocated,
            "rows": len(entry.rows), "row_allocated_bytes": sum(row.allocated for row in entry.rows),
        } for entry in report.entries],
        "notices": report.notices,
    }


def freed_estimate(rows: Sequence[Row]) -> int:
    """Allocated bytes of inodes whose every hard link the rows remove (a link outside the rows keeps its file)."""
    links: dict[tuple[int, int], int] = {}
    files: dict[tuple[int, int], tuple[int, int]] = {}
    other = 0
    for row in rows:
        found = measure(row.path)
        unique = {inode: blocks for inode, _count, blocks in found.files}
        other += found.allocated - sum(unique.values())
        for inode, count, blocks in found.files:
            links[inode] = links.get(inode, 0) + 1
            files[inode] = (count, blocks)
    return other + sum(blocks for inode, (count, blocks) in files.items() if links[inode] >= count)


def kept_manifest(root: Path, install: Install) -> str:
    """``sha256sum`` lines of the kept files present in ``install``, repository-relative."""
    lines: list[str] = []
    for path in kept_paths(install):
        if path.is_file() and not path.is_symlink():
            lines.append(f"{work_gc.sha256_file(path)}  {path.relative_to(root).as_posix()}")
    if not lines:
        raise RetentionError(f"{install.path}: no kept file to pin")
    return "".join(f"{line}\n" for line in lines)


def tree_slug(root: Path, install: Install) -> str:
    return install.path.relative_to(root).as_posix().replace("/", "_")


def write_proposal(report: Plan, out: Path) -> tuple[int, int, int]:
    """Write ``rows.tsv``, ``summary.json``, ``status.txt`` and one kept-file manifest per install to reduce; returns
    the row count, their allocated bytes and the bytes their removal would free."""
    out.mkdir(parents=True, exist_ok=True)
    if (out / "rows.tsv").exists():
        raise RetentionError(f"{out / 'rows.tsv'} exists; a proposal is written once, choose a new directory")
    rows = report.rows
    manifests: dict[str, str] = {}
    for entry in report.entries:
        if entry.target == REDUCED and entry.rows:
            name = f"kept-{entry.install.build}-{tree_slug(report.root, entry.install)}.sha256"
            _ = (out / name).write_text(kept_manifest(report.root, entry.install), encoding="utf-8")
            manifests[entry.install.path.relative_to(report.root).as_posix()] = name
    per_install = [{
        "path": entry.install.path.relative_to(report.root).as_posix(), "build": entry.install.build, "state": entry.state,
        "target": entry.target, "rows": len(entry.rows), "allocated_bytes": sum(row.allocated for row in entry.rows),
        "kept_manifest": manifests.get(entry.install.path.relative_to(report.root).as_posix()),
    } for entry in report.entries if entry.rows]
    allocated, freed = sum(row.allocated for row in rows), freed_estimate(rows)
    summary: dict[str, object] = {
        "pin": report.pin,
        "rows": len(rows),
        "allocated_bytes": allocated,
        "freed_bytes_estimate": freed,
        "by_action": {action: sum(row.allocated for row in rows if row.action == action) for action in (REDUCE, REMOVE)},
        "installs": per_install,
        "notices": report.notices,
    }
    _ = (out / "rows.tsv").write_text("\t".join(HEADER) + "\n" + "".join(f"{row.tsv()}\n" for row in rows), encoding="utf-8")
    _ = (out / "summary.json").write_text(json.dumps(summary, indent=1, sort_keys=True) + "\n", encoding="utf-8")
    _ = (out / "status.txt").write_text("\n".join(render_status(report)) + "\n", encoding="utf-8")
    return len(rows), allocated, freed


# ---------------------------------------------------------------------------
# Apply
# ---------------------------------------------------------------------------


def read_rows(manifest: Path) -> list[Row]:
    try:
        lines = manifest.read_text(encoding="utf-8").split("\n")
    except (OSError, UnicodeDecodeError) as error:
        raise RetentionError(f"{manifest}: unreadable: {error}") from error
    if lines and lines[-1] == "":
        _ = lines.pop()
    if not lines or tuple(lines[0].split("\t")) != HEADER:
        raise RetentionError(f"{manifest}: first line must be {' '.join(HEADER)}")
    rows: list[Row] = []
    seen: set[Path] = set()
    for number, line in enumerate(lines[1:], start=2):
        fields = line.split("\t")
        if len(fields) != len(HEADER):
            raise RetentionError(f"{manifest}:{number}: {len(fields)} fields, not {len(HEADER)}")
        action, method, size, text = fields
        if action not in (REDUCE, REMOVE) or method not in COMMANDS or not size.isdigit():
            raise RetentionError(f"{manifest}:{number}: unknown action or method, or a size that is not a byte count")
        path = Path(text)
        if not path.is_absolute() or os.path.normpath(text) != text or "*" in text or "?" in text or "[" in text:
            raise RetentionError(f"{manifest}:{number}: {text!r} is not a literal normal absolute path")
        if path in seen:
            raise RetentionError(f"{manifest}:{number}: {text} is listed twice")
        seen.add(path)
        rows.append(Row(action, method, int(size), path))
    return rows


@dataclass
class Guards:
    """What ``apply`` consults; tests replace the clock, the processes and the protected set."""

    pin: Callable[[Path], int] = accepted_pin
    protected: Callable[[Path], set[Path]] = work_gc.protected_paths
    live: Callable[[], set[Path] | None] = work_gc.live_paths
    now: Callable[[], float] = time.time
    settle_hours: float = SETTLE_HOURS


@dataclass
class Outcome:
    row: Row
    result: str
    checks: dict[str, str]


def recheck(root: Path, row: Row, guards: Guards, protected: work_gc.PathIndex, pin: int, touched: frozenset[Path]) -> tuple[dict[str, str], Install | None]:
    """Every check of one row, in order, until the first failure; the failing check's value starts with ``fail``."""
    checks: dict[str, str] = {}

    def done(name: str, ok: bool, detail: str = "") -> bool:
        checks[name] = ("ok" if ok else "fail") + (f": {detail}" if detail else "")
        return ok

    path = row.path
    try:
        info = path.lstat()
    except OSError as error:
        _ = done("exists", False, str(error))
        return checks, None
    if not done("exists", True) or not done("not-symlink", not stat.S_ISLNK(info.st_mode)):
        return checks, None
    if not done("no-symlinked-parent", Path(os.path.realpath(path)) == path, os.path.realpath(path)):
        return checks, None
    excluded = [name for name in EXCLUDED_ROOTS if work_gc.is_within(path, root / name) or work_gc.is_within(Path(os.path.realpath(path)), Path(os.path.realpath(root / name)))]
    if not done("outside-excluded-roots", not excluded, ", ".join(excluded)):
        return checks, None
    installs, _notices = discover(root)
    install = next((item for item in installs if work_gc.is_within(path, item.path)), None)
    if not done("inside-install", install is not None) or install is None:
        return checks, None
    # A whole-install removal contains the kept files by definition; ``still-proposed`` below pins such a row
    # to the root of a build the rule removes.
    kept = [] if row.action == REMOVE else [rel for rel, kept_path in zip(KEPT, kept_paths(install), strict=True)
                                            if work_gc.is_within(kept_path, path)]
    if not done("not-kept", not kept, ", ".join(kept)):
        return checks, None
    rule = targets((item.build for item in installs), pin)
    current = {item.key() for item in install_rows(install, rule[install.build])}
    if not done("still-proposed", row.key() in current, f"build {install.build} is now {rule[install.build]}"):
        return checks, install
    is_dir = stat.S_ISDIR(info.st_mode)
    if not done("method-matches-type", (row.method == RM_RF) == is_dir, "directory" if is_dir else "file"):
        return checks, install
    if not done("same-file-system", info.st_dev == install.path.lstat().st_dev):
        return checks, install
    size = measure(path).allocated
    if not done("size", abs(size - row.allocated) <= row.allocated * SIZE_TOLERANCE, f"{size} now, {row.allocated} proposed"):
        return checks, install
    if not done("unprotected", not protected.overlaps(path)):
        return checks, install
    running = guards.live()
    users = None if running is None else [item for item in running if work_gc.is_within(item, install.path)]
    if not done("not-live", users == [], "process liveness unknown" if users is None else str(users[0]) if users else ""):
        return checks, install
    newest = measure(install.path, ignore=touched).newest
    age = guards.now() - newest
    if not done("settled", age >= guards.settle_hours * 3600, f"newest change {age / 3600:.1f} h ago"):
        return checks, install
    if row.action == REDUCE:
        missing = [rel for rel, kept_path in zip(KEPT, kept_paths(install), strict=True) if kept_path.is_symlink() or not kept_path.is_file()]
        _ = done("kept-files-present", not missing, ", ".join(missing))
    return checks, install


def durable_line(path: Path, entry: dict[str, object]) -> None:
    with path.open("a", encoding="utf-8") as handle:
        _ = handle.write(json.dumps(entry, sort_keys=True) + "\n")
        handle.flush()
        os.fsync(handle.fileno())


def apply(root: Path, manifest: Path, authorization: str, *, guards: Guards | None = None, receipt: Path | None = None) -> list[Outcome]:
    """Remove each row of ``manifest`` that passes its recheck; log and receipt every row."""
    if not authorization.strip():
        raise RetentionError("--authorization must name the owner's approval")
    guards = guards or Guards()
    rows = read_rows(manifest)
    stamp = datetime.fromtimestamp(guards.now(), UTC).strftime("%Y%m%dT%H%M%SZ")
    if receipt is None:
        receipt = manifest.parent / f"applied-{stamp}.jsonl"
        number = 1
        while receipt.exists():
            number += 1
            receipt = manifest.parent / f"applied-{stamp}-{number}.jsonl"
    elif receipt.exists():
        raise RetentionError(f"{receipt} exists")
    log = root / work_gc.WORK / work_gc.LOG_DIR / "log.jsonl"
    log.parent.mkdir(parents=True, exist_ok=True)
    receipt_name = receipt.relative_to(root).as_posix() if work_gc.is_within(receipt, root) else str(receipt)
    outcomes: list[Outcome] = []
    touched: set[Path] = set()
    loaded_for: Path | None = None
    protected = work_gc.PathIndex(())
    pin = 0
    for row in rows:
        try:
            installs, _notices = discover(root)
            owner = next((item.path for item in installs if work_gc.is_within(row.path, item.path)), row.path)
            if owner != loaded_for:
                # The protected set takes seconds to read: it is refreshed for each install, not each row.
                loaded_for = None
                try:
                    protected = work_gc.PathIndex(guards.protected(root))
                except paths.ProtectedPathsError as error:
                    raise RetentionError(f"protected paths unknown: {error}") from error
                pin = guards.pin(root)
                loaded_for = owner
            checks, _install = recheck(root, row, guards, protected, pin, frozenset(touched))
        except RetentionError as error:
            # An unreadable pin, protected set or app manifest holds the row; the others are still tried.
            checks = {"rule": f"fail: {error}"}
        failed = next((f"{name} {value}" for name, value in checks.items() if value.startswith("fail")), None)
        result = f"skipped: {failed}" if failed else "removed"
        date = datetime.fromtimestamp(guards.now(), UTC).isoformat(timespec="seconds")
        if result == "removed":
            durable_line(receipt, {"date": date, "path": str(row.path), "row": row.tsv(), "result": "attempt", "checks": checks})
            completed = subprocess.run([*COMMANDS[row.method], str(row.path)], capture_output=True, text=True, check=False)
            if completed.returncode != 0 or row.path.exists() or row.path.is_symlink():
                result = f"failed: rm exited {completed.returncode}: {completed.stderr.strip()}"
            touched.add(row.path.parent)
        durable_line(receipt, {"date": date, "path": str(row.path), "row": row.tsv(), "result": result, "checks": checks})
        durable_line(log, {"date": date, "path": str(row.path), "authorization": authorization, "result": result, "recheck": receipt_name})
        outcomes.append(Outcome(row, result, checks))
    return outcomes


# ---------------------------------------------------------------------------
# Command line
# ---------------------------------------------------------------------------


class Options(argparse.Namespace):
    command: str = ""
    root: Path | None = None
    pin: Path | None = None
    json: bool = False
    out: Path | None = None
    manifest: Path | None = None
    authorization: str = ""
    receipt: Path | None = None


def parse_options(argv: Sequence[str] | None) -> Options:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    _ = parser.add_argument("--root", type=Path, default=None, help="a path in the repository (default: cwd); its primary checkout is used")
    _ = parser.add_argument("--pin", type=Path, default=None, help=f"read the pin from this release profile instead of {PIN_REF}:{PIN_FILE}")
    commands = parser.add_subparsers(dest="command", required=True)
    status = commands.add_parser("status", help="report installs against the rule; exit 1 while the caps are exceeded")
    _ = status.add_argument("--json", action="store_true")
    propose = commands.add_parser("propose", help="write the exact-path removal proposal and kept-file manifests")
    _ = propose.add_argument("--out", type=Path, required=True)
    run = commands.add_parser("apply", help="remove the rows of a reviewed proposal that pass their recheck")
    _ = run.add_argument("--manifest", type=Path, required=True)
    _ = run.add_argument("--authorization", required=True)
    _ = run.add_argument("--receipt", type=Path, default=None)
    options = Options()
    _ = parser.parse_args(argv, namespace=options)
    return options


def main(argv: Sequence[str] | None = None) -> int:
    options = parse_options(argv)
    root = work_gc.find_root((options.root or Path.cwd()).resolve())
    pin_file = options.pin.resolve() if options.pin is not None else None

    def read_pin(primary: Path) -> int:
        if pin_file is None:
            return accepted_pin(primary)
        try:
            return pin_build(pin_file.read_text(encoding="utf-8"))
        except (OSError, UnicodeDecodeError) as error:
            raise RetentionError(f"{pin_file}: {error}") from error

    try:
        if options.command == "apply" and options.manifest is not None:
            outcomes = apply(root, options.manifest.resolve(), options.authorization, guards=Guards(pin=read_pin),
                             receipt=options.receipt.resolve() if options.receipt is not None else None)
            removed = [outcome for outcome in outcomes if outcome.result == "removed"]
            for outcome in outcomes:
                if outcome.result != "removed":
                    print(f"{outcome.row.path}: {outcome.result}")
            print(f"install_retention: removed {len(removed)} of {len(outcomes)} row(s), {gib(sum(item.row.allocated for item in removed))} allocated")
            return 0 if len(removed) == len(outcomes) else 1
        report = plan(root, read_pin(root))
        if options.command == "propose" and options.out is not None:
            count, allocated, freed = write_proposal(report, options.out.resolve())
            print("\n".join(render_status(report)))
            print(f"install_retention: wrote {options.out}: {count} row(s), {gib(allocated)} allocated, about {gib(freed)} freed")
            return 0
        if options.json:
            print(json.dumps(status_json(report), indent=1, sort_keys=True))
        else:
            print("\n".join(render_status(report)))
        return 1 if report.exceeded() else 0
    except RetentionError as error:
        print(f"install_retention: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
