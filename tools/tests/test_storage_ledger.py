"""Authored fixtures for the daily storage ledger, in temporary directories and Git repositories.

No test reads or writes the real home, the real ledger or a real system path: every root, the system-roots
file and the ledger are injected through ``storage_ledger.Host``, and ``df`` through ``disk_usage``.
"""

from collections.abc import Mapping
import contextlib
import dataclasses
from datetime import UTC, datetime
import io
import json
import os
from pathlib import Path
import stat
import sys
import tempfile
import time
from typing import cast, override
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from tools import storage_ledger as ledger  # noqa: E402
from tools.memory import online  # noqa: E402
from tools.tests.memory_fixtures import clean_git_environment, new_repository, run_git  # noqa: E402

GIB = ledger.GIB
MIB = 1 << 20
NOW = float(int(time.time()))
DAY = 24 * 3600.0
HOME = Path("/invented/home")


def entry(at: float, *, used: int = 100 * GIB, available: int = 60 * GIB, roots: Mapping[str, int] | None = None,
          unregistered: list[dict[str, object]] | None = None, problems: list[str] | None = None) -> dict[str, object]:
    """A ledger entry as ``measure`` writes it (no status yet)."""
    return {
        "time": datetime.fromtimestamp(at, UTC).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "df": {"size": 300 * GIB, "used": used, "available": available},
        "roots": {path: {"bytes": size, "state": "measured"} for path, size in (roots or {}).items()},
        "unregistered": unregistered or [],
        "problems": problems or [],
    }


def at(value: object, *keys: str | int) -> object:
    """The value under ``keys`` in parsed JSON; ``None`` where a key is missing."""
    for key in keys:
        if isinstance(key, int) and isinstance(value, list) and key < len(cast(list[object], value)):
            value = cast(list[object], value)[key]
        elif isinstance(key, str) and isinstance(value, dict):
            value = cast(dict[str, object], value).get(key)
        else:
            return None
    return value


def write_bytes(path: Path, size: int) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    _ = path.write_bytes(b"\x5a" * size)
    return path


class Judge(unittest.TestCase):
    def status(self, current: dict[str, object], *history: dict[str, object]) -> tuple[str, str]:
        status, message, _growth = ledger.judge(current, list(history), NOW, HOME)
        return status, message

    def test_free_space_bands(self) -> None:
        cases = [(60 * GIB, "ok"), (55 * GIB, "ok"), (55 * GIB - 1, "warning"), (45 * GIB, "warning"), (45 * GIB - 1, "alert"), (GIB, "alert")]
        for available, expected in cases:
            with self.subTest(available=available):
                status, message = self.status(entry(NOW, available=available))
                self.assertEqual(expected, status)
                self.assertTrue(message.startswith(f"storage ledger: {expected.upper()}, "), message)
        self.assertIn("60.0 GiB free", self.status(entry(NOW, available=60 * GIB))[1])

    def test_growth_above_twenty_gib_against_the_newest_entry_seven_days_old_warns(self) -> None:
        roots = {"/r/a": 10 * GIB, "/r/b": 10 * GIB, "/r/c": 10 * GIB, "/r/d": 10 * GIB}
        older = entry(NOW - 9 * DAY, used=50 * GIB, roots=roots)
        week = entry(NOW - 7 * DAY, used=100 * GIB, roots=roots)
        recent = entry(NOW - 6 * DAY, used=130 * GIB, roots=roots)
        grown = {"/r/a": 11 * GIB, "/r/b": 25 * GIB, "/r/c": 14 * GIB, "/r/d": 9 * GIB, "/r/new": 5 * GIB}
        status, message = self.status(entry(NOW, used=120 * GIB + 1, roots=grown), older, week, recent)
        self.assertEqual("warning", status)
        self.assertIn("used +20.0 GiB since", message)
        self.assertIn("grew most: /r/b +15.0, /r/c +4.0, /r/a +1.0 GiB", message)
        self.assertNotIn("/r/d", message)
        # Exactly 20 GiB is not "more than" 20 GiB.
        self.assertEqual("ok", self.status(entry(NOW, used=120 * GIB, roots=grown), older, week, recent)[0])
        _status, _message, growth = ledger.judge(entry(NOW, used=120 * GIB, roots=grown), [older, week, recent], NOW, HOME)
        self.assertEqual(datetime.fromtimestamp(NOW - 7 * DAY, UTC).strftime("%Y-%m-%dT%H:%M:%SZ"), (growth or {}).get("since"))

    def test_no_entry_seven_days_old_means_no_growth_check(self) -> None:
        recent = entry(NOW - 6 * DAY, used=10 * GIB)
        status, message = self.status(entry(NOW, used=200 * GIB), recent)
        self.assertEqual("ok", status)
        self.assertIn("growth not checked", message)
        self.assertEqual("ok", self.status(entry(NOW, used=200 * GIB))[0])

    def test_an_unregistered_checkout_warns_and_is_named(self) -> None:
        status, message = self.status(entry(NOW, unregistered=[{"path": "/p/orphan", "bytes": 7 * GIB}]))
        self.assertEqual("warning", status)
        self.assertIn("unregistered checkouts: /p/orphan (7.0 GiB)", message)

    def test_the_most_severe_status_wins(self) -> None:
        orphan: list[dict[str, object]] = [{"path": "/p/orphan", "bytes": 1}]
        self.assertEqual("alert", self.status(entry(NOW, available=GIB, unregistered=orphan))[0])
        status, message = self.status(entry(NOW, available=GIB, unregistered=orphan, problems=["system data missing"]))
        self.assertEqual("incomplete", status)
        self.assertIn("incomplete: system data missing", message)
        self.assertEqual({"ok": 0, "warning": 10, "alert": 20, "incomplete": 30}, dict(ledger.EXIT_CODES))

    def test_thresholds_are_the_approved_ones(self) -> None:
        self.assertEqual((55 * GIB, 45 * GIB, 20 * GIB, 7 * DAY, 36 * 3600, 400),
                         (ledger.OK_FREE, ledger.ALERT_FREE, ledger.GROWTH_LIMIT, ledger.GROWTH_WINDOW, ledger.SYSTEM_MAX_AGE, ledger.KEEP_LINES))


class Sizes(unittest.TestCase):
    top: Path = Path()

    @override
    def setUp(self) -> None:
        self.top = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()

    def test_a_hardlinked_inode_counts_once_per_root_and_a_symlink_is_not_followed(self) -> None:
        one, two = self.top / "one", self.top / "two"
        big = write_bytes(one / "big", MIB)
        two.mkdir()
        os.link(big, one / "again")
        os.link(big, two / "elsewhere")
        os.symlink(big, two / "link")
        outside = write_bytes(self.top / "outside" / "huge", 4 * MIB)
        os.symlink(outside.parent, one / "dir-link")
        sizes = {name: ledger.allocated(self.top / name).bytes or 0 for name in ("one", "two")}
        self.assertGreaterEqual(sizes["one"], MIB)
        self.assertLess(sizes["one"], 2 * MIB)
        self.assertGreaterEqual(sizes["two"], MIB)
        self.assertLess(sizes["two"], 2 * MIB)

    def test_counts_allocated_blocks_not_apparent_size(self) -> None:
        sparse = self.top / "sparse"
        with sparse.open("wb") as handle:
            _ = handle.seek(64 * MIB)
            _ = handle.write(b"x")
        size = ledger.allocated(sparse)
        self.assertEqual(("measured", os.lstat(sparse).st_blocks * 512), (size.state, size.bytes))
        self.assertLess(size.bytes or 0, MIB)

    def test_an_absent_root_is_absent_and_excluded_paths_are_skipped(self) -> None:
        self.assertEqual(ledger.Size(None, "absent"), ledger.allocated(self.top / "missing"))
        _ = write_bytes(self.top / "root" / "skip" / "big", 2 * MIB)
        whole = ledger.allocated(self.top / "root").bytes or 0
        skipped = ledger.allocated(self.top / "root", [self.top / "root" / "skip"]).bytes or 0
        self.assertGreaterEqual(whole - skipped, 2 * MIB)

    @unittest.skipIf(os.geteuid() == 0, "root reads every directory")
    def test_an_unreadable_directory_makes_the_root_partial(self) -> None:
        locked = self.top / "root" / "locked"
        _ = write_bytes(locked / "file", 10)
        locked.chmod(0)
        self.addCleanup(locked.chmod, stat.S_IRWXU)
        size = ledger.allocated(self.top / "root")
        self.assertEqual(("partial", 1), (size.state, size.unreadable_count))
        self.assertIn("locked", size.unreadable[0])


class Roots(unittest.TestCase):
    def test_roots_are_disjoint_and_skip_the_primary_and_worktrees_inside_work(self) -> None:
        top = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        primary, home = top / "primary", top / "home"
        for name in ("work", "icarus-orig", "icarus-server-1", "target", ".git", "reference-data", "src"):
            (primary / name).mkdir(parents=True)
        nested = primary / "work" / "case" / "checkout"
        t3 = home / ".t3" / "worktrees" / "project" / "t3-1"
        sibling = top / "sibling"
        roots = ledger.plan_roots(primary, [primary, nested, t3, sibling], home, [top / "brew"])
        paths = [root.path for root in roots]
        self.assertEqual(len(paths), len(set(paths)))
        for name in ("work", "icarus-orig", "icarus-server-1", "target", ".git", "reference-data"):
            self.assertIn(primary / name, paths)
        self.assertNotIn(primary, paths)
        self.assertNotIn(primary / "src", paths)
        self.assertNotIn(nested, paths)
        self.assertIn(t3, paths)
        self.assertIn(sibling, paths)
        self.assertIn(top / "brew", paths)
        by_path = {root.path: root for root in roots}
        # ~/.t3 skips its worktrees directory, which holds the t3-1 root.
        self.assertIn(home / ".t3" / "worktrees", by_path[home / ".t3"].exclude)
        for root in roots:
            for other in paths:
                if other != root.path and other.is_relative_to(root.path):
                    self.assertIn(other, root.exclude)

    def test_disjoint_roots_count_each_file_once(self) -> None:
        top = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        primary, home = top / "primary", top / "home"
        _ = write_bytes(primary / "work" / "case" / "checkout" / "big", 3 * MIB)
        _ = write_bytes(home / ".t3" / "worktrees" / "project" / "t3-1" / "big", 2 * MIB)
        _ = write_bytes(home / ".t3" / "own", MIB)
        roots = ledger.plan_roots(primary, [primary, primary / "work" / "case" / "checkout", home / ".t3" / "worktrees" / "project" / "t3-1"], home, [])
        sizes = {root.path: ledger.allocated(root.path, root.exclude).bytes or 0 for root in roots}
        self.assertGreaterEqual(sizes[primary / "work"], 3 * MIB)
        self.assertLess(sizes[home / ".t3"], 2 * MIB)
        self.assertGreaterEqual(sizes[home / ".t3"], MIB)
        self.assertGreaterEqual(sizes[home / ".t3" / "worktrees" / "project" / "t3-1"], 2 * MIB)
        self.assertLess(sum(sizes.values()), 7 * MIB)


class SystemFile(unittest.TestCase):
    top: Path = Path()
    file: Path = Path()

    @override
    def setUp(self) -> None:
        self.top = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.file = self.top / "system-roots.tsv"

    def read(self, text: str | None, *, age: float = 0.0) -> ledger.SystemData:
        if text is not None:
            _ = self.file.write_text(text)
            os.utime(self.file, (NOW - age, NOW - age))
        return ledger.read_system(self.file, NOW, ["/a", "/b"])

    def test_complete(self) -> None:
        data = self.read("10\t/a\n20\t/b\n30\t/b/c\n", age=35 * 3600)
        self.assertEqual((None, {"/a": 10, "/b": 20, "/b/c": 30}), (data.problem, dict(data.sizes)))

    def test_missing_stale_malformed_or_incomplete_files_are_problems(self) -> None:
        cases = [
            (None, 0.0, "is missing"),
            ("10\t/a\n20\t/b\n", 37 * 3600, "is stale"),
            ("10 /a\n20\t/b\n", 0.0, "malformed at line 1"),
            ("ten\t/a\n20\t/b\n", 0.0, "malformed at line 1"),
            ("10\t/a\n20\trelative\n", 0.0, "malformed at line 2"),
            ("10\t/a\n10\t/a\n20\t/b\n", 0.0, "malformed at line 2"),
            ("10\t/a\n", 0.0, "lacks /b"),
        ]
        for text, age, expected in cases:
            with self.subTest(expected=expected, text=text):
                self.file.unlink(missing_ok=True)
                data = self.read(text, age=age)
                self.assertIn(expected, data.problem or "")
                self.assertEqual({}, dict(data.sizes))


class Recorded(unittest.TestCase):
    """End to end: ``record`` against a fixture repository, home, system file and ledger."""

    top: Path = Path()
    primary: Path = Path()
    host: ledger.Host = ledger.Host(Path(), Path(), (), (), (), Path(), Path())
    available: int = 60 * GIB

    @override
    def setUp(self) -> None:
        self.top = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.enterContext(clean_git_environment())
        self.primary = self.top / "checkouts" / "primary"
        self.primary.mkdir(parents=True)
        new_repository(self.primary)
        _ = run_git(self.primary, "commit", "-q", "--allow-empty", "-m", "fixture")
        _ = write_bytes(self.primary / "work" / "release-1" / "official" / "server.pak", MIB)
        _ = run_git(self.primary, "worktree", "add", "-q", "--detach", str(self.top / "checkouts" / "linked"))
        _ = write_bytes(self.top / "checkouts" / "linked" / "target" / "debug.bin", MIB)
        system = [self.top / "sys" / name for name in ("docker", "containerd", "log")]
        for path in (*system, system[0] / "logs"):
            path.mkdir(parents=True)
        self.host = ledger.Host(start=self.top / "checkouts" / "linked", home=self.top / "home", host_roots=(self.top / "brew",),
                                system_roots=tuple(str(path) for path in system), system_breakdown=(str(system[0] / "logs"),),
                                system_file=self.top / "system-roots.tsv", ledger=self.top / "state" / "icarus-storage" / "ledger.jsonl")
        self.write_system()
        self.available = 60 * GIB
        _ = self.enterContext(patch.object(ledger, "disk_usage", self.disk_usage))

    def disk_usage(self, _path: Path) -> dict[str, int]:
        return {"size": 300 * GIB, "used": 200 * GIB, "available": self.available}

    def write_system(self, *, skip: str | None = None) -> None:
        paths = [*self.host.system_roots, *self.host.system_breakdown]
        _ = self.host.system_file.write_text("".join(f"{index * 1000}\t{path}\n" for index, path in enumerate(paths, start=1) if path != skip))

    def lines(self) -> list[dict[str, object]]:
        parsed = [ledger.parse_line(line) for line in self.host.ledger.read_text().splitlines()]
        return [item for item in parsed if item is not None]

    def test_a_complete_run_is_ok_and_measures_the_primary_checkout_from_a_linked_worktree(self) -> None:
        code, message = ledger.record(self.host, NOW)
        self.assertEqual((0, "storage ledger: OK, 60.0 GiB free; growth not checked (no entry 7 days old yet)"), (code, message))
        written = self.lines()[-1]
        self.assertEqual(str(self.primary), written["primary"])
        self.assertEqual("ok", written["status"])
        self.assertIsInstance(at(written, "roots", str(self.primary / "work"), "bytes"), int)
        self.assertIsInstance(at(written, "roots", str(self.top / "checkouts" / "linked"), "bytes"), int)
        self.assertIsNone(at(written, "roots", str(self.primary)))
        self.assertEqual({"bytes": None, "state": "absent"}, at(written, "roots", str(self.top / "brew")))
        self.assertEqual({"bytes": 1000, "state": "measured"}, at(written, "roots", self.host.system_roots[0]))
        self.assertIsInstance(at(written, "breakdown", str(self.primary / "work" / "release-1" / "official"), "bytes"), int)
        self.assertIsInstance(at(written, "breakdown", str(self.top / "checkouts" / "linked" / "target"), "bytes"), int)
        self.assertEqual({"bytes": 4000, "state": "measured"}, at(written, "breakdown", self.host.system_breakdown[0]))
        self.assertEqual(stat.S_IFREG | 0o600, os.stat(self.host.ledger).st_mode)

    def test_bands_map_to_exit_codes(self) -> None:
        for available, code in ((50 * GIB, 10), (40 * GIB, 20)):
            with self.subTest(available=available):
                self.available = available
                self.assertEqual(code, ledger.record(self.host, NOW)[0])

    def test_missing_stale_or_partial_system_data_is_incomplete(self) -> None:
        self.host.system_file.unlink()
        code, message = ledger.record(self.host, NOW)
        self.assertEqual(30, code)
        self.assertIn("INCOMPLETE", message)
        self.assertIn("is missing", message)
        self.assertEqual({"bytes": None, "state": "unknown"}, at(self.lines()[-1], "roots", self.host.system_roots[1]))
        self.write_system(skip=self.host.system_roots[2])
        self.assertIn("lacks", ledger.record(self.host, NOW)[1])
        self.write_system()
        os.utime(self.host.system_file, (NOW - 40 * 3600, NOW - 40 * 3600))
        self.assertEqual(30, ledger.record(self.host, NOW)[0])

    def test_an_absent_system_root_is_absent_not_required(self) -> None:
        missing = self.host.system_roots[2]
        Path(missing).rmdir()
        self.write_system(skip=missing)
        code, _message = ledger.record(self.host, NOW)
        self.assertEqual(0, code)

    def test_an_unregistered_checkout_is_found_from_its_git_file(self) -> None:
        orphan = self.top / "checkouts" / "orphan"
        _ = write_bytes(orphan / "target" / "big", MIB)
        common = self.primary / ".git"
        _ = (orphan / ".git").write_text(f"gitdir: {common}/worktrees/orphan\n")
        foreign = self.top / "checkouts" / "foreign"
        foreign.mkdir()
        _ = (foreign / ".git").write_text(f"gitdir: {self.top}/other-repo/.git/worktrees/foreign\n")
        relative = self.top / "checkouts" / "relative"
        relative.mkdir()
        _ = (relative / ".git").write_text("gitdir: ../primary/.git/worktrees/relative\n")
        found = ledger.unregistered_checkouts(common, [self.primary, self.top / "checkouts" / "linked"])
        self.assertEqual([orphan, relative], found)
        code, message = ledger.record(self.host, NOW)
        self.assertEqual(10, code)
        self.assertIn(f"unregistered checkouts: {orphan} (", message)
        self.assertEqual(str(orphan), at(self.lines()[-1], "unregistered", 0, "path"))
        size = at(self.lines()[-1], "unregistered", 0, "bytes")
        self.assertIsInstance(size, int)
        self.assertGreaterEqual(size if isinstance(size, int) else 0, MIB)

    def test_growth_is_judged_against_the_ledger(self) -> None:
        _ = ledger.record(self.host, NOW - 8 * DAY)
        first = self.lines()[0]
        first["df"] = {"size": 300 * GIB, "used": 170 * GIB, "available": 130 * GIB}
        _ = self.host.ledger.write_text(json.dumps(first) + "\n")
        code, message = ledger.record(self.host, NOW)
        self.assertEqual(10, code)
        self.assertIn("used +30.0 GiB since", message)

    def test_the_ledger_keeps_its_last_400_lines(self) -> None:
        for index in range(405):
            ledger.append(self.host.ledger, {"index": index})
        kept = self.lines()
        self.assertEqual(400, len(kept))
        self.assertEqual(({"index": 5}, {"index": 404}), (kept[0], kept[-1]))
        self.assertEqual(0o700, stat.S_IMODE(os.stat(self.host.ledger.parent).st_mode))

    def test_a_ledger_with_undecodable_bytes_does_not_stop_later_runs(self) -> None:
        self.host.ledger.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        _ = self.host.ledger.write_bytes(b"\xff\xfe not text\n")
        code, message = ledger.record(self.host, NOW)
        self.assertEqual(0, code, message)
        self.assertEqual(1, len(self.lines()))

    def test_a_failed_write_leaves_no_temporary_file(self) -> None:
        with patch("os.fsync", side_effect=OSError(28, "No space left on device")), self.assertRaises(OSError):
            ledger.append(self.host.ledger, {"index": 1})
        self.assertEqual([], sorted(path.name for path in self.host.ledger.parent.glob("*.tmp")))

    def test_a_repository_that_cannot_be_found_is_incomplete(self) -> None:
        stray = self.top / "not-a-repository"
        stray.mkdir()
        host = dataclasses.replace(self.host, start=stray)
        with patch.dict(os.environ, {"GIT_CEILING_DIRECTORIES": str(self.top)}):
            code, message = ledger.record(host, NOW)
        self.assertEqual(30, code)
        self.assertTrue(message.startswith("storage ledger: INCOMPLETE, git "), message)


class Status(unittest.TestCase):
    top: Path = Path()

    @override
    def setUp(self) -> None:
        self.top = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()

    def test_no_ledger_yet(self) -> None:
        line = ledger.status_line(self.top / "ledger.jsonl", NOW)
        self.assertTrue(line.startswith("storage ledger: no ledger yet"), line)
        with patch.dict(os.environ, {"XDG_STATE_HOME": str(self.top)}), contextlib.redirect_stdout(io.StringIO()) as out:
            self.assertEqual(0, ledger.main(["status"]))
        self.assertIn("no ledger yet", out.getvalue())
        self.assertIn(str(self.top / "icarus-storage" / "ledger.jsonl"), out.getvalue())

    def test_the_latest_line_and_its_age(self) -> None:
        path = self.top / "ledger.jsonl"
        ledger.append(path, {**entry(NOW - 3 * DAY), "message": "storage ledger: OK, old"})
        ledger.append(path, {**entry(NOW - 2 * 3600), "message": "storage ledger: WARNING, newest"})
        self.assertEqual("storage ledger: WARNING, newest (recorded 2 h ago)", ledger.status_line(path, NOW))
        ledger.append(path, {**entry(NOW - 3 * DAY), "message": "storage ledger: OK, stale"})
        self.assertIn("STALE", ledger.status_line(path, NOW))

    def test_an_unreadable_ledger_is_reported_not_raised(self) -> None:
        path = self.top / "ledger.jsonl"
        _ = path.write_text("{not json\n")
        self.assertTrue(ledger.status_line(path, NOW).startswith("storage ledger: unavailable"))
        path.unlink()
        path.mkdir()
        self.assertTrue(ledger.status_line(path, NOW).startswith("storage ledger: unavailable"))

    def test_memory_status_prints_the_line_and_tolerates_any_failure(self) -> None:
        with patch.dict(os.environ, {"XDG_STATE_HOME": str(self.top)}):
            self.assertTrue(online.storage_ledger_line().startswith("storage ledger: no ledger yet"))

        def broken(_path: Path | None = None, _now: float | None = None) -> str:
            raise RuntimeError("invented failure")

        with patch.object(ledger, "status_line", broken):
            self.assertEqual("storage ledger: unavailable", online.storage_ledger_line())


if __name__ == "__main__":
    _ = unittest.main()
