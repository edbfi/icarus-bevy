"""An authored kept install under ``work/<case>/official``, its complete manifest and a fake record lookup.

Nothing here is an original file: the "executable", data file and Steam app manifest are invented bytes.
"""

import hashlib
from pathlib import Path
from typing import final

from tools.reference_intake import EvidenceRecord
from tools.run_reference_offline import REFERENCE_EXE, digest
from tools.runtime_types import JsonObject

IDENTIFIER = "M-9001"
BUILD_ID = 90000001
RELEASE = "9.0.1.1-test"


@final
class FakeRecords:
    """``reference_intake.Records`` over invented records: only what is added here is active and accepted."""

    def __init__(self) -> None:
        self.records: dict[str, EvidenceRecord] = {}
        self.releases: dict[int, str] = {}

    def add(self, identifier: str, path: Path, root: Path) -> None:
        self.records[identifier] = EvidenceRecord(identifier, path.relative_to(root).as_posix(), digest(path))

    def evidence(self, identifier: str) -> EvidenceRecord:
        record = self.records.get(identifier)
        if record is None:
            raise ValueError(f"reference input {identifier} is not an active accepted evidence record")
        return record

    def evidence_at(self, path: str) -> tuple[EvidenceRecord, ...]:
        return tuple(record for record in self.records.values() if record.path == path)

    def release(self, build_id: int) -> str | None:
        return self.releases.get(build_id)


def app_manifest(build_id: int, size_on_disk: int, *, app_id: str = "2089300", state: str = "4", extra: str = "") -> bytes:
    """An invented Steam app manifest in the ``appmanifest_*.acf`` layout."""
    return ('"AppState"\n{\n'
            + f'\t"appid"\t\t"{app_id}"\n\t"StateFlags"\t\t"{state}"\n'
            + '\t"installdir"\t\t"Authored Server"\n'
            + f'\t"SizeOnDisk"\t\t"{size_on_disk}"\n\t"buildid"\t\t"{build_id}"\n{extra}'
            + '\t"InstalledDepots"\n\t{\n\t\t"1"\n\t\t{\n\t\t\t"size"\t\t"1"\n\t\t}\n\t}\n}\n').encode()


@final
class KeptInstall:
    """A complete authored install, its manifest in the case's ``intake/`` and a record naming that manifest."""

    def __init__(self, root: Path, case: str = "kept-case", identifier: str = IDENTIFIER, build_id: int = BUILD_ID) -> None:
        self.root: Path = root
        self.identifier: str = identifier
        self.build_id: int = build_id
        self.case: Path = root / "work" / case
        self.install: Path = self.case / "official"
        self.manifest: Path = self.case / "intake/official-fixity.sha256"
        self.manifest.parent.mkdir(parents=True)
        self.reference: Path = self.install / REFERENCE_EXE
        self.reference.parent.mkdir(parents=True)
        _ = self.reference.write_bytes(b"authored server fixture")
        self.data: Path = self.install / "authored data.test"
        _ = self.data.write_bytes(b"authored package fixture")
        self.downloading: Path = self.install / "steamapps/downloading"
        self.downloading.mkdir(parents=True)
        self.steam_temp: Path = self.install / "steamapps/temp"
        self.steam_temp.mkdir()
        self.app_manifest: Path = self.install / "steamapps/appmanifest_2089300.acf"
        self.records: FakeRecords = FakeRecords()
        self.records.releases[build_id] = RELEASE
        self.write_app_manifest()
        self.manifest_body: str = self.body(self.reference, self.data, self.app_manifest)
        self.write_manifest(self.manifest_body)

    def write_app_manifest(self, data: bytes | None = None) -> None:
        size = sum(path.stat().st_size for path in (self.reference, self.data) if path.exists())
        _ = self.app_manifest.write_bytes(data if data is not None else app_manifest(self.build_id, size))

    def body(self, *paths: Path) -> str:
        return "".join(f"{digest(path)}  {path.relative_to(self.root)}\n" for path in paths)

    def write_manifest(self, body: str) -> None:
        """Write the manifest and re-pin the record to its new bytes."""
        _ = self.manifest.write_text(body)
        self.records.add(self.identifier, self.manifest, self.root)

    def relist(self) -> None:
        """Rewrite the app manifest and manifest after an authored change to the listed files."""
        self.write_app_manifest()
        self.manifest_body = self.body(self.reference, self.data, self.app_manifest)
        self.write_manifest(self.manifest_body)

    def add_in_tree_fixity(self, body: str, *, pinned: bool = True) -> Path:
        """An install-root ``fixity.sha256`` (as an intake may keep), optionally pinned by its own record."""
        path = self.install / "fixity.sha256"
        _ = path.write_text(body)
        if pinned:
            self.records.add("M-9002", path, self.root)
        return path

    def in_tree_line(self, path: Path) -> str:
        return f"{hashlib.sha256(path.read_bytes()).hexdigest()}  {path.relative_to(self.install)}\n"

    def binding(self, authorization_source: str, *, release: bool = True) -> JsonObject:
        binding: JsonObject = {"evidence": self.identifier, "build_id": self.build_id, "manifest": str(self.manifest),
                               "manifest_sha256": digest(self.manifest), "authorization_source": authorization_source}
        if release:
            binding["release"] = RELEASE
        return binding
