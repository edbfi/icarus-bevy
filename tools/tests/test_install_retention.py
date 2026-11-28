"""Install retention (F-1297) on invented installs in temporary Git repositories; no repository file is read."""

import contextlib
import io
import os
from pathlib import Path
import sys
import tempfile
import time
from typing import override
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from tools import install_retention as retention, sha256_manifest, work_gc  # noqa: E402
from tools.memory.journal import Revision, write_change_set  # noqa: E402
from tools.memory.model import Record  # noqa: E402
from tools.memory.paths import ProtectedPathsError  # noqa: E402
from tools.tests.memory_fixtures import CREATED, clean_git_environment, commit_all, evidence, new_repository, run_git  # noqa: E402

OLD = time.time() - 30 * 24 * 3600
EXTRA = ("IcarusServer.exe", "Engine/Binaries/Win64/engine.dll", "Icarus/Content/Paks/pakchunk0-WindowsServer.pak",
         "Icarus/Binaries/Win64/steamclient64.dll", "Icarus/Config/DefaultGame.ini", "steamapps/temp/.keep")


def load(text: str) -> dict[object, object]:
    value = work_gc.load_object(text)
    assert value is not None
    return value


def no_processes() -> set[Path]:
    return set()


class Fixture(unittest.TestCase):
    top: Path = Path()
    root: Path = Path()
    pin: int = 0
    protected: set[Path] = set()
    running: set[Path] | None = None

    @override
    def setUp(self) -> None:
        self.top = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.root = self.top / "primary"
        self.root.mkdir()
        self.enterContext(clean_git_environment())
        new_repository(self.root)
        self.protected = set()
        self.running = set()

    def write(self, rel: str, data: bytes = b"x") -> Path:
        path = self.root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        _ = path.write_bytes(data)
        return path

    def install(self, rel: str, build: int, extra: tuple[str, ...] = EXTRA) -> Path:
        for kept in retention.KEPT:
            _ = self.write(f"{rel}/{kept}", f'"AppState"\n{{\n\t"appid"\t\t"2089300"\n\t"buildid"\t\t"{build}"\n}}\n'.encode()
                           if kept == retention.ACF else f"{kept} of {build}".encode())
        for name in extra:
            _ = self.write(f"{rel}/{name}", f"{name} of {build}".encode() * 64)
        return self.root / rel

    def age(self) -> None:
        for parent, dirs, files in os.walk(self.root):
            if ".git" in Path(parent).parts:
                continue
            for name in (*dirs, *files):
                os.utime(Path(parent) / name, (OLD, OLD), follow_symlinks=False)

    def processes(self, *paths: Path | None) -> None:
        """Running processes use ``paths``; ``None`` alone means liveness is unknown."""
        self.running = None if paths == (None,) else {path for path in paths if path is not None}

    def plan(self, pin: int) -> retention.Plan:
        return retention.plan(self.root, pin)

    def guards(self, pin: int) -> retention.Guards:
        def protected(_root: Path) -> set[Path]:
            return self.protected

        def live() -> set[Path] | None:
            return self.running

        return retention.Guards(pin=lambda _root: pin, protected=protected, live=live)

    def propose(self, pin: int, name: str = "proposal") -> Path:
        out = self.root / "work" / "review-20261128" / name
        _ = retention.write_proposal(self.plan(pin), out)
        return out / "rows.tsv"

    def apply(self, manifest: Path, pin: int, guards: retention.Guards | None = None) -> list[retention.Outcome]:
        return retention.apply(self.root, manifest, "Owner approved (test)", guards=guards or self.guards(pin))

    def six_builds(self) -> None:
        """Today's shape, invented: two root installs sharing nothing, four case installs, one pinned."""
        _ = self.install("icarus-server-101", 101)
        _ = self.install("icarus-server-102", 102)
        _ = self.install("work/a-20261107/official", 103)
        _ = self.install("work/b-20261113/official", 104)
        _ = self.install("work/c-20261119/official", 105)
        _ = self.install("work/d-20261127/official", 106)


class RuleTests(Fixture):
    def test_the_owner_rule_is_the_policy(self) -> None:
        self.assertEqual((retention.COMPLETE_CAP, retention.REDUCED_CAP), (3, 5))
        self.assertEqual(retention.KEPT, (
            "Icarus/Binaries/Win64/IcarusServer-Win64-Shipping.exe", "Icarus/Binaries/Win64/IcarusServer-Win64-Shipping.pdb",
            "steamapps/appmanifest_2089300.acf", "Icarus/Config/version.json"))
        self.assertEqual(retention.EXCLUDED_ROOTS, ("icarus-orig", "icarus-client-orig"))

    def test_caps_and_the_pin_moving_up_by_one(self) -> None:
        builds = list(range(1, 11))
        self.assertEqual(retention.targets(builds, 8), {
            10: retention.NEWER, 9: retention.NEWER, 8: retention.COMPLETE, 7: retention.COMPLETE, 6: retention.COMPLETE,
            5: retention.REDUCED, 4: retention.REDUCED, 3: retention.REDUCED, 2: retention.REDUCED, 1: retention.REDUCED})
        moved = retention.targets(builds, 9)
        self.assertEqual([build for build in builds if moved[build] == retention.COMPLETE], [7, 8, 9])
        self.assertEqual([build for build in builds if moved[build] == retention.REDUCED], [2, 3, 4, 5, 6])
        self.assertEqual(moved[1], retention.REMOVED, "the sixth reduced build is removed entirely")
        self.assertEqual(moved[10], retention.NEWER)

    def test_a_pin_without_an_install_still_keeps_two_builds_below_it(self) -> None:
        self.assertEqual(retention.targets([1, 2, 3, 5], 4),
                         {5: retention.NEWER, 3: retention.COMPLETE, 2: retention.COMPLETE, 1: retention.REDUCED})

    def test_pin_is_read_from_origin_main(self) -> None:
        _ = self.write("config/release.toml", b"[release]\napp_id = 2089300\nbuild_id = 106\n")
        commit_all(self.root)
        _ = self.write("config/release.toml", b"[release]\nbuild_id = 107\n")
        self.assertEqual(retention.accepted_pin(self.root), 106, "an unmerged pin move does not count")
        for text in ("[release]\nbuild_id = '106'\n", "[other]\nbuild_id = 1\n", "not toml ["):
            with self.subTest(text=text), self.assertRaises(retention.RetentionError):
                _ = retention.pin_build(text)


class DiscoveryTests(Fixture):
    def test_discovers_root_and_case_installs_only(self) -> None:
        self.six_builds()
        _ = self.install("icarus-orig", 100)
        _ = self.install("icarus-client-orig", 99)
        _ = self.install("icarus-server-latest", 98)
        _ = self.install("work/nested/deeper/official", 97)
        _ = self.write("work/partial-20261106/official/Icarus/Binaries/Win64/IcarusServer-Win64-Shipping.exe")
        _ = self.install("icarus-server-200", 106)
        installs, notices = retention.discover(self.root)
        self.assertEqual(sorted(install.build for install in installs), [101, 102, 103, 104, 105, 106, 106])
        self.assertTrue(all("orig" not in install.path.as_posix() for install in installs))
        self.assertTrue(any("partial-20261106/official: no steamapps" in notice for notice in notices))
        self.assertTrue(any("icarus-server-200: its app manifest says build 106" in notice for notice in notices))

    def test_two_trees_of_one_build_follow_the_build(self) -> None:
        self.six_builds()
        _ = self.install("work/copy-20261108/official", 103)
        report = self.plan(106)
        same = [entry for entry in report.entries if entry.install.build == 103]
        self.assertEqual([entry.target for entry in same], [retention.REDUCED, retention.REDUCED])
        self.assertTrue(all(entry.rows for entry in same))
        self.assertTrue(any("build 103 has 2 installs" in notice for notice in report.notices))

    def test_classification_and_exit_status(self) -> None:
        self.six_builds()
        report = self.plan(106)
        self.assertEqual({entry.install.build: (entry.state, entry.target) for entry in report.entries}, {
            106: (retention.COMPLETE, retention.COMPLETE), 105: (retention.COMPLETE, retention.COMPLETE),
            104: (retention.COMPLETE, retention.COMPLETE), 103: (retention.COMPLETE, retention.REDUCED),
            102: (retention.COMPLETE, retention.REDUCED), 101: (retention.COMPLETE, retention.REDUCED)})
        self.assertTrue(report.exceeded())
        pin = self.write("pin.toml", b"[release]\nbuild_id = 106\n")
        for args, expected in ((["status"], 1), (["status", "--json"], 1)):
            with self.subTest(args=args), contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertEqual(retention.main(["--root", str(self.root), "--pin", str(pin), *args]), expected)
            self.assertIn("101", out.getvalue())
        reduced = self.install("work/e-20261001/official", 90, extra=())
        entry = next(item for item in self.plan(106).entries if item.install.path == reduced)
        self.assertEqual((entry.state, entry.target), (retention.REDUCED, retention.REDUCED))
        self.assertTrue(any("should be complete but is reduced" in notice for notice in self.plan(91).notices))


class ProposalTests(Fixture):
    def test_rows_never_list_kept_files_their_parents_or_originals(self) -> None:
        self.six_builds()
        _ = self.install("icarus-orig", 50)
        manifest = self.propose(106)
        rows = retention.read_rows(manifest)
        listed = {row.path for row in rows}
        installs = [self.root / "icarus-server-101", self.root / "icarus-server-102", self.root / "work/a-20261107/official"]
        for install in installs:
            for kept in retention.KEPT:
                for path in (install / kept, *(install / kept).parents):
                    self.assertNotIn(path, listed)
        self.assertFalse(any("icarus-orig" in row.path.as_posix() for row in rows))
        self.assertFalse(any("work/b-" in row.path.as_posix() or "work/d-" in row.path.as_posix() for row in rows))
        self.assertIn(self.root / "icarus-server-101/Engine", listed, "a directory without kept files is one row")
        self.assertIn(self.root / "icarus-server-101/Icarus/Binaries/Win64/steamclient64.dll", listed)
        self.assertIn(self.root / "icarus-server-101/steamapps/temp", listed)
        self.assertEqual({row.action for row in rows}, {retention.REDUCE})
        for row in rows:
            self.assertEqual(row.method == retention.RM_RF, row.path.is_dir())
            self.assertGreater(row.allocated, 0)
        summary = load((manifest.parent / "summary.json").read_text())
        self.assertEqual(summary["rows"], len(rows))
        self.assertEqual(summary["allocated_bytes"], sum(row.allocated for row in rows))
        kept = manifest.parent / "kept-101-icarus-server-101.sha256"
        entries = sha256_manifest.read_manifest(self.root, kept)
        assert entries is not None
        self.assertEqual([entry.path for entry in entries], [f"icarus-server-101/{rel}" for rel in retention.KEPT])
        self.assertTrue(all(entry.candidates[-1].is_file() for entry in entries), "entries resolve against the repository root")
        with self.assertRaises(retention.RetentionError):
            _ = retention.write_proposal(self.plan(106), manifest.parent)

    def test_builds_beyond_the_reduced_cap_are_removed_whole(self) -> None:
        for build in range(1, 10):
            _ = self.install(f"icarus-server-{build}", build, extra=("IcarusServer.exe",) if build < 7 else EXTRA)
        rows = retention.read_rows(self.propose(9))
        self.assertEqual([row for row in rows if row.action == retention.REMOVE][0].path, self.root / "icarus-server-1")
        self.assertEqual(len([row for row in rows if row.action == retention.REMOVE]), 1)

    def test_freed_estimate_counts_hard_links_once_and_only_when_all_go(self) -> None:
        self.six_builds()
        shared = self.root / "icarus-server-101/Engine/shared.bin"
        _ = shared.write_bytes(b"s" * 65536)
        os.link(shared, self.root / "icarus-server-102/Engine/shared.bin")
        os.link(shared, self.root / "work/d-20261127/official/Engine/shared.bin")
        both = [row for row in self.plan(106).rows if "icarus-server-10" in row.path.as_posix() and row.path.name == "Engine"]
        alone = sum(retention.measure(row.path).allocated for row in both)
        blocks = os.lstat(shared).st_blocks * 512
        self.assertEqual(retention.freed_estimate(both), alone - 2 * blocks, "a link the pinned install keeps frees nothing")
        os.unlink(self.root / "work/d-20261127/official/Engine/shared.bin")
        self.assertEqual(retention.freed_estimate(both), alone - blocks, "removing both links frees the file once")


class ApplyTests(Fixture):
    def ready(self) -> Path:
        self.six_builds()
        _ = self.install("icarus-orig", 50)
        manifest = self.propose(106)
        self.age()
        return manifest

    def skipped(self, outcomes: list[retention.Outcome], check: str) -> list[retention.Outcome]:
        return [outcome for outcome in outcomes if outcome.result.startswith(f"skipped: {check} ")]

    def test_reduces_to_the_kept_files_and_logs_each_path(self) -> None:
        manifest = self.ready()
        rows = retention.read_rows(manifest)
        outcomes = self.apply(manifest, 106)
        self.assertEqual([outcome.result for outcome in outcomes], ["removed"] * len(rows))
        for install in ("icarus-server-101", "icarus-server-102", "work/a-20261107/official"):
            left = sorted(path.relative_to(self.root / install).as_posix() for path in (self.root / install).rglob("*") if path.is_file())
            self.assertEqual(left, sorted(retention.KEPT))
        self.assertTrue((self.root / "work/b-20261113/official/Engine").is_dir())
        self.assertTrue((self.root / "icarus-orig/Engine").is_dir())
        log = [load(line) for line in (self.root / "work/.gc/log.jsonl").read_text().splitlines()]
        self.assertEqual([entry["path"] for entry in log], [str(row.path) for row in rows])
        self.assertEqual({tuple(sorted(map(str, entry))) for entry in log}, {("authorization", "date", "path", "recheck", "result")})
        receipt = self.root / str(log[0]["recheck"])
        self.assertEqual(len(receipt.read_text().splitlines()), 2 * len(rows), "an attempt line, then the result")
        report = self.plan(106)
        self.assertFalse(report.exceeded())
        self.assertEqual({entry.state for entry in report.entries if entry.install.build < 104}, {retention.REDUCED})
        again = self.apply(manifest, 106)
        self.assertEqual({outcome.result.split(" ")[1] for outcome in again}, {"exists"})

    def test_a_build_beyond_the_reduced_cap_is_removed_whole(self) -> None:
        for build in range(1, 10):
            _ = self.install(f"icarus-server-{build}", build, extra=("IcarusServer.exe",) if build < 7 else EXTRA)
        manifest = self.propose(9)
        self.age()
        rows = retention.read_rows(manifest)
        whole = [row for row in rows if row.action == retention.REMOVE]
        self.assertEqual([row.path for row in whole], [self.root / "icarus-server-1"])
        outcomes = self.apply(manifest, 9)
        self.assertEqual({outcome.result for outcome in outcomes}, {"removed"})
        self.assertFalse((self.root / "icarus-server-1").exists())
        log = [load(line) for line in (self.root / "work/.gc/log.jsonl").read_text().splitlines()]
        self.assertIn(str(self.root / "icarus-server-1"), [entry["path"] for entry in log])
        self.assertFalse(self.plan(9).exceeded())
        # A forged whole-install row for a build the rule keeps is not proposed, so it is skipped.
        forged = self.root / "work/review-20261128/forged-remove.tsv"
        _ = forged.write_text(manifest.read_text().splitlines()[0] + f"\nremove\trm-rf\t4096\t{self.root / 'icarus-server-9'}\n")
        self.assertTrue(self.apply(forged, 9)[0].result.startswith("skipped: still-proposed"))
        self.assertTrue((self.root / "icarus-server-9/Engine").is_dir())

    def test_a_protected_path_is_skipped(self) -> None:
        manifest = self.ready()
        self.protected.update({self.root / "icarus-server-101/Engine/Binaries/Win64/engine.dll", self.root / "icarus-server-102"})
        outcomes = self.apply(manifest, 106)
        skipped = {outcome.row.path for outcome in self.skipped(outcomes, "unprotected")}
        self.assertIn(self.root / "icarus-server-101/Engine", skipped, "a row containing a protected path")
        self.assertTrue(all(path.is_relative_to(self.root / "icarus-server-102") for path in skipped - {self.root / "icarus-server-101/Engine"}))
        self.assertTrue((self.root / "icarus-server-101/Engine/Binaries/Win64/engine.dll").exists())
        self.assertFalse((self.root / "work/a-20261107/official/Engine").exists(), "other rows continue")

    def test_unknown_protected_paths_skip_everything(self) -> None:
        manifest = self.ready()

        def unknown(_root: Path) -> set[Path]:
            raise ProtectedPathsError("invented: journal unreadable")

        outcomes = self.apply(manifest, 106, retention.Guards(pin=lambda _root: 106, protected=unknown, live=no_processes))
        self.assertTrue(all(outcome.result.startswith("skipped: rule fail: protected paths unknown") for outcome in outcomes))
        self.assertTrue((self.root / "icarus-server-101/Engine").exists())

    def test_an_unreadable_app_manifest_skips_rows_and_the_run_continues(self) -> None:
        manifest = self.ready()
        broken = self.root / "work/a-20261107/official" / retention.ACF
        _ = broken.write_text("no build here\n")
        os.utime(broken, (OLD, OLD))
        outcomes = self.apply(manifest, 106)
        self.assertTrue(outcomes)
        self.assertTrue(all(outcome.result.startswith("skipped: rule fail:") for outcome in outcomes))
        self.assertTrue((self.root / "icarus-server-101/Engine").exists(), "discovery fails closed for every row")

    def test_a_live_process_skips_its_install(self) -> None:
        manifest = self.ready()
        self.processes(self.root / "icarus-server-102/Icarus/Binaries/Win64/IcarusServer-Win64-Shipping.exe")
        outcomes = self.apply(manifest, 106)
        self.assertTrue(self.skipped(outcomes, "not-live"))
        self.assertTrue(all(outcome.row.path.is_relative_to(self.root / "icarus-server-102") for outcome in self.skipped(outcomes, "not-live")))
        self.assertTrue((self.root / "icarus-server-102/Engine").exists())
        self.assertFalse((self.root / "icarus-server-101/Engine").exists())
        self.processes(None)
        unknown = self.apply(manifest, 106)
        self.assertTrue(all(outcome.result.startswith("skipped:") for outcome in unknown))

    def test_a_recent_change_anywhere_in_the_install_skips_it(self) -> None:
        manifest = self.ready()
        os.utime(self.root / "work/a-20261107/official/Icarus/Config/version.json")
        outcomes = self.apply(manifest, 106)
        recent = self.skipped(outcomes, "settled")
        self.assertTrue(recent)
        self.assertTrue(all(outcome.row.path.is_relative_to(self.root / "work/a-20261107/official") for outcome in recent))
        self.assertEqual(len(recent), len([row for row in retention.read_rows(manifest) if "work/a-" in row.path.as_posix()]))

    def test_a_changed_size_skips_the_row(self) -> None:
        manifest = self.ready()
        grown = self.root / "icarus-server-101/Icarus/Binaries/Win64/steamclient64.dll"
        _ = grown.write_bytes(b"g" * 1024 * 1024)
        os.utime(grown, (OLD, OLD))
        outcomes = self.apply(manifest, 106)
        self.assertEqual([outcome.row.path for outcome in self.skipped(outcomes, "size")], [grown])
        self.assertTrue(grown.exists())

    def test_a_row_no_longer_proposed_is_skipped(self) -> None:
        manifest = self.ready()
        rows = (self.root / "work/review-20261128/proposal/rows.tsv").read_text()
        kept = self.root / "icarus-server-101" / retention.KEPT[0]
        orig = self.root / "icarus-orig/Engine"
        loose = self.write("work/loose-20261101/notes.md")
        os.utime(loose, (OLD, OLD))
        forged = self.root / "work/review-20261128/forged.tsv"
        _ = forged.write_text(rows + f"reduce\trm\t4096\t{kept}\nreduce\trm-rf\t4096\t{orig}\nreduce\trm\t4096\t{loose}\n")
        outcomes = self.apply(forged, 104)
        self.assertEqual({outcome.row.path for outcome in outcomes if outcome.result == "removed"},
                         {row.path for row in retention.read_rows(manifest) if "icarus-server-101" in row.path.as_posix()},
                         "with the pin two lower, only the oldest build still leaves the complete set")
        results = {outcome.row.path: outcome.result for outcome in outcomes}
        self.assertTrue(results[kept].startswith("skipped: not-kept"))
        self.assertTrue(results[orig].startswith("skipped: outside-excluded-roots"))
        self.assertTrue(results[loose].startswith("skipped: inside-install"))
        self.assertTrue(results[self.root / "work/a-20261107/official/Engine"].startswith("skipped: still-proposed"))
        for path in (kept, orig, loose, self.root / "work/a-20261107/official/Engine"):
            self.assertTrue(path.exists())

    def test_symlinks_and_malformed_manifests(self) -> None:
        manifest = self.ready()
        target = self.root / "icarus-server-101/Engine"
        moved = self.root / "work/elsewhere-20261101/Engine"
        moved.parent.mkdir(parents=True)
        _ = target.rename(moved)
        target.symlink_to(moved)
        outcome = next(item for item in self.apply(manifest, 106) if item.row.path == target)
        self.assertTrue(outcome.result.startswith("skipped: not-symlink"))
        self.assertTrue(moved.is_dir())
        for text in ("action\tmethod\n", "action\tmethod\tallocated_bytes\tpath\nreduce\trm\t1\trelative/path\n",
                     f"action\tmethod\tallocated_bytes\tpath\nreduce\trm\t1\t{self.root}/a/*\n",
                     f"action\tmethod\tallocated_bytes\tpath\nprune\trm\t1\t{self.root}/a\n"):
            bad = self.write("work/review-20261128/bad.tsv", text.encode())
            with self.subTest(text=text), self.assertRaises(retention.RetentionError):
                _ = self.apply(bad, 106)
        with self.assertRaises(retention.RetentionError):
            _ = retention.apply(self.root, manifest, "  ", guards=self.guards(106))


class EvidenceProcedureTests(Fixture):
    """The procedure of .agents/rules/storage.md through the real ``memory protected-paths``: a complete-install
    manifest record holds the install until the kept files' manifest supersedes it on origin/main."""

    def setup_build(self) -> tuple[Path, Path]:
        self.six_builds()
        install = self.root / "work/a-20261107/official"
        lines = [f"{'0' * 64}  {path.relative_to(self.root).as_posix()}" for path in sorted(install.rglob("*")) if path.is_file()]
        complete = self.write("work/a-20261107/official-fixity.sha256", ("\n".join(lines) + "\n").encode())
        _ = write_change_set(self.root, CREATED, [Revision.of(Record.from_json(evidence("M-101", complete.relative_to(self.root).as_posix())))])
        commit_all(self.root)
        manifest = self.propose(106)
        self.age()
        return manifest, manifest.parent / "kept-103-work_a-20261107_official.sha256"

    def guards_with_memory(self) -> retention.Guards:
        return retention.Guards(pin=lambda _root: 106, live=no_processes)

    def test_supersession_must_be_accepted_before_apply_finds_the_paths_unprotected(self) -> None:
        manifest, kept = self.setup_build()
        def held(outcomes: list[retention.Outcome]) -> set[Path]:
            return {outcome.row.path for outcome in outcomes if outcome.result.startswith("skipped: unprotected")}

        first = self.apply(manifest, 106, self.guards_with_memory())
        self.assertTrue(held(first))
        self.assertTrue(all(path.is_relative_to(self.root / "work/a-20261107/official") for path in held(first)))
        self.assertTrue((self.root / "work/a-20261107/official/Engine").exists())

        superseder = Revision.of(Record.from_json(evidence("M-102", kept.relative_to(self.root).as_posix(), kind="manifest", supersedes=["M-101"])))
        proposing = self.top / "proposing"
        _ = run_git(self.root, "worktree", "add", "-q", "--detach", str(proposing))
        _ = write_change_set(proposing, CREATED.replace(second=1), [superseder])
        manifest = self.propose(106, "proposal-2")
        self.age()
        self.assertTrue(held(self.apply(manifest, 106, self.guards_with_memory())), "a proposed supersession releases nothing")

        with patch.object(sha256_manifest, "REMOVAL_RECEIPTS", frozenset({"M-101"})):
            self.assertTrue(held(self.apply(manifest, 106, self.guards_with_memory())),
                            "a removal receipt leaves its entries pinned lexically, so it releases nothing")

        _ = write_change_set(self.root, CREATED.replace(second=1), [superseder])
        commit_all(self.root)
        outcomes = self.apply(manifest, 106, self.guards_with_memory())
        self.assertEqual(held(outcomes), set())
        self.assertFalse((self.root / "work/a-20261107/official/Engine").exists())
        for rel in retention.KEPT:
            self.assertTrue((self.root / "work/a-20261107/official" / rel).is_file())


if __name__ == "__main__":
    _ = unittest.main()
