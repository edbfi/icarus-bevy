"""Connected launcher binding and launch-shape regressions; never invokes Docker."""

from collections.abc import Sequence
import configparser
from contextlib import redirect_stdout
import datetime
import errno
import fcntl
import io
import json
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
import time
from types import SimpleNamespace
from typing import final, override
import unittest

from unittest.mock import patch

from tools import reference_intake
from tools.run_reference_connected import (CAPTURE_FILE, CAPTURE_FILTER, DIRECT_ENGINE_INI, ENGINE_INI,
    F_SEAL_EXEC, F_SEAL_GROW, F_SEAL_SEAL, F_SEAL_SHRINK, F_SEAL_WRITE, GAME_PORT, GAME_PORT_HELPER,
    GAME_PORT_OUTPUT_BYTES, MFD_EXEC, QUERY_PORT, SERVER_LOG,
    ApprovedRun, Arguments, GamePortCheck, LogObservation, ProspectCreate, ProspectEvents, capture_launch, observe, prepare_launch,
    prospect_observation, reconcile_capped_capture, record_outputs, reserve_run, returned_to_lobby, run_game_port_helper,
    server_settings, validate_session)
from tools.run_reference_offline import Budget, IMAGE, PLAYER_DATA, PROSPECTS, REFERENCE_EXE, SERVER_SETTINGS, digest
from tools.runtime_types import JsonObject, json_object, parse_json, string_field
from tools.tests.kept_install_fixtures import FakeRecords, KeptInstall
from tools.tests.test_reference_offline import NAME, TOKEN, Clock, DockerFixture, disk_space, inspection

ROOT = Path(__file__).resolve().parents[2]
F_GET_SEALS = 1024 + 10  # linux/fcntl.h
CREATE: JsonObject = {"prospect_type": "Outpost006_Olympus", "difficulty": 3, "hardcore": False, "save_name": "Test_01"}
LOBBY_MAP_LOG = "LogLoad: Took 1.0 seconds to LoadMap(/Game/Maps/DedicatedServerEntry)"
WORLD_MAP_LOG = "[2026.01.01-00.00.00:123][ 10]LogLoad: Took 5.0 seconds to LoadMap(/Game/Maps/AuthoredWorld)"
GAME_PORT_MAP = "/Game/Maps/Authoring/ReadinessWorld.ReadinessWorld"
GAME_PORT_MAP_LOG = f"LogLoad: Took 5.0 seconds to LoadMap({GAME_PORT_MAP})"
OTHER_GAME_PORT_MAP_LOG = GAME_PORT_MAP_LOG.replace("/Authoring/", "/Other/")
GAME_PORT_START_LOG = f"[2026.01.01-00.00.00:123][ 10]LogLoad: LoadMap: {GAME_PORT_MAP.partition('.')[0]}?listen"
OTHER_GAME_PORT_START_LOG = GAME_PORT_START_LOG.replace("/Authoring/", "/Other/")
HELPER_BYTES = b"authored non-executable game port helper fixture"
SAVE_LOG = "-------  Saving and shutting down  -------"
PROSPECT_LOAD_LOG = "Prospect file loaded. Loading map..."


class Fixture:
    def __init__(self, directory: str) -> None:
        self.root: Path = Path(directory).resolve()
        self.case: Path = self.root / "work/connected-case"
        self.case.mkdir(parents=True)
        self.scope: Path = self.case / "scope.md"
        _ = self.scope.write_text("## auth\n- status: granted\n## network_profile\n- mode: connected\n"
                                 + "## signoff\n- ready_for_act: true\n")
        self.reference: Path = self.root / "icarus-server-123" / REFERENCE_EXE
        self.reference.parent.mkdir(parents=True)
        _ = self.reference.write_bytes(b"authored non-executable reference fixture")
        self.save: Path = self.case / "inputs" / "authored_prospect.json"
        self.save.parent.mkdir()
        _ = self.save.write_bytes(b'{"authored":true}')
        self.now: datetime.datetime = datetime.datetime.now(datetime.UTC)
        self.session: JsonObject = {
            "scope": "reference-connected", "authorization_source": "authored test authorization",
            "case_root": str(self.case), "scope_sha256": digest(self.scope), "image": IMAGE,
            "reference_root": str(self.root / "icarus-server-123"), "reference_executable": str(self.reference),
            "reference_sha256": digest(self.reference), "save_input": str(self.save),
            "save_input_sha256": digest(self.save), "scenario_id": "s1",
            "shutdown_if_not_joined_seconds": 900, "shutdown_if_empty_seconds": 60, "max_players": 1,
            "observation_seconds": 1800, "run_timeout_seconds": 1920, "max_runs": 2,
            "start_utc": (self.now - datetime.timedelta(seconds=1)).isoformat(),
            "end_utc": (self.now + datetime.timedelta(hours=2)).isoformat(),
        }
        self.path: Path = self.case / "session.json"
        self.args: Arguments = Arguments()
        self.args.case_root = str(self.case)
        self.args.session = str(self.path)
        self.args.run_name = "authored"
        self.write()

    def write(self, update: JsonObject | None = None) -> None:
        _ = self.path.write_text(json.dumps({**self.session, **(update or {})}))

    def approve(self) -> ApprovedRun:
        return validate_session(self.root, self.args, self.now)


@final
class KeptFixture(Fixture):
    """A connected session selecting a kept install by its record, as ``--reference-input`` does."""

    def __init__(self, directory: str) -> None:
        super().__init__(directory)
        self.kept: KeptInstall = KeptInstall(self.root)
        self.records: FakeRecords = self.kept.records
        self.args.reference_input = self.kept.identifier
        self.scope_base: str = self.scope.read_text()
        self.session.update(reference_root=str(self.kept.install), reference_executable=str(self.kept.reference),
                            reference_sha256=digest(self.kept.reference))
        self.binding: JsonObject = self.kept.binding(string_field(self.session, "authorization_source"))
        self.write_binding()

    def write_binding(self) -> None:
        fields = {**self.binding, "status": "granted",
                  **{key: self.session[key] for key in ("reference_root", "reference_executable", "reference_sha256")}}
        _ = self.scope.write_text(self.scope_base + "## reference_input\n"
                                  + "".join(f"- {name}: {value}\n" for name, value in fields.items()))
        self.session.update(reference_input=self.binding, scope_sha256=digest(self.scope))
        self.write()

    @override
    def approve(self) -> ApprovedRun:
        return validate_session(self.root, self.args, self.now, self.records)

    def authorize_create(self) -> None:
        del self.session["save_input"], self.session["save_input_sha256"]
        self.session["create_prospect"] = CREATE
        self.scope_base += ("## create_prospect\n- status: granted\n- authorization_source: authored test authorization\n"
                            f"- start_utc: {self.session['start_utc']}\n- end_utc: {self.session['end_utc']}\n"
                            f"- scenario_id: {self.session['scenario_id']}\n"
                            f"- connection_method: {self.session.get('connection_method', 'default')}\n"
                            f"- capture_image: {self.session.get('capture_image', 'none')}\n"
                            f"- capture_max_bytes: {self.session.get('capture_max_bytes', 0)}\n"
                            "- prospect_type: Outpost006_Olympus\n- difficulty: 3\n- hardcore: false\n- save_name: Test_01\n")
        self.scope_base += "".join(f"- {name}: {self.session[name]}\n" for name in (
            "max_players", "observation_seconds", "run_timeout_seconds", "max_runs",
            "shutdown_if_not_joined_seconds", "shutdown_if_empty_seconds"))
        self.write_binding()

    def authorize_game_port_check(self) -> GamePortCheck:
        helper = self.case / GAME_PORT_HELPER
        _ = helper.write_bytes(HELPER_BYTES)
        check = GamePortCheck(GAME_PORT_MAP, digest(helper))
        self.session["game_port_check"] = {"expected_map": check.expected_map, "helper_sha256": check.helper_sha256}
        self.scope_base += ("## game_port_check\n- status: granted\n"
                            f"- expected_map: {check.expected_map}\n- helper_sha256: {check.helper_sha256}\n")
        self.write_binding()
        return check


class ConnectedTests(unittest.TestCase):
    def test_session_selects_a_kept_install_by_its_record(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            fixture = KeptFixture(directory)
            approved = fixture.approve()
            self.assertEqual(approved.reference, fixture.kept.install)
            self.assertIsNotNone(approved.intake)
            fixture.args.reference_input = None
            with self.assertRaisesRegex(ValueError, "requires explicit --reference-input"):
                _ = fixture.approve()
            fixture.args.reference_input = fixture.kept.identifier
            updates: list[JsonObject] = [{"reference_input": {**fixture.binding, "manifest_sha256": "0" * 64}},
                                         {"reference_input": {**fixture.binding, "build_id": fixture.kept.build_id + 1}},
                                         {"reference_sha256": "0" * 64}, {"save_input_sha256": "0" * 64}]
            for update in updates:
                with self.subTest(update=update):
                    fixture.write(update)
                    with self.assertRaises(ValueError):
                        _ = fixture.approve()
            session = dict(fixture.session)
            del session["reference_input"]
            _ = fixture.path.write_text(json.dumps(session))
            with self.assertRaisesRegex(ValueError, "does not approve the selected reference input"):
                _ = fixture.approve()
            fixture.write()
            _ = fixture.scope.write_text(fixture.scope.read_text().replace("mode: connected", "mode: offline"))
            fixture.write({"scope_sha256": digest(fixture.scope)})
            with self.assertRaisesRegex(ValueError, "network_profile"):
                _ = fixture.approve()
            fixture.write_binding()
            fixture.kept.data.unlink()
            with self.assertRaisesRegex(ValueError, "reduced install cannot be launched"):
                _ = fixture.approve()

    def test_kept_install_launch_rechecks_the_tree_in_the_container(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            fixture = KeptFixture(directory)
            approved = fixture.approve()
            if approved.intake is None:
                raise AssertionError("expected intake approval")
            tree = reference_intake.verify_install(approved.intake, time.monotonic() + 10)
            steam = fixture.root / "steamcmd"
            for bits in ("32", "64"):
                (steam / f"linux{bits}").mkdir(parents=True)
                _ = (steam / f"linux{bits}/steamclient.so").write_bytes(b"authored")
            run = fixture.case / "run"
            run.mkdir()
            with patch("tools.run_reference_connected.STEAMCLIENT_ROOT", new=steam):
                with self.assertRaisesRegex(ValueError, "verified install identity"):
                    _ = prepare_launch(ROOT, approved, run, NAME, TOKEN, "abcd1234")
                argv = prepare_launch(ROOT, approved, run, NAME, TOKEN, "abcd1234", tree)
            home = run / "home"
            self.assertEqual(stat.S_IMODE(home.stat().st_mode), 0o700)
            self.assertIn(f"type=bind,src={fixture.kept.install},dst=/reference,readonly,bind-recursive=disabled", argv)
            self.assertIn(f"type=bind,src={home},dst=/home/container,bind-recursive=disabled", argv)
            self.assertEqual(argv[argv.index("--network") + 1], "bridge")
            published = [argv[i + 1] for i, value in enumerate(argv) if value == "--publish"]
            self.assertEqual(published, [f"{GAME_PORT}:{GAME_PORT}/udp", f"{QUERY_PORT}:{QUERY_PORT}/udp"])
            self.assertIn("--no-healthcheck", argv)
            self.assertEqual(argv[-3:-1], ["/bin/bash", "-c"])
            self.assertTrue(argv[-1].startswith(reference_intake.guard_launch(tree, home, None, TOKEN) + "exec /bin/bash -lc "))
            record = json_object(parse_json((run / "invocation.json").read_text()))
            self.assertEqual(record["reference_binding"], f"{fixture.kept.identifier}_full_tree")
            recorded = record["argv"]
            if not isinstance(recorded, list):
                raise AssertionError("expected recorded argv")
            self.assertEqual(recorded[:3], ["docker", "--host", f"unix://{reference_intake.DOCKER_SOCKET}"])

    def test_kept_install_run_needs_the_local_daemon_and_the_mount_receipt(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            fixture = KeptFixture(directory)
            approved = fixture.approve()
            run = fixture.case / "run"
            (run / "home").mkdir(parents=True)
            docker = DockerFixture()
            with (patch.dict(os.environ, {"DOCKER_HOST": "unverified"}),
                  patch("tools.run_reference_offline.command", new=docker),
                  self.assertRaisesRegex(ValueError, "host/context")):
                _ = observe(approved, run, NAME, TOKEN, ["docker", "run"])
            self.assertEqual(docker.calls, [])

            def on_socket(args: Sequence[str], timeout: float = 30, check: bool = True) -> subprocess.CompletedProcess[str]:
                self.assertEqual(list(args[:3]), ["docker", "--host", f"unix://{reference_intake.DOCKER_SOCKET}"])
                return docker([args[0], *args[3:]], timeout, check)

            with (patch.object(reference_intake, "verify_local_dockerd"),
                  patch("tools.run_reference_offline.command", new=on_socket),
                  patch("tools.run_reference_connected.available_memory", return_value=4 * 1024**3),
                  patch("tools.run_reference_connected.shutil.disk_usage", new=disk_space),
                  self.assertRaisesRegex(RuntimeError, "did not verify its reference mount")):
                _ = observe(approved, run, NAME, TOKEN, ["docker", "run"])
            self.assertIn(["docker", "rm", "--force", "a" * 64], docker.calls)


    def test_session_binds_a_fetched_install_and_connected_scope(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            fixture = Fixture(directory)
            approved = fixture.approve()
            self.assertEqual((approved.scenario, approved.max_players), ("s1", 1))
            other = fixture.root / "icarus-orig" / REFERENCE_EXE
            other.parent.mkdir(parents=True)
            _ = other.write_bytes(b"authored")
            updates: list[JsonObject] = [
                {"scope": "reference-offline"}, {"authorization_source": " "}, {"image": "other"},
                {"reference_root": str(fixture.root / "icarus-orig"), "reference_executable": str(other),
                 "reference_sha256": digest(other)},
                {"reference_sha256": "0" * 64}, {"save_input_sha256": "0" * 64}, {"scenario_id": "S 1"},
                {"observation_seconds": 59}, {"observation_seconds": 2701}, {"run_timeout_seconds": 1919},
                {"run_timeout_seconds": 2821}, {"shutdown_if_not_joined_seconds": 29},
                {"shutdown_if_empty_seconds": 601}, {"max_players": 9}, {"max_runs": 5},
                {"end_utc": (fixture.now + datetime.timedelta(seconds=1900)).isoformat()},
            ]
            for update in updates:
                with self.subTest(update=update):
                    fixture.write(update)
                    with self.assertRaises(ValueError):
                        _ = fixture.approve()
            fixture.write()
            _ = fixture.scope.write_text(fixture.scope.read_text().replace("connected", "offline"))
            fixture.write({"scope_sha256": digest(fixture.scope)})
            with self.assertRaisesRegex(ValueError, "network_profile"):
                _ = fixture.approve()

    def test_launch_publishes_only_the_game_and_query_ports(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            fixture = Fixture(directory)
            approved = fixture.approve()
            run = fixture.case / "run"
            run.mkdir()
            steam = fixture.root / "steamcmd"
            for bits in ("32", "64"):
                (steam / f"linux{bits}").mkdir(parents=True)
                _ = (steam / f"linux{bits}/steamclient.so").write_bytes(f"authored {bits}".encode())
            with patch("tools.run_reference_connected.STEAMCLIENT_ROOT", new=steam):
                argv = prepare_launch(ROOT, approved, run, "icarus-connected-authored", "token", "abcd1234")
            self.assertEqual((run / "home/.steam/sdk64/steamclient.so").read_bytes(), b"authored 64")
            self.assertEqual(argv[argv.index("--network") + 1], "bridge")
            published = [argv[i + 1] for i, value in enumerate(argv) if value == "--publish"]
            self.assertEqual(published, [f"{GAME_PORT}:{GAME_PORT}/udp", f"{QUERY_PORT}:{QUERY_PORT}/udp"])
            self.assertIn(f"type=bind,src={approved.reference},dst=/reference,readonly", argv)
            self.assertIn("-LoadProspect=authored_prospect", argv[-1])
            self.assertIn('-SteamServerName="icarus-research-s1"', argv[-1])
            settings = (run / "home/Icarus/Saved/Config/WindowsServer/ServerSettings.ini").read_text()
            self.assertEqual(settings, server_settings(approved, "abcd1234"))
            self.assertIn("JoinPassword=abcd1234\nMaxPlayers=1\nResumeProspect=False\n", settings)
            secret = run / "join-password.txt"
            self.assertEqual(stat.S_IMODE(secret.stat().st_mode), 0o600)
            record = json_object(parse_json((run / "invocation.json").read_text()))
            self.assertNotIn("abcd1234", json.dumps(record))
            self.assertEqual(record["save_copy_sha256"], digest(fixture.save))

    def test_capture_binding_needs_a_local_image_id_and_a_bounded_cap(self) -> None:
        image = "sha256:" + "a" * 64
        with tempfile.TemporaryDirectory() as directory:
            fixture = Fixture(directory)
            self.assertIsNone(fixture.approve().capture_image)
            fixture.write({"capture_image": image, "capture_max_bytes": 64 * 1024**2})
            approved = fixture.approve()
            self.assertEqual((approved.capture_image, approved.capture_max_bytes), (image, 64 * 1024**2))
            updates: list[JsonObject] = [
                {"capture_image": image}, {"capture_max_bytes": 64 * 1024**2},
                {"capture_image": "alpine:latest", "capture_max_bytes": 64 * 1024**2},
                {"capture_image": "sha256:" + "A" * 64, "capture_max_bytes": 64 * 1024**2},
                {"capture_image": image, "capture_max_bytes": 1024**2 - 1},
                {"capture_image": image, "capture_max_bytes": 2 * 1024**3 + 1},
            ]
            for update in updates:
                with self.subTest(update=update):
                    fixture.write(update)
                    with self.assertRaises(ValueError):
                        _ = fixture.approve()

    def test_capture_sidecar_shares_only_the_server_namespace_unprivileged(self) -> None:
        image = "sha256:" + "b" * 64
        server = "c" * 64
        with tempfile.TemporaryDirectory() as directory:
            fixture = Fixture(directory)
            fixture.write({"capture_image": image, "capture_max_bytes": 64 * 1024**2})
            approved = fixture.approve()
            run = fixture.case / "run"
            run.mkdir()
            argv = capture_launch(approved, run, "icarus-connected-authored-capture", "token", server)
            self.assertTrue((run / "capture").is_dir())
            mode = stat.S_IMODE((run / "capture").stat().st_mode)
            self.assertEqual(mode, 0o700 if os.getuid() == 1000 else 0o1733)
            self.assertEqual(argv[argv.index("--network") + 1], "container:" + server)
            self.assertNotIn("--publish", argv)
            self.assertNotIn("--privileged", argv)
            caps = [argv[i + 1] for i, value in enumerate(argv) if value == "--cap-add"]
            self.assertEqual(sorted(caps), ["NET_RAW", "SETGID", "SETUID"])
            self.assertEqual(argv[argv.index("--cap-drop") + 1], "ALL")
            self.assertIn("--read-only", argv)
            self.assertIn(f"type=bind,src={run / 'capture'},dst=/capture", argv)
            self.assertEqual(argv[argv.index("--label") + 1], "icarus.research.run=icarus-connected-authored-capture")
            command = argv[argv.index(image):]
            self.assertEqual(command[1], "tcpdump")
            self.assertEqual(command[command.index("-Z") + 1], "capture")
            self.assertEqual(command[-1], CAPTURE_FILTER)
            self.assertEqual(CAPTURE_FILTER, f"udp port {GAME_PORT} or udp port {QUERY_PORT}")
            with self.assertRaises(ValueError):
                _ = capture_launch(approved, fixture.case / "other", "name", "token", "not-an-id")
            fixture.write()
            with self.assertRaises(ValueError):
                _ = capture_launch(fixture.approve(), fixture.case / "other", "name", "token", server)

    def test_direct_connection_method_selects_ip_driver_and_direct_advertisement(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            fixture = Fixture(directory)
            steam = fixture.root / "steamcmd"
            for bits in ("32", "64"):
                (steam / f"linux{bits}").mkdir(parents=True)
                _ = (steam / f"linux{bits}/steamclient.so").write_bytes(b"authored")
            for method, written in (("default", False), ("direct", True)):
                with self.subTest(method=method):
                    fixture.write({"connection_method": method})
                    approved = fixture.approve()
                    run = fixture.case / ("run-" + method)
                    run.mkdir()
                    with patch("tools.run_reference_connected.STEAMCLIENT_ROOT", new=steam):
                        _ = prepare_launch(ROOT, approved, run, "icarus-connected-authored", "token", "abcd1234")
                    engine = run / "home" / ENGINE_INI
                    self.assertEqual(engine.is_file(), written)
                    if written:
                        self.assertEqual(engine.read_text(), DIRECT_ENGINE_INI)
                        # Saved config consumes literal array keys; source-config
                        # +/! directives left the packaged Steam driver selected.
                        config = configparser.ConfigParser(interpolation=None)
                        config.read_string(engine.read_text())
                        for section in ("/Script/Engine.Engine", "/Script/Engine.GameEngine"):
                            driver = config.get(section, "NetDriverDefinitions")
                            self.assertIn('DefName="GameNetDriver"', driver)
                            self.assertIn('DriverClassName="OnlineSubsystemUtils.IpNetDriver"', driver)
                    record = json_object(parse_json((run / "invocation.json").read_text()))
                    self.assertEqual(record["engine_ini_sha256"] is not None, written)
            fixture.write({"connection_method": "p2p"})
            with self.assertRaises(ValueError):
                _ = fixture.approve()

    def test_lobby_return_needs_load_then_save_then_lobby(self) -> None:
        load, save, lobby = (PROSPECT_LOAD_LOG, SAVE_LOG,
                             "LogLoad: Took 6.4 seconds to LoadMap(/Game/Maps/DedicatedServerEntry)")
        startup_lobby = "LogLoad: Took 1.0 seconds to LoadMap(/Game/Maps/DedicatedServerEntry)"
        self.assertTrue(returned_to_lobby("\n".join([startup_lobby, load, save, lobby])))
        self.assertFalse(returned_to_lobby("\n".join([startup_lobby, load])))
        self.assertFalse(returned_to_lobby("\n".join([startup_lobby, load, save])))
        self.assertFalse(returned_to_lobby("\n".join([lobby, save, load])))

    def test_create_requires_pinned_intake_and_a_separate_scope_grant(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            fixture = KeptFixture(directory)
            with patch("tools.run_reference_connected.accepted_pin", return_value=fixture.kept.build_id):
                fixture.write({"create_prospect": CREATE})
                with self.assertRaisesRegex(ValueError, "mutually exclusive"):
                    _ = fixture.approve()
                fixture.authorize_create()
                self.assertEqual(fixture.approve().prospect, ProspectCreate("Outpost006_Olympus", 3, False, "Test_01"))
                fixture.args.reference_input = None
                with self.assertRaisesRegex(ValueError, "requires explicit --reference-input"):
                    _ = fixture.approve()
                fixture.args.reference_input = fixture.kept.identifier

                approved_scope = fixture.scope.read_text()
                for before, after in (("## create_prospect", "## notes"), ("save_name: Test_01", "save_name: test_01"),
                                      ("hardcore: false", "hardcore: false\n- hardcore: true"),
                                      ("run_timeout_seconds: 1920", "run_timeout_seconds: 1921")):
                    with self.subTest(field=before):
                        _ = fixture.scope.write_text(approved_scope.replace(before, after))
                        fixture.write({"scope_sha256": digest(fixture.scope)})
                        with self.assertRaisesRegex(ValueError, r"create_prospect\."):
                            _ = fixture.approve()
                fixture.write_binding()
                for field in ("start_utc", "end_utc"):
                    fixture.write({field: (fixture.now + datetime.timedelta(hours=3)).isoformat()})
                    with self.assertRaisesRegex(ValueError, rf"create_prospect\.{field}"):
                        _ = fixture.approve()
                shorter = (fixture.now + datetime.timedelta(seconds=1920)).isoformat()
                _ = fixture.scope.write_text(fixture.scope.read_text().replace(str(fixture.session["end_utc"]), shorter))
                fixture.write({"end_utc": shorter, "scope_sha256": digest(fixture.scope)})
                with self.assertRaisesRegex(ValueError, "insufficient approved time"):
                    _ = fixture.approve()
                fixture.write_binding()
                fixture.write({"scope_sha256": "0" * 64})
                with self.assertRaisesRegex(ValueError, "scope_sha256 mismatch"):
                    _ = fixture.approve()
                fixture.write({"reference_input": {**fixture.binding, "release": "incorrect-release"}})
                with self.assertRaisesRegex(ValueError, "selected reference intake's release"):
                    _ = fixture.approve()
                fixture.write()
            with (patch("tools.run_reference_connected.accepted_pin", return_value=fixture.kept.build_id + 1),
                  self.assertRaisesRegex(ValueError, "pinned build")):
                _ = fixture.approve()

    def test_creation_grant_binds_listing_transport_and_capture(self) -> None:
        image = "sha256:" + "a" * 64
        capture: JsonObject = {"capture_image": image, "capture_max_bytes": 1024**2}
        for enabled in (False, True):
            with self.subTest(enabled=enabled), tempfile.TemporaryDirectory() as directory:
                fixture = KeptFixture(directory)
                if enabled:
                    fixture.session.update(capture)
                    fixture.session["connection_method"] = "direct"
                fixture.authorize_create()
                with patch("tools.run_reference_connected.accepted_pin", return_value=fixture.kept.build_id):
                    approved = fixture.approve()
                    self.assertEqual(approved.direct, enabled)
                    self.assertEqual(approved.capture_image, image if enabled else None)
                    changes: list[JsonObject] = [
                        {"scenario_id": "changed"}, {"connection_method": "default" if enabled else "direct"},
                        {"capture_max_bytes": 2 * 1024**2} if enabled else capture,
                    ]
                    for change in changes:
                        fixture.write(change)
                        with self.assertRaisesRegex(ValueError, r"create_prospect\."):
                            _ = fixture.approve()
                    if enabled:
                        del fixture.session["capture_image"], fixture.session["capture_max_bytes"]
                        fixture.write()
                        with self.assertRaisesRegex(ValueError, r"create_prospect\.capture_image"):
                            _ = fixture.approve()

    def test_create_rejects_mixed_inputs_untyped_settings_and_unsafe_names(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            fixture = KeptFixture(directory)
            fixture.authorize_create()
            with patch("tools.run_reference_connected.accepted_pin", return_value=fixture.kept.build_id):
                invalid_sessions: list[JsonObject] = [
                    {"save_input_sha256": None}, {"save_input": str(fixture.save)}, {"max_players": 2},
                    {"create_prospect": "Outpost006_Olympus 3 false Test_01"},
                    {"create_prospect": {"prospect_type": "Outpost006_Olympus"}},
                ]
                invalid_create: list[JsonObject] = [
                    {"prospect_type": "OpenWorld_Olympus"}, {"prospect_type": "Outpost006_Olympus --help"},
                    {"difficulty": True}, {"difficulty": 0}, {"difficulty": 5}, {"hardcore": "false"},
                    {"save_name": "../other"}, {"save_name": "CON"}, {"save_name": "Test.json"},
                    {"save_name": "a\nLoadProspect=other"}, {"save_name": "$(whoami)"}, {"args": ["--unexpected"]},
                ]
                invalid_sessions.extend({"create_prospect": {**CREATE, **item}} for item in invalid_create)
                for update in invalid_sessions:
                    with self.subTest(update=update):
                        fixture.write(update)
                        with self.assertRaisesRegex(ValueError, "create_prospect|hardcore|difficulty"):
                            _ = fixture.approve()
                fixture.write()
                _ = fixture.path.write_text(fixture.path.read_text().replace('"difficulty": 3', '"difficulty": 3, "difficulty": 4'))
                with self.assertRaisesRegex(ValueError, "duplicate JSON key"):
                    _ = fixture.approve()

    def test_game_port_check_requires_direct_connection(self) -> None:
        for method in (None, "default"):
            with self.subTest(method=method), tempfile.TemporaryDirectory() as directory:
                fixture = KeptFixture(directory)
                if method is not None:
                    fixture.session["connection_method"] = method
                fixture.authorize_create()
                _ = fixture.authorize_game_port_check()
                with (patch("tools.run_reference_connected.accepted_pin", return_value=fixture.kept.build_id),
                      self.assertRaisesRegex(ValueError, "requires connection_method: direct")):
                    _ = fixture.approve()

    def test_game_port_check_requires_an_exact_fresh_prospect_grant(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            fixture = KeptFixture(directory)
            self.assertIsNone(fixture.approve().game_port_check)
            fixture.write({"game_port_check": {"expected_map": GAME_PORT_MAP, "helper_sha256": "a" * 64}})
            with self.assertRaisesRegex(ValueError, "requires a fresh prospect"):
                _ = fixture.approve()
            fixture.session["connection_method"] = "direct"
            fixture.authorize_create()
            with patch("tools.run_reference_connected.accepted_pin", return_value=fixture.kept.build_id):
                self.assertIsNone(fixture.approve().game_port_check)
                check = fixture.authorize_game_port_check()
                self.assertEqual(fixture.approve().game_port_check, check)
                for field, value in (("expected_map", GAME_PORT_MAP.lower()), ("helper_sha256", "0" * 64)):
                    grant = {**json_object(fixture.session["game_port_check"]), field: value}
                    fixture.write({"game_port_check": grant})
                    with self.assertRaisesRegex(ValueError, rf"game_port_check\.{field}"):
                        _ = fixture.approve()
                fixture.write({"scenario_id": "changed"})
                with self.assertRaisesRegex(ValueError, r"create_prospect\.scenario_id"):
                    _ = fixture.approve()
                scope = fixture.scope.read_text()
                for denied in (scope.replace("## game_port_check\n- status: granted", "## game_port_check\n- status: pending"),
                               scope.replace("## game_port_check", "## other"),
                               scope + "## game_port_check\n- status: granted\n"):
                    _ = fixture.scope.write_text(denied)
                    fixture.write({"scope_sha256": digest(fixture.scope)})
                    with self.assertRaisesRegex(ValueError, r"game_port_check\."):
                        _ = fixture.approve()
                fixture.write_binding()
                helper = fixture.case / GAME_PORT_HELPER
                _ = helper.write_bytes(b"changed")
                with self.assertRaisesRegex(ValueError, "helper_sha256 mismatch"):
                    _ = fixture.approve()
                helper.unlink()
                helper.symlink_to(fixture.save)
                with self.assertRaisesRegex(ValueError, "redirected game port helper"):
                    _ = fixture.approve()

    def test_game_port_helper_snapshot_cannot_be_replaced_or_written(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            fixture = KeptFixture(directory)
            check = fixture.authorize_game_port_check()
            original_create = os.memfd_create
            writable_fds: list[int] = []
            extra_seals = 0

            def tracked_create(name: str, flags: int) -> int:
                nonlocal extra_seals
                fd = original_create(name, flags)
                if flags & MFD_EXEC:
                    extra_seals = F_SEAL_EXEC
                writable_fds.append(fd)
                return fd

            # Model Python builds that expose the syscall wrapper without seal constants.
            with (patch("tools.run_reference_connected.os.memfd_create", new=tracked_create),
                  patch("tools.run_reference_connected.fcntl", new=SimpleNamespace(fcntl=fcntl.fcntl)),
                  check.executable(fixture.case) as fd):
                _ = (fixture.case / GAME_PORT_HELPER).write_bytes(b"changed")
                self.assertEqual(os.pread(fd, len(HELPER_BYTES), 0), HELPER_BYTES)
                self.assertEqual(len(writable_fds), 1)
                with self.assertRaises(OSError) as closed:
                    _ = os.fstat(writable_fds[0])
                self.assertEqual(closed.exception.errno, errno.EBADF)
                self.assertEqual(fcntl.fcntl(fd, fcntl.F_GETFL) & os.O_ACCMODE, os.O_RDONLY)
                expected_seals = F_SEAL_WRITE | F_SEAL_GROW | F_SEAL_SHRINK | F_SEAL_SEAL | extra_seals
                self.assertEqual(fcntl.fcntl(fd, F_GET_SEALS) & expected_seals, expected_seals)
                with self.assertRaises(OSError) as read_only:
                    _ = os.pwrite(fd, b"changed", 0)
                self.assertEqual(read_only.exception.errno, errno.EBADF)
            with self.assertRaisesRegex(ValueError, "helper_sha256 mismatch"):
                with check.executable(fixture.case):
                    self.fail("helper executable should have been rejected")

    def test_game_port_helper_respects_kernel_execution_policy(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            fixture = KeptFixture(directory)
            check = fixture.authorize_game_port_check()
            legacy = os.MFD_CLOEXEC | os.MFD_ALLOW_SEALING
            with patch("tools.run_reference_connected.os.memfd_create",
                       side_effect=PermissionError(errno.EACCES, "no executable memory files")) as create:
                with self.assertRaises(PermissionError), check.executable(fixture.case):
                    self.fail("enforced no-exec policy should prevent execution")
                create.assert_called_once_with(GAME_PORT_HELPER, legacy | MFD_EXEC)

            original_create = os.memfd_create
            for executable in (True, False):
                with self.subTest(executable=executable):
                    def legacy_create(name: str, flags: int) -> int:
                        if flags & MFD_EXEC:
                            raise OSError(errno.EINVAL, "unrecognized flag")
                        try:
                            fd = original_create(name, flags | MFD_EXEC)
                        except OSError as error:
                            if error.errno != errno.EINVAL:
                                raise
                            fd = original_create(name, flags)
                        os.fchmod(fd, 0o700 if executable else 0o600)
                        return fd

                    with patch("tools.run_reference_connected.os.memfd_create", new=legacy_create):
                        if executable:
                            with check.executable(fixture.case) as fd:
                                self.assertEqual(os.pread(fd, len(HELPER_BYTES), 0), HELPER_BYTES)
                        else:
                            with self.assertRaisesRegex(PermissionError, "executable memory file"), check.executable(fixture.case):
                                self.fail("non-executable fallback should be refused before chmod")

    def authored_game_port_helper(self, case: Path, body: str) -> GamePortCheck:
        helper = case / GAME_PORT_HELPER
        _ = helper.write_text(f"#!{sys.executable}\n{body}")
        return GamePortCheck(GAME_PORT_MAP, digest(helper))

    def test_game_port_subprocess_contract(self) -> None:
        valid = b'{"event":"game_port_challenge","local_port":32001}'
        full = valid.ljust(GAME_PORT_OUTPUT_BYTES)
        contract = ("import os, sys\n"
                    "assert len(sys.argv) == 1\n"
                    "assert os.environ['ICARUS_REFERENCE_GAME_PORT_CHECK'] == '1'\n"
                    "assert sys.stdin.read() == ''\n")
        with tempfile.TemporaryDirectory() as directory:
            case = Path(directory)
            check = self.authored_game_port_helper(case, f"{contract}sys.stdout.buffer.write({full!r})\n")
            with check.executable(case) as fd:
                self.assertEqual(run_game_port_helper(fd, time.monotonic() + 5), 32001)

            for output, exit_status, error in (
                    (valid, 7, "did not return a challenge"),
                    (full + b" ", 0, "output exceeds"),
                    (valid.replace(b"32001", b"32001, \"local_port\": 32002"), 0, "duplicate JSON key"),
                    (b'{"event":', 0, "Expecting value"),
                    (valid.replace(b"32001", b"true"), 0, "must be an integer"),
                    (valid.replace(b"32001", b"0"), 0, "invalid game port helper local port"),
                    (valid.replace(b"32001", b"65536"), 0, "invalid game port helper local port")):
                with self.subTest(error=error, output=output, exit_status=exit_status):
                    check = self.authored_game_port_helper(
                        case, f"{contract}sys.stdout.buffer.write({output!r})\nsys.exit({exit_status})\n")
                    with check.executable(case) as fd, self.assertRaisesRegex(ValueError, error):
                        _ = run_game_port_helper(fd, time.monotonic() + 5)

    def test_game_port_subprocess_deadline_reaps_the_started_helper(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            case = Path(directory)
            pid_path = case / "authored-helper.pid"
            body = ("import os, time\n"
                    f"with open({str(pid_path)!r}, 'w') as stream:\n"
                    "    stream.write(str(os.getpid()))\n"
                    "time.sleep(10)\n")
            check = self.authored_game_port_helper(case, body)
            with check.executable(case) as fd:
                with self.assertRaises(TimeoutError):
                    _ = run_game_port_helper(fd, time.monotonic())
                self.assertFalse(pid_path.exists())
                with self.assertRaises(TimeoutError):
                    _ = run_game_port_helper(fd, time.monotonic() + 1)
            pid = int(pid_path.read_text())
            with self.assertRaises(ChildProcessError):
                _ = os.waitpid(pid, os.WNOHANG)

    def test_game_port_check_observes_one_active_map_within_the_run(self) -> None:
        for mode, expected, attempts in (
                ("ready", "ready", 1), ("default", None, 0), ("wrong_map", "deadline", 0),
                ("default_pending_travel", None, 0), ("load_finishes_before_check", "ready", 1),
                ("historical", "deadline", 0), ("backlog", "deadline", 0),
                ("deadline", "deadline", 0), ("exited", "exited", 0), ("lobby", "lobby", 0),
                ("reopened_lobby", "deadline", 0), ("unverified", "deadline", 0),
                ("failed", "failed", 1), ("timed_out", "timed_out", 1), ("world_inactive", "world_inactive", 1),
                ("saving", "deadline", 0), ("saving_before_load", "deadline", 0),
                ("saving_on_prior_poll", "deadline", 0), ("saving_during_check", "world_inactive", 1),
                ("other_interface", "deadline", 0), ("binding_removed", "world_inactive", 1),
                ("exited_during_check", "exited", 1), ("pending_travel", "deadline", 0),
                ("pending_reload", "deadline", 0), ("partial_start", "deadline", 0),
                ("travel_during_check", "world_inactive", 1), ("reload_during_check", "world_inactive", 1),
                ("reload_finishes_during_check", "world_inactive", 1), ("completion_during_check", "world_inactive", 1)):
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as directory:
                self.check_game_port_observation(directory, mode, expected, attempts)

    def check_game_port_observation(self, directory: str, mode: str, expected: str | None, attempts: int) -> None:
        fixture = KeptFixture(directory)
        fixture.session.update(observation_seconds=60, run_timeout_seconds=180, shutdown_if_not_joined_seconds=60)
        if expected is not None:
            fixture.session["connection_method"] = "direct"
        fixture.authorize_create()
        check = fixture.authorize_game_port_check() if expected is not None else None
        with patch("tools.run_reference_connected.accepted_pin", return_value=fixture.kept.build_id):
            approved = fixture.approve()
        raw = parse_json(inspection(running=mode != "exited"))
        assert isinstance(raw, list)
        inspected = json_object(raw[0])
        host = "192.0.2.1" if mode == "other_interface" else "0.0.0.0"
        inspected["NetworkSettings"] = {"Ports": {"17777/udp": [{"HostIp": host, "HostPort": "17777"}]}}
        docker = DockerFixture(payload=json.dumps(raw))
        clock = Clock()
        stdout = io.StringIO()
        with reserve_run(approved, "authored") as run:
            home = run / "home"
            mount = home / reference_intake.MOUNT_RECEIPT
            log = home / SERVER_LOG
            log.parent.mkdir(parents=True)
            if mode not in {"unverified", "ready"}:
                _ = mount.write_text(TOKEN + "\n")
            historical = "\n".join((GAME_PORT_MAP_LOG, OTHER_GAME_PORT_MAP_LOG))
            pending_travel = "\n".join((GAME_PORT_MAP_LOG, OTHER_GAME_PORT_START_LOG))
            pending_reload = "\n".join((GAME_PORT_MAP_LOG, GAME_PORT_START_LOG))
            maps = {
                "wrong_map": OTHER_GAME_PORT_MAP_LOG,
                "saving": "\n".join((GAME_PORT_MAP_LOG, SAVE_LOG)),
                "saving_before_load": "\n".join((SAVE_LOG, GAME_PORT_MAP_LOG)),
                "saving_on_prior_poll": SAVE_LOG,
                "historical": historical,
                "backlog": historical,
                "default_pending_travel": pending_travel,
                "pending_travel": pending_travel,
                "pending_reload": pending_reload,
                "partial_start": GAME_PORT_MAP_LOG + "\nLogLoad: LoadMap:",
                "load_finishes_before_check": pending_reload,
                "deadline": LOBBY_MAP_LOG,
                "lobby": "\n".join((GAME_PORT_MAP_LOG, SAVE_LOG, LOBBY_MAP_LOG)),
                "reopened_lobby": "\n".join((GAME_PORT_MAP_LOG, LOBBY_MAP_LOG, GAME_PORT_MAP_LOG)),
            }
            _ = log.write_text(maps.get(mode, GAME_PORT_MAP_LOG) + ("" if mode == "partial_start" else "\n"))
            attempt_times: list[float] = []

            def on_socket(args: Sequence[str], timeout: float = 30, check: bool = True) -> subprocess.CompletedProcess[str]:
                self.assertEqual(list(args[:3]), ["docker", "--host", f"unix://{reference_intake.DOCKER_SOCKET}"])
                if args[3] == "stats" and clock.now == 0:
                    if mode == "ready":
                        _ = mount.write_text(TOKEN + "\n")
                    elif mode in {"saving_on_prior_poll", "load_finishes_before_check"}:
                        with log.open("a") as stream:
                            _ = stream.write(GAME_PORT_MAP_LOG + "\n")
                    elif mode == "deadline":
                        clock.now = 54
                if args[3] == "inspect" and mode == "deadline" and clock.now == 59:
                    with log.open("a") as stream:
                        _ = stream.write(GAME_PORT_MAP_LOG + "\n")
                    clock.now = 60
                if args[3] == "stats" and mode == "unverified" and clock.now == 55:
                    # A token first read at cutoff is insufficient to start the helper.
                    _ = mount.write_text(TOKEN + "\n")
                    clock.now = 60
                return docker([args[0], *args[3:]], timeout, check)

            def mock_helper(fd: int, deadline: float) -> int:
                self.assertEqual(os.pread(fd, len(HELPER_BYTES), 0), HELPER_BYTES)
                self.assertEqual(mount.read_text(), TOKEN + "\n")
                self.assertLess(clock.now, deadline)
                self.assertLessEqual(deadline, float(approved.observation_seconds))
                attempt_times.append(clock.now)
                if mode == "failed":
                    raise ValueError("private helper output")
                if mode == "timed_out":
                    clock.now = deadline
                    raise subprocess.TimeoutExpired([GAME_PORT_HELPER], 1)
                transitions = {
                    "world_inactive": OTHER_GAME_PORT_MAP_LOG + "\n",
                    "saving_during_check": SAVE_LOG + "\n",
                    "travel_during_check": OTHER_GAME_PORT_START_LOG + "\n",
                    "reload_during_check": GAME_PORT_START_LOG,
                    "reload_finishes_during_check": GAME_PORT_START_LOG + "\n" + GAME_PORT_MAP_LOG + "\n",
                    "completion_during_check": GAME_PORT_MAP_LOG + "\n",
                }
                if mode in transitions:
                    with log.open("a") as stream:
                        _ = stream.write(transitions[mode])
                elif mode == "binding_removed":
                    docker.payload = inspection(running=True)
                elif mode == "exited_during_check":
                    docker.payload = inspection(running=False)
                return 32001

            with (patch.object(reference_intake, "verify_local_dockerd"),
                  patch("tools.run_reference_offline.command", new=on_socket),
                  patch("tools.run_reference_connected.available_memory", return_value=4 * 1024**3),
                  patch("tools.run_reference_connected.shutil.disk_usage", new=disk_space),
                  patch("tools.run_reference_connected.time.monotonic", new=clock),
                  patch("tools.run_reference_connected.time.sleep", new=clock.sleep),
                  patch("tools.run_reference_connected.run_game_port_helper", new=mock_helper),
                  patch("tools.run_reference_connected.LOG_READ_BYTES", new=(
                      len(GAME_PORT_MAP_LOG) + 1 if mode == "backlog" else 8 * 1024**2)),
                  redirect_stdout(stdout)):
                outcome = observe(approved, run, NAME, TOKEN, ["docker", "run"])
            self.assertEqual(len(attempt_times), attempts)
            self.assertIs(outcome["removed"], True)
            receipt = run / "game-port-check.json"
            if check is None:
                self.assertNotIn("game_port_check", outcome)
                self.assertFalse(receipt.exists())
            else:
                record = json_object(parse_json(receipt.read_text()))
                self.assertEqual(record, outcome["game_port_check"])
                self.assertEqual(record["result"], expected)
                self.assertEqual(record["endpoint"], "127.0.0.1:17777")
                self.assertEqual(record["expected_map"], check.expected_map)
                self.assertEqual(record["helper_sha256"], check.helper_sha256)
                self.assertEqual(stat.S_IMODE(receipt.stat().st_mode), 0o600)
                self.assertEqual(record["started_utc"] is not None, attempts > 0)
                self.assertNotIn("private helper output", receipt.read_text())
            self.assertEqual(stdout.getvalue().count('"game_port_ready": true'), int(expected == "ready"))
            if expected == "ready":
                self.assertEqual(attempt_times, [5.0])
            if expected in {"failed", "timed_out", "world_inactive"}:
                self.assertEqual(outcome["ended"], "game_port_check_failed")
                self.assertLess(clock.now, approved.observation_seconds)
            if mode == "exited_during_check":
                self.assertEqual(outcome["ended"], "exited")
            if mode in {"binding_removed", "saving_during_check", "exited_during_check"}:
                self.assertEqual(clock.now, attempt_times[0])
                self.assertFalse(any(command[1] == "stats" for command in docker.calls))
            if mode in {"deadline", "historical", "backlog", "default_pending_travel"}:
                self.assertEqual(outcome["non_lobby_map_loaded"], GAME_PORT_MAP)

    def test_create_launch_starts_with_a_private_writable_home_and_records_output(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            fixture = KeptFixture(directory)
            fixture.authorize_create()
            fixture.save.unlink()
            with patch("tools.run_reference_connected.accepted_pin", return_value=fixture.kept.build_id):
                approved = fixture.approve()
            if approved.intake is None:
                raise AssertionError("expected intake approval")
            tree = reference_intake.verify_install(approved.intake, time.monotonic() + 10)
            steam = fixture.root / "steamcmd"
            for bits in ("32", "64"):
                (steam / f"linux{bits}").mkdir(parents=True)
                _ = (steam / f"linux{bits}/steamclient.so").write_bytes(b"authored")
            with (reserve_run(approved, "authored") as run,
                  patch("tools.run_reference_connected.STEAMCLIENT_ROOT", new=steam)):
                argv = prepare_launch(ROOT, approved, run, NAME, TOKEN, "abcd1234", tree)
                home = run / "home"
                self.assertEqual(stat.S_IMODE(run.stat().st_mode), 0o700)
                self.assertEqual(stat.S_IMODE(home.stat().st_mode), 0o700)
                self.assertIn(f"type=bind,src={fixture.kept.install},dst=/reference,readonly,bind-recursive=disabled", argv)
                self.assertIn(f"type=bind,src={home},dst=/home/container,bind-recursive=disabled", argv)
                self.assertIn('-UserDir="Z:/home/container/Icarus"', argv[-1])
                self.assertNotIn("-LoadProspect", argv[-1])
                self.assertNotIn("-ResumeProspect", argv[-1])
                self.assertFalse((home / PLAYER_DATA).exists())
                config = configparser.ConfigParser(interpolation=None)
                config.read_string((home / SERVER_SETTINGS).read_text())
                settings = config["/Script/Icarus.DedicatedServerSettings"]
                self.assertEqual(settings["CreateProspect"], "Outpost006_Olympus 3 false Test_01")
                self.assertEqual((settings["JoinPassword"], settings["MaxPlayers"], settings["ResumeProspect"]),
                                 ("abcd1234", "1", "False"))
                self.assertEqual(settings["AllowNonAdminsToLaunchProspects"], "False")
                self.assertRegex(settings["AdminPassword"], "^[0-9a-f]{32}$")
                self.assertNotIn("LoadProspect", settings)
                receipt = (run / "invocation.json").read_text()
                record = json_object(parse_json(receipt))
                self.assertEqual(record["prospect_mode"], "create")
                self.assertIsNone(record["save_copy_sha256"])
                self.assertNotIn("abcd1234", receipt)
                self.assertNotIn(settings["AdminPassword"], receipt)
                with self.assertRaises(FileExistsError):
                    _ = prepare_launch(ROOT, approved, run, NAME, TOKEN, "abcd1234", tree)
                self.assertIsNone(record_outputs(run, approved)["created_prospect"])
                candidate = home / PROSPECTS / "Test_01.json"
                candidate.parent.mkdir(parents=True)
                candidate.symlink_to(fixture.kept.data)
                self.assertEqual(record_outputs(run, approved)["files"], [])
                candidate.unlink()
                _ = os.link(fixture.kept.data, candidate)
                self.assertIsNone(record_outputs(run, approved)["created_prospect"])
                candidate.unlink()
                _ = candidate.write_bytes(b'{"authored":true}')
                outputs = record_outputs(run, approved)
                self.assertEqual(outputs["created_prospect"], {"relative_path": str(candidate.relative_to(home)),
                                                              "bytes": candidate.stat().st_size, "sha256": digest(candidate)})
                self.assertIsNone(outputs["input_sha256"])

    def test_create_observes_completed_world_map_before_save_and_lobby(self) -> None:
        create = ProspectCreate("Outpost006_Olympus", 3, False, "Test_01")
        expected = {"non_lobby_map_loaded": "/Game/Maps/AuthoredWorld"}
        self.assertEqual(prospect_observation("\n".join((LOBBY_MAP_LOG, WORLD_MAP_LOG, SAVE_LOG, LOBBY_MAP_LOG)), create),
                         (expected, True))
        self.assertEqual(prospect_observation("\n".join((SAVE_LOG, WORLD_MAP_LOG, LOBBY_MAP_LOG)), create),
                         (expected, False))
        self.assertEqual(prospect_observation("\n".join((WORLD_MAP_LOG, SAVE_LOG)), create), (expected, False))
        for line in ("Prospect file loaded", "LogLoad: LoadMap(/Game/Maps/AuthoredWorld)", LOBBY_MAP_LOG):
            with self.subTest(line=line):
                self.assertEqual(prospect_observation("\n".join((line, SAVE_LOG, LOBBY_MAP_LOG)), create),
                                 ({"non_lobby_map_loaded": None}, False))

    def test_poll_timeout_records_only_an_expired_deadline_and_cleans_up(self) -> None:
        for expired in (False, True):
            with self.subTest(expired=expired), tempfile.TemporaryDirectory() as directory:
                fixture = KeptFixture(directory)
                fixture.authorize_create()
                with patch("tools.run_reference_connected.accepted_pin", return_value=fixture.kept.build_id):
                    approved = fixture.approve()
                docker = DockerFixture(payload=inspection(running=True))
                clock = [0.0]

                def on_socket(args: Sequence[str], timeout: float = 30, check: bool = True) -> subprocess.CompletedProcess[str]:
                    if args[3] == "stats":
                        log = run / "home" / SERVER_LOG
                        log.parent.mkdir(parents=True, exist_ok=True)
                        _ = log.write_text("LogLoad: Took 1 seconds to LoadMap(/Game/Maps/Authored)\n")
                        clock[0] += approved.observation_seconds if expired else 1
                        raise subprocess.TimeoutExpired(list(args), timeout)
                    return docker([args[0], *args[3:]], timeout, check)

                with reserve_run(approved, "authored") as run:
                    home = run / "home"
                    home.mkdir()
                    _ = (home / reference_intake.MOUNT_RECEIPT).write_text(TOKEN + "\n")
                    with (patch.object(reference_intake, "verify_local_dockerd"),
                          patch("tools.run_reference_offline.command", new=on_socket),
                          patch("tools.run_reference_connected.available_memory", return_value=4 * 1024**3),
                          patch("tools.run_reference_connected.shutil.disk_usage", new=disk_space),
                          patch("tools.run_reference_connected.time.monotonic", side_effect=lambda: clock[0])):
                        if expired:
                            result = observe(approved, run, NAME, TOKEN, ["docker", "run"])
                            self.assertEqual(result["ended"], "deadline")
                            receipt = json_object(parse_json((run / "observed.json").read_text()))
                            self.assertEqual(receipt["ended"], "deadline")
                            self.assertEqual(receipt["non_lobby_map_loaded"], "/Game/Maps/Authored")
                        else:
                            with self.assertRaises(subprocess.TimeoutExpired):
                                _ = observe(approved, run, NAME, TOKEN, ["docker", "run"])
                    self.assertIn(["docker", "rm", "--force", "a" * 64], docker.calls)

    def test_sidecar_cleanup_crossing_deadline_preserves_last_observation(self) -> None:
        for already_in_lobby, timeout in ((False, False), (True, False), (False, True)):
            with self.subTest(already_in_lobby=already_in_lobby, timeout=timeout):
                self.check_sidecar_cleanup(already_in_lobby, timeout)

    def check_sidecar_cleanup(self, already_in_lobby: bool, timeout: bool) -> None:
        with tempfile.TemporaryDirectory() as directory:
            fixture = KeptFixture(directory)
            fixture.session.update(capture_image="sha256:" + "a" * 64, capture_max_bytes=1024**2)
            fixture.authorize_create()
            with patch("tools.run_reference_connected.accepted_pin", return_value=fixture.kept.build_id):
                approved = fixture.approve()
            docker = DockerFixture(payload=inspection(running=True))
            clock = [0.0]
            stops: list[tuple[str, float]] = []
            with reserve_run(approved, "authored") as run:
                log = run / "home" / SERVER_LOG
                log.parent.mkdir(parents=True)
                _ = (run / "home" / reference_intake.MOUNT_RECEIPT).write_text(TOKEN + "\n")
                if already_in_lobby:
                    _ = log.write_text("\n".join((WORLD_MAP_LOG, SAVE_LOG, LOBBY_MAP_LOG)))
                pcap = run / "capture" / CAPTURE_FILE
                pcap.parent.mkdir()
                with pcap.open("xb") as stream:
                    _ = stream.truncate(approved.capture_max_bytes)

                def capture_running(*_args: object) -> bool:
                    clock[0] = approved.observation_seconds - 1
                    return True

                stop_failure = subprocess.TimeoutExpired(["docker", "stop"], 2)

                def cleanup(_run: Path, name: str, _token: str, _container: str | None,
                            budget: Budget, label: str = "") -> JsonObject:
                    stops.append((name, budget.deadline))
                    if label == "capture-":
                        clock[0] += 2
                        _ = log.write_text(WORLD_MAP_LOG)
                        if timeout:
                            raise stop_failure
                    elif timeout:
                        raise RuntimeError("authored server cleanup failure")
                    return {"removed": True}

                def on_socket(args: Sequence[str], timeout: float = 30, check: bool = True) -> subprocess.CompletedProcess[str]:
                    return docker([args[0], *args[3:]], timeout, check)

                with (patch.object(reference_intake, "verify_local_dockerd"),
                      patch("tools.run_reference_offline.command", new=on_socket),
                      patch("tools.run_reference_connected.capture_launch", return_value=["docker", "run"]),
                      patch("tools.run_reference_connected.capture_running", new=capture_running),
                      patch("tools.run_reference_connected.cleanup_container", new=cleanup),
                      patch("tools.run_reference_connected.available_memory", return_value=4 * 1024**3),
                      patch("tools.run_reference_connected.shutil.disk_usage", new=disk_space),
                      patch("tools.run_reference_connected.time.monotonic", side_effect=lambda: clock[0])):
                    if timeout:
                        with self.assertRaises(subprocess.TimeoutExpired) as raised:
                            _ = observe(approved, run, NAME, TOKEN, ["docker", "run"])
                        self.assertIs(raised.exception, stop_failure)
                        self.assertIn("stop_server failed: authored server cleanup failure", raised.exception.__notes__)
                        self.assertFalse((run / "observed.json").exists())
                    else:
                        result = observe(approved, run, NAME, TOKEN, ["docker", "run"])
                        self.assertEqual(result["ended"], "lobby" if already_in_lobby else "deadline")
                        self.assertEqual(result["non_lobby_map_loaded"], "/Game/Maps/AuthoredWorld" if already_in_lobby else None)
                        self.assertIs(result["log_observation_complete"], already_in_lobby)
                        self.assertIs(json_object(result["capture"])["truncated"], True)
                self.assertEqual([name for name, _ in stops], [NAME + "-capture", NAME])
                self.assertLess(stops[0][1], stops[1][1])

    def test_capped_capture_reconciles_only_the_exact_remaining_id(self) -> None:
        identity = "a" * 64
        with tempfile.TemporaryDirectory() as directory:
            for remaining in ("", identity):
                with self.subTest(remaining=remaining):
                    result = subprocess.CompletedProcess(["docker", "ps"], 0, stdout=remaining)
                    with (patch("tools.run_reference_connected.cleanup_container") as cleanup,
                          patch.object(Budget, "run", return_value=result)):
                        reconcile_capped_capture(Path(directory), NAME, TOKEN, identity, Budget(time.monotonic() + 10))
                    self.assertEqual([call.kwargs["label"] for call in cleanup.call_args_list],
                                     ["capture-retry-"] if remaining else [])

    def test_load_observation_records_lobby_or_deadline_and_cleans_up(self) -> None:
        for ending in ("lobby", "deadline", "expired poll"):
            with self.subTest(ending=ending):
                self.check_load_observation(ending)

    def check_load_observation(self, ending: str) -> None:
        with tempfile.TemporaryDirectory() as directory:
            approved = KeptFixture(directory).approve()
            docker = DockerFixture(payload=inspection(running=True))
            clock = [0.0]
            poll_times: list[float] = []

            with reserve_run(approved, "authored") as run:
                home = run / "home"
                log = home / SERVER_LOG
                log.parent.mkdir(parents=True)
                mount = home / reference_intake.MOUNT_RECEIPT
                _ = log.write_text("\n".join((PROSPECT_LOAD_LOG, SAVE_LOG, LOBBY_MAP_LOG, "")))

                def on_socket(args: Sequence[str], timeout: float = 30, check: bool = True) -> subprocess.CompletedProcess[str]:
                    self.assertEqual(list(args[:3]), ["docker", "--host", f"unix://{reference_intake.DOCKER_SOCKET}"])
                    if args[3] == "stats":
                        poll_times.append(clock[0])
                        if len(poll_times) == 1:
                            _ = log.write_text("\n".join((LOBBY_MAP_LOG, PROSPECT_LOAD_LOG, "")))
                            _ = mount.write_text(TOKEN + "\n")
                        elif ending == "lobby":
                            with log.open("a") as stream:
                                for _batch in range(24):
                                    _ = stream.write("LogWorld: Authored progress\n" * 2048)
                                _ = stream.write(SAVE_LOG + "\n" + LOBBY_MAP_LOG + "\n")
                        else:
                            clock[0] = approved.observation_seconds
                            if ending == "expired poll":
                                raise subprocess.TimeoutExpired(list(args), timeout)
                    return docker([args[0], *args[3:]], timeout, check)

                def advance(seconds: float) -> None:
                    clock[0] += seconds

                with (patch.object(reference_intake, "verify_local_dockerd") as verify_daemon,
                      patch("tools.run_reference_offline.command", new=on_socket),
                      patch("tools.run_reference_connected.available_memory", return_value=4 * 1024**3),
                      patch("tools.run_reference_connected.shutil.disk_usage", new=disk_space),
                      patch("tools.run_reference_connected.time.monotonic", side_effect=lambda: clock[0]),
                      patch("tools.run_reference_connected.time.sleep", new=advance)):
                    result = observe(approved, run, NAME, TOKEN, ["docker", "run"])
                verify_daemon.assert_called_once_with()
                self.assertEqual(poll_times, [0.0, 5.0])
                self.assertEqual(result["prospect_mode"], "load")
                self.assertIs(result["prospect_file_loaded"], True)
                expected_end = "lobby" if ending == "lobby" else "deadline"
                self.assertEqual(result["ended"], expected_end)
                self.assertIs(result["log_observation_complete"], True)
                observations = json_object(parse_json((run / "observed.json").read_text()))
                self.assertEqual(observations["prospect_mode"], "load")
                self.assertIs(observations["prospect_file_loaded"], True)
                self.assertEqual(observations["ended"], expected_end)
                self.assertIs(observations["log_observation_complete"], True)
                self.assertIs(json_object(parse_json((run / "cleanup.json").read_text()))["removed"], True)
                self.assertIn(["docker", "rm", "--force", "a" * 64], docker.calls)

    def test_log_observation_reads_busy_logs_in_bounded_polls(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            log = Path(directory).resolve() / "server.log"
            progress = "LogWorld: Authored progress\n" * 7
            _ = log.write_text("\n".join((PROSPECT_LOAD_LOG, progress + SAVE_LOG, LOBBY_MAP_LOG, "")))
            observation = LogObservation(ProspectEvents(create=False))
            with patch("tools.run_reference_connected.LOG_READ_BYTES", new=128):
                first = observation.poll(log)
                self.assertTrue(first.loaded)
                self.assertFalse(first.lobby)
                self.assertFalse(observation.complete)
                second = observation.poll(log)
                self.assertFalse(second.lobby)
                self.assertFalse(observation.complete)
                third = observation.poll(log)
                self.assertTrue(third.loaded)
                self.assertTrue(third.lobby)
                self.assertTrue(observation.complete)

    def test_create_log_observation_handles_cr_and_split_crlf(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            log = Path(directory).resolve() / "server.log"
            for separator in (b"\r", b"\r\n"):
                with self.subTest(separator=separator):
                    prefix = separator.join((LOBBY_MAP_LOG.encode(), WORLD_MAP_LOG.encode()))
                    _ = log.write_bytes(prefix + separator + separator.join((SAVE_LOG.encode(), LOBBY_MAP_LOG.encode())))
                    observation = LogObservation(ProspectEvents(create=True))
                    # The first poll ends immediately after the separator's CR.
                    with patch("tools.run_reference_connected.LOG_READ_BYTES", new=len(prefix) + 1):
                        world = observation.poll(log)
                        self.assertEqual(world.map_loaded, "/Game/Maps/AuthoredWorld")
                        self.assertFalse(world.lobby)
                        self.assertFalse(observation.complete)
                        lobby = observation.poll(log)
                        self.assertEqual(lobby.map_loaded, "/Game/Maps/AuthoredWorld")
                        self.assertTrue(lobby.lobby)
                        self.assertTrue(observation.complete)

    def test_create_observation_records_lobby_end_and_cleans_up_through_local_daemon(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            fixture = KeptFixture(directory)
            fixture.authorize_create()
            with patch("tools.run_reference_connected.accepted_pin", return_value=fixture.kept.build_id):
                approved = fixture.approve()
            docker = DockerFixture(payload=inspection(running=True))
            with reserve_run(approved, "authored") as run:
                home = run / "home"
                log = home / SERVER_LOG
                log.parent.mkdir(parents=True)
                _ = (home / reference_intake.MOUNT_RECEIPT).write_text(TOKEN + "\n")
                _ = log.write_text("\n".join((LOBBY_MAP_LOG, WORLD_MAP_LOG)))

                def on_socket(args: Sequence[str], timeout: float = 30, check: bool = True) -> subprocess.CompletedProcess[str]:
                    self.assertEqual(list(args[:3]), ["docker", "--host", f"unix://{reference_intake.DOCKER_SOCKET}"])
                    if args[3] == "stats":
                        with log.open("a") as stream:
                            _ = stream.write("\n" + SAVE_LOG + "\n" + LOBBY_MAP_LOG)
                    return docker([args[0], *args[3:]], timeout, check)

                stdout = io.StringIO()
                with (patch.object(reference_intake, "verify_local_dockerd"),
                      patch("tools.run_reference_offline.command", new=on_socket),
                      patch("tools.run_reference_connected.available_memory", return_value=4 * 1024**3),
                      patch("tools.run_reference_connected.shutil.disk_usage", new=disk_space),
                      patch("tools.run_reference_connected.time.sleep"), redirect_stdout(stdout)):
                    cleanup = observe(approved, run, NAME, TOKEN, ["docker", "run"])
                status = json_object(parse_json(stdout.getvalue()))
                self.assertEqual(status["non_lobby_map_loaded"], "/Game/Maps/AuthoredWorld")
                observations = json_object(parse_json((run / "observed.json").read_text()))
                self.assertEqual(observations["prospect_mode"], "create")
                self.assertEqual(observations["non_lobby_map_loaded"], "/Game/Maps/AuthoredWorld")
                self.assertEqual(observations["ended"], "lobby")
                self.assertEqual(cleanup["ended"], "lobby")
                self.assertIn(["docker", "rm", "--force", "a" * 64], docker.calls)


if __name__ == "__main__":
    _ = unittest.main()
