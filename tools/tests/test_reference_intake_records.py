"""The journal record lookup behind ``--reference-input``: only active records accepted on origin/main count."""

from pathlib import Path
import tempfile
import unittest

from tools.memory.journal import Revision, write_change_set
from tools.memory.model import Record
from tools.reference_intake import EvidenceRecord, JournalRecords
from tools.tests.memory_fixtures import CREATED, DIGEST, clean_git_environment, commit_all, evidence, new_repository, release, write

MANIFEST = "work/kept-case/intake/official-fixity.sha256"
FIXITY = "work/kept-case/official/fixity.sha256"


def retire(root: Path, identifier: str, path: str, second: int) -> None:
    active = Revision.of(Record.from_json(evidence(identifier, path)))
    retired = Revision.of(Record.from_json(evidence(identifier, path, status="retired")), prev=[active.rev])
    _ = write_change_set(root, CREATED.replace(second=second), [retired])


class JournalRecordsTests(unittest.TestCase):
    def test_only_active_accepted_records_select_an_install(self) -> None:
        with tempfile.TemporaryDirectory() as directory, clean_git_environment():
            root = Path(directory)
            new_repository(root)
            _ = write(root, [evidence("M-201", MANIFEST), evidence("M-202", "work/old/intake/fixity.sha256"),
                             evidence("M-203", FIXITY), evidence("M-204", "work/other/intake/fixity.sha256"),
                             release("REL-9.0.1", "90000001", "90000000")])
            retire(root, "M-202", "work/old/intake/fixity.sha256", 1)
            commit_all(root)
            # In this checkout only: a proposal not yet accepted, and a retirement not yet accepted.
            _ = write(root, [evidence("M-205", "work/new/intake/fixity.sha256")], second=2)
            retire(root, "M-204", "work/other/intake/fixity.sha256", 3)
            records = JournalRecords(root)
            self.assertEqual(records.evidence("M-201"), EvidenceRecord("M-201", MANIFEST, DIGEST))
            for identifier, expected in (("M-200", "not an evidence record in origin/main"),
                                         ("REL-9.0.1", "not an evidence record"),
                                         ("M-202", "retired in origin/main"),
                                         ("M-205", "not an evidence record in origin/main"),
                                         ("M-204", "retired in this checkout")):
                with self.subTest(identifier=identifier), self.assertRaisesRegex(ValueError, expected):
                    _ = records.evidence(identifier)
            self.assertEqual(records.evidence_at(FIXITY), (EvidenceRecord("M-203", FIXITY, DIGEST),))
            self.assertEqual(records.evidence_at("work/old/intake/fixity.sha256"), ())
            self.assertEqual(records.release(90000001), "9.0.1.1-test")
            self.assertIsNone(records.release(90000002))

    def test_an_unreadable_acceptance_ref_selects_nothing(self) -> None:
        with tempfile.TemporaryDirectory() as directory, clean_git_environment():
            root = Path(directory)
            new_repository(root)
            _ = write(root, [evidence("M-201", MANIFEST)])
            with self.assertRaisesRegex(ValueError, "cannot read the evidence records"):
                _ = JournalRecords(root).evidence("M-201")


if __name__ == "__main__":
    _ = unittest.main()
