#!/usr/bin/env python3
"""Bounded connected reference run: a matched official server on this host that
the user's stock client joins over the internet (connected-scenarios route B).

The server runs in the pinned Proton image on a bridged network with only the
game and query UDP ports published, behind a generated join password. It loads
one case-local save copy or creates a prospect in a fresh private home for one
player. The run observes a save and return to lobby, exit, or deadline.
Container ownership, budgets and cleanup are the offline launcher's.

A session may bind a local capture image (`capture_image`, an image ID built
from `tools/capture.Dockerfile`) and a byte cap (`capture_max_bytes`). A
sidecar then shares only the server container's network namespace, records
the game and query UDP ports with tcpdump as an unprivileged user, and is
stopped before the server; a capture reaching its cap is stopped early.

`--reference-input M-<digits>` selects a kept install by the evidence record of
its complete sha256 manifest, as the offline launcher does: the whole tree is
hashed on the host, mounted without recursive binds, and rechecked inside the
container before the server runs, through the pinned local Docker socket.
Without it, the session names a repository-root `icarus-server-<buildid>`
install and only its executable is hashed.

`connection_method: "direct"` writes an Engine.ini turning off
`bUseSteamNetworking` and `bAllowP2PPacketRelay` and selects `IpNetDriver`.
The switches advertise `CONMETHOD=Direct`; the driver selection opens the
game UDP listener. Without direct mode the packaged configuration is kept.
"""

import argparse
from collections.abc import Callable, Generator
from contextlib import ExitStack, contextmanager
from dataclasses import dataclass, replace
import datetime
import errno
import fcntl
from functools import partial
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import selectors
import shutil
import signal
import stat
import subprocess
import sys
import time
from types import FrameType
from typing import Literal
import uuid

if __package__ in (None, ""):
    sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from tools import reference_intake
from tools.install_retention import accepted_pin
from tools.run_reference_offline import (IMAGE, PLAYER_DATA, PROSPECT_FILE, PROSPECTS, REFERENCE_EXE,
    SERVER_SETTINGS, Budget, approved_intake, available_memory, cleanup_container, digest, guarded_command,
    owned_container, regular_path, scope_bytes, selected_intake, unredirected, validate_scope_text, verified_tree)
from tools.runtime_types import JsonObject, JsonValue, integer_field, json_object, parse_container_state, parse_json, publishes_loopback_game_port, string_field

GAME_PORT = 17777
QUERY_PORT = 27015
GAME_PORT_HELPER = "reference_game_port_check"
GAME_PORT_ENDPOINT = f"127.0.0.1:{GAME_PORT}"
GAME_PORT_HELPER_BYTES = 64 * 1024**2
GAME_PORT_OUTPUT_BYTES = 256
GAME_PORT_CHECK_SECONDS = 5
# Linux UAPI values from linux/memfd.h and linux/fcntl.h. Some Python builds
# expose the fcntl syscall wrapper without the seal commands or flags.
MFD_EXEC = 0x0010
F_ADD_SEALS = 1024 + 9
F_SEAL_SEAL = 0x0001
F_SEAL_SHRINK = 0x0002
F_SEAL_GROW = 0x0004
F_SEAL_WRITE = 0x0008
F_SEAL_EXEC = 0x0020
MAX_OBSERVATION_SECONDS = 2700
CLEANUP_SECONDS = 120
CAPTURE_IMAGE = re.compile(r"sha256:[0-9a-f]{64}")
MIN_CAPTURE_BYTES = 1024**2
MAX_CAPTURE_BYTES = 2 * 1024**3
CAPTURE_FILE = "game.pcap"
CAPTURE_FILTER = f"udp port {GAME_PORT} or udp port {QUERY_PORT}"
CAPTURE_START_SECONDS = 15
CAPTURE_UID = 1000
ENGINE_INI = Path("Icarus/Saved/Config/WindowsServer/Engine.ini")
# Saved config requires literal array keys. The GameEngine section must
# override its packaged Steam driver; the base Engine section alone does not.
DIRECT_ENGINE_INI = (
    "[OnlineSubsystemSteam]\nbUseSteamNetworking=False\nbAllowP2PPacketRelay=False\n"
    "\n[/Script/Engine.Engine]\n"
    'NetDriverDefinitions=(DefName="GameNetDriver",'
    'DriverClassName="OnlineSubsystemUtils.IpNetDriver",'
    'DriverClassNameFallback="OnlineSubsystemUtils.IpNetDriver")\n'
    "\n[/Script/Engine.GameEngine]\n"
    'NetDriverDefinitions=(DefName="GameNetDriver",'
    'DriverClassName="OnlineSubsystemUtils.IpNetDriver",'
    'DriverClassNameFallback="OnlineSubsystemUtils.IpNetDriver")\n'
)
SCENARIO_ID = re.compile(r"[a-z0-9][a-z0-9-]{0,23}")
SERVER_LOG = Path("Icarus/Saved/Logs/Icarus.log")
LOG_READ_BYTES = 8 * 1024**2
PROSPECT_LOADED = "Prospect file loaded"
SAVING = "Saving and shutting down"
LOBBY_MAP = "/Game/Maps/DedicatedServerEntry"
LOBBY_LOADED = f"LoadMap({LOBBY_MAP})"
MAP_LOG_PREFIX = r"^(?:\[[^\r\n\]]*\][ \t]*)*LogLoad: "
MAP_LOAD_COMPLETION = r"Took [0-9]+(?:\.[0-9]+)? seconds to LoadMap\((/Game/[A-Za-z0-9_/.]+)\)"
MAP_LOADED = re.compile(MAP_LOG_PREFIX + MAP_LOAD_COMPLETION, re.MULTILINE)
# LoadMap logs the travel URL before teardown, then the package when the load finishes.
MAP_TRANSITION = re.compile(MAP_LOG_PREFIX + r"(?:LoadMap:(?=[ \t]|$)|" + MAP_LOAD_COMPLETION + ")", re.MULTILINE)
PACKAGE_MAP = re.compile(r"/Game/(?:[A-Za-z0-9_]+/)*[A-Za-z0-9_]+(?:\.[A-Za-z0-9_]+)?")
# The publisher's Prospect Names page and launch-parameter example list these identifiers.
CREATE_PROSPECT_TYPES = frozenset({"Outpost006_Olympus", "OpenWorld_Styx", "Tier1_Forest_Recon_0"})
WINDOWS_DEVICE_NAME = re.compile(r"(?i:CON|PRN|AUX|NUL|COM[1-9]|LPT[1-9])")
# Proton's Steam bridge loads the Linux client library from $HOME/.steam/sdk*,
# where the user's Pelican egg installer copies SteamCMD's copies.
STEAMCLIENT_ROOT = Path.home() / ".local/share/steamcmd"


class Arguments(argparse.Namespace):
    case_root: str = ""
    session: str = ""
    run_name: str = ""
    reference_input: str | None = None


def validate_connected_scope(scope: Path) -> None:
    validate_scope_text(scope.read_text(), mode="connected")


@dataclass(frozen=True)
class ProspectCreate:
    prospect_type: str
    difficulty: int
    hardcore: bool
    save_name: str

    @classmethod
    def parse(cls, value: JsonValue) -> "ProspectCreate":
        if not isinstance(value, dict) or value.keys() != {"prospect_type", "difficulty", "hardcore", "save_name"}:
            raise ValueError("create_prospect must be an object with prospect_type, difficulty, hardcore and save_name")
        prospect_type = string_field(value, "prospect_type")
        difficulty = integer_field(value, "difficulty")
        hardcore = value["hardcore"]
        save_name = string_field(value, "save_name")
        if prospect_type not in CREATE_PROSPECT_TYPES:
            raise ValueError("create_prospect.prospect_type must be a supported publisher identifier")
        if not 1 <= difficulty <= 4 or not isinstance(hardcore, bool):
            raise ValueError("create_prospect requires difficulty 1..4 and a boolean hardcore")
        if (PROSPECT_FILE.fullmatch(save_name + ".json") is None
                or WINDOWS_DEVICE_NAME.fullmatch(save_name) is not None):
            raise ValueError("create_prospect.save_name must be a Windows-safe prospect basename without .json")
        return cls(prospect_type, difficulty, hardcore, save_name)


@dataclass(frozen=True)
class GamePortCheck:
    expected_map: str
    helper_sha256: str

    @classmethod
    def parse(cls, value: JsonValue) -> "GamePortCheck":
        if not isinstance(value, dict) or value.keys() != {"expected_map", "helper_sha256"}:
            raise ValueError("game_port_check must bind expected_map and helper_sha256")
        expected_map = string_field(value, "expected_map")
        helper_sha256 = string_field(value, "helper_sha256")
        if PACKAGE_MAP.fullmatch(expected_map) is None or expected_map.partition(".")[0] == LOBBY_MAP:
            raise ValueError("game_port_check.expected_map must be a full non-lobby game map")
        if re.fullmatch(r"[0-9a-f]{64}", helper_sha256) is None:
            raise ValueError("game_port_check.helper_sha256 must be 64 lowercase hex characters")
        return cls(expected_map, helper_sha256)

    def verified_bytes(self, case: Path) -> bytes:
        raw = reference_intake.read_bounded(case / GAME_PORT_HELPER, GAME_PORT_HELPER_BYTES, "game port helper")
        if hashlib.sha256(raw).hexdigest() != self.helper_sha256:
            raise ValueError("game_port_check.helper_sha256 mismatch")
        return raw

    @contextmanager
    def executable(self, case: Path) -> Generator[int]:
        raw = self.verified_bytes(case)
        # Pin the checked contents even if the case file is replaced or edited in place.
        flags = os.MFD_CLOEXEC | os.MFD_ALLOW_SEALING
        seals = F_SEAL_WRITE | F_SEAL_GROW | F_SEAL_SHRINK | F_SEAL_SEAL
        try:
            writable = os.memfd_create(GAME_PORT_HELPER, flags | MFD_EXEC)
            seals |= F_SEAL_EXEC
        except OSError as error:
            if error.errno != errno.EINVAL:
                raise
            writable = os.memfd_create(GAME_PORT_HELPER, flags)
        try:
            # EINVAL also covered no-exec enforcement on early kernels with MFD_EXEC.
            if not os.fstat(writable).st_mode & stat.S_IXUSR:
                raise PermissionError("game port helper needs an executable memory file")
            with os.fdopen(writable, "wb", closefd=False) as stream:
                _ = stream.write(raw)
            os.fchmod(writable, 0o500)
            _ = fcntl.fcntl(writable, F_ADD_SEALS, seals)
            fd = os.open(f"/proc/self/fd/{writable}", os.O_RDONLY | os.O_CLOEXEC)
        finally:
            os.close(writable)
        try:
            yield fd
        finally:
            os.close(fd)


@dataclass(frozen=True)
class ApprovedRun:
    case: Path
    session: JsonObject
    session_sha256: str
    reference: Path
    prospect: Path | ProspectCreate
    scenario: str
    not_joined_seconds: int
    empty_seconds: int
    max_players: int
    observation_seconds: int
    lifetime_seconds: int
    max_runs: int
    capture_image: str | None = None
    capture_max_bytes: int = 0
    direct: bool = False
    intake: reference_intake.Intake | None = None
    game_port_check: GamePortCheck | None = None

    @property
    def prospect_mode(self) -> str:
        return "create" if isinstance(self.prospect, ProspectCreate) else "load"


def validate_session(root: Path, args: Arguments, now: datetime.datetime,
                     records: reference_intake.Records | None = None) -> ApprovedRun:
    case = unredirected(Path(args.case_root))
    if not case.is_dir() or not case.is_relative_to(root / "work") or case == root / "work":
        raise ValueError("case must be an existing directory below work")
    intake = None
    if args.reference_input is not None:
        records = records if records is not None else reference_intake.JournalRecords(root)
        intake = selected_intake(root, case, args.reference_input, records)
    session_path = regular_path(Path(args.session))
    scope = regular_path(case / "scope.md")
    if not session_path.is_relative_to(case):
        raise ValueError("session must be case-local")
    with session_path.open("rb") as stream:
        raw = stream.read(65537)
    if len(raw) > 65536:
        raise ValueError("session exceeds 64 KiB")
    session = json_object(parse_json(raw, unique_keys=args.reference_input is not None))
    if string_field(session, "scope") != "reference-connected":
        raise ValueError("session does not authorize reference-connected")
    authorization = string_field(session, "authorization_source")
    if not authorization.strip():
        raise ValueError("authorization_source must identify the current instruction")
    if string_field(session, "case_root") != str(case) or string_field(session, "image") != IMAGE:
        raise ValueError("session case/image binding mismatch")
    prospect: Path | ProspectCreate
    if "create_prospect" in session:
        if "save_input" in session or "save_input_sha256" in session:
            raise ValueError("create_prospect and save input fields are mutually exclusive")
        if intake is None or "reference_input" not in session:
            raise ValueError("create_prospect requires explicit --reference-input and a session intake binding")
        prospect = ProspectCreate.parse(session["create_prospect"])
        if ("release" not in json_object(session["reference_input"])
                or intake.build_id != accepted_pin(root)):
            raise ValueError("create_prospect requires an intake bound to the pinned build and its accepted release")
    else:
        if "save_input" not in session or "save_input_sha256" not in session:
            raise ValueError("session must bind save_input and save_input_sha256 or create_prospect")
        prospect = regular_path(Path(string_field(session, "save_input")))
        if not prospect.is_relative_to(case) or PROSPECT_FILE.fullmatch(prospect.name) is None:
            raise ValueError("save input must be a case-local <prospect>.json file")
    checks: list[tuple[str, Path]] = []
    if intake is None:
        if "reference_input" in session:
            raise ValueError("reference intake binding requires explicit --reference-input")
        reference = unredirected(Path(string_field(session, "reference_root")))
        if reference.parent != root or re.fullmatch(r"icarus-server-[0-9]+", reference.name) is None:
            raise ValueError("reference_root must be a fetched icarus-server-<buildid> install")
        executable = regular_path(reference / REFERENCE_EXE)
        if string_field(session, "reference_executable") != str(executable):
            raise ValueError("session reference binding mismatch")
        checks.extend((("scope_sha256", scope), ("reference_sha256", executable)))
    elif "reference_input" not in session:
        raise ValueError("session does not approve the selected reference input")
    else:
        reference = intake.root
    if isinstance(prospect, Path):
        checks.append(("save_input_sha256", prospect))
    for field, path in checks:
        expected = string_field(session, field)
        if re.fullmatch(r"[0-9a-f]{64}", expected) is None or expected != digest(path):
            raise ValueError(f"{field} mismatch")
    scenario = string_field(session, "scenario_id")
    if SCENARIO_ID.fullmatch(scenario) is None:
        raise ValueError("scenario_id must be short lowercase alphanumeric/hyphens")
    not_joined = integer_field(session, "shutdown_if_not_joined_seconds")
    empty = integer_field(session, "shutdown_if_empty_seconds")
    players = integer_field(session, "max_players")
    observation = integer_field(session, "observation_seconds")
    lifetime = integer_field(session, "run_timeout_seconds")
    max_runs = integer_field(session, "max_runs")
    if not 60 <= observation <= MAX_OBSERVATION_SECONDS:
        raise ValueError(f"observation must be 60..{MAX_OBSERVATION_SECONDS} seconds")
    if not observation + CLEANUP_SECONDS <= lifetime <= MAX_OBSERVATION_SECONDS + CLEANUP_SECONDS:
        raise ValueError("lifetime must reserve 120 cleanup seconds within the connected bound")
    if not 30 <= not_joined <= observation or not 0 <= empty <= 600 or not 1 <= players <= 8:
        raise ValueError("server timers or player cap out of bounds")
    if not 1 <= max_runs <= 4:
        raise ValueError("max_runs must be 1..4")
    capture_image: str | None = None
    capture_max_bytes = 0
    if ("capture_image" in session) != ("capture_max_bytes" in session):
        raise ValueError("capture_image and capture_max_bytes are bound together")
    if "capture_image" in session:
        capture_image = string_field(session, "capture_image")
        capture_max_bytes = integer_field(session, "capture_max_bytes")
        if CAPTURE_IMAGE.fullmatch(capture_image) is None:
            raise ValueError("capture_image must be a local image ID (sha256:<64 hex>)")
        if not MIN_CAPTURE_BYTES <= capture_max_bytes <= MAX_CAPTURE_BYTES:
            raise ValueError("capture_max_bytes must be 1 MiB..2 GiB")
    direct = False
    if "connection_method" in session:
        method = string_field(session, "connection_method")
        if method not in ("default", "direct"):
            raise ValueError("connection_method must be default or direct")
        direct = method == "direct"
    scope_fields: dict[tuple[str, str], str] = {}
    if isinstance(prospect, ProspectCreate):
        if players != 1:
            raise ValueError("create_prospect requires max_players=1")
        scope_fields = {("create_prospect", key): value for key, value in {
            "status": "granted", "authorization_source": authorization, "scenario_id": scenario,
            "connection_method": "direct" if direct else "default",
            "capture_image": capture_image or "none", "capture_max_bytes": str(capture_max_bytes),
            "start_utc": string_field(session, "start_utc"), "end_utc": string_field(session, "end_utc"),
            "prospect_type": prospect.prospect_type, "difficulty": str(prospect.difficulty),
            "hardcore": str(prospect.hardcore).lower(), "save_name": prospect.save_name,
            "max_players": str(players), "observation_seconds": str(observation),
            "run_timeout_seconds": str(lifetime), "max_runs": str(max_runs),
            "shutdown_if_not_joined_seconds": str(not_joined), "shutdown_if_empty_seconds": str(empty),
        }.items()}
    game_port_check: GamePortCheck | None = None
    if "game_port_check" in session:
        if not isinstance(prospect, ProspectCreate):
            raise ValueError("game_port_check requires a fresh prospect")
        if not direct:
            raise ValueError("game_port_check requires connection_method: direct")
        game_port_check = GamePortCheck.parse(session["game_port_check"])
        scope_fields.update({("game_port_check", "status"): "granted",
                             ("game_port_check", "expected_map"): game_port_check.expected_map,
                             ("game_port_check", "helper_sha256"): game_port_check.helper_sha256})
    if intake is None or records is None:
        validate_connected_scope(scope)
    else:
        approved_intake(intake, scope_bytes(scope, session), session, records, mode="connected",
                        exact_fields=scope_fields)
    start = datetime.datetime.fromisoformat(string_field(session, "start_utc"))
    end = datetime.datetime.fromisoformat(string_field(session, "end_utc"))
    if start.utcoffset() is None or end.utcoffset() is None:
        raise ValueError("session timestamps must include timezone offsets")
    if not start <= now < end or now + datetime.timedelta(seconds=lifetime) >= end:
        raise ValueError("session is future, expired or has insufficient approved time")
    if game_port_check is not None:
        _ = game_port_check.verified_bytes(case)
    return ApprovedRun(case, session, hashlib.sha256(raw).hexdigest(), reference, prospect, scenario,
                       not_joined, empty, players, observation, lifetime, max_runs, capture_image,
                       capture_max_bytes, direct, intake, game_port_check)


@contextmanager
def reserve_run(approved: ApprovedRun, run_name: str) -> Generator[Path]:
    if re.fullmatch(r"[a-z0-9][a-z0-9-]{0,39}", run_name) is None:
        raise ValueError("run-name must be short lowercase alphanumeric/hyphens")
    descriptor = os.open(approved.case / "reference-connected.lock", os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
    try:
        if not stat.S_ISREG(os.fstat(descriptor).st_mode):
            raise ValueError("case lock must be a regular file")
        fcntl.flock(descriptor, fcntl.LOCK_EX | fcntl.LOCK_NB)
        runs = unredirected(approved.case / "runtime")
        runs.mkdir(exist_ok=True)
        if sum(1 for _ in runs.glob("run-*")) >= approved.max_runs:
            raise RuntimeError("approved run count exhausted")
        run = runs / ("run-" + run_name)
        run.mkdir(mode=0o700 if isinstance(approved.prospect, ProspectCreate) else 0o777)
        yield run
    finally:
        os.close(descriptor)


def server_settings(approved: ApprovedRun, password: str) -> str:
    return ("[/Script/Icarus.DedicatedServerSettings]\n"
            + f"JoinPassword={password}\nMaxPlayers={approved.max_players}\nResumeProspect=False\n"
            + f"ShutdownIfNotJoinedFor={approved.not_joined_seconds}\n"
            + f"ShutdownIfEmptyFor={approved.empty_seconds}\n"
            + "AllowNonAdminsToLaunchProspects=False\nAllowNonAdminsToDeleteProspects=False\n")


def prepare_launch(root: Path, approved: ApprovedRun, run: Path, name: str, token: str,
                   password: str, tree: reference_intake.TreeIdentity | None = None) -> list[str]:
    if (tree is None) != (approved.intake is None):
        raise ValueError("intake launch requires a verified install identity")
    home = run / "home"
    if tree is not None:
        home.mkdir(mode=0o700)
    prospect = approved.prospect
    save_copy_sha256: str | None = None
    settings = server_settings(approved, password)
    prospect_arg = ""
    if isinstance(prospect, ProspectCreate):
        hardcore = str(prospect.hardcore).lower()
        # Use the publisher's config form to keep the value intact across Proton startup.
        settings += f"CreateProspect={prospect.prospect_type} {prospect.difficulty} {hardcore} {prospect.save_name}\n"
        # A joining player must not be able to start a second prospect via admin login.
        settings += f"AdminPassword={secrets.token_hex(16)}\n"
    else:
        target = home / PROSPECTS / prospect.name
        target.parent.mkdir(parents=True)
        _ = shutil.copyfile(prospect, target)
        save_copy_sha256 = digest(target)
        if save_copy_sha256 != string_field(approved.session, "save_input_sha256"):
            raise ValueError("save copy digest mismatch")
        prospect_arg = f" -LoadProspect={prospect.stem}"
    (home / SERVER_SETTINGS).parent.mkdir(parents=True)
    _ = (home / SERVER_SETTINGS).write_text(settings)
    engine: str | None = None
    if approved.direct:
        _ = (home / ENGINE_INI).write_text(DIRECT_ENGINE_INI)
        engine = digest(home / ENGINE_INI)
    steam: JsonObject = {}
    for bits in ("32", "64"):
        source = regular_path(STEAMCLIENT_ROOT / f"linux{bits}/steamclient.so")
        target = home / f".steam/sdk{bits}/steamclient.so"
        target.parent.mkdir(parents=True)
        _ = shutil.copyfile(source, target)
        steam[f"sdk{bits}"] = {"source": str(source), "sha256": digest(target)}
    secret = run / "join-password.txt"
    _ = secret.write_text(password + "\n")
    secret.chmod(0o600)
    server_name = "icarus-research-" + approved.scenario
    launch = ('mkdir -p "$STEAM_COMPAT_DATA_PATH"; exec xvfb-run -a proton run '
              + '/reference/Icarus/Binaries/Win64/IcarusServer-Win64-Shipping.exe '
              + '-UserDir="Z:/home/container/Icarus" -Log '
              + f'-SteamServerName="{server_name}" -PORT={GAME_PORT} -QueryPort={QUERY_PORT}'
              + prospect_arg)
    reference_mount = f"type=bind,src={approved.reference},dst=/reference,readonly"
    home_mount = f"type=bind,src={home},dst=/home/container"
    if tree is not None:
        reference_mount += ",bind-recursive=disabled"
        home_mount += ",bind-recursive=disabled"
    argv = ["docker", "run", "--detach", "--pull", "never", "--name", name,
            "--label", "icarus.research.run=" + name,
            "--label", "icarus.research.owner=" + token, "--cidfile", str(run / "container.cid"),
            "--network", "bridge",
            "--publish", f"{GAME_PORT}:{GAME_PORT}/udp", "--publish", f"{QUERY_PORT}:{QUERY_PORT}/udp",
            "--read-only", "--cap-drop", "ALL",
            "--security-opt", "no-new-privileges", "--memory", "6g", "--cpus", "2",
            "--pids-limit", "512", "--shm-size", "256m",
            "--tmpfs", "/tmp:rw,exec,nosuid,size=1g", "--tmpfs", "/run:rw,nosuid,size=16m",
            "--mount", reference_mount, "--mount", home_mount, "--workdir", "/reference",
            "--env", "SteamAppId=1149460", "--env", "SteamGameId=1149460",
            "--env", "STEAM_COMPAT_DATA_PATH=/home/container/proton-prefix",
            "--env", "STEAM_COMPAT_CLIENT_INSTALL_PATH=/home/container"]
    helpers = [Path(__file__), root / "tools/run_reference_offline.py", root / "tools/runtime_types.py"]
    binding = "executable_only_not_full_tree"
    if tree is None or approved.intake is None:
        argv += [IMAGE, "/bin/bash", "-lc", launch]
    else:
        argv += guarded_command(tree, home, None, token, launch)
        helpers += [root / "tools/reference_intake.py", root / "tools/sha256_manifest.py"]
        binding = f"{approved.intake.evidence}_full_tree"
    if isinstance(prospect, ProspectCreate):
        helpers.append(root / "tools/install_retention.py")
    record_argv: list[JsonValue] = list(reference_intake.local_docker_argv(argv) if tree is not None else argv)
    record: JsonObject = {
        "time": datetime.datetime.now(datetime.UTC).isoformat(), "argv": record_argv, "reference_binding": binding,
        "server_name": server_name, "join_password_sha256": hashlib.sha256(password.encode()).hexdigest(),
        "timeout_seconds": approved.lifetime_seconds, "observation_seconds": approved.observation_seconds,
        "approval": approved.session, "session_sha256": approved.session_sha256,
        "prospect_mode": approved.prospect_mode, "save_copy_sha256": save_copy_sha256,
        "steamclient": steam, "server_settings_sha256": digest(home / SERVER_SETTINGS),
        "engine_ini_sha256": engine,
        "helpers": {str(path.relative_to(root)): digest(path) for path in helpers},
    }
    with (approved.case / "commands.jsonl").open("a") as stream:
        _ = stream.write(json.dumps(record) + "\n")
    _ = (run / "invocation.json").write_text(json.dumps(record, indent=2) + "\n")
    return argv


def capture_launch(approved: ApprovedRun, run: Path, name: str, token: str, server: str) -> list[str]:
    """The sidecar joins only the server's network namespace; tcpdump opens the
    interface as root with NET_RAW, then drops to the image's uid 1000 user
    before writing the capture into the run's own directory."""
    if approved.capture_image is None or re.fullmatch(r"[0-9a-f]{64}", server) is None:
        raise ValueError("capture needs a bound image and the verified server ID")
    capture = run / "capture"
    capture.mkdir()
    # tcpdump writes as the image's uid 1000. Another launching user keeps the
    # directory but lets uid 1000 create files it cannot list or delete.
    capture.chmod(0o700 if os.getuid() == CAPTURE_UID else 0o1733)
    return ["docker", "run", "--detach", "--pull", "never", "--name", name,
            "--label", "icarus.research.run=" + name, "--label", "icarus.research.owner=" + token,
            "--cidfile", str(run / "capture-container.cid"), "--network", "container:" + server,
            "--read-only", "--cap-drop", "ALL", "--cap-add", "NET_RAW", "--cap-add", "SETUID",
            "--cap-add", "SETGID", "--security-opt", "no-new-privileges", "--memory", "256m",
            "--cpus", "0.5", "--pids-limit", "32",
            "--mount", f"type=bind,src={capture},dst=/capture",
            approved.capture_image, "tcpdump", "-i", "eth0", "-p", "-n", "-U", "-s", "0",
            "-Z", "capture", "-w", "/capture/" + CAPTURE_FILE, CAPTURE_FILTER]


def capture_running(budget: Budget, name: str, token: str, container: str) -> bool:
    inspected = budget.run(["docker", "inspect", name])
    _ = owned_container(inspected.stdout, name, token, container)
    return parse_container_state(inspected.stdout).running


def run_game_port_helper(fd: int, deadline: float) -> int:
    def remaining() -> float:
        seconds = deadline - time.monotonic()
        if seconds <= 0:
            raise TimeoutError("game port check timed out")
        return seconds

    _ = remaining()
    with subprocess.Popen([GAME_PORT_HELPER], executable=f"/proc/self/fd/{fd}", pass_fds=(fd,),
                          env={"ICARUS_REFERENCE_GAME_PORT_CHECK": "1"}, stdin=subprocess.DEVNULL,
                          stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as helper:
        try:
            if helper.stdout is None:
                raise RuntimeError("game port helper stdout is unavailable")
            output = b""
            with selectors.DefaultSelector() as ready:
                _ = ready.register(helper.stdout, selectors.EVENT_READ)
                while len(output) <= GAME_PORT_OUTPUT_BYTES:
                    if not ready.select(remaining()):
                        raise TimeoutError("game port check timed out")
                    chunk = os.read(helper.stdout.fileno(), GAME_PORT_OUTPUT_BYTES + 1 - len(output))
                    if not chunk:
                        break
                    output += chunk
                else:
                    raise ValueError("game port helper output exceeds its byte limit")
            if helper.wait(timeout=remaining()) != 0:
                raise ValueError("game port helper did not return a challenge")
        finally:
            if helper.poll() is None:
                helper.kill()
    result = json_object(parse_json(output, unique_keys=True))
    if result.keys() != {"event", "local_port"} or result.get("event") != "game_port_challenge":
        raise ValueError("invalid game port helper result")
    port = integer_field(result, "local_port")
    if not 1 <= port <= 65535:
        raise ValueError("invalid game port helper local port")
    return port


def write_game_port_receipt(run: Path, check: GamePortCheck, result: str, *,
                            started: datetime.datetime | None = None, local_port: int | None = None) -> JsonObject:
    record: JsonObject = {"time": datetime.datetime.now(datetime.UTC).isoformat(),
                          "started_utc": started.isoformat() if started is not None else None,
                          "endpoint": GAME_PORT_ENDPOINT, "expected_map": check.expected_map,
                          "helper_sha256": check.helper_sha256, "result": result, "local_port": local_port}
    fd = os.open(run / "game-port-check.json", os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
    with os.fdopen(fd, "w") as stream:
        _ = stream.write(json.dumps(record) + "\n")
    return record


def check_game_port(run: Path, check: GamePortCheck, fd: int, deadline: float,
                    confirm_active_map: Callable[[], Literal["ready", "world_inactive", "exited", "lobby"]]) -> JsonObject:
    started = datetime.datetime.now(datetime.UTC)
    result = "failed"
    local_port: int | None = None
    try:
        helper_deadline = min(deadline, time.monotonic() + GAME_PORT_CHECK_SECONDS)
        try:
            local_port = run_game_port_helper(fd, helper_deadline)
        except TimeoutError:
            # Preserve the timeout result because TimeoutError is an OSError.
            raise
        except (OSError, ValueError):
            pass
        if time.monotonic() >= helper_deadline:
            result = "timed_out"
        elif local_port is not None:
            result = confirm_active_map()
        if time.monotonic() >= deadline:
            result = "timed_out"
    except (TimeoutError, subprocess.TimeoutExpired):
        result = "timed_out"
    except KeyboardInterrupt:
        result = "interrupted"
        raise
    finally:
        record = write_game_port_receipt(run, check, result, started=started, local_port=local_port)
    return record


@dataclass
class ProspectEvents:
    create: bool
    loaded: bool = False
    map_loaded: str | None = None
    saving: bool = False
    lobby: bool = False
    active_map: str | None = None
    world_left_for_lobby: bool = False
    shutdown_seen: bool = False
    track_map_activity: bool = False
    completed_load: int = 0

    def scan(self, log: str) -> None:
        start = 0
        if self.create:
            if self.track_map_activity:
                self.shutdown_seen |= SAVING in log
            pattern = MAP_TRANSITION if self.track_map_activity else MAP_LOADED
            for match in pattern.finditer(log):
                map_name = match[1]
                if self.track_map_activity:
                    self.active_map = map_name
                if map_name is None:
                    continue
                if self.track_map_activity:
                    self.completed_load += 1
                if map_name.partition(".")[0] == LOBBY_MAP:
                    self.world_left_for_lobby |= self.loaded
                elif not self.loaded:
                    self.map_loaded = map_name
                    self.loaded = True
                    start = match.end()
        elif not self.loaded:
            start = log.find(PROSPECT_LOADED)
            self.loaded = start >= 0
        if not self.loaded or self.lobby:
            return
        if not self.saving:
            start = log.find(SAVING, start)
            self.saving = start >= 0
        if self.saving:
            if self.create:
                self.lobby = any(event[1].partition(".")[0] == LOBBY_MAP for event in MAP_LOADED.finditer(log, start))
            else:
                self.lobby = log.find(LOBBY_LOADED, start) >= 0

    def observations(self) -> JsonObject:
        if self.create:
            return {"non_lobby_map_loaded": self.map_loaded}
        return {"prospect_file_loaded": self.loaded}


def returned_to_lobby(log: str) -> bool:
    """The prospect loaded, then the server saved and loaded its lobby map."""
    events = ProspectEvents(create=False)
    events.scan(log)
    return events.lobby


def prospect_observation(log: str, prospect: Path | ProspectCreate) -> tuple[JsonObject, bool]:
    events = ProspectEvents(isinstance(prospect, ProspectCreate))
    events.scan(log)
    return events.observations(), events.lobby


def open_log(log: Path) -> int:
    """Resolve each component beneath a verified directory descriptor."""
    if log.anchor != "/" or ".." in log.parts:
        raise OSError("noncanonical server log path")
    directory_flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
    directory = os.open(log.anchor, directory_flags)
    try:
        for part in log.parts[1:-1]:
            child = os.open(part, directory_flags, dir_fd=directory)
            os.close(directory)
            directory = child
        return os.open(log.name, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW, dir_fd=directory)
    finally:
        os.close(directory)


@dataclass
class LogObservation:
    events: ProspectEvents
    identity: tuple[int, int] | None = None
    offset: int = 0
    partial: bytes = b""
    trailing_cr: bool = False
    stopped: bool = False
    complete: bool = False

    def poll(self, log: Path) -> ProspectEvents:
        self.complete = False
        if self.stopped:
            return self.events
        try:
            fd = open_log(log)
            try:
                info = os.fstat(fd)
                if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
                    return self.events
                identity = (info.st_dev, info.st_ino)
                if self.identity not in (None, identity) or info.st_size < self.offset:
                    self.stopped = True
                    return self.events
                length = info.st_size - self.offset
                data = os.pread(fd, min(length, LOG_READ_BYTES), self.offset)
            finally:
                os.close(fd)
        except OSError:
            return self.events
        self.identity = identity
        self.offset += len(data)
        complete = len(data) == length
        if data:
            trailing_cr = data.endswith(b"\r")
            if self.trailing_cr:
                data = data.removeprefix(b"\n")
            self.trailing_cr = trailing_cr
            data = data.replace(b"\r\n", b"\n").replace(b"\r", b"\n")
        lines, newline, partial = (self.partial + data).rpartition(b"\n")
        if newline:
            self.events.scan(lines.decode(errors="replace"))
        if len(partial) >= LOG_READ_BYTES:
            # Keep the authoritative prefix. Skipping a line could hide a transition.
            self.stopped = True
            return self.events
        self.partial = partial
        self.complete = complete
        if self.complete and partial:
            snapshot = replace(self.events)
            snapshot.scan(partial.decode(errors="replace"))
            return snapshot
        return self.events


def reconcile_capped_capture(run: Path, name: str, token: str, container: str, budget: Budget) -> None:
    """Retry removal only for an exact ID still present after interrupted cleanup."""
    remaining = budget.run(["docker", "ps", "--all", "--no-trunc", "--filter",
                            f"id={container}", "--format", "{{.ID}}"]).stdout.strip()
    if remaining == container:
        _ = cleanup_container(run, name, token, container, budget, label="capture-retry-")
    elif remaining:
        raise RuntimeError("unexpected container ID during capture cleanup verification")


@contextmanager
def cleanup_on_exit(action: Callable[[], None]) -> Generator[None]:
    try:
        yield
    except BaseException as failure:
        try:
            action()
        except (Exception, KeyboardInterrupt) as cleanup_error:
            failure.add_note(f"{action.__name__} failed: {cleanup_error}")
        raise
    else:
        action()


def observe(approved: ApprovedRun, run: Path, name: str, token: str, argv: list[str]) -> JsonObject:
    bound = approved.intake is not None
    if bound:
        reference_intake.verify_local_dockerd()
        if available_memory() < 3 * 1024**3 or shutil.disk_usage(approved.case).free < 30 * 1024**3:
            raise RuntimeError("resource floor reached before container launch")
    start = time.monotonic()
    now = datetime.datetime.now(datetime.UTC)
    session_start = datetime.datetime.fromisoformat(string_field(approved.session, "start_utc"))
    end = datetime.datetime.fromisoformat(string_field(approved.session, "end_utc"))
    remaining = (end - now).total_seconds()
    if now < session_start or remaining <= approved.observation_seconds + CLEANUP_SECONDS:
        raise ValueError("session has insufficient approved time at launch")
    budget = Budget(start + min(approved.lifetime_seconds, remaining), local_docker=bound)
    observation = Budget(start + approved.observation_seconds, local_docker=bound)
    # The capture always stops first. Reserve half the cleanup window for the server.
    capture_cleanup = Budget(budget.deadline - CLEANUP_SECONDS / 2, local_docker=bound)

    def interrupted(_signum: int, _frame: FrameType | None) -> None:
        raise KeyboardInterrupt("connected observation interrupted")

    previous = signal.signal(signal.SIGTERM, interrupted)
    previous_int = signal.signal(signal.SIGINT, interrupted)
    container: str | None = None
    capture_name = name + "-capture"
    capture_id: str | None = None
    capture_started = False
    capture: JsonObject = {}
    ended = "deadline"
    game_port_check = approved.game_port_check
    log_observation = LogObservation(ProspectEvents(isinstance(approved.prospect, ProspectCreate),
                                                    track_map_activity=game_port_check is not None))
    events = log_observation.events
    map_reported = False
    polling = True
    cleanup: JsonObject = {}
    game_port_receipt: JsonObject | None = None
    log = run / "home" / SERVER_LOG
    mount_receipt = run / "home" / reference_intake.MOUNT_RECEIPT
    verified = not bound

    loopback_published = False

    def poll_server(server_id: str) -> bool:
        nonlocal events, verified, loopback_published
        inspected = observation.run(["docker", "inspect", server_id])
        _ = owned_container(inspected.stdout, name, token, server_id)
        if game_port_check is not None:
            loopback_published = publishes_loopback_game_port(inspected.stdout)
        if not verified:
            verified = reference_intake.mount_verified(mount_receipt, token)
        if verified:
            events = log_observation.poll(log)
        return parse_container_state(inspected.stdout).running

    def active_expected_load() -> int | None:
        if (game_port_check is not None and bound and verified and log_observation.complete
                and loopback_published and not events.shutdown_seen and not events.world_left_for_lobby
                and game_port_check.expected_map == events.active_map):
            return events.completed_load
        return None

    def stop_server() -> None:
        cleanup.update(cleanup_container(run, name, token, container, budget))

    def stop_capture() -> None:
        if capture_started and "truncated" not in capture:
            if not polling and capture_id is not None:
                reconcile_capped_capture(run, capture_name, token, capture_id, capture_cleanup)
            else:
                capture.update(cleanup_container(run, capture_name, token, capture_id, capture_cleanup,
                                                 label="capture-"))

    with ExitStack() as finish:
        _ = finish.callback(signal.signal, signal.SIGINT, previous_int)
        _ = finish.callback(signal.signal, signal.SIGTERM, previous)
        fd = finish.enter_context(game_port_check.executable(approved.case)) if game_port_check is not None else None
        _ = finish.enter_context(cleanup_on_exit(stop_server))
        _ = finish.enter_context(cleanup_on_exit(stop_capture))
        result = observation.run(argv, cap=45)
        candidate = result.stdout.strip()
        if re.fullmatch(r"[0-9a-f]{64}", candidate) is None:
            raise RuntimeError("unexpected container ID")
        container = candidate

        def confirm_active_map(completed_load: int) -> Literal["ready", "world_inactive", "exited", "lobby"]:
            if not poll_server(candidate):
                return "exited"
            if events.lobby:
                return "lobby"
            return "ready" if active_expected_load() == completed_load else "world_inactive"

        if approved.capture_image is not None:
            capture_argv = capture_launch(approved, run, capture_name, token, container)
            with (approved.case / "commands.jsonl").open("a") as stream:
                _ = stream.write(json.dumps({"time": datetime.datetime.now(datetime.UTC).isoformat(),
                                             "capture_argv": capture_argv}) + "\n")
            capture_started = True
            started = observation.run(capture_argv, cap=30).stdout.strip()
            if re.fullmatch(r"[0-9a-f]{64}", started) is None:
                raise RuntimeError("unexpected capture container ID")
            capture_id = started
            pcap = run / "capture" / CAPTURE_FILE
            started_by = time.monotonic() + CAPTURE_START_SECONDS
            while not pcap.is_file():
                if not capture_running(observation, capture_name, token, capture_id) or time.monotonic() > started_by:
                    raise RuntimeError("capture sidecar did not start writing its capture")
                time.sleep(1)
        try:
            with (run / "resource-samples.jsonl").open("x") as samples:
                while time.monotonic() < observation.deadline:
                    if available_memory() < 3 * 1024**3 or shutil.disk_usage(approved.case).free < 30 * 1024**3:
                        raise RuntimeError("resource floor reached during observation")
                    # A server exit can take the shared namespace and the sidecar
                    # with it; record the exit before judging the sidecar.
                    if not poll_server(container):
                        ended = "exited"
                        break
                    pcap = run / "capture" / CAPTURE_FILE
                    if capture_id is not None and not capture_running(observation, capture_name, token, capture_id):
                        raise RuntimeError("capture sidecar stopped during the run")
                    if (capture_id is not None and "truncated" not in capture and pcap.is_file()
                            and pcap.stat().st_size >= approved.capture_max_bytes):
                        polling = False
                        capture.update(cleanup_container(run, capture_name, token, capture_id, capture_cleanup,
                                                         label="capture-"))
                        capture["truncated"] = True
                        capture_id = None
                        if not events.lobby and time.monotonic() >= observation.deadline:
                            break
                        polling = True
                    elif (game_port_check is not None and fd is not None and game_port_receipt is None
                          and active_expected_load() is not None):
                        # The sidecar inspection can outlast the server state just read.
                        if capture_id is not None and not poll_server(container):
                            ended = "exited"
                            break
                        check_time = time.monotonic()
                        check_deadline = min(observation.deadline,
                                             check_time + (end - datetime.datetime.now(datetime.UTC)).total_seconds())
                        completed_load = active_expected_load()
                        if check_time < check_deadline and completed_load is not None:
                            game_port_receipt = check_game_port(run, game_port_check, fd, check_deadline,
                                                               partial(confirm_active_map, completed_load))
                            check_result = game_port_receipt["result"]
                            if check_result != "ready":
                                if check_result == "exited":
                                    ended = "exited"
                                elif events.lobby:
                                    ended = "lobby"
                                elif time.monotonic() < observation.deadline:
                                    ended = "game_port_check_failed"
                                break
                            if time.monotonic() < check_deadline:
                                print(json.dumps({"run": str(run), "game_port_ready": True}), flush=True)
                    if events.lobby:
                        ended = "lobby"
                        break
                    if not map_reported and events.map_loaded is not None:
                        print(json.dumps({"run": str(run), "prospect_mode": approved.prospect_mode, **events.observations()}), flush=True)
                        map_reported = True
                    _ = samples.write(observation.run(["docker", "stats", "--no-stream", "--format",
                                                       "{{json .}}", container]).stdout)
                    samples.flush()
                    time.sleep(min(5, max(0, observation.deadline - time.monotonic())))
        except (TimeoutError, subprocess.TimeoutExpired):
            if not polling or time.monotonic() < observation.deadline:
                raise
        if not verified and not reference_intake.mount_verified(mount_receipt, token):
            raise RuntimeError("container did not verify its reference mount before execution")
        if ended == "deadline" and polling:
            events = log_observation.poll(log)
        observations: JsonObject = {"prospect_mode": approved.prospect_mode, "ended": ended,
                                    "log_observation_complete": polling and log_observation.complete,
                                    **events.observations()}
        if game_port_check is not None:
            if game_port_receipt is None:
                game_port_receipt = write_game_port_receipt(run, game_port_check, ended)
            observations["game_port_check"] = game_port_receipt
        _ = (run / "observed.json").write_text(json.dumps({"seconds": time.monotonic() - start, **observations}) + "\n")
    cleanup.update(observations)
    if capture_started:
        pcap = run / "capture" / CAPTURE_FILE
        capture["file"] = str(pcap.relative_to(run)) if pcap.is_file() else None
        capture["bytes"] = pcap.stat().st_size if pcap.is_file() else 0
        capture["sha256"] = digest(pcap) if pcap.is_file() else None
        cleanup["capture"] = capture
    return cleanup


def record_outputs(run: Path, approved: ApprovedRun) -> JsonObject:
    player_data = run / "home" / PLAYER_DATA
    files: list[JsonObject] = []
    if player_data.is_dir() and player_data.resolve() == player_data:
        for path in sorted(player_data.rglob("*")):
            info = path.stat(follow_symlinks=False)
            if stat.S_ISREG(info.st_mode) and info.st_nlink == 1 and path.resolve() == path:
                files.append({"relative_path": str(path.relative_to(run / "home")),
                              "bytes": info.st_size, "sha256": digest(path)})
    outputs: JsonObject = {"prospect_mode": approved.prospect_mode, "files": list(files), "input_sha256": None}
    if isinstance(approved.prospect, ProspectCreate):
        expected = str(PROSPECTS / (approved.prospect.save_name + ".json"))
        outputs["created_prospect"] = next((file for file in files if file["relative_path"] == expected), None)
    else:
        outputs["input_sha256"] = string_field(approved.session, "save_input_sha256")
    _ = (run / "save-outputs.json").write_text(json.dumps(outputs, indent=2) + "\n")
    return outputs


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    _ = parser.add_argument("--case-root", required=True)
    _ = parser.add_argument("--session", required=True)
    _ = parser.add_argument("--run-name", required=True)
    _ = parser.add_argument("--reference-input", metavar="M-<digits>",
                            help="evidence record of a kept install's complete sha256 manifest")
    args = parser.parse_args(namespace=Arguments())
    root = Path(__file__).resolve().parents[1]
    approved = validate_session(root, args, datetime.datetime.now(datetime.UTC))
    if available_memory() < 3 * 1024**3 or shutil.disk_usage(approved.case).free < 30 * 1024**3:
        raise RuntimeError("resource floor reached; defer the run")
    with reserve_run(approved, args.run_name) as run:
        token = uuid.uuid4().hex
        name = "icarus-connected-" + token
        password = secrets.token_hex(4)
        tree = None
        if approved.intake is not None:
            tree = verified_tree(approved.session, approved.intake, approved.lifetime_seconds)
        argv = prepare_launch(root, approved, run, name, token, password, tree)
        if validate_session(root, args, datetime.datetime.now(datetime.UTC)) != approved:
            raise RuntimeError("session changed during preparation")
        print(json.dumps({"run": str(run), "prospect_mode": approved.prospect_mode,
                          "server_name": "icarus-research-" + approved.scenario, "join_password": password}), flush=True)
        try:
            cleanup = observe(approved, run, name, token, argv)
        except BaseException as failure:
            try:
                _ = record_outputs(run, approved)
            except Exception as recording:
                failure.add_note(f"save outputs not recorded: {recording}")
            raise
        outputs = record_outputs(run, approved)
        if isinstance(approved.prospect, ProspectCreate):
            cleanup["created_prospect"] = outputs["created_prospect"]
        print(json.dumps({"run": str(run), **cleanup}))


if __name__ == "__main__":
    main()
