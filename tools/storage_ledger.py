#!/usr/bin/env python3
"""Daily storage ledger: free space, growth and unregistered checkouts (``.agents/rules/storage.md``).

``record`` measures the host and appends one JSON line to
``${XDG_STATE_HOME:-~/.local/state}/icarus-storage/ledger.jsonl`` (owner-only; the last 400 lines are kept),
then prints the one-line status message and exits with the status code. ``status`` prints the latest
line's status and its age without measuring; it always exits 0, also when there is no ledger yet.

What ``record`` measures, always for the PRIMARY checkout (found from the Git common directory, whichever
worktree runs the tool):

* ``df`` size, used and available bytes of the filesystem holding the primary checkout;
* allocated bytes (``st_blocks``) of disjoint ROOTS: in the primary checkout ``work``, each ``icarus-*``
  entry, ``reference-data``, ``target`` and ``.git``; every registered worktree other than the primary
  checkout and other than one inside the primary checkout's ``work/`` (counted there); ``~/.t3`` without
  ``~/.t3/worktrees``; ``~/.codex``, ``~/.claude``, ``~/.local``, ``~/.bun``, ``~/.cache``, ``~/.cargo``,
  ``~/.rustup``; ``/home/linuxbrew``; and the system roots ``/opt/docker-all``, ``/var/lib/containerd`` and
  ``/var/log``. A walk never follows a symlink, stays on the root's filesystem, counts a hardlinked inode once
  per root and skips every other root nested inside it, so no byte is counted twice. A root that does not
  exist is recorded ``absent``;
* breakdown fields, recorded and never ranked (an absent one is left out): each ``work/*/official``, each
  registered worktree's ``target`` and ``/opt/docker-all/miscSoftware/cliproxyapi/logs``;
* unregistered checkouts: directories directly under a parent directory of a registered worktree whose
  ``.git`` file points into ``<Git common dir>/worktrees/`` but which ``git worktree list`` does not list.

The system roots are unreadable to the user and this tool never calls sudo. It reads
``/var/lib/icarus-storage/system-roots.tsv`` (lines ``bytes<TAB>path``), which the root
``icarus-storage-system-roots`` timer writes with a fixed ``du -sx -B1`` per path
(``docs/runbooks/storage.md``). When that file is missing, unparsable, older than 36 hours or lacks an
existing system root, the run is ``incomplete``; so is a ROOT with unreadable entries.

Status, the most severe winning (incomplete > alert > warning > ok):

* free space: at least 55 GiB ok; 45 to 55 GiB warning; below 45 GiB alert;
* growth: ``used`` more than 20 GiB above the newest entry at least 7 days old is a warning
  (no such entry: no growth check);
* any unregistered checkout is a warning;
* unreadable or absent system-root data, or unreadable entries in a ROOT: incomplete.

Exit status of ``record``: 0 ok, 10 warning, 20 alert, 30 incomplete (also when the primary checkout cannot
be found or the ledger cannot be written); 2 usage. ``status`` exits 0.

It runs with the system ``python3`` and the standard library only.

Usage::

    python3 tools/storage_ledger.py record    # measure, append, print the status line
    python3 tools/storage_ledger.py status    # the latest status line and its age
"""

from __future__ import annotations

import argparse
from collections.abc import Iterable, Mapping, Sequence
from dataclasses import dataclass
from datetime import UTC, datetime
import fcntl
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import time
from typing import TypeIs, cast

GIB = 1 << 30

# ---------------------------------------------------------------------------
# Policy constants, approved by the owner on 2026-11-28 (F-1295, M-1655). Changing them is a reviewed decision.
# ---------------------------------------------------------------------------

OK_FREE = 55 * GIB
ALERT_FREE = 45 * GIB
GROWTH_LIMIT = 20 * GIB
GROWTH_WINDOW = 7 * 24 * 3600
SYSTEM_MAX_AGE = 36 * 3600
KEEP_LINES = 400
TOP_GROWTH = 3
UNREADABLE_SHOWN = 3

EXIT_CODES: Mapping[str, int] = {"ok": 0, "warning": 10, "alert": 20, "incomplete": 30}
SEVERITY: Sequence[str] = ("ok", "warning", "alert", "incomplete")

PRIMARY_ROOTS: Sequence[str] = ("work", "reference-data", "target", ".git")
PRIMARY_GLOB = "icarus-*"
HOME_ROOTS: Sequence[str] = (".t3", ".codex", ".claude", ".local", ".bun", ".cache", ".cargo", ".rustup")
HOME_EXCLUDED: Sequence[str] = (".t3/worktrees",)
HOST_ROOTS: Sequence[str] = ("/home/linuxbrew",)
SYSTEM_ROOTS: Sequence[str] = ("/opt/docker-all", "/var/lib/containerd", "/var/log")
SYSTEM_BREAKDOWN: Sequence[str] = ("/opt/docker-all/miscSoftware/cliproxyapi/logs",)
SYSTEM_FILE = Path("/var/lib/icarus-storage/system-roots.tsv")
LEDGER_DIRECTORY = "icarus-storage"
LEDGER_NAME = "ledger.jsonl"
FORMAT = 1

# Variables a calling hook may export that would redirect Git away from the checkout asked about.
GIT_REDIRECTS: Sequence[str] = ("GIT_DIR", "GIT_WORK_TREE", "GIT_COMMON_DIR", "GIT_INDEX_FILE", "GIT_OBJECT_DIRECTORY")


class LedgerError(RuntimeError):
    """The host cannot be measured or the ledger cannot be written."""


def _object_dict(value: object) -> TypeIs[dict[object, object]]:
    return isinstance(value, dict)


def _int(value: object) -> int | None:
    return value if isinstance(value, int) and not isinstance(value, bool) else None


# ---------------------------------------------------------------------------
# Measuring
# ---------------------------------------------------------------------------


@dataclass(frozen=True)
class Size:
    """Allocated bytes of one path. ``state``: measured, absent, partial (some entries unreadable; ``bytes``
    counts the rest), unreadable (the path itself) or unknown (system data unavailable)."""

    bytes: int | None
    state: str
    unreadable: tuple[str, ...] = ()
    unreadable_count: int = 0

    def as_json(self) -> dict[str, object]:
        data: dict[str, object] = {"bytes": self.bytes, "state": self.state}
        if self.unreadable_count:
            data["unreadable"] = list(self.unreadable)
            data["unreadable_count"] = self.unreadable_count
        return data


def canonical(path: Path) -> Path:
    """``path`` with its parent directories resolved and its last component kept, so a symlink is never followed."""
    absolute = Path(os.path.abspath(path))
    if absolute.parent == absolute:
        return absolute
    return Path(os.path.realpath(absolute.parent)) / absolute.name


def allocated(path: Path, exclude: Iterable[Path] = ()) -> Size:
    """Allocated bytes under ``path`` like ``du -sx``: no symlink followed, one filesystem, each hardlinked inode
    counted once, the paths in ``exclude`` (and everything below them) skipped."""
    try:
        top = os.lstat(path)
    except FileNotFoundError:
        return Size(None, "absent")
    except OSError as error:
        return Size(None, "unreadable", (f"{path}: {error.strerror}",), 1)
    skipped = {os.fspath(item) for item in exclude}
    seen: set[tuple[int, int]] = set()
    unreadable: list[str] = []

    def blocks(info: os.stat_result) -> int:
        if info.st_nlink > 1 and not stat.S_ISDIR(info.st_mode):
            key = (info.st_dev, info.st_ino)
            if key in seen:
                return 0
            seen.add(key)
        return info.st_blocks * 512

    total = blocks(top)
    if not stat.S_ISDIR(top.st_mode):
        return Size(total, "measured")
    device = top.st_dev
    pending = [os.fspath(path)]
    while pending:
        directory = pending.pop()
        try:
            with os.scandir(directory) as entries:
                for entry in entries:
                    if entry.path in skipped:
                        continue
                    try:
                        info = entry.stat(follow_symlinks=False)
                    except FileNotFoundError:
                        continue
                    except OSError as error:
                        unreadable.append(f"{entry.path}: {error.strerror}")
                        continue
                    if info.st_dev != device:
                        continue
                    total += blocks(info)
                    if stat.S_ISDIR(info.st_mode):
                        pending.append(entry.path)
        except FileNotFoundError:
            continue
        except OSError as error:
            unreadable.append(f"{directory}: {error.strerror}")
    if unreadable:
        return Size(total, "partial", tuple(sorted(unreadable)[:UNREADABLE_SHOWN]), len(unreadable))
    return Size(total, "measured")


@dataclass(frozen=True)
class Root:
    """One measured root and the paths its walk skips (nested roots and explicit exclusions)."""

    path: Path
    exclude: tuple[Path, ...] = ()


def inside(path: Path, parent: Path) -> bool:
    return path != parent and path.is_relative_to(parent)


def plan_roots(primary: Path, worktrees: Sequence[Path], home: Path, host_roots: Sequence[Path] | None = None) -> list[Root]:
    """The disjoint user-readable ROOTS, each with the nested roots its walk skips."""
    primary = canonical(primary)
    home = canonical(home)
    work = primary / "work"
    paths: list[Path] = [primary / name for name in PRIMARY_ROOTS]
    try:
        paths += sorted(entry for entry in primary.iterdir() if entry.match(PRIMARY_GLOB))
    except OSError as error:
        raise LedgerError(f"cannot list the primary checkout {primary}: {error}") from error
    for checkout in worktrees:
        checkout = canonical(checkout)
        if checkout != primary and not inside(checkout, work):
            paths.append(checkout)
    paths += [home / name for name in HOME_ROOTS]
    paths += [canonical(Path(item)) for item in HOST_ROOTS] if host_roots is None else [canonical(item) for item in host_roots]
    unique = list(dict.fromkeys(paths))
    excluded = [home / name for name in HOME_EXCLUDED]
    roots: list[Root] = []
    for path in unique:
        nested = [other for other in (*unique, *excluded) if inside(other, path)]
        roots.append(Root(path, tuple(dict.fromkeys(nested))))
    return roots


def breakdown_paths(primary: Path, worktrees: Sequence[Path]) -> list[Path]:
    """User-readable breakdown fields: each ``work/*/official`` and each registered worktree's ``target``."""
    primary = canonical(primary)
    found = sorted(canonical(path) for path in (primary / "work").glob("*/official"))
    found += [canonical(checkout) / "target" for checkout in worktrees if canonical(checkout) != primary]
    return list(dict.fromkeys(found))


@dataclass(frozen=True)
class SystemData:
    """Allocated bytes per path from the root timer's file, or why they are unavailable."""

    sizes: Mapping[str, int]
    problem: str | None


def exists(path: Path) -> bool:
    """Whether ``path`` exists; a path whose existence cannot be checked counts as existing."""
    try:
        _ = os.lstat(path)
    except FileNotFoundError:
        return False
    except OSError:
        return True
    return True


def read_system(file: Path, now: float, required: Sequence[str]) -> SystemData:
    """Parse the root timer's ``bytes<TAB>path`` file; ``problem`` when it is missing, malformed, stale or lacks
    a path of ``required``."""
    try:
        info = os.stat(file)
        text = file.read_text(encoding="utf-8")
    except FileNotFoundError:
        return SystemData({}, f"{file} is missing (is icarus-storage-system-roots.timer installed?)")
    except (OSError, UnicodeError) as error:
        return SystemData({}, f"{file} is unreadable: {error}")
    age = now - info.st_mtime
    if age > SYSTEM_MAX_AGE:
        return SystemData({}, f"{file} is stale: written {age / 3600:.0f} h ago (limit {SYSTEM_MAX_AGE // 3600} h)")
    sizes: dict[str, int] = {}
    for number, line in enumerate(text.splitlines(), start=1):
        fields = line.split("\t")
        if len(fields) != 2 or not fields[0].isascii() or not fields[0].isdigit() or not fields[1].startswith("/") or fields[1] in sizes:
            return SystemData({}, f"{file} is malformed at line {number}: {line[:80]!r}")
        sizes[fields[1]] = int(fields[0])
    if missing := [path for path in required if path not in sizes]:
        return SystemData({}, f"{file} lacks {', '.join(missing)}")
    return SystemData(sizes, None)


def system_size(path: str, data: SystemData) -> Size:
    if not exists(Path(path)):
        return Size(None, "absent")
    if data.problem is None and path in data.sizes:
        return Size(data.sizes[path], "measured")
    return Size(None, "unknown")


def _git(start: Path, *args: str) -> str:
    environment = {key: value for key, value in os.environ.items() if key not in GIT_REDIRECTS}
    try:
        result = subprocess.run(["git", "-C", str(start), *args], capture_output=True, text=True, env=environment, timeout=60)
    except (OSError, subprocess.TimeoutExpired) as error:
        raise LedgerError(f"git {' '.join(args)} failed: {error}") from error
    if result.returncode != 0:
        raise LedgerError(f"git {' '.join(args)} failed: {result.stderr.strip()}")
    return result.stdout


def common_directory(start: Path) -> Path:
    return Path(_git(start, "rev-parse", "--path-format=absolute", "--git-common-dir").strip())


def primary_of(common: Path) -> Path:
    """The primary checkout owning the Git common directory ``common`` (its parent when it is a ``.git``)."""
    if common.name != ".git":
        raise LedgerError(f"Git common directory {common} does not belong to a checkout")
    return canonical(common.parent)


def parse_worktrees(output: str) -> list[Path]:
    """Checkout paths from ``git worktree list --porcelain -z`` (bare entries skipped)."""
    found: list[Path] = []
    for block in output.split("\0\0"):
        fields = [item for item in block.split("\0") if item]
        if not fields:
            continue
        if not fields[0].startswith("worktree "):
            raise LedgerError(f"unexpected git worktree list output: {fields[0]!r}")
        if "bare" not in fields:
            found.append(Path(fields[0].removeprefix("worktree ")))
    return found


def registered_worktrees(primary: Path) -> list[Path]:
    return parse_worktrees(_git(primary, "worktree", "list", "--porcelain", "-z"))


def gitdir_target(checkout: Path) -> Path | None:
    """Where ``checkout/.git`` points when it is a ``gitdir:`` file; ``None`` otherwise."""
    dotgit = checkout / ".git"
    try:
        if not stat.S_ISREG(os.lstat(dotgit).st_mode):
            return None
        with dotgit.open("rb") as handle:
            head = handle.read(4096).decode("utf-8", errors="replace")
    except OSError:
        return None
    first = head.splitlines()[0] if head else ""
    if not first.startswith("gitdir:"):
        return None
    target = Path(first.removeprefix("gitdir:").strip())
    return Path(os.path.realpath(target if target.is_absolute() else checkout / target))


def unregistered_checkouts(common: Path, worktrees: Sequence[Path]) -> list[Path]:
    """Directories directly under a parent of a registered worktree whose ``.git`` file points into
    ``common/worktrees/`` and which ``worktrees`` does not list."""
    admin = Path(os.path.realpath(common)) / "worktrees"
    registered = {canonical(path) for path in worktrees}
    found: list[Path] = []
    for parent in sorted({canonical(path).parent for path in worktrees}):
        try:
            children = sorted(parent.iterdir())
        except OSError:
            continue
        for child in children:
            try:
                if not stat.S_ISDIR(os.lstat(child).st_mode):
                    continue
            except OSError:
                continue
            if child in registered:
                continue
            target = gitdir_target(child)
            if target is not None and inside(target, admin):
                found.append(child)
    return found


@dataclass(frozen=True)
class Host:
    """Every input ``record`` reads; tests point each at a fixture."""

    start: Path
    home: Path
    host_roots: tuple[Path, ...]
    system_roots: tuple[str, ...]
    system_breakdown: tuple[str, ...]
    system_file: Path
    ledger: Path

    @classmethod
    def of(cls, start: Path, environ: Mapping[str, str] | None = None) -> Host:
        env = os.environ if environ is None else environ
        return cls(start, home_of(env), tuple(Path(item) for item in HOST_ROOTS), tuple(SYSTEM_ROOTS), tuple(SYSTEM_BREAKDOWN),
                   SYSTEM_FILE, ledger_path(env))


def home_of(environ: Mapping[str, str]) -> Path:
    value = environ.get("HOME", "")
    return Path(value) if value.startswith("/") else Path.home()


def ledger_path(environ: Mapping[str, str] | None = None) -> Path:
    env = os.environ if environ is None else environ
    value = env.get("XDG_STATE_HOME", "")
    base = Path(value) if value.startswith("/") else home_of(env) / ".local" / "state"
    return base / LEDGER_DIRECTORY / LEDGER_NAME


def disk_usage(path: Path) -> dict[str, int]:
    """``df`` size, used and available bytes of the filesystem holding ``path`` (used counts reserved blocks)."""
    try:
        vfs = os.statvfs(path)
    except OSError as error:
        raise LedgerError(f"df of {path} failed: {error}") from error
    return {"size": vfs.f_blocks * vfs.f_frsize, "used": (vfs.f_blocks - vfs.f_bfree) * vfs.f_frsize, "available": vfs.f_bavail * vfs.f_frsize}


def measure(host: Host, now: float) -> dict[str, object]:
    """One ledger entry without its status: df, ROOTS, breakdown, unregistered checkouts and problems."""
    common = common_directory(host.start)
    primary = primary_of(common)
    worktrees = registered_worktrees(primary)
    df = disk_usage(primary)
    problems: list[str] = []
    roots: dict[str, Size] = {}
    for root in plan_roots(primary, worktrees, host.home, host.host_roots):
        roots[str(root.path)] = allocated(root.path, root.exclude)
    required = [path for path in (*host.system_roots, *host.system_breakdown) if exists(Path(path))]
    data = read_system(host.system_file, now, required)
    if data.problem is not None:
        problems.append(data.problem)
    for path in host.system_roots:
        roots[path] = system_size(path, data)
    for path, size in roots.items():
        if size.state in ("partial", "unreadable"):
            shown = "; ".join(size.unreadable)
            problems.append(f"{size.unreadable_count} unreadable entr{'y' if size.unreadable_count == 1 else 'ies'} in {short(path, host.home)} ({shown})")
    # An absent breakdown path is left out: most worktrees have no target, and the ledger keeps 400 lines.
    sizes = {str(path): allocated(path) for path in breakdown_paths(primary, worktrees)}
    sizes |= {path: system_size(path, data) for path in host.system_breakdown}
    breakdown = {path: size.as_json() for path, size in sizes.items() if size.state != "absent"}
    unregistered = [{"path": str(path), "bytes": allocated(path).bytes} for path in unregistered_checkouts(common, worktrees)]
    return {
        "format": FORMAT,
        "time": datetime.fromtimestamp(now, UTC).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "primary": str(primary),
        "df": df,
        "roots": {path: size.as_json() for path, size in roots.items()},
        "breakdown": breakdown,
        "unregistered": unregistered,
        "problems": problems,
    }


# ---------------------------------------------------------------------------
# Judging
# ---------------------------------------------------------------------------


def short(path: str, home: Path) -> str:
    prefix = str(home)
    return "~" + path[len(prefix):] if path == prefix or path.startswith(prefix + "/") else path


def gib(value: float) -> str:
    return f"{value / GIB:.1f}"


def entry_time(entry: Mapping[str, object]) -> float | None:
    value = entry.get("time")
    if not isinstance(value, str):
        return None
    try:
        return datetime.strptime(value, "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=UTC).timestamp()
    except ValueError:
        return None


def df_field(entry: Mapping[str, object], name: str) -> int | None:
    df = entry.get("df")
    return _int(df.get(name)) if _object_dict(df) else None


def root_bytes(entry: Mapping[str, object]) -> dict[str, int]:
    roots = entry.get("roots")
    found: dict[str, int] = {}
    if _object_dict(roots):
        for path, size in roots.items():
            if isinstance(path, str) and _object_dict(size) and (value := _int(size.get("bytes"))) is not None:
                found[path] = value
    return found


def reference_entry(history: Sequence[Mapping[str, object]], now: float) -> Mapping[str, object] | None:
    """The newest entry at least ``GROWTH_WINDOW`` old with a ``used`` figure."""
    best: tuple[float, Mapping[str, object]] | None = None
    for entry in history:
        when = entry_time(entry)
        if when is None or when > now - GROWTH_WINDOW or df_field(entry, "used") is None:
            continue
        if best is None or when >= best[0]:
            best = (when, entry)
    return None if best is None else best[1]


def judge(entry: Mapping[str, object], history: Sequence[Mapping[str, object]], now: float, home: Path) -> tuple[str, str, dict[str, object] | None]:
    """Status, one-line message and growth summary of ``entry`` against ``history`` (older entries)."""
    available = df_field(entry, "available") or 0
    used = df_field(entry, "used") or 0
    levels: list[str] = ["ok"]
    parts: list[str] = [f"{gib(available)} GiB free"]
    if available < ALERT_FREE:
        levels.append("alert")
        parts[0] += f" (alert below {ALERT_FREE // GIB} GiB)"
    elif available < OK_FREE:
        levels.append("warning")
        parts[0] += f" (warning below {OK_FREE // GIB} GiB)"
    growth: dict[str, object] | None = None
    reference = reference_entry(history, now)
    if reference is None:
        parts.append("growth not checked (no entry 7 days old yet)")
    else:
        delta = used - (df_field(reference, "used") or 0)
        since = str(reference.get("time"))
        then, current = root_bytes(reference), root_bytes(entry)
        grown = sorted(((current[path] - then[path], path) for path in current if path in then), key=lambda item: (-item[0], item[1]))
        top = [(change, path) for change, path in grown[:TOP_GROWTH] if change > 0]
        growth = {"since": since, "used": delta, "top": [{"path": path, "bytes": change} for change, path in top]}
        text = f"used {'+' if delta >= 0 else '-'}{gib(abs(delta))} GiB since {since}"
        if delta > GROWTH_LIMIT:
            levels.append("warning")
            text += f" (warning above {GROWTH_LIMIT // GIB} GiB in 7 days)"
        if top:
            text += "; grew most: " + ", ".join(f"{short(path, home)} +{gib(change)}" for change, path in top) + " GiB"
        parts.append(text)
    unregistered = entry.get("unregistered")
    if isinstance(unregistered, list) and unregistered:
        levels.append("warning")
        shown: list[str] = []
        for item in cast(list[object], unregistered):
            if _object_dict(item):
                size = _int(item.get("bytes"))
                shown.append(f"{item.get('path')} ({'?' if size is None else gib(size)} GiB)")
        parts.append("unregistered checkouts: " + ", ".join(shown))
    problems = entry.get("problems")
    if isinstance(problems, list) and problems:
        levels.append("incomplete")
        parts.append("incomplete: " + "; ".join(str(item) for item in cast(list[object], problems)))
    status = max(levels, key=SEVERITY.index)
    return status, f"storage ledger: {status.upper()}, " + "; ".join(parts), growth


# ---------------------------------------------------------------------------
# The ledger file
# ---------------------------------------------------------------------------


def parse_line(line: str) -> dict[str, object] | None:
    try:
        value = cast(object, json.loads(line))
    except ValueError:
        return None
    return {str(key): item for key, item in value.items()} if _object_dict(value) else None


def read_lines(path: Path) -> list[str]:
    try:
        # Undecodable bytes become a line ``parse_line`` drops; a damaged ledger must not stop every later run.
        return path.read_text(encoding="utf-8", errors="replace").splitlines()
    except FileNotFoundError:
        return []


def append(path: Path, entry: Mapping[str, object], keep: int = KEEP_LINES) -> None:
    """Append ``entry`` as one line under an exclusive lock, keeping the last ``keep`` lines, owner-only."""
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    lock = os.open(path.parent / f".{path.name}.lock", os.O_RDWR | os.O_CREAT, 0o600)
    try:
        fcntl.flock(lock, fcntl.LOCK_EX)
        lines = [*read_lines(path), json.dumps(entry, sort_keys=True, separators=(",", ":"))][-keep:]
        temporary = path.parent / f".{path.name}.{os.getpid()}.tmp"
        handle = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        try:
            try:
                _ = os.write(handle, ("\n".join(lines) + "\n").encode())
                os.fsync(handle)
            finally:
                os.close(handle)
            os.replace(temporary, path)
        except OSError:
            # A full disk is when this runs out of room; never leave the temporary copy behind.
            temporary.unlink(missing_ok=True)
            raise
    finally:
        os.close(lock)


def record(host: Host, now: float | None = None) -> tuple[int, str]:
    """Measure, append and return (exit code, status line)."""
    moment = time.time() if now is None else now
    try:
        entry = measure(host, moment)
        history = [parsed for line in read_lines(host.ledger) if (parsed := parse_line(line)) is not None]
        status, message, growth = judge(entry, history, moment, host.home)
        entry |= {"status": status, "message": message, "growth": growth}
        append(host.ledger, entry)
    except (LedgerError, OSError) as error:
        return EXIT_CODES["incomplete"], f"storage ledger: INCOMPLETE, {error}"
    return EXIT_CODES[status], message


def age_text(seconds: float) -> str:
    if seconds < 3600:
        return f"{max(seconds, 0) / 60:.0f} min"
    if seconds < 48 * 3600:
        return f"{seconds / 3600:.0f} h"
    return f"{seconds / 86400:.0f} d"


def status_line(path: Path | None = None, now: float | None = None) -> str:
    """The latest entry's message and age; never raises."""
    ledger = ledger_path() if path is None else path
    moment = time.time() if now is None else now
    try:
        lines = read_lines(ledger)
    except (OSError, UnicodeError) as error:
        return f"storage ledger: unavailable ({ledger}: {error})"
    if not lines:
        return f"storage ledger: no ledger yet ({ledger}; see docs/runbooks/storage.md)"
    entry = parse_line(lines[-1])
    when = None if entry is None else entry_time(entry)
    message = None if entry is None else entry.get("message")
    if entry is None or when is None or not isinstance(message, str):
        return f"storage ledger: unavailable (the latest line of {ledger} is unreadable)"
    age = moment - when
    stale = "; STALE, is icarus-storage-ledger.timer running?" if age > SYSTEM_MAX_AGE else ""
    return f"{message} (recorded {age_text(age)} ago{stale})"


class Options(argparse.Namespace):
    command: str = ""
    root: Path | None = None


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    _ = parser.add_argument("command", choices=("record", "status"))
    _ = parser.add_argument("--root", type=Path, default=None,
                            help="a path in the repository (default: this tool's checkout); its primary checkout is measured")
    options = Options()
    _ = parser.parse_args(argv, namespace=options)
    if options.command == "status":
        print(status_line())
        return 0
    code, message = record(Host.of((options.root or Path(__file__).resolve().parent).resolve()))
    print(message)
    return code


if __name__ == "__main__":
    sys.exit(main())
