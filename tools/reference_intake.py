"""Fixity and Linux bind-mount verification for a kept official install named by its evidence record.

A launcher's ``--reference-input M-<digits>`` names an evidence record whose file is a complete sha256
manifest of one install at ``work/<case>/official``. The record must be active in ``origin/main``'s
journal (accepted) and in this checkout's, with the same path and digest. The manifest must match the
record's digest; every line must be a ``sha256sum`` line naming a repository-relative file inside that
one install (a manifest that lists anything else is refused). The install's own
``steamapps/appmanifest_2089300.acf``, itself listed, gives the build id, and the listed files other
than it must total exactly its ``SizeOnDisk``: a reduced install (executable and PDB only) is refused
as incomplete before any hashing. ``verify_install`` then hashes the whole tree: every file a regular
file with one link and listed with its digest, nothing missing, nothing unlisted except one install-root
``fixity.sha256`` that is itself pinned by an active accepted evidence record and whose every line
repeats a manifest line (the partial in-tree fixity some intakes keep).
"""

from collections.abc import Sequence
from dataclasses import dataclass, field
import hashlib
import os
from pathlib import Path
import re
import shlex
import socket
import stat
import sys
import time
from typing import Protocol

from tools.memory.gitio import GitError
from tools.memory.journal import JournalError, read_git, read_tree
from tools.memory.state import State, replay
from tools.sha256_manifest import DIGEST_LINE

APP_ID = "2089300"
APP_MANIFEST = Path(f"steamapps/appmanifest_{APP_ID}.acf")
INSTALL_NAME = "official"
IN_TREE_FIXITY = Path("fixity.sha256")
EVIDENCE_ID = re.compile(r"M-[0-9]+")
SHA256_HEX = re.compile(r"[0-9a-f]{64}")
ACCEPTANCE_REF = "origin/main"
MAX_MANIFEST_BYTES = 1024**2
MAX_APP_MANIFEST_BYTES = 64 * 1024
# A Steam app manifest value line: "key"<whitespace>"value".
ACF_VALUE = re.compile(r'\s*"([A-Za-z]+)"\s+"([^"]*)"\s*')
# Steam's fully-installed state flag.
ACF_INSTALLED = "4"
DOCKER_SOCKET = Path("/run/docker.sock")
MOUNT_RECEIPT = ".reference-mount-verified"
FIND_FORMAT = r"%y %D %i %s %n %T@ %C@ %P\0"
MAX_INSTALL_BYTES = 16 * 1024**3
MAX_VERIFY_SECONDS = 300
EMPTY_STEAM_DIRS = frozenset({Path("steamapps/downloading"), Path("steamapps/temp")})


@dataclass(frozen=True)
class EvidenceRecord:
    """An active, accepted evidence record: its ID, repository-relative path and file digest."""

    identifier: str
    path: str
    sha256: str


class Records(Protocol):
    """The evidence and release records a reference selection is checked against."""

    def evidence(self, identifier: str) -> EvidenceRecord:
        """The active accepted evidence record ``identifier``; raises ``ValueError`` otherwise."""
        ...

    def evidence_at(self, path: str) -> tuple[EvidenceRecord, ...]:
        """Every active accepted evidence record whose path is the repository-relative ``path``."""
        ...

    def release(self, build_id: int) -> str | None:
        """The accepted release record's version string for ``build_id``, if one exists."""
        ...


class JournalRecords:
    """``Records`` read from ``origin/main``'s journal (accepted) and this checkout's journal, once."""

    def __init__(self, root: Path) -> None:
        self.root: Path = root
        self._states: tuple[State, State] | None = None

    def states(self) -> tuple[State, State]:
        if self._states is None:
            try:
                accepted = read_git(self.root, f"{ACCEPTANCE_REF}^{{commit}}")
                local = read_tree(self.root)
            except (GitError, JournalError) as error:
                raise ValueError(f"cannot read the evidence records: {error}") from error
            union = {segment.name: segment for segment in (*accepted, *local)}
            self._states = (replay(accepted), replay(union.values()))
        return self._states

    def evidence(self, identifier: str) -> EvidenceRecord:
        found: list[EvidenceRecord] = []
        for state, where in zip(self.states(), (ACCEPTANCE_REF, "this checkout"), strict=True):
            entry = state.entries.get(identifier)
            if entry is None or entry.record.type != "evidence":
                raise ValueError(f"reference input {identifier} is not an evidence record in {where}")
            if entry.conflict:
                raise ValueError(f"reference input {identifier} has conflicting revisions in {where}")
            status = state.status(identifier)
            if status != "active":
                raise ValueError(f"reference input {identifier} is {status} in {where}, not active")
            path, sha256 = entry.record.text("path"), entry.record.text("sha256")
            if not path or sha256 is None or SHA256_HEX.fullmatch(sha256) is None:
                raise ValueError(f"reference input {identifier} records no path and sha256")
            found.append(EvidenceRecord(identifier, path, sha256))
        if found[0] != found[1]:
            raise ValueError(f"reference input {identifier} differs between {ACCEPTANCE_REF} and this checkout")
        return found[0]

    def evidence_at(self, path: str) -> tuple[EvidenceRecord, ...]:
        accepted, _ = self.states()
        named: list[EvidenceRecord] = []
        for identifier, entry in accepted.entries.items():
            if entry.record.type == "evidence" and entry.record.text("path") == path:
                try:
                    named.append(self.evidence(identifier))
                except ValueError:
                    continue
        return tuple(named)

    def release(self, build_id: int) -> str | None:
        accepted, _ = self.states()
        record = accepted.release(str(build_id))
        if record is None or accepted.status(record.id) in ("superseded", "retired"):
            return None
        return record.text("version_string")


@dataclass(frozen=True)
class Intake:
    """A kept install checked against its record: ``files`` from the manifest, ``extras`` pinned by others."""

    root: Path
    files: dict[Path, str]
    evidence: str
    manifest: Path
    manifest_sha256: str
    build_id: int
    extras: dict[Path, str] = field(default_factory=dict[Path, str])

    def preserved_cases(self, repo: Path) -> tuple[Path, Path]:
        """The case holding the install and the case holding its manifest."""
        return self.root.parent, repo.joinpath(*self.manifest.relative_to(repo).parts[:2])


def canonical_parts(text: str, what: str) -> tuple[str, ...]:
    parts = tuple(text.split("/"))
    if any(part in {"", ".", ".."} or "\0" in part for part in parts):
        raise ValueError(f"noncanonical {what}")
    return parts


def read_bounded(path: Path, limit: int, what: str) -> bytes:
    """A regular, unredirected file's bytes, at most ``limit``."""
    if path.resolve(strict=True) != path:
        raise ValueError(f"redirected {what}")
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as stream:
        info = os.fstat(stream.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
            raise ValueError(f"{what} must be a regular file with one link")
        raw = stream.read(limit + 1)
    if len(raw) > limit:
        raise ValueError(f"{what} exceeds {limit} bytes")
    return raw


def parse_manifest(raw: bytes) -> tuple[Path, dict[Path, str]]:
    """The install a complete manifest covers and its install-relative file digests."""
    install: Path | None = None
    files: dict[Path, str] = {}
    for line in raw.decode("utf-8").splitlines():
        entry = DIGEST_LINE.fullmatch(line)
        if entry is None:
            raise ValueError("invalid intake digest line")
        parts = canonical_parts(entry[2], "intake manifest entry")
        if install is None:
            if len(parts) < 4 or parts[0] != "work" or parts[2] != INSTALL_NAME:
                raise ValueError(f"manifest entry is outside the install: not under work/<case>/{INSTALL_NAME}")
            install = Path(*parts[:3])
        path = Path(*parts)
        if not path.is_relative_to(install) or path == install:
            raise ValueError("manifest entry is outside the install")
        relative = path.relative_to(install)
        if relative in files:
            raise ValueError("duplicate intake digest entry")
        files[relative] = entry[1].lower()
    if install is None:
        raise ValueError("intake manifest lists no files")
    return install, files


def app_manifest_values(raw: bytes) -> dict[str, str]:
    """The install-identity values of a Steam app manifest, each required exactly once."""
    wanted = ("appid", "buildid", "StateFlags", "SizeOnDisk")
    found: dict[str, list[str]] = {key: [] for key in wanted}
    for line in raw.decode("utf-8").splitlines():
        if (match := ACF_VALUE.fullmatch(line)) is not None and match[1] in found:
            found[match[1]].append(match[2])
    values: dict[str, str] = {}
    for key in wanted:
        if len(found[key]) != 1:
            raise ValueError(f"app manifest must state {key} exactly once")
        values[key] = found[key][0]
    if values["appid"] != APP_ID or values["StateFlags"] != ACF_INSTALLED:
        raise ValueError(f"app manifest is not a fully installed app {APP_ID}")
    if not (values["buildid"].isdecimal() and values["SizeOnDisk"].isdecimal()):
        raise ValueError("app manifest buildid and SizeOnDisk must be decimal")
    return values


def in_tree_fixity(repo: Path, install: Path, files: dict[Path, str], records: Records) -> dict[Path, str]:
    """The unlisted install-root fixity file, when present: pinned by a record and repeating manifest lines."""
    path = repo / install / IN_TREE_FIXITY
    if IN_TREE_FIXITY in files or (not path.exists() and not path.is_symlink()):
        return {}
    raw = read_bounded(path, MAX_MANIFEST_BYTES, "in-tree fixity file")
    checksum = hashlib.sha256(raw).hexdigest()
    pinned = records.evidence_at((install / IN_TREE_FIXITY).as_posix())
    if not any(record.sha256 == checksum for record in pinned):
        raise ValueError(f"unlisted file in reference install: {IN_TREE_FIXITY} is not pinned by an active evidence record")
    for line in raw.decode("utf-8").splitlines():
        entry = DIGEST_LINE.fullmatch(line)
        if entry is None or files.get(Path(*canonical_parts(entry[2], "in-tree fixity entry"))) != entry[1].lower():
            raise ValueError(f"in-tree {IN_TREE_FIXITY} disagrees with the intake manifest")
    return {IN_TREE_FIXITY: checksum}


def read_intake(repo: Path, executable: Path, identifier: str, records: Records) -> Intake:
    """Check a kept install named by its evidence record, without hashing the tree (``verify_install`` does)."""
    if EVIDENCE_ID.fullmatch(identifier) is None:
        raise ValueError("reference input must be an evidence record ID (M-<digits>)")
    record = records.evidence(identifier)
    manifest_parts = canonical_parts(record.path, "intake manifest path")
    if len(manifest_parts) < 3 or manifest_parts[0] != "work":
        raise ValueError("intake manifest must lie in a case under work/")
    manifest = repo.joinpath(*manifest_parts)
    raw = read_bounded(manifest, MAX_MANIFEST_BYTES, "intake manifest")
    if hashlib.sha256(raw).hexdigest() != record.sha256:
        raise ValueError("intake manifest digest mismatch")
    install, files = parse_manifest(raw)
    if Path(*manifest_parts).is_relative_to(install):
        raise ValueError("intake manifest must lie outside the install it covers")
    for required in (executable, APP_MANIFEST):
        if required not in files:
            raise ValueError(f"intake manifest does not name the reference executable or app manifest: {required}")
    root = repo / install
    if not root.is_dir() or root.resolve(strict=True) != root:
        raise ValueError(f"redirected or missing reference install: {install}")
    missing = 0
    listed_bytes = 0
    for relative in files:
        try:
            info = os.lstat(root / relative)
        except (FileNotFoundError, NotADirectoryError):
            # A file where a listed directory should be is the same finding: the listed file is not there.
            missing += 1
            continue
        if not stat.S_ISREG(info.st_mode):
            raise ValueError(f"reference entry must be a regular file, without symbolic links: {relative}")
        if relative != APP_MANIFEST:
            listed_bytes += info.st_size
    if missing:
        raise ValueError(f"{identifier} install {install} is incomplete: {missing} of {len(files)} listed files "
                         + "are missing; a reduced install cannot be launched")
    acf = read_bounded(root / APP_MANIFEST, MAX_APP_MANIFEST_BYTES, "app manifest")
    if hashlib.sha256(acf).hexdigest() != files[APP_MANIFEST]:
        raise ValueError("app manifest digest mismatch")
    values = app_manifest_values(acf)
    if listed_bytes != int(values["SizeOnDisk"]):
        raise ValueError(f"{identifier} install {install} is incomplete: its listed files total {listed_bytes} bytes, "
                         + f"its app manifest records {values['SizeOnDisk']}")
    extras = in_tree_fixity(repo, install, files, records)
    return Intake(root, files, identifier, manifest, record.sha256, int(values["buildid"]), extras)


@dataclass(frozen=True)
class TreeIdentity:
    sha256: str
    length: int


def find_time(nanoseconds: int) -> str:
    seconds, fraction = divmod(nanoseconds, 10**9)
    if seconds < 0:
        raise ValueError("intake timestamp predates the Unix epoch")
    return f"{seconds}.{fraction:09d}0"


def identity_record(info: os.stat_result, relative: Path, kind: str) -> bytes:
    # Match GNU find's NUL-terminated output under LC_ALL=C, including the root.
    prefix = (f"{kind} {info.st_dev} {info.st_ino} {info.st_size} {info.st_nlink} "
              f"{find_time(info.st_mtime_ns)} {find_time(info.st_ctime_ns)} ")
    return prefix.encode() + (os.fsencode(relative) if relative.parts else b"") + b"\0"


def check_install_mounts(root: Path) -> None:
    for line in Path("/proc/self/mountinfo").read_bytes().splitlines():
        # Linux escapes space, tab, newline and backslash in mountinfo paths.
        unescaped = re.sub(rb"\\([0-7]{3})", lambda match: bytes([int(match[1], 8)]), line.split()[4])
        path = Path(os.fsdecode(unescaped))
        if path.is_relative_to(root):
            raise ValueError("unexpected mount within the reference install")


def walk_error(error: OSError) -> None:
    raise error


def verify_install(intake: Intake, deadline: float) -> TreeIdentity:
    """Hash once on the host and capture the identities of those same files."""
    if intake.root.resolve(strict=True) != intake.root:
        raise ValueError("redirected reference install")
    check_install_mounts(intake.root)
    expected = {**intake.files, **intake.extras}
    pending_files = set(expected)
    pending_dirs = {parent for path in pending_files for parent in path.parents}
    allowed_dirs = pending_dirs | EMPTY_STEAM_DIRS
    records: list[bytes] = []
    remaining_bytes = MAX_INSTALL_BYTES

    def check_time() -> None:
        if time.monotonic() >= deadline:
            raise TimeoutError("reference fixity verification exceeded its preparation window")

    for directory, dirs, names, parent_fd in os.fwalk(intake.root, onerror=walk_error):
        check_time()
        relative = Path(directory).relative_to(intake.root)
        if relative not in allowed_dirs:
            raise ValueError("unlisted directory in reference install")
        if relative in EMPTY_STEAM_DIRS and (dirs or names):
            raise ValueError("expected an empty Steam directory in reference install")
        pending_dirs.discard(relative)
        records.append(identity_record(os.fstat(parent_fd), relative, "d"))
        for name in dirs:
            if relative / name not in allowed_dirs or not stat.S_ISDIR(
                os.stat(name, dir_fd=parent_fd, follow_symlinks=False).st_mode
            ):
                raise ValueError("unlisted or redirected directory in reference install")
        for name in names:
            path = relative / name
            if path not in pending_files:
                raise ValueError("unlisted file in reference install")
            pending_files.remove(path)
            if not stat.S_ISREG(os.stat(name, dir_fd=parent_fd, follow_symlinks=False).st_mode):
                raise ValueError("reference entry must be a regular file, without symbolic links")
            fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent_fd)
            with os.fdopen(fd, "rb") as stream:
                info = os.fstat(stream.fileno())
                if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
                    raise ValueError("reference entry must be a regular file with one link")
                if info.st_size > remaining_bytes:
                    raise ValueError("reference install byte budget exceeded")
                record = identity_record(info, path, "f")
                checksum = hashlib.sha256()
                unread = info.st_size
                while unread:
                    check_time()
                    chunk = stream.read(min(unread, 1024**2))
                    if not chunk:
                        raise ValueError("reference entry shortened during hashing")
                    checksum.update(chunk)
                    unread -= len(chunk)
                if stream.read(1) or identity_record(os.fstat(stream.fileno()), path, "f") != record:
                    raise ValueError("reference entry changed during hashing")
                if checksum.hexdigest() != expected[path]:
                    raise ValueError(f"reference file digest mismatch: {path}")
                remaining_bytes -= info.st_size
                records.append(record)
    if pending_files or pending_dirs:
        raise ValueError("manifest entry is missing from reference install")
    data = b"".join(sorted(records))
    return TreeIdentity(hashlib.sha256(data).hexdigest(), len(data))


def local_docker_argv(argv: Sequence[str]) -> list[str]:
    return [argv[0], "--host", f"unix://{DOCKER_SOCKET}", *argv[1:]]


def verify_local_dockerd() -> None:
    """Reject environment-selected endpoints, socket forwarding and VM daemons."""
    if any(os.environ.get(key) for key in ("DOCKER_HOST", "DOCKER_CONTEXT")):
        raise ValueError("intake requires the pinned local Docker socket without host/context overrides")
    if DOCKER_SOCKET.resolve(strict=True) != DOCKER_SOCKET:
        raise ValueError("redirected Docker socket")
    info = DOCKER_SOCKET.stat()
    if not stat.S_ISSOCK(info.st_mode) or info.st_uid != 0:
        raise ValueError("intake requires a root-owned local Docker socket")
    with socket.socket(socket.AF_UNIX) as peer:
        peer.settimeout(2)
        peer.setsockopt(socket.SOL_SOCKET, socket.SO_PASSCRED, 1)
        peer.connect(str(DOCKER_SOCKET))
        peer.sendall(b"GET /_ping HTTP/1.1\r\nHost: docker\r\nConnection: close\r\n\r\n")
        # Socket activation can make the listen-time peer systemd. Verify the
        # kernel credentials of the process that actually sends the response.
        # Linux struct ucred holds three native-endian 32-bit integers.
        credentials_size = 12
        response = peer.recvmsg(4096, socket.CMSG_SPACE(credentials_size))
        reply, ancillary, flags = response[:3]
        if flags & socket.MSG_CTRUNC or not reply.startswith(b"HTTP/1.1 200 OK\r\n") or len(ancillary) != 1:
            raise ValueError("could not authenticate the local Docker response")
        level, kind, data = ancillary[0]
        if (level, kind, len(data)) != (socket.SOL_SOCKET, socket.SCM_CREDENTIALS, credentials_size):
            raise ValueError("missing Docker sender credentials")
        pid = int.from_bytes(data[:4], sys.byteorder, signed=True)
        uid = int.from_bytes(data[4:8], sys.byteorder)
        if pid <= 0 or uid != 0 or Path(f"/proc/{pid}/comm").read_text().strip() != "dockerd":
            raise ValueError("Docker response sender is not a local root dockerd")
    if not os.path.samestat(info, DOCKER_SOCKET.stat()):
        raise ValueError("Docker socket changed during verification")


def mount_identity(path: Path) -> str:
    if path.resolve(strict=True) != path:
        raise ValueError("redirected mount source")
    info = path.stat()
    return f"{info.st_dev}:{info.st_ino}"


def guard_launch(tree: TreeIdentity, home: Path, probe: Path | None, token: str) -> str:
    """Run inside the actual bind-mount view before executing the original."""
    checks = ["/reference:ro", "/home/container:rw"]
    identity_checks = [f'[[ $(stat -c "%d:%i" /home/container) = {mount_identity(home)} ]]']
    if probe is not None:
        checks.append("/probes/handshake_probe:ro")
        identity_checks.append(f'[[ $(stat -c "%d:%i" /probes/handshake_probe) = {mount_identity(probe)} ]]')
    mount_checks = [
        f"awk '$5 == \"{target}\" {{ count++; good = ($6 ~ /(^|,){mode}(,|$)/) }} "
        + "END { exit count != 1 || !good }' /proc/self/mountinfo"
        for target, mode in (check.split(":") for check in checks)
    ]
    return "\n".join([
        "set -euo pipefail", """trap 'echo "reference guard failed at line $LINENO" >&2' ERR""",
        *mount_checks, *identity_checks,
        "awk 'index($5, \"/reference/\") == 1 || index($5, \"/home/container/\") == 1 { exit 1 }' /proc/self/mountinfo",
        f"actual=$(export LC_ALL=C; timeout 10s find -P /reference -xdev -printf {shlex.quote(FIND_FORMAT)} "
        + f"| head -c {tree.length + 1} | sort -z | sha256sum)",
        f'[[ $actual = "{tree.sha256}  -" ]]',
        f"(umask 077; set -C; printf '%s\\n' {shlex.quote(token)} > /home/container/{MOUNT_RECEIPT})",
        "",
    ])


def mount_verified(receipt: Path, token: str) -> bool:
    try:
        fd = os.open(receipt, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    except FileNotFoundError:
        return False
    expected = (token + "\n").encode()
    with os.fdopen(fd, "rb") as stream:
        return (stat.S_ISREG(os.fstat(stream.fileno()).st_mode)
                and stream.read(len(expected) + 1) == expected)
