use std::{
    fs,
    io::{BufRead, BufReader},
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

#[path = "cli/entry_preflight.rs"]
mod entry_preflight;

#[path = "pak_writer/mod.rs"]
mod pak_writer;

#[path = "common/c001_inventory_owners.rs"]
mod inventory_fixture;
#[path = "common/c001_scalar_owners.rs"]
mod scalar;
#[path = "common/c001_inventory_source.rs"]
mod source;

#[path = "cli/native_inventory_restore.rs"]
mod native_inventory_restore;

fn cli() -> Command {
    Command::new(env!("CARGO_BIN_EXE_icarus-server"))
}

#[test]
fn config_validation_does_not_create_runtime_directory() {
    let directory = tempfile::tempdir().unwrap();
    let state = directory.path().join("state");
    let output = cli()
        .args(["check-config", "--data-dir"])
        .arg(&state)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!state.exists());
    assert!(
        !cli()
            .args(["check-config", "--tick-hz", "0"])
            .output()
            .unwrap()
            .status
            .success()
    );
}

#[test]
fn import_with_a_missing_source_fails_without_writing_paths() {
    let directory = tempfile::tempdir().unwrap();
    let destination = directory.path().join("imported");
    for dry_run in [true, false] {
        let mut command = cli();
        command
            .args([
                "import-save",
                "--source",
                "missing-official-save",
                "--destination",
            ])
            .arg(&destination);
        if dry_run {
            command.arg("--dry-run");
        }
        let output = command.output().unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains("open prospect envelope"));
        assert!(!destination.exists());
    }
}

#[test]
fn headless_process_saves_then_resumes_its_clock() {
    let directory = tempfile::tempdir().unwrap();
    for _ in 0..2 {
        let output = cli()
            .args(["run", "--tick-hz", "120", "--max-ticks", "3", "--data-dir"])
            .arg(directory.path())
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let logs = String::from_utf8_lossy(&output.stderr);
        assert!(logs.contains("save_committed"));
        assert!(logs.contains("\"gameplay_ready\":false"));
        assert!(logs.contains("\"event\":\"stopped\""));
    }
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(directory.path().join("manifest.json")).unwrap()).unwrap();
    assert_eq!(manifest["current"]["number"], 2);
    let saved: serde_json::Value =
        serde_json::from_slice(&fs::read(directory.path().join("snapshot-2.json")).unwrap())
            .unwrap();
    assert!(saved["tick"].as_u64().unwrap() >= 6);
}

#[test]
fn restored_state_without_process_lock_resumes_on_first_start() {
    let directory = tempfile::tempdir().unwrap();
    let run = || {
        cli()
            .args(["run", "--compressed", "--max-ticks", "3", "--data-dir"])
            .arg(directory.path())
            .output()
            .unwrap()
    };
    assert!(run().status.success());
    let first = fs::read(directory.path().join("snapshot-1.json")).unwrap();
    fs::remove_file(directory.path().join("server.lock")).unwrap();
    let resumed = run();
    assert!(
        resumed.status.success(),
        "{}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    assert_eq!(
        fs::read(directory.path().join("snapshot-1.json")).unwrap(),
        first
    );
    let store = icarus_bevy::persistence::SnapshotStore::open(directory.path()).unwrap();
    let loaded = store.load().unwrap().unwrap();
    assert_eq!(loaded.snapshot.tick, 6);
    assert!(!loaded.recovered_previous);
}

#[test]
fn compressed_run_keeps_every_autosave_of_its_simulated_time() {
    let directory = tempfile::tempdir().unwrap();
    assert!(
        !cli()
            .args(["run", "--compressed", "--data-dir"])
            .arg(directory.path())
            .output()
            .unwrap()
            .status
            .success(),
        "a compressed run must be bounded by max_ticks"
    );
    let started = Instant::now();
    // 7,200 ticks at 30 Hz are 240 simulated seconds.
    let output = cli()
        .args([
            "run",
            "--compressed",
            "--max-ticks",
            "7200",
            "--autosave-seconds",
            "10",
            "--data-dir",
        ])
        .arg(directory.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        started.elapsed() < Duration::from_secs(120),
        "a compressed run must not pace to the wall clock"
    );
    let events: Vec<serde_json::Value> = String::from_utf8_lossy(&output.stderr)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    let count = |name: &str| events.iter().filter(|event| event["event"] == name).count();
    // Autosaves fall due at 10..=230 simulated seconds; the run stops at 240,
    // before that autosave, and the final save follows.
    assert_eq!(count("save_committed"), 24);
    assert_eq!(count("save_failed"), 0);
    // Status every 10 simulated seconds (the default), also stopping at 240.
    assert_eq!(count("status"), 23);
    assert!(
        events
            .iter()
            .filter(|event| event["event"] == "status")
            .all(|event| event["clamped_frames"].is_null())
    );
    let stopped = events
        .iter()
        .find(|event| event["event"] == "stopped")
        .unwrap();
    assert_eq!(stopped["tick"], 7_200);
    let saved_ticks: Vec<u64> = events
        .iter()
        .filter(|event| event["event"] == "save_committed")
        .map(|event| event["tick"].as_u64().unwrap())
        .collect();
    assert_eq!(saved_ticks.first(), Some(&300));
    assert_eq!(saved_ticks.last(), Some(&7_200));
}

#[test]
fn recovery_point_overrun_uses_resumed_ticks_and_reports_between_status_records() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("server.toml");
    let store = directory.path().join("store");
    fs::write(
        &config,
        "tick_hz = 30\nautosave_seconds = 95\nstatus_interval_seconds = 30\n",
    )
    .unwrap();
    let run = |ticks: &str| {
        let output = cli()
            .args(["run", "--compressed", "--max-ticks", ticks, "--config"])
            .arg(&config)
            .arg("--data-dir")
            .arg(&store)
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{log}");
        log.lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .collect::<Vec<_>>()
    };
    run("120");
    let events = run("6400");
    let status_at = |tick: u64| {
        events
            .iter()
            .find(|event| event["event"] == "status" && event["tick"] == tick)
            .unwrap()
    };
    let at_limit = status_at(1920);
    assert_eq!(at_limit["durable_tick"], 120);
    assert_eq!(at_limit["unsaved_ticks"], 1800);
    assert_eq!(at_limit["recovery_point_overrun"], false);
    assert!(at_limit["seconds_since_save"].is_null());

    let over_limit = status_at(2820);
    assert_eq!(over_limit["durable_tick"], 120);
    assert_eq!(over_limit["unsaved_ticks"], 2700);
    assert_eq!(over_limit["recovery_point_overrun"], true);

    let first_episode_events = events
        .iter()
        .take_while(|event| event["event"] != "save_committed")
        .filter(|event| event["event"] == "recovery_point_overrun")
        .count();
    assert_eq!(first_episode_events, 1);
    let event = events
        .iter()
        .find(|event| event["event"] == "recovery_point_overrun")
        .unwrap();
    assert_eq!(event["durable_tick"], 120);
    assert_eq!(event["tick"], 1921);
    assert_eq!(event["unsaved_ticks"], 1801);
    assert_eq!(event["limit_ticks"], 1800);

    // By the second submission the compressed runner has waited for the
    // first ACK if necessary. The second ACK can arrive before or after this
    // status, so use the stream to identify the latest observed receipt.
    let later_status_tick = 6420;
    let advanced = status_at(later_status_tick);
    let durable_tick = events
        .iter()
        .take_while(|event| *event != advanced)
        .filter(|event| event["event"] == "save_committed")
        .map(|event| event["tick"].as_u64().unwrap())
        .last()
        .unwrap();
    // The first periodic save is due at the resumed tick 120 plus
    // 95 simulated seconds at 30 Hz.
    assert!(durable_tick >= 120 + 95 * 30);
    assert_eq!(advanced["durable_tick"], durable_tick);
    assert_eq!(advanced["unsaved_ticks"], later_status_tick - durable_tick);
    assert_eq!(
        advanced["recovery_point_overrun"],
        later_status_tick - durable_tick > 1800
    );
}

struct RunningServer {
    child: Child,
    logs: Receiver<String>,
}

impl RunningServer {
    fn start(directory: &std::path::Path) -> Self {
        Self::start_with_autosave(directory, "1")
    }

    fn start_with_autosave(directory: &std::path::Path, autosave: &str) -> Self {
        let mut command = cli();
        command
            .args([
                "run",
                "--tick-hz",
                "120",
                "--autosave-seconds",
                autosave,
                "--data-dir",
            ])
            .arg(directory);
        Self::spawn(command)
    }

    fn start_with_config(config: &std::path::Path) -> Self {
        let mut command = cli();
        command.args(["run", "--config"]).arg(config);
        Self::spawn(command)
    }

    fn spawn(mut command: Command) -> Self {
        let mut child = command
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stream = child.stderr.take().unwrap();
        let (sender, logs) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stream).lines() {
                if sender.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });
        Self { child, logs }
    }

    fn wait_event(&self, event: &str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let line = self
                .logs
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|error| panic!("waiting for {event}: {error}"));
            if serde_json::from_str::<serde_json::Value>(&line).unwrap()["event"] == event {
                return;
            }
        }
    }

    fn signal(&self, signal: &str) {
        assert!(
            Command::new("kill")
                .args([signal, &self.child.id().to_string()])
                .status()
                .unwrap()
                .success()
        );
    }

    fn wait_exit(&mut self) -> std::process::ExitStatus {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "server did not exit within deadline"
            );
            thread::sleep(Duration::from_millis(1));
        }
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn configuration_inputs_are_bounded_before_runtime_state_creation() {
    use std::os::unix::fs::{FileTypeExt, symlink};

    for mode in ["check-config", "run"] {
        for kind in [
            "fifo",
            "fifo-symlink",
            "oversized",
            "directory",
            "invalid-utf8",
        ] {
            let directory = tempfile::tempdir().unwrap();
            let config = directory.path().join("server.toml");
            let state = directory.path().join("state");
            let source_bytes = match kind {
                "fifo" | "fifo-symlink" => {
                    rustix::fs::mkfifoat(
                        rustix::fs::CWD,
                        &config,
                        rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
                    )
                    .unwrap();
                    None
                }
                "directory" => {
                    fs::create_dir(&config).unwrap();
                    None
                }
                "oversized" => {
                    // Valid empty/default TOML except for a single long comment.
                    let bytes = vec![b'#'; 64 * 1024 + 1];
                    fs::write(&config, &bytes).unwrap();
                    Some(bytes)
                }
                "invalid-utf8" => {
                    let bytes = b"#\xff".to_vec();
                    fs::write(&config, &bytes).unwrap();
                    Some(bytes)
                }
                _ => unreachable!(),
            };
            let link = directory.path().join("linked.toml");
            let selected = if kind == "fifo-symlink" {
                symlink(&config, &link).unwrap();
                &link
            } else {
                &config
            };
            let mut command = cli();
            command
                .arg(mode)
                .arg("--config")
                .arg(selected)
                .arg("--data-dir")
                .arg(&state);
            let mut child = RunningServer::spawn(command);
            assert!(!child.wait_exit().success(), "accepted {kind} in {mode}");
            let logs = child.logs.iter().collect::<Vec<_>>().join("\n");
            let expected = match kind {
                "fifo" | "fifo-symlink" | "directory" => "regular file",
                "oversized" => "64 KiB",
                "invalid-utf8" => "UTF-8",
                _ => unreachable!(),
            };
            assert!(logs.contains(expected), "{mode}/{kind}: {logs}");
            assert!(!logs.contains("\"event\":\"started\""));
            assert!(!logs.contains("save_committed"));
            assert!(!state.exists());
            if let Some(bytes) = source_bytes {
                assert_eq!(fs::read(&config).unwrap(), bytes);
            } else if kind == "directory" {
                assert!(config.is_dir());
                assert_eq!(fs::read_dir(&config).unwrap().count(), 0);
            } else {
                assert!(fs::symlink_metadata(&config).unwrap().file_type().is_fifo());
            }
            if kind == "fifo-symlink" {
                assert!(
                    fs::symlink_metadata(&link)
                        .unwrap()
                        .file_type()
                        .is_symlink()
                );
                assert_eq!(fs::read_link(&link).unwrap(), config);
            }
        }
    }
}

#[test]
fn configuration_at_byte_limit_and_regular_symlink_preserve_overrides() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("server.toml");
    let linked = directory.path().join("linked.toml");
    let state = directory.path().join("state");
    let mut bytes = b"tick_hz = 20\nautosave_seconds = 30\n#".to_vec();
    bytes.resize(64 * 1024, b' ');
    fs::write(&config, &bytes).unwrap();
    std::os::unix::fs::symlink(&config, &linked).unwrap();
    for selected in [&config, &linked] {
        let output = cli()
            .arg("check-config")
            .arg("--config")
            .arg(selected)
            .arg("--data-dir")
            .arg(&state)
            .args(["--tick-hz", "120"])
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let effective: icarus_bevy::config::ServerConfig =
            toml::from_str(&String::from_utf8(output.stdout).unwrap()).unwrap();
        assert_eq!(effective.tick_hz, 120);
        assert_eq!(effective.autosave_seconds, 30);
        assert_eq!(effective.max_catch_up_ticks, 4);
        assert_eq!(effective.data_dir, state);
        assert!(!state.exists());
        assert_eq!(fs::read(&config).unwrap(), bytes);
    }
    assert!(
        fs::symlink_metadata(&linked)
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

#[test]
fn malformed_manifest_checksums_stop_startup_without_rewriting_state() {
    use icarus_bevy::{persistence::SnapshotStore, simulation::WorldSnapshot};

    for generation in ["current", "previous"] {
        let directory = tempfile::tempdir().unwrap();
        let mut store = SnapshotStore::open(directory.path()).unwrap();
        for tick in [10, 20] {
            store
                .save(&WorldSnapshot {
                    tick,
                    ..Default::default()
                })
                .unwrap();
        }
        drop(store);
        let manifest_path = directory.path().join("manifest.json");
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
        manifest[generation]["sha256"] = "".into();
        let manifest_bytes = serde_json::to_vec(&manifest).unwrap();
        fs::write(&manifest_path, &manifest_bytes).unwrap();
        let snapshots = [1, 2].map(|number| {
            fs::read(directory.path().join(format!("snapshot-{number}.json"))).unwrap()
        });
        let mut server = RunningServer::start(directory.path());
        assert!(!server.wait_exit().success());
        assert_eq!(fs::read(manifest_path).unwrap(), manifest_bytes);
        for (index, bytes) in snapshots.iter().enumerate() {
            assert_eq!(
                fs::read(
                    directory
                        .path()
                        .join(format!("snapshot-{}.json", index + 1))
                )
                .unwrap(),
                *bytes
            );
        }
        assert!(!directory.path().join("snapshot-3.json").exists());
    }
}

#[test]
fn termination_signals_commit_before_clean_exit() {
    for signal in ["-TERM", "-INT"] {
        let directory = tempfile::tempdir().unwrap();
        let mut server = RunningServer::start(directory.path());
        server.wait_event("started");
        server.signal(signal);
        assert!(server.wait_exit().success());
        server.wait_event("save_committed");
        server.wait_event("stopped");
        assert!(directory.path().join("manifest.json").exists());
    }
}

#[test]
fn broken_status_pipe_commits_progress_before_failing() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("server.toml");
    fs::write(
        &config,
        "tick_hz = 120\nautosave_seconds = 3600\nstatus_interval_seconds = 1\n",
    )
    .unwrap();
    let mut child = cli()
        .args(["run", "--config"])
        .arg(&config)
        .arg("--data-dir")
        .arg(directory.path())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stream = child.stderr.take().unwrap();
    let (sender, logs) = mpsc::channel();
    let mut server = RunningServer { child, logs };
    thread::spawn(move || {
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        // Closing the only reader makes the next paced status write fail.
        // The long autosave interval leaves final shutdown responsible for
        // committing the progress made after the started event.
        drop(reader);
        let _ = sender.send(line);
    });
    server.wait_event("started");
    assert!(!server.wait_exit().success());

    let store = icarus_bevy::persistence::SnapshotStore::open(directory.path()).unwrap();
    let loaded = store.load().unwrap().unwrap();
    assert!(!loaded.recovered_previous);
    assert!(loaded.snapshot.tick > 0);
}

#[test]
fn abrupt_process_death_preserves_acknowledged_autosave() {
    let directory = tempfile::tempdir().unwrap();
    let mut server = RunningServer::start(directory.path());
    server.wait_event("save_committed");
    server.signal("-KILL");
    assert!(!server.wait_exit().success());
    let store = icarus_bevy::persistence::SnapshotStore::open(directory.path()).unwrap();
    let loaded = store.load().unwrap().unwrap();
    assert!(!loaded.recovered_previous);
    assert!(loaded.snapshot.tick > 0);
}

#[test]
fn abrupt_process_death_preserves_current_release_player_checkpoint() {
    use icarus_bevy::{
        authored_world_bootstrap::AuthoredWorldBootstrap,
        config::{NetworkConfig, PlayerPersistenceConfig, ServerConfig},
        data_pak::DataPak,
        experimental::pawn_open::CharacterVitals,
        gameplay_profile::{FreshPlayerValues, fresh_player_profile},
        native_player_runtime::PlayerRegistry,
        native_players::{PlayerCheckpoint, PlayerKey, PlayerSnapshot},
        network,
        persistence::SnapshotStore,
        simulation::{SNAPSHOT_SCHEMA_PLAYERS, WorldSnapshot},
    };

    let directory = tempfile::tempdir().unwrap();
    let release_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let pak = directory.path().join("authored.pak");
    fs::write(&pak, pak_writer::fresh_join_pak()).unwrap();
    let gameplay = directory.path().join("authored.json");
    let profile = fresh_player_profile(
        &mut DataPak::open(&pak).unwrap(),
        &FreshPlayerValues::default(),
    )
    .unwrap();
    fs::write(&gameplay, serde_json::to_vec(&profile).unwrap()).unwrap();
    let network_config = NetworkConfig {
        enabled: false,
        player_persistence: Some(PlayerPersistenceConfig {
            prospect_id: "authored-prospect".into(),
            map_url: "/Authored/Checkpoint".into(),
            prospect_row: "AuthoredWorkshop".into(),
            difficulty: 2,
        }),
        release_profile: Some(release_path.clone()),
        data_pak: Some(pak),
        authored_gameplay: Some(gameplay),
        authored_world: Some(AuthoredWorldBootstrap {
            seed: 42,
            seed_initialised: true,
            flod_tile_count: 0,
            clock: None,
        }),
        ..Default::default()
    };
    let server_config = ServerConfig {
        data_dir: directory.path().to_path_buf(),
        autosave_seconds: 1,
        network: network_config,
        ..Default::default()
    };
    let config = directory.path().join("server.toml");
    fs::write(&config, toml::to_string(&server_config).unwrap()).unwrap();
    let (_, prepared) = network::prepare_run_with_tick_hz(
        &server_config.network,
        network::peer_lab_config(&server_config.network),
        server_config.tick_hz,
    )
    .unwrap();
    let prepared = prepared.unwrap();
    let mut players = PlayerRegistry::new(
        PlayerSnapshot::fresh(prepared.context.clone(), &prepared.release).unwrap(),
        &prepared.context,
        64,
    )
    .unwrap();
    let key = PlayerKey::new(987654321, 2).unwrap();
    let checkpoint = PlayerCheckpoint {
        location_cm: [-700., 800., 900.],
        vitals: CharacterVitals {
            health: 41,
            max_health: 100,
            stamina: 100,
            max_stamina: 100,
            oxygen: 100,
            max_oxygen: 100,
            water: 100,
            max_water: 100,
            food: 100,
            max_food: 100,
            biome_row: 0,
            growth_row: 0,
        },
    };
    players.reserve(key, 1, checkpoint).unwrap();
    players.activate(1).unwrap();
    let expected = players.snapshot().projection(key).unwrap();
    let state = WorldSnapshot {
        schema_version: SNAPSHOT_SCHEMA_PLAYERS,
        native_players: Some(players.snapshot()),
        ..Default::default()
    };
    let mut store = SnapshotStore::open(directory.path()).unwrap();
    let seed_receipt = store.save(&state).unwrap();
    drop(store);

    let mut server = RunningServer::start_with_config(&config);
    server.wait_event("save_committed");
    server.signal("-KILL");
    assert!(!server.wait_exit().success());

    let store = SnapshotStore::open_existing(directory.path()).unwrap();
    let loaded = store.load().unwrap().unwrap();
    assert!(!loaded.recovered_previous);
    assert!(loaded.selected_generation > seed_receipt.generation);
    assert!(loaded.snapshot.tick > 0);
    let restored = loaded.snapshot.native_players.unwrap();
    assert_eq!(restored.written_under(), Some(&prepared.release));
    assert_eq!(restored.projection(key), Some(expected));
}

#[test]
fn special_snapshot_inputs_fail_promptly_without_publication() {
    for name in ["manifest.json", "snapshot-1.json", "server.lock"] {
        let directory = tempfile::tempdir().unwrap();
        if name == "snapshot-1.json" {
            fs::write(
                directory.path().join("manifest.json"),
                br#"{"schema_version":1,"current":{"number":1,"sha256":"0000000000000000000000000000000000000000000000000000000000000000"},"previous":null}"#,
            )
            .unwrap();
        }
        let path = directory.path().join(name);
        rustix::fs::mkfifoat(
            rustix::fs::CWD,
            &path,
            rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
        )
        .unwrap();
        let manifest_before = (name == "snapshot-1.json")
            .then(|| fs::read(directory.path().join("manifest.json")).unwrap());
        let mut server = RunningServer::start(directory.path());
        assert!(!server.wait_exit().success(), "accepted FIFO {name}");
        let logs = server.logs.iter().collect::<Vec<_>>().join("\n");
        assert!(logs.contains("regular file"), "{name}: {logs}");
        assert!(!logs.contains("save_committed"));
        assert!(!logs.contains("\"event\":\"started\""));
        use std::os::unix::fs::FileTypeExt;
        assert!(fs::symlink_metadata(path).unwrap().file_type().is_fifo());
        if let Some(bytes) = manifest_before {
            assert_eq!(
                fs::read(directory.path().join("manifest.json")).unwrap(),
                bytes
            );
        }
        assert!(!directory.path().join("snapshot-2.json").exists());
    }
}

#[test]
fn fifo_current_generation_recovers_regular_previous_generation() {
    use icarus_bevy::simulation::{DomainId, EntityRecord, Position, WorldSnapshot};
    let directory = tempfile::tempdir().unwrap();
    let previous = WorldSnapshot {
        tick: 10,
        entities: vec![EntityRecord {
            door: None,
            id: DomainId(1),
            position: Position([1.0, 2.0, 3.0]),
        }],
        ..Default::default()
    };
    let current = WorldSnapshot {
        tick: 20,
        entities: vec![EntityRecord {
            door: None,
            id: DomainId(2),
            position: Position([4.0, 5.0, 6.0]),
        }],
        ..Default::default()
    };
    let mut store = icarus_bevy::persistence::SnapshotStore::open(directory.path()).unwrap();
    store.save(&previous).unwrap();
    store.save(&current).unwrap();
    drop(store);
    let manifest = fs::read(directory.path().join("manifest.json")).unwrap();
    let previous_bytes = fs::read(directory.path().join("snapshot-1.json")).unwrap();
    let path = directory.path().join("snapshot-2.json");
    fs::remove_file(&path).unwrap();
    rustix::fs::mkfifoat(
        rustix::fs::CWD,
        &path,
        rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
    )
    .unwrap();
    let mut server = RunningServer::start_with_autosave(directory.path(), "3600");
    server.wait_event("recovered_previous_generation");
    server.wait_event("started");
    assert_eq!(
        fs::read(directory.path().join("manifest.json")).unwrap(),
        manifest
    );
    assert_eq!(
        fs::read(directory.path().join("snapshot-1.json")).unwrap(),
        previous_bytes
    );
    server.signal("-TERM");
    assert!(server.wait_exit().success());
    server.wait_event("save_committed");
    let store = icarus_bevy::persistence::SnapshotStore::open(directory.path()).unwrap();
    let loaded = store.load().unwrap().unwrap();
    assert!(loaded.snapshot.tick >= previous.tick);
    assert_eq!(loaded.snapshot.entities, previous.entities);
}

/// The server binary can never enable gated level visibility actors:
/// `[network] level_visibility_actors = true` fails `check-config` and `run`
/// with the gated message before any state exists; `false` passes and
/// `check-config` reports it as false.
#[test]
fn the_gated_level_visibility_switch_is_refused_by_the_binary() {
    let directory = tempfile::tempdir().unwrap();
    let state = directory.path().join("state");
    let config = directory.path().join("server.toml");
    fs::write(&config, "[network]\nlevel_visibility_actors = true\n").unwrap();
    for mode in ["check-config", "run"] {
        let output = cli()
            .arg(mode)
            .arg("--config")
            .arg(&config)
            .arg("--data-dir")
            .arg(&state)
            .output()
            .unwrap();
        assert!(!output.status.success(), "{mode}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        let fatal = stderr
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|event| event["event"] == "fatal")
            .unwrap_or_else(|| panic!("{mode}: {stderr}"));
        assert!(
            fatal["error"]
                .as_str()
                .unwrap()
                .contains(icarus_bevy::config::LEVEL_VISIBILITY_ACTORS_GATED),
            "{mode}: {stderr}"
        );
        assert!(!state.exists());
    }
    fs::write(&config, "[network]\nlevel_visibility_actors = false\n").unwrap();
    let output = cli()
        .arg("check-config")
        .arg("--config")
        .arg(&config)
        .arg("--data-dir")
        .arg(&state)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let effective: icarus_bevy::config::ServerConfig =
        toml::from_str(&String::from_utf8(output.stdout).unwrap()).unwrap();
    assert!(!effective.network.level_visibility_actors);
    assert!(!state.exists());
}

/// Only the join probe can install the private pawn-channel bunch capture:
/// the server binary has no such flag or configuration key, and refuses both
/// before any state or capture file exists.
#[test]
fn the_server_binary_cannot_enable_the_private_pawn_bunch_capture() {
    let directory = tempfile::tempdir().unwrap();
    let state = directory.path().join("state");
    let output_path = directory.path().join("pawn-bunches.jsonl");
    let flag = cli()
        .arg("run")
        .arg("--data-dir")
        .arg(&state)
        .arg("--private-pawn-bunches-output")
        .arg(&output_path)
        .output()
        .unwrap();
    assert!(!flag.status.success());
    let config = directory.path().join("server.toml");
    fs::write(
        &config,
        format!(
            "[network]\nprivate_pawn_bunches_output = {:?}\n",
            output_path.to_str().unwrap()
        ),
    )
    .unwrap();
    for mode in ["check-config", "run"] {
        let output = cli()
            .arg(mode)
            .arg("--config")
            .arg(&config)
            .arg("--data-dir")
            .arg(&state)
            .output()
            .unwrap();
        assert!(!output.status.success(), "{mode}");
    }
    assert!(!state.exists());
    assert!(!output_path.exists());
}
