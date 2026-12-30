//! Source-authored checkpoint preflight and offline retention contracts.
use super::*;
use icarus_bevy::{
    authored_world_bootstrap::AuthoredWorldBootstrap,
    config::PlayerPersistenceConfig,
    data_pak::DataPak,
    experimental::release::ReleaseProfile,
    gameplay_profile::{FreshPlayerValues, fresh_player_profile},
    native_player_runtime::PlayerRegistry,
    native_players::{PlayerCheckpoint, PlayerKey},
    network::PreparedPlayers,
    persistence::SnapshotStore,
    simulation::{SNAPSHOT_SCHEMA_PLAYERS, capture},
};

fn inputs() -> (tempfile::TempDir, NetworkConfig) {
    let directory = tempfile::tempdir().unwrap();
    let pak = directory.path().join("authored.pak");
    fs::write(&pak, pak_writer::fresh_join_pak()).unwrap();
    let gameplay = directory.path().join("authored.json");
    let profile = fresh_player_profile(
        &mut DataPak::open(&pak).unwrap(),
        &FreshPlayerValues::default(),
    )
    .unwrap();
    fs::write(&gameplay, serde_json::to_vec(&profile).unwrap()).unwrap();
    let config = NetworkConfig {
        enabled: false,
        player_persistence: Some(PlayerPersistenceConfig {
            prospect_id: "authored-checkpoint".into(),
            map_url: "/Authored/Maps/Workshop".into(),
            prospect_row: "AuthoredWorkshop".into(),
            difficulty: 2,
        }),
        release_profile: Some(release_toml()),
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
    (directory, config)
}

#[test]
fn controller_leave_opt_in_defaults_off_and_requires_player_preparation() {
    let parsed: ServerConfig = toml::from_str("").unwrap();
    assert!(!parsed.network.authored_controller_leave);
    assert!(
        ReleaseProfile::fixture("3.0.36")
            .controller_leave_plan()
            .unwrap()
            .is_some()
    );
    let config = NetworkConfig {
        authored_controller_leave: true,
        ..Default::default()
    };
    assert!(
        config
            .validate()
            .unwrap_err()
            .to_string()
            .contains("requires player persistence")
    );
    assert!(network::prepare_run(&config, network::peer_lab_config(&config)).is_err());
    assert!(network::prepare_session(&config, network::peer_lab_config(&config)).is_err());
}

#[test]
fn pinned_3_0_38_controller_leave_refuses_before_network_or_state_side_effects() {
    let (directory, mut config) = inputs();
    config.release_profile = Some(ReleaseProfile::fixture_path("3.0.38"));
    config.authored_controller_leave = true;
    assert!(
        ReleaseProfile::fixture("3.0.38")
            .controller_leave_plan()
            .unwrap()
            .is_none()
    );
    let error = network::prepare_run(&config, network::peer_lab_config(&config))
        .err()
        .expect("the pinned profile must fail closed without a qualified codec");
    assert!(
        format!("{error:#}").contains("requires qualified controller codecs"),
        "{error:#}"
    );
    let state = directory.path().join("state");
    let config_path = directory.path().join("server.toml");
    fs::write(
        &config_path,
        toml::to_string(&ServerConfig {
            data_dir: state.clone(),
            network: config,
            ..Default::default()
        })
        .unwrap(),
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_icarus-server"))
        .args(["run", "--max-ticks", "1", "--config"])
        .arg(config_path)
        .output()
        .unwrap();
    assert!(!output.status.success());
    let logs = String::from_utf8_lossy(&output.stderr);
    assert!(
        logs.contains("requires qualified controller codecs"),
        "{logs}"
    );
    assert!(!logs.contains("\"event\":\"started\""), "{logs}");
    assert!(
        !state.exists(),
        "preflight must not create a player state directory"
    );
}

#[test]
fn controller_leave_offline_reopen_validates_binding_without_installing_a_session() {
    let (_directory, mut config) = inputs();
    config.release_profile = Some(ReleaseProfile::fixture_path("3.0.36"));
    let (_, mut snapshot) = stored_players(&config, &[(3, "Player")]);
    config.authored_controller_leave = true;
    let (session, players) =
        network::prepare_run(&config, network::peer_lab_config(&config)).unwrap();
    assert!(session.is_none());
    // The transport opt-in changes no persisted player input or schema.
    network::open_player_snapshot(&mut snapshot, players.as_ref()).unwrap();
    let app = build_app(&ServerConfig::default(), &snapshot).unwrap();
    assert!(!app.world().contains_resource::<PeerLab>());
}

#[test]
fn controller_leave_bad_qualification_refuses_before_network_or_state_side_effects() {
    let (directory, mut config) = inputs();
    config.authored_controller_leave = true;
    let qualified = ReleaseProfile::fixture_path("3.0.36");
    let original: toml::Value = toml::from_str(&fs::read_to_string(qualified).unwrap()).unwrap();
    for variant in ["absent", "controller", "checksum", "controller_checksum"] {
        let mut profile = original.clone();
        match variant {
            "absent" => {
                profile.as_table_mut().unwrap().remove("qualifications");
            }
            "controller" => {
                profile.as_table_mut().unwrap().remove("player_controller");
            }
            "checksum" => {
                profile["qualifications"]["pin"]["network_checksum"] = 1.into();
            }
            _ => {
                profile["player_controller"]["archetype"][0]["checksum"] = 1.into();
            }
        }
        let path = directory.path().join(format!("{variant}-release.toml"));
        fs::write(&path, toml::to_string(&profile).unwrap()).unwrap();
        config.release_profile = Some(path);
        let error = network::prepare_run(&config, network::peer_lab_config(&config))
            .err()
            .unwrap();
        let text = format!("{error:#}");
        assert!(
            text.contains(if variant == "absent" {
                "requires qualified controller codecs"
            } else {
                "network.release_profile"
            }),
            "{variant}: {text}"
        );
        let state = directory.path().join(format!("{variant}-state"));
        let config_path = directory.path().join(format!("{variant}-server.toml"));
        fs::write(
            &config_path,
            toml::to_string(&ServerConfig {
                data_dir: state.clone(),
                network: config.clone(),
                ..Default::default()
            })
            .unwrap(),
        )
        .unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_icarus-server"))
            .args(["run", "--max-ticks", "1", "--config"])
            .arg(config_path)
            .output()
            .unwrap();
        assert!(!output.status.success());
        let logs = String::from_utf8_lossy(&output.stderr);
        assert!(!logs.contains("\"event\":\"started\""), "{variant}: {logs}");
        assert!(
            !state.exists(),
            "{variant}: startup must refuse before creating state"
        );
    }
}

#[test]
fn controller_leave_installs_only_for_explicit_prepared_authenticated_player_sessions() {
    let (_directory, mut config) = inputs();
    // Offline checkpoint fixtures need no hosting prospect lookup. This test
    // prepares an authenticated host, which also resolves its independently
    // authored prospect row before any listener or service is acquired.
    fs::write(
        config.data_pak.as_ref().unwrap(),
        pak_writer::fresh_join_pak_with(&[(
            "Prospects/D_ProspectList.json",
            pak_writer::table_json(&["AuthoredWorkshop"]),
        )]),
    )
    .unwrap();
    let occupied = UdpSocket::bind("127.0.0.1:0").unwrap();
    config.enabled = true;
    config.port = occupied.local_addr().unwrap().port();
    let declaration = config.player_persistence.as_ref().unwrap();
    config.hosting = Some(icarus_bevy::native_hosting::HostingConfig {
        query_bind: "127.0.0.1".parse().unwrap(),
        query_port: if config.port == 27015 { 27016 } else { 27015 },
        private_ip: "127.0.0.1".parse().unwrap(),
        seconds: 60,
        name: "Authored workshop".into(),
        map_url: declaration.map_url.clone(),
        prospect_id: declaration.prospect_id.clone(),
        prospect_row: declaration.prospect_row.clone(),
        lobby_name: "Workshop".into(),
        difficulty: declaration.difficulty,
    });
    for enabled in [false, true] {
        config.authored_controller_leave = enabled;
        config.release_profile = Some(ReleaseProfile::fixture_path("3.0.36"));
        let (session, players) =
            network::prepare_run(&config, network::peer_lab_config(&config)).unwrap();
        let mut session = session.unwrap();
        assert!(players.is_some());
        let lab = &session.session_mut().lab;
        assert_eq!(lab.has_authored_controller_leave(), enabled);
        // An occupied game port does not obstruct pure preflight: no socket or
        // Steam backend has been acquired, and no player state was published.
        assert!(lab.local_addr().is_err());
        assert_eq!(lab.session_counts().active_peers, 0);
    }
    // The early checkpoint pawn reaches the lab only through this wiring.
    for enabled in [false, true] {
        config.checkpoint_pawn_before_identity = enabled;
        let (session, _) =
            network::prepare_run(&config, network::peer_lab_config(&config)).unwrap();
        let mut session = session.unwrap();
        let lab = &session.session_mut().lab;
        assert_eq!(lab.has_checkpoint_early_pawn(), enabled);
        assert_eq!(
            lab.session_counts().checkpoint_locations_unapplied,
            enabled.then_some(0)
        );
    }
}

/// `network.checkpoint_saved_locations` and
/// `network.checkpoint_location_correction` reach the lab only through live
/// preparation, after the early pawn and move reading they need; off, their
/// counts are absent; the configuration refuses either without them.
#[test]
fn saved_locations_and_correction_reach_the_lab_only_through_live_preparation() {
    let (_directory, mut config) = inputs();
    fs::write(
        config.data_pak.as_ref().unwrap(),
        pak_writer::fresh_join_pak_with(&[(
            "Prospects/D_ProspectList.json",
            pak_writer::table_json(&["AuthoredWorkshop"]),
        )]),
    )
    .unwrap();
    let occupied = UdpSocket::bind("127.0.0.1:0").unwrap();
    config.enabled = true;
    config.port = occupied.local_addr().unwrap().port();
    let declaration = config.player_persistence.as_ref().unwrap();
    config.hosting = Some(icarus_bevy::native_hosting::HostingConfig {
        query_bind: "127.0.0.1".parse().unwrap(),
        query_port: if config.port == 27015 { 27016 } else { 27015 },
        private_ip: "127.0.0.1".parse().unwrap(),
        seconds: 60,
        name: "Authored workshop".into(),
        map_url: declaration.map_url.clone(),
        prospect_id: declaration.prospect_id.clone(),
        prospect_row: declaration.prospect_row.clone(),
        lobby_name: "Workshop".into(),
        difficulty: declaration.difficulty,
    });
    config.pawn_move_acks = true;
    config.checkpoint_pawn_before_identity = true;
    for (saved, correction) in [(false, false), (true, false), (false, true), (true, true)] {
        config.checkpoint_saved_locations = saved;
        config.checkpoint_location_correction = correction;
        let (session, players) =
            network::prepare_run(&config, network::peer_lab_config(&config)).unwrap();
        assert!(players.is_some());
        let mut session = session.unwrap();
        let lab = &session.session_mut().lab;
        assert!(lab.has_pawn_move_acks() && lab.has_checkpoint_early_pawn());
        assert_eq!(lab.has_checkpoint_saved_locations(), saved);
        assert_eq!(lab.has_checkpoint_location_correction(), correction);
        let counts = lab.session_counts();
        assert_eq!(counts.checkpoint_saved_locations.is_some(), saved);
        assert_eq!(counts.checkpoint_relocation.is_some(), correction);
        assert_eq!(counts.checkpoint_locations_unapplied, Some(0));
        // Pure preflight: nothing bound.
        assert!(lab.local_addr().is_err());
    }
    // Without move reading (or, for correction, the early pawn) the
    // configuration refuses before anything is prepared.
    config.pawn_move_acks = false;
    for (saved, correction) in [(true, false), (false, true)] {
        config.checkpoint_saved_locations = saved;
        config.checkpoint_location_correction = correction;
        let error = network::prepare_run(&config, network::peer_lab_config(&config))
            .err()
            .unwrap();
        assert!(
            format!("{error:#}").contains("network.pawn_move_acks"),
            "{error:#}"
        );
    }
    config.pawn_move_acks = true;
    config.checkpoint_pawn_before_identity = false;
    let error = network::prepare_run(&config, network::peer_lab_config(&config))
        .err()
        .unwrap();
    assert!(
        format!("{error:#}").contains("requires network.checkpoint_pawn_before_identity"),
        "{error:#}"
    );
}

#[test]
fn offline_context_is_prepared_and_old_schema_is_never_promoted() {
    let (_directory, config) = inputs();
    let (session, prepared) =
        network::prepare_run(&config, network::peer_lab_config(&config)).unwrap();
    assert!(session.is_none());
    let prepared = prepared.unwrap();
    for schema in 1..SNAPSHOT_SCHEMA_PLAYERS {
        let old = WorldSnapshot {
            schema_version: schema,
            ..Default::default()
        };
        assert!(network::validate_player_snapshot(&old, Some(&prepared)).is_err());
    }
    let fresh = network::fresh_player_snapshot(Some(&prepared));
    assert_eq!(fresh.schema_version, SNAPSHOT_SCHEMA_PLAYERS);
    assert!(network::validate_player_snapshot(&fresh, None).is_err());
    network::validate_player_snapshot(&fresh, Some(&prepared)).unwrap();
}

#[test]
fn changed_world_or_authored_input_refuses_naming_it() {
    let (_directory, config) = inputs();
    let (_, snapshot) = stored_players(&config, &[(3, "Player")]);
    for (variant, named) in [
        ("prospect", "network.player_persistence.prospect_id"),
        ("map", "network.player_persistence.map_url"),
        (
            "row",
            "player store input changed: network.player_persistence differs",
        ),
        (
            "difficulty",
            "player store input changed: network.player_persistence differs",
        ),
        ("spawn", "player store input changed: network.spawn differs"),
        (
            "world",
            "player store input changed: network.authored_world differs",
        ),
        (
            "bytes",
            "player store input changed: network.authored_gameplay differs",
        ),
    ] {
        // Unchanged inputs open, so each refusal below is its input's.
        let (_, same) = network::prepare_run(&config, network::peer_lab_config(&config)).unwrap();
        network::open_player_snapshot(&mut snapshot.clone(), same.as_ref()).unwrap();
        let mut changed = config.clone();
        match variant {
            "prospect" => changed
                .player_persistence
                .as_mut()
                .unwrap()
                .prospect_id
                .push('x'),
            "map" => {
                changed.player_persistence.as_mut().unwrap().map_url = "/Authored/Maps/Other".into()
            }
            "row" => changed
                .player_persistence
                .as_mut()
                .unwrap()
                .prospect_row
                .push('x'),
            "difficulty" => changed.player_persistence.as_mut().unwrap().difficulty = 3,
            "spawn" => changed
                .spawn
                .points
                .push(icarus_bevy::spawn_placement::SpawnPoint {
                    x: 1.0,
                    y: 2.0,
                    z: 3.0,
                    yaw: None,
                }),
            "world" => changed.authored_world.as_mut().unwrap().seed = 43,
            "bytes" => {
                let path = changed.authored_gameplay.as_ref().unwrap();
                let mut bytes = fs::read(path).unwrap();
                bytes.push(b'\n');
                fs::write(path, bytes).unwrap();
            }
            _ => unreachable!(),
        }
        let (_, other) =
            network::prepare_run(&changed, network::peer_lab_config(&changed)).unwrap();
        let mut refused = snapshot.clone();
        let error = network::open_player_snapshot(&mut refused, other.as_ref()).unwrap_err();
        assert!(format!("{error:#}").contains(named), "{variant}: {error:#}");
        assert_eq!(refused, snapshot, "{variant}: a refusal changes nothing");
        if variant == "bytes" {
            let path = config.authored_gameplay.as_ref().unwrap();
            let mut bytes = fs::read(path).unwrap();
            bytes.pop();
            fs::write(path, bytes).unwrap();
        }
    }
}

/// Prepare `config`, commit one player per `(slot, growth row name)` with
/// distinct vitals and positions, publish it and load it back as a stored
/// generation, as `run` would on its next start.
fn stored_players(
    config: &NetworkConfig,
    players: &[(i32, &str)],
) -> (PreparedPlayers, WorldSnapshot) {
    let (_, prepared) = network::prepare_run(config, network::peer_lab_config(config)).unwrap();
    let prepared = prepared.unwrap();
    let mut fresh = network::fresh_player_snapshot(Some(&prepared));
    let mut registry =
        PlayerRegistry::new(fresh.native_players.take().unwrap(), &prepared.context, 8).unwrap();
    let rows = growth_rows(config);
    for (epoch, (slot, row)) in (1..).zip(players) {
        let mut vitals = prepared.initial_vitals;
        vitals.growth_row = rows.iter().position(|name| name == row).unwrap() as u8;
        vitals.health = 10 + *slot;
        let key = PlayerKey::new(76_561_197_960_265_770, *slot).unwrap();
        let location = f64::from(*slot);
        registry
            .reserve(
                key,
                epoch,
                PlayerCheckpoint {
                    location_cm: [location, 2.0 * location, 3.0 * location],
                    vitals,
                },
            )
            .unwrap();
        registry.activate(epoch).unwrap();
    }
    let state = tempfile::tempdir().unwrap();
    let mut store = SnapshotStore::open(state.path()).unwrap();
    store
        .save(&WorldSnapshot {
            native_players: Some(registry.snapshot()),
            ..fresh
        })
        .unwrap();
    (prepared, store.load().unwrap().unwrap().snapshot)
}

fn growth_rows(config: &NetworkConfig) -> Vec<String> {
    let gameplay = fs::read(config.authored_gameplay.as_ref().unwrap()).unwrap();
    icarus_bevy::data_pak::DataTables::runtime_bytes(config.data_pak.as_ref().unwrap(), &gameplay)
        .unwrap()
        .rows(network::CHARACTER_GROWTH_TABLE)
        .unwrap()
        .to_vec()
}

fn with_growth_rows(
    config: &NetworkConfig,
    directory: &std::path::Path,
    rows: &[&str],
) -> NetworkConfig {
    let pak = directory.join(format!("growth-{}.pak", rows.join("-")));
    fs::write(
        &pak,
        pak_writer::fresh_join_pak_with(&[(
            "Character/D_CharacterGrowth.json",
            pak_writer::table_json(rows),
        )]),
    )
    .unwrap();
    NetworkConfig {
        data_pak: Some(pak),
        ..config.clone()
    }
}

/// Checkpoints of a stored snapshot opened against the inputs it was written with.
fn opened_checkpoints(
    stored: &WorldSnapshot,
    prepared: &PreparedPlayers,
    slots: &[i32],
) -> Vec<PlayerCheckpoint> {
    let mut snapshot = stored.clone();
    network::open_player_snapshot(&mut snapshot, Some(prepared)).unwrap();
    checkpoints(&snapshot, slots)
}

fn checkpoints(snapshot: &WorldSnapshot, slots: &[i32]) -> Vec<PlayerCheckpoint> {
    let players = snapshot.native_players.as_ref().unwrap();
    slots
        .iter()
        .map(|slot| {
            let key = PlayerKey::new(76_561_197_960_265_770, *slot).unwrap();
            players.projection(key).unwrap().checkpoint
        })
        .collect()
}

#[test]
fn store_written_under_one_release_reopens_under_another_with_identical_players() {
    let (_directory, mut config) = inputs();
    let (older, newer) = (
        ReleaseProfile::fixture_path("3.0.35"),
        ReleaseProfile::fixture_path("3.0.36"),
    );
    config.release_profile = Some(older.clone());
    let (written, mut snapshot) = stored_players(&config, &[(3, "Player"), (4, "Creature")]);
    let before = opened_checkpoints(&snapshot, &written, &[3, 4]);
    let older_pin = ReleaseProfile::fixture("3.0.35").pin;
    let newer_pin = ReleaseProfile::fixture("3.0.36").pin;
    assert_eq!(written.release, older_pin);
    assert_ne!(fs::read(&older).unwrap(), fs::read(&newer).unwrap());
    assert_ne!(older_pin.build_id, newer_pin.build_id);
    assert_ne!(older_pin.project_version, newer_pin.project_version);
    assert_ne!(older_pin.network_checksum, newer_pin.network_checksum);
    let players = snapshot.native_players.as_ref().unwrap();
    assert_eq!(players.written_under(), Some(&older_pin));

    config.release_profile = Some(newer);
    let (_, prepared) = network::prepare_run(&config, network::peer_lab_config(&config)).unwrap();
    let prepared = prepared.unwrap();
    let last = network::open_player_snapshot(&mut snapshot, Some(&prepared)).unwrap();
    assert_eq!(last, Some(older_pin), "provenance reports the old release");
    assert_eq!(checkpoints(&snapshot, &[3, 4]), before);
    let players = snapshot.native_players.as_ref().unwrap();
    assert_eq!(players.written_under(), Some(&newer_pin));
    assert_eq!(players.context(), &prepared.context);
    // The opened store installs and captures under the new release.
    let server = ServerConfig {
        network: config.clone(),
        ..Default::default()
    };
    let mut app = build_app(&server, &snapshot).unwrap();
    network::install_player_registry(app.world_mut(), Some(&prepared), &config).unwrap();
    let captured = capture(app.world_mut()).unwrap();
    assert_eq!(checkpoints(&captured, &[3, 4]), before);
    let state = tempfile::tempdir().unwrap();
    let mut store = SnapshotStore::open(state.path()).unwrap();
    store.save(&captured).unwrap();
    let reloaded = store.load().unwrap().unwrap().snapshot;
    let players = reloaded.native_players.as_ref().unwrap();
    assert_eq!(players.written_under(), Some(&newer_pin));
}

#[test]
fn inserted_and_reordered_growth_rows_resolve_stored_rows_by_name() {
    let (directory, config) = inputs();
    let gameplay_path = config.authored_gameplay.as_ref().unwrap();
    let gameplay_bytes = fs::read(gameplay_path).unwrap();
    let gameplay: serde_json::Value = serde_json::from_slice(&gameplay_bytes).unwrap();
    assert!(gameplay["tables"].get("D_CharacterGrowth").is_none());
    assert_eq!(growth_rows(&config), ["Creature", "Player"]);
    let (original, stored) = stored_players(&config, &[(3, "Player"), (4, "Creature")]);
    assert_eq!(original.initial_vitals.growth_row, 1);
    let before = opened_checkpoints(&stored, &original, &[3, 4]);
    assert_eq!(
        before
            .iter()
            .map(|c| c.vitals.growth_row)
            .collect::<Vec<_>>(),
        [1, 0]
    );
    for rows in [
        &["Inserted_A", "Inserted_B", "Creature", "Player"][..],
        &["Player", "Inserted", "Creature"][..],
    ] {
        let changed = with_growth_rows(&config, directory.path(), rows);
        let (_, prepared) =
            network::prepare_run(&changed, network::peer_lab_config(&changed)).unwrap();
        let prepared = prepared.unwrap();
        let installed = growth_rows(&changed);
        assert_eq!(installed, rows);
        let mut snapshot = stored.clone();
        network::open_player_snapshot(&mut snapshot, Some(&prepared)).unwrap();
        let after = checkpoints(&snapshot, &[3, 4]);
        for ((was, now), name) in before.iter().zip(&after).zip(["Player", "Creature"]) {
            assert_eq!(installed[usize::from(now.vitals.growth_row)], name);
            let mut moved = *was;
            moved.vitals.growth_row = now.vitals.growth_row;
            assert_eq!(*now, moved, "only the row index moves");
        }
        assert_eq!(
            prepared.initial_vitals.growth_row,
            after[0].vitals.growth_row
        );
        // The authored gameplay is unchanged; only the installed rows moved.
        assert_eq!(fs::read(gameplay_path).unwrap(), gameplay_bytes);
    }
}

#[test]
fn sparse_recipe_reopens_players_across_catalog_changes_without_reauthoring() {
    let (directory, config) = inputs();
    let recipe = fs::read(config.authored_gameplay.as_ref().unwrap()).unwrap();
    let (original, stored) = stored_players(&config, &[(3, "Player"), (4, "Creature")]);
    let before = opened_checkpoints(&stored, &original, &[3, 4]);
    let original_names = DataPak::open(config.data_pak.as_ref().unwrap())
        .unwrap()
        .table_rows("D_Stats")
        .unwrap();
    for variant in ["insert", "reorder", "remove-unused"] {
        let mut names = original_names.clone();
        match variant {
            "insert" => names.insert(21, "UnusedInserted".into()),
            "reorder" => names[21..].reverse(),
            "remove-unused" => {
                names.remove(20);
            }
            _ => unreachable!(),
        }
        let pak = directory.path().join(format!("{variant}.pak"));
        fs::write(
            &pak,
            pak_writer::fresh_join_pak_with(&[
                (
                    "Stats/D_Stats.json",
                    pak_writer::table_json(&names.iter().map(String::as_str).collect::<Vec<_>>()),
                ),
                (
                    "Traits/D_Inventory.json",
                    pak_writer::table_json(&["Player", "UnusedInventory"]),
                ),
                (
                    "Stats/D_CharacterStartingStats.json",
                    pak_writer::table_json(&["UnusedStarting", "Base_Stats"]),
                ),
                (
                    "Factions/D_FactionMissions.json",
                    pak_writer::table_json(&["OtherMission", "Mission_Z"]),
                ),
            ]),
        )
        .unwrap();
        // Generation itself is stable: only authored values/names are written,
        // even when unused packaged rows change and wire indices move.
        let regenerated = fresh_player_profile(
            &mut DataPak::open(&pak).unwrap(),
            &FreshPlayerValues::default(),
        )
        .unwrap();
        assert_eq!(serde_json::to_vec(&regenerated).unwrap(), recipe);
        let changed = NetworkConfig {
            data_pak: Some(pak.clone()),
            ..config.clone()
        };
        let (_, prepared) =
            network::prepare_run(&changed, network::peer_lab_config(&changed)).unwrap();
        let prepared = prepared.unwrap();
        let mut reopened = stored.clone();
        network::open_player_snapshot(&mut reopened, Some(&prepared)).unwrap();
        assert_eq!(checkpoints(&reopened, &[3, 4]), before, "{variant}");
        let mut tables = icarus_bevy::data_pak::DataTables::runtime_bytes(&pak, &recipe).unwrap();
        let stats = icarus_bevy::pawn_stats::fresh_player_stats(
            &mut tables,
            network::STARTING_STATS_TABLE,
            network::STARTING_STATS_ROW,
        )
        .unwrap();
        let mut expected = FreshPlayerValues::default()
            .grants()
            .into_iter()
            .take(5)
            .map(|(_, derived, value)| {
                (
                    names.iter().position(|name| name == derived).unwrap() as u32,
                    value,
                )
            })
            .collect::<Vec<_>>();
        expected.sort_by_key(|pair| pair.0);
        assert_eq!(
            stats
                .items
                .iter()
                .map(|pair| (pair.stat, pair.value))
                .collect::<Vec<_>>(),
            expected
        );
        let server = ServerConfig {
            network: changed.clone(),
            ..Default::default()
        };
        let mut app = build_app(&server, &reopened).unwrap();
        network::install_player_registry(app.world_mut(), Some(&prepared), &changed).unwrap();
        let captured = capture(app.world_mut()).unwrap();
        let state = tempfile::tempdir().unwrap();
        let mut store = SnapshotStore::open(state.path()).unwrap();
        store.save(&captured).unwrap();
        let reloaded = store.load().unwrap().unwrap().snapshot;
        assert_eq!(opened_checkpoints(&reloaded, &prepared, &[3, 4]), before);
        assert_eq!(
            fs::read(config.authored_gameplay.as_ref().unwrap()).unwrap(),
            recipe
        );
    }
}

#[test]
fn removed_authored_row_or_granted_base_refuses_player_preflight() {
    let (directory, config) = inputs();
    let names = DataPak::open(config.data_pak.as_ref().unwrap())
        .unwrap()
        .table_rows("D_Stats")
        .unwrap();
    for (removed, reason) in [
        ("MovementSpeed_+", "missing from the installed catalog"),
        ("BaseMovementSpeed_+", "D_Stats lacks a granted stat"),
    ] {
        let remaining = names
            .iter()
            .filter(|name| name.as_str() != removed)
            .map(String::as_str)
            .collect::<Vec<_>>();
        let pak = directory.path().join(format!("removed-{removed}.pak"));
        fs::write(
            &pak,
            pak_writer::fresh_join_pak_with(&[(
                "Stats/D_Stats.json",
                pak_writer::table_json(&remaining),
            )]),
        )
        .unwrap();
        for enabled in [false, true] {
            let mut changed = NetworkConfig {
                enabled,
                data_pak: Some(pak.clone()),
                ..config.clone()
            };
            if enabled {
                let declaration = changed.player_persistence.as_ref().unwrap();
                changed.hosting = Some(icarus_bevy::native_hosting::HostingConfig {
                    query_bind: "127.0.0.1".parse().unwrap(),
                    query_port: 27015,
                    private_ip: "127.0.0.1".parse().unwrap(),
                    seconds: 60,
                    name: "Authored workshop".into(),
                    map_url: declaration.map_url.clone(),
                    prospect_id: declaration.prospect_id.clone(),
                    prospect_row: declaration.prospect_row.clone(),
                    lobby_name: "Workshop".into(),
                    difficulty: declaration.difficulty,
                });
            }
            let error = network::prepare_run(&changed, network::peer_lab_config(&changed))
                .err()
                .unwrap();
            assert!(
                format!("{error:#}").contains(reason),
                "{removed}: {error:#}"
            );
        }
    }
}

#[test]
fn changing_a_sparse_authored_value_still_refuses_the_player_store() {
    let (_directory, config) = inputs();
    let (_, stored) = stored_players(&config, &[(3, "Player")]);
    let path = config.authored_gameplay.as_ref().unwrap();
    let mut recipe: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    recipe["tables"]["D_CharacterStartingStats"][0]["StatsGranted"]["(Value=\"BaseMovementSpeed_+\")"] =
        601.into();
    fs::write(path, serde_json::to_vec(&recipe).unwrap()).unwrap();
    let (_, prepared) = network::prepare_run(&config, network::peer_lab_config(&config)).unwrap();
    let mut refused = stored.clone();
    let error = network::open_player_snapshot(&mut refused, prepared.as_ref()).unwrap_err();
    assert!(
        format!("{error:#}").contains("network.authored_gameplay differs"),
        "{error:#}"
    );
    assert_eq!(refused, stored);
}

#[test]
fn legacy_aligned_recipe_reopens_and_conversion_to_sparse_refuses_existing_store() {
    let (_directory, config) = inputs();
    let path = config.authored_gameplay.as_ref().unwrap();
    let sparse = fs::read(path).unwrap();
    let profile: serde_json::Value = serde_json::from_slice(&sparse).unwrap();
    let mut tables = icarus_bevy::data_pak::DataTables::runtime_bytes(
        config.data_pak.as_ref().unwrap(),
        &sparse,
    )
    .unwrap();
    let mut aligned = serde_json::Map::new();
    for name in profile["tables"].as_object().unwrap().keys() {
        aligned.insert(
            name.clone(),
            serde_json::json!(tables.objects(name).unwrap()),
        );
    }
    fs::write(
        path,
        serde_json::to_vec(&serde_json::json!({"schema_version":1,"tables":aligned})).unwrap(),
    )
    .unwrap();
    let (prepared, stored) = stored_players(&config, &[(3, "Player")]);
    let before = opened_checkpoints(&stored, &prepared, &[3]);
    let (_, same) = network::prepare_run(&config, network::peer_lab_config(&config)).unwrap();
    assert_eq!(
        opened_checkpoints(&stored, same.as_ref().unwrap(), &[3]),
        before
    );
    fs::write(path, sparse).unwrap();
    let (_, converted) = network::prepare_run(&config, network::peer_lab_config(&config)).unwrap();
    let mut refused = stored.clone();
    let error = network::open_player_snapshot(&mut refused, converted.as_ref()).unwrap_err();
    assert!(
        format!("{error:#}").contains("network.authored_gameplay differs"),
        "{error:#}"
    );
    assert_eq!(refused, stored);
}

#[test]
fn removed_growth_row_refuses_naming_table_and_row_without_changes() {
    let (directory, config) = inputs();
    let (_, stored) = stored_players(&config, &[(3, "Player"), (4, "Creature")]);
    let changed = with_growth_rows(&config, directory.path(), &["Player", "Renamed"]);
    let (_, prepared) = network::prepare_run(&changed, network::peer_lab_config(&changed)).unwrap();
    let mut snapshot = stored.clone();
    let error = network::open_player_snapshot(&mut snapshot, prepared.as_ref()).unwrap_err();
    assert_eq!(
        format!("{error:#}"),
        "player store references D_CharacterGrowth row \"Creature\", which the installed game data no longer has; restore data with that row or move the state directory aside to start a fresh store"
    );
    assert_eq!(
        snapshot, stored,
        "a refused store is never reset or guessed"
    );
}

#[test]
fn ambiguous_installed_growth_rows_refuse_startup_naming_table_and_reason() {
    let (directory, config) = inputs();
    let changed = with_growth_rows(&config, directory.path(), &["Creature", "Player", "Player"]);
    let error = network::prepare_run(&changed, network::peer_lab_config(&changed))
        .err()
        .unwrap();
    assert_eq!(
        format!("{error:#}"),
        "installed game data table D_CharacterGrowth cannot back player checkpoints: row name \"Player\" appears more than once; checkpoints store rows by name, so names must be non-empty, unique and bounded"
    );
}

#[test]
fn offline_reopen_and_network_teardown_retain_committed_vital_checkpoint() {
    let (directory, network_config) = inputs();
    let (_, prepared) =
        network::prepare_run(&network_config, network::peer_lab_config(&network_config)).unwrap();
    let prepared = prepared.unwrap();
    let config = ServerConfig {
        network: network_config.clone(),
        ..Default::default()
    };
    let mut app = build_app(&config, &network::fresh_player_snapshot(Some(&prepared))).unwrap();
    network::install_player_registry(app.world_mut(), Some(&prepared), &network_config).unwrap();
    let key = PlayerKey::new(76_561_197_960_265_770, 3).unwrap();
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    let initial = PlayerCheckpoint {
        location_cm: [100.0, 200.0, 300.0],
        vitals: prepared.initial_vitals,
    };
    registry.reserve(key, 1, initial).unwrap();
    let first = registry.activate(1).unwrap();
    let mut checkpoint = first.checkpoint;
    checkpoint.vitals.health = 37;
    checkpoint.location_cm = [700.0, 800.0, 900.0];
    registry.edit(key, first.revision, checkpoint).unwrap();
    network::drain_player_bridge(app.world_mut());
    network::teardown(app.world_mut());
    let captured = capture(app.world_mut()).unwrap();
    let mut store = SnapshotStore::open(&directory.path().join("state")).unwrap();
    store.save(&captured).unwrap();
    let mut loaded = store.load().unwrap().unwrap().snapshot;
    network::open_player_snapshot(&mut loaded, Some(&prepared)).unwrap();
    let mut reopened = build_app(&config, &loaded).unwrap();
    let saved = capture(reopened.world_mut()).unwrap();
    assert_eq!(
        saved
            .native_players
            .unwrap()
            .projection(key)
            .unwrap()
            .checkpoint,
        checkpoint
    );
}

fn run_checkpoint_cli(path: &std::path::Path) -> (std::process::ExitStatus, Vec<String>) {
    // Drop kills and waits on failure.
    let mut server = RunningServer::spawn(
        Command::new(env!("CARGO_BIN_EXE_icarus-server"))
            .arg("run")
            .arg("--config")
            .arg(path)
            .args(["--compressed", "--max-ticks", "3"]),
    );
    let status = server.wait_exit();
    server.drain();
    (status, server.seen.clone())
}

fn shared_object_inputs() -> (tempfile::TempDir, ServerConfig) {
    let (directory, mut network) = inputs();
    network
        .shared_objects
        .push(icarus_bevy::config::SharedObjectConfig {
            door: None,
            id: 11,
            position_cm: [20, 50, 80],
            archetype: "Default__Cart".into(),
            package: "/Authored/Cart".into(),
            checksum: 27,
            movable: true,
        });
    let config = ServerConfig {
        data_dir: directory.path().join("state"),
        network,
        ..Default::default()
    };
    (directory, config)
}

#[test]
fn shared_objects_bind_preparation_and_capture_to_the_same_declaration() {
    let (_directory, config) = shared_object_inputs();
    let network = &config.network;
    let (session, prepared) =
        network::prepare_run(network, network::peer_lab_config(network)).unwrap();
    assert!(session.is_none());
    let players = prepared.as_ref();
    let mut cleared = config.clone();
    cleared.network.shared_objects.clear();
    assert!(network::fresh_configured_snapshot(players, &cleared.network).is_err());
    let mut fresh = network::fresh_configured_snapshot(players, network).unwrap();
    let default = ServerConfig::default();
    assert!(build_app(&default, &fresh).is_err());
    // Raw storage has only digests until open_player_snapshot rebinds the
    // context. A host skipping that step cannot attach the prepared players.
    let mut loaded = serde_json::from_slice(&serde_json::to_vec(&fresh).unwrap()).unwrap();
    let mut unconfigured = build_app(&default, &loaded).unwrap();
    assert!(
        network::install_player_registry(unconfigured.world_mut(), players, &default.network)
            .is_err()
    );
    assert!(network::install_player_registry(unconfigured.world_mut(), players, network).is_err());
    network::open_player_snapshot(&mut loaded, players).unwrap();
    assert!(build_app(&default, &loaded).is_err());
    let mut configured = build_app(&config, &loaded).unwrap();
    assert_eq!(capture(configured.world_mut()).unwrap(), fresh);
    assert!(build_app(&cleared, &fresh).is_err());
    fresh.entities.clear();
    assert!(build_app(&config, &fresh).is_err());
}

#[test]
fn offline_player_body_is_bound_and_checked_on_capture_and_reopen() {
    use icarus_bevy::{
        config::{PlayerBody, SharedObjectBounds},
        simulation::{DomainId, Position},
        spawn_placement::SpawnPoint,
    };
    let body = PlayerBody {
        half_width_cm: 34,
        below_actor_cm: 90,
        above_actor_cm: 90,
        step_height_cm: None,
    };
    let stepping = |height| {
        Some(PlayerBody {
            step_height_cm: Some(height),
            ..body
        })
    };
    for original in [None, Some(body), stepping(65)] {
        let (directory, mut config) = shared_object_inputs();
        config
            .network
            .shared_object_bounds
            .push(SharedObjectBounds {
                id: 11,
                half_extents_cm: [10; 3],
            });
        config.network.spawn.points.push(SpawnPoint {
            x: 65.,
            y: 50.,
            z: 80.,
            yaw: None,
        });
        config.network.player_body = original;
        let path = directory.path().join("server.toml");
        let manifest = config.data_dir.join("manifest.json");
        let run = |candidate: &ServerConfig| {
            fs::write(&path, toml::to_string(candidate).unwrap()).unwrap();
            run_checkpoint_cli(&path)
        };
        let refused = |candidate: &ServerConfig, reason: &str| {
            let before = fs::read(&manifest).unwrap();
            let (status, logs) = run(candidate);
            assert!(!status.success(), "{logs:?}");
            assert!(logs.iter().any(|line| line.contains(reason)), "{logs:?}");
            assert_eq!(fs::read(&manifest).unwrap(), before);
        };
        let (status, logs) = run(&config);
        assert!(status.success(), "{logs:?}");
        for replacement in [
            None,
            Some(body),
            stepping(65),
            stepping(64),
            Some(PlayerBody {
                half_width_cm: 33,
                ..body
            }),
        ] {
            if replacement != original {
                let mut changed = config.clone();
                changed.network.player_body = replacement;
                refused(&changed, "network.player_body");
            }
        }
        let (status, logs) = run(&config);
        assert!(status.success(), "{logs:?}");
        if original.is_none() {
            continue;
        }
        // The cart's saved face comes within 33 cm of the spawn.
        let mut store = SnapshotStore::open_existing(&config.data_dir).unwrap();
        let mut saved = store.load_current().unwrap().snapshot;
        let net = &config.network;
        let (_, prepared) = network::prepare_run(net, network::peer_lab_config(net)).unwrap();
        network::open_player_snapshot(&mut saved, prepared.as_ref()).unwrap();
        let mut app = build_app(&config, &saved).unwrap();
        let world = app.world_mut();
        let cart = Position([22., 50., 80.]);
        for (id, mut position) in world.query::<(&DomainId, &mut Position)>().iter_mut(world) {
            if *id == DomainId(11) {
                *position = cart;
            }
        }
        let reason = "network.shared_object_bounds[0] blocks network.spawn.points[0]";
        assert!(format!("{:#}", capture(world).unwrap_err()).contains(reason));
        saved.entities[0].position = cart;
        store.save(&saved).unwrap();
        drop(store);
        refused(&config, reason);
    }
}

#[test]
fn offline_shared_object_bounds_are_pinned_and_checked_at_capture_and_restart() {
    use icarus_bevy::{
        config::{SharedObjectBounds, SharedObjectConfig},
        simulation::{DomainId, Position},
        spawn_placement::SpawnPoint,
    };

    let (directory, mut config) = shared_object_inputs();
    config.network.shared_objects.push(SharedObjectConfig {
        door: None,
        id: 12,
        position_cm: [41, 50, 80],
        archetype: "Default__Bench".into(),
        package: "/Authored/Bench".into(),
        checksum: 28,
        movable: false,
    });
    config.network.shared_object_bounds = [11, 12]
        .map(|id| SharedObjectBounds {
            id,
            half_extents_cm: [10; 3],
        })
        .into();
    let spawn = |x| SpawnPoint {
        x,
        y: 50.,
        z: 80.,
        yaw: None,
    };
    // The bench ends at 51 cm. The first spawn rounds clear of it at 51.1 cm.
    config.network.spawn.points = vec![spawn(51.06), spawn(0.)];
    let path = directory.path().join("server.toml");
    for (point, x, object) in [
        (0, 41., 1),   // Inside the fixed bench.
        (1, 10., 0),   // On the cart's lower face.
        (1, 30.04, 0), // Rounds onto the cart's upper face on the wire.
    ] {
        let mut blocked = config.clone();
        blocked.network.spawn.points[point] = spawn(x);
        fs::write(&path, toml::to_string(&blocked).unwrap()).unwrap();
        let (status, logs) = run_checkpoint_cli(&path);
        let reason =
            format!("network.shared_object_bounds[{object}] blocks network.spawn.points[{point}]");
        assert!(!status.success(), "{logs:?}");
        assert!(logs.iter().any(|line| line.contains(&reason)), "{logs:?}");
        assert!(!config.data_dir.exists());
    }
    fs::write(&path, toml::to_string(&config).unwrap()).unwrap();
    let (status, logs) = run_checkpoint_cli(&path);
    assert!(status.success(), "{logs:?}");

    let manifest = config.data_dir.join("manifest.json");
    let refused = |candidate: &ServerConfig, reason: &str| {
        let before = fs::read(&manifest).unwrap();
        fs::write(&path, toml::to_string(candidate).unwrap()).unwrap();
        let (status, logs) = run_checkpoint_cli(&path);
        assert!(!status.success(), "{logs:?}");
        assert!(logs.iter().any(|line| line.contains(reason)), "{logs:?}");
        assert!(
            !logs
                .iter()
                .any(|line| line.contains("\"event\":\"started\""))
        );
        assert_eq!(fs::read(&manifest).unwrap(), before);
    };
    let mut changed = config.clone();
    changed.network.shared_object_bounds[0].half_extents_cm[2] = 9;
    refused(
        &changed,
        "check network.shared_objects, network.shared_object_bounds and network.player_body",
    );

    let mut saved = SnapshotStore::open_existing(&config.data_dir)
        .unwrap()
        .load_current()
        .unwrap()
        .snapshot;
    let network = &config.network;
    let (_, prepared) = network::prepare_run(network, network::peer_lab_config(network)).unwrap();
    network::open_player_snapshot(&mut saved, prepared.as_ref()).unwrap();
    let mut app = build_app(&config, &saved).unwrap();
    let world = app.world_mut();
    assert_eq!(capture(world).unwrap(), saved);
    for (cart, reason) in [
        (
            Position([21., 50., 80.]),
            "contacts network.shared_object_bounds",
        ),
        (
            Position([0., 50., 80.]),
            "network.shared_object_bounds[0] blocks network.spawn.points[1]",
        ),
    ] {
        for (id, mut position) in world.query::<(&DomainId, &mut Position)>().iter_mut(world) {
            if *id == DomainId(11) {
                *position = cart;
            }
        }
        let error = capture(world).unwrap_err();
        assert!(format!("{error:#}").contains(reason), "{error:#}");

        // Keep a valid previous generation for each structurally valid collision.
        {
            let mut store = SnapshotStore::open_existing(&config.data_dir).unwrap();
            store.save(&saved).unwrap();
            let mut blocked = saved.clone();
            blocked.entities[0].position = cart;
            store.save(&blocked).unwrap();
        }
        refused(&config, reason);
    }
}

#[test]
fn offline_cli_seeds_shared_objects_only_on_a_fresh_store() {
    use icarus_bevy::simulation::{DomainId, EntityRecord, Position};

    let (directory, config) = shared_object_inputs();
    let path = directory.path().join("server.toml");
    // The map and object package would share a GUID with different loading flags.
    let mut collision = config.clone();
    collision.network.shared_objects[0].package = "/Authored/Maps/Workshop".into();
    fs::write(&path, toml::to_string(&collision).unwrap()).unwrap();
    let (status, logs) = run_checkpoint_cli(&path);
    assert!(!status.success(), "{logs:?}");
    assert!(
        logs.iter()
            .any(|line| line.contains("static path identity conflict")),
        "{logs:?}"
    );
    assert!(!config.data_dir.exists());
    // Both names fit the individual limits, but their export cannot be split.
    let mut oversized = config.clone();
    oversized.network.shared_objects[0].archetype = "A".repeat(600);
    oversized.network.shared_objects[0].package = format!("/{}", "B".repeat(600));
    fs::write(&path, toml::to_string(&oversized).unwrap()).unwrap();
    let (status, logs) = run_checkpoint_cli(&path);
    assert!(!status.success(), "{logs:?}");
    assert!(
        logs.iter()
            .any(|line| line.contains("shared object export")),
        "{logs:?}"
    );
    assert!(!config.data_dir.exists());
    fs::write(&path, toml::to_string(&config).unwrap()).unwrap();
    let (status, logs) = run_checkpoint_cli(&path);
    assert!(status.success(), "{logs:?}");
    let moved = Position([90., 40., 80.]);
    {
        let mut store = SnapshotStore::open_existing(&config.data_dir).unwrap();
        let mut saved = store.load_current().unwrap().snapshot;
        assert_eq!(
            saved.entities,
            [EntityRecord {
                door: None,
                id: DomainId(11),
                position: Position([20., 50., 80.])
            }]
        );
        saved.entities[0].position = moved;
        store.save(&saved).unwrap();
    }
    let (status, logs) = run_checkpoint_cli(&path);
    assert!(status.success(), "{logs:?}");
    {
        let mut store = SnapshotStore::open_existing(&config.data_dir).unwrap();
        let mut saved = store.load_current().unwrap().snapshot;
        assert_eq!(saved.tick, 6);
        assert_eq!(saved.entities[0].position, moved);
        saved.entities.clear();
        store.save(&saved).unwrap();
    }
    let manifest = config.data_dir.join("manifest.json");
    let before = fs::read(&manifest).unwrap();
    let (status, logs) = run_checkpoint_cli(&path);
    assert!(!status.success());
    assert!(
        logs.iter()
            .any(|line| line.contains("network.shared_objects[0]")),
        "{logs:?}"
    );
    assert!(
        !logs
            .iter()
            .any(|line| line.contains("\"event\":\"started\""))
    );
    assert_eq!(fs::read(&manifest).unwrap(), before);
}

#[test]
fn actual_offline_runner_creates_reopens_and_refuses_unconfigured_player_store() {
    let (directory, network_config) = inputs();
    let state = directory.path().join("runner-state");
    let config_path = directory.path().join("runner.toml");
    let mut config = ServerConfig {
        data_dir: state.clone(),
        network: network_config.clone(),
        ..Default::default()
    };
    fs::write(&config_path, toml::to_string_pretty(&config).unwrap()).unwrap();
    let run = || run_checkpoint_cli(&config_path);
    let (status, records) = run();
    assert!(status.success(), "{records:?}");
    let started = records
        .iter()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|record| record["event"] == "started")
        .unwrap();
    assert_eq!(started["native_schema"], SNAPSHOT_SCHEMA_PLAYERS);
    assert_eq!(started["network_enabled"], false);
    let (_, prepared) =
        network::prepare_run(&network_config, network::peer_lab_config(&network_config)).unwrap();
    let prepared = prepared.unwrap();
    let key = PlayerKey::new(76_561_197_960_265_770, 3).unwrap();
    let checkpoint = {
        let mut store = SnapshotStore::open(&state).unwrap();
        let mut snapshot = store.load().unwrap().unwrap().snapshot;
        assert_eq!(snapshot.tick, 3);
        assert_eq!(snapshot.schema_version, SNAPSHOT_SCHEMA_PLAYERS);
        network::open_player_snapshot(&mut snapshot, Some(&prepared)).unwrap();
        let mut registry = PlayerRegistry::new(
            snapshot.native_players.take().unwrap(),
            &prepared.context,
            8,
        )
        .unwrap();
        registry
            .reserve(
                key,
                1,
                PlayerCheckpoint {
                    location_cm: [100.0, 200.0, 300.0],
                    vitals: prepared.initial_vitals,
                },
            )
            .unwrap();
        let first = registry.activate(1).unwrap();
        let mut changed = first.checkpoint;
        changed.vitals.health = 37;
        changed.location_cm = [700.0, 800.0, 900.0];
        let accepted = registry.edit(key, first.revision, changed).unwrap();
        snapshot.native_players = Some(registry.snapshot());
        store.save(&snapshot).unwrap();
        accepted
    };
    let official = state.join(network::OFFICIAL_DIR);
    fs::create_dir_all(&official).unwrap();
    let pak = config.network.data_pak.take().unwrap();
    let bytes = fs::read(&pak).unwrap();
    network::publish_official_row_catalog(
        &official,
        &pak,
        pak_writer::official_install_record(&bytes, &prepared.release),
    )
    .unwrap();
    fs::remove_file(official.join(network::OFFICIAL_DATA_PAK)).unwrap();
    assert!(!pak.exists());
    config.network.installed_row_catalog = true;
    fs::write(&config_path, toml::to_string_pretty(&config).unwrap()).unwrap();

    let (status, records) = run();
    assert!(status.success(), "{records:?}");
    let reopened = records
        .iter()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|record| record["event"] == "player_store_reopened")
        .unwrap();
    assert_eq!(reopened["build_id"], prepared.release.build_id);
    assert_eq!(reopened["last_written_build_id"], prepared.release.build_id);
    {
        let store = SnapshotStore::open(&state).unwrap();
        let mut snapshot = store.load().unwrap().unwrap().snapshot;
        assert_eq!(snapshot.tick, 6, "runner resumes the persisted tick");
        network::open_player_snapshot(&mut snapshot, Some(&prepared)).unwrap();
        let reopened = snapshot.native_players.unwrap().projection(key).unwrap();
        assert_eq!(reopened.player_id, checkpoint.player_id);
        assert_eq!(reopened.revision, checkpoint.revision);
        assert_eq!(reopened.checkpoint, checkpoint.checkpoint);
    }
    let manifest_path = state.join("manifest.json");
    let manifest_before = fs::read(&manifest_path).unwrap();
    config.network.player_persistence = None;
    fs::write(&config_path, toml::to_string_pretty(&config).unwrap()).unwrap();
    let (status, records) = run();
    assert!(!status.success());
    assert!(
        records
            .iter()
            .any(|line| line.contains("player persistence"))
    );
    assert!(
        !records
            .iter()
            .any(|line| line.contains("\"event\":\"started\""))
    );
    assert_eq!(fs::read(manifest_path).unwrap(), manifest_before);
    let store = SnapshotStore::open(&state).unwrap();
    let mut unchanged = store.load().unwrap().unwrap().snapshot;
    assert_eq!(unchanged.tick, 6);
    network::open_player_snapshot(&mut unchanged, Some(&prepared)).unwrap();
    assert_eq!(
        unchanged
            .native_players
            .unwrap()
            .projection(key)
            .unwrap()
            .checkpoint,
        checkpoint.checkpoint
    );
}

#[test]
fn offline_cli_restart_preserves_two_players_and_their_bags() {
    use icarus_bevy::{
        native_inventory::InventoryActionOutcomeV1,
        native_player_inventory::{
            PlayerInventoryActionV1, PlayerInventoryRequestV1, PlayerStackEndpointV1,
        },
        native_player_runtime::{activate_player, apply_player_inventory_action},
        native_players::{PlayerProjection, PlayerSnapshot},
        persistence::SaveReceipt,
        simulation::{DomainId, EntityRecord, Position, SNAPSHOT_SCHEMA_PLAYER_INVENTORY},
    };
    use serde_json::json;

    let (directory, mut network_config) = inputs();
    network_config.player_inventory =
        Some(release_toml().with_file_name("player-inventory-consumables.example.json"));
    network_config.max_players = 1;
    let config = ServerConfig {
        data_dir: directory.path().join("runner-state"),
        network: network_config,
        ..Default::default()
    };
    let config_path = directory.path().join("runner.toml");
    fs::write(&config_path, toml::to_string(&config).unwrap()).unwrap();
    let (session, prepared) = network::prepare_cli_run_in_data_dir(
        &config.network,
        network::peer_lab_config(&config.network),
        config.tick_hz,
        &config.data_dir,
    )
    .unwrap();
    assert!(session.is_none());
    let prepared = prepared.unwrap();

    let start_app = |snapshot: &WorldSnapshot| {
        let mut app = build_app(&config, snapshot).unwrap();
        network::install_player_registry(app.world_mut(), Some(&prepared), &config.network)
            .unwrap();
        app
    };
    let consume = |snapshot: &WorldSnapshot, player: PlayerProjection, amount| {
        let bag = snapshot
            .player_inventory
            .as_ref()
            .unwrap()
            .bag(player.player_id)
            .unwrap();
        PlayerInventoryRequestV1 {
            player_id: player.player_id,
            expected_player_revision: player.revision,
            expected_bag_revision: bag.revision,
            action: PlayerInventoryActionV1::Consume {
                source: PlayerStackEndpointV1 {
                    owner: bag.owner,
                    inventory: "bag".into(),
                    stack_id: bag.inventories[0].slots[0].as_ref().unwrap().id,
                },
                amount,
            },
        }
    };

    let inert_entity = EntityRecord {
        door: None,
        id: DomainId(42),
        position: Position([1., 2., 3.]),
    };
    let (seeded, mut players, unused_player_id) = {
        let mut initial = network::fresh_player_snapshot(Some(&prepared));
        initial.entities.push(inert_entity.clone());
        let mut app = start_app(&initial);
        let players = [
            (1, [400., 500., 600.], 37, None),
            (2, [-700., 800., 900.], 73, Some(1)),
        ]
        .map(|(epoch, location_cm, health, amount)| {
            let key = PlayerKey::new(9000 + epoch, 0).unwrap();
            let mut vitals = prepared.initial_vitals;
            vitals.health = health;
            let checkpoint = PlayerCheckpoint {
                location_cm,
                vitals,
            };
            app.world_mut()
                .resource_mut::<PlayerRegistry>()
                .reserve(key, epoch, checkpoint)
                .unwrap();
            let mut player = activate_player(app.world_mut(), epoch).unwrap();
            assert!(player.is_new);
            assert_eq!(player.checkpoint, checkpoint);
            if let Some(amount) = amount {
                let request = consume(&capture(app.world_mut()).unwrap(), player, amount);
                assert_eq!(
                    apply_player_inventory_action(app.world_mut(), key, epoch, &request).unwrap(),
                    InventoryActionOutcomeV1::Applied
                );
                player.revision += 1;
            }
            assert!(
                app.world_mut()
                    .resource_mut::<PlayerRegistry>()
                    .detach(epoch)
            );
            (
                key,
                PlayerProjection {
                    is_new: false,
                    ..player
                },
            )
        });
        // A canceled reservation consumes an ID without adding a player or bag.
        let unused_player_id = {
            let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
            let key = PlayerKey::new(9003, 0).unwrap();
            let pending = registry.reserve(key, 3, players[0].1.checkpoint).unwrap();
            assert!(pending.is_new);
            assert!(registry.cancel(3));
            pending.player_id
        };
        (capture(app.world_mut()).unwrap(), players, unused_player_id)
    };
    let [(first_key, first_player), (second_key, second_player)] = players;
    assert_ne!(first_player.player_id, second_player.player_id);
    assert_eq!(seeded.entities.as_slice(), &[inert_entity]);
    let stored_players = seeded.native_players.as_ref().unwrap();
    assert_eq!(stored_players.len(), 2);
    let stored_high_water = serde_json::to_value(stored_players).unwrap()["high_water"]
        .as_u64()
        .unwrap();
    assert_eq!(stored_high_water, unused_player_id);
    assert!(stored_high_water > first_player.player_id.max(second_player.player_id));
    let stored_inventory = seeded.player_inventory.as_ref().unwrap();
    assert!(stored_inventory.bag(unused_player_id).is_none());
    for (key, player, count) in [(first_key, first_player, 3), (second_key, second_player, 2)] {
        assert_eq!(stored_players.projection(key), Some(player));
        let bag = stored_inventory.bag(player.player_id).unwrap();
        assert_eq!(bag.inventories[0].slots[0].as_ref().unwrap().count, count);
    }
    let seeded_receipt = SnapshotStore::open(&config.data_dir)
        .unwrap()
        .save_new(&seeded)
        .unwrap();

    let load_committed = |receipt: &SaveReceipt| {
        let store = SnapshotStore::open_existing(&config.data_dir).unwrap();
        let loaded = store.load().unwrap().unwrap();
        assert!(!loaded.recovered_previous);
        assert_eq!(loaded.selected_generation, receipt.generation);
        assert_eq!(loaded.snapshot.tick, receipt.tick);
        // Persisted checkpoints index their stored row names. Reopen against
        // the installed row order before comparing with the live projections.
        let mut snapshot = loaded.snapshot;
        assert_eq!(
            network::open_player_snapshot(&mut snapshot, Some(&prepared)).unwrap(),
            Some(prepared.release.clone())
        );
        snapshot
    };
    let run = |before: &SaveReceipt, mut expected: WorldSnapshot| {
        let mut server = RunningServer::spawn(
            Command::new(env!("CARGO_BIN_EXE_icarus-server"))
                .arg("run")
                .arg("--config")
                .arg(&config_path)
                .args(["--compressed", "--max-ticks", "3"]),
        );
        let reopened = server.event("player_store_reopened");
        assert_eq!(reopened["last_written_build_id"], prepared.release.build_id);
        assert_eq!(reopened["build_id"], prepared.release.build_id);
        let started = server.event("started");
        assert_eq!(started["tick"], before.tick);
        assert_eq!(started["native_schema"], SNAPSHOT_SCHEMA_PLAYER_INVENTORY);
        assert_eq!(started["network_enabled"], false);
        let committed = server.event("save_committed");
        let receipt = SaveReceipt {
            generation: committed["generation"].as_u64().unwrap(),
            tick: committed["tick"].as_u64().unwrap(),
        };
        assert_eq!(receipt.generation, before.generation + 1);
        assert_eq!(receipt.tick, before.tick + 3);
        assert_eq!(server.event("stopped")["tick"], receipt.tick);
        assert!(server.wait_exit().success());
        server.drain();
        assert!(
            !server
                .seen
                .iter()
                .any(|line| line.contains("recovered_previous_generation"))
        );
        let loaded = load_committed(&receipt);
        expected.tick = receipt.tick;
        assert_eq!(loaded, expected);
        (receipt, loaded)
    };

    let (first_receipt, first_state) = run(&seeded_receipt, seeded);

    let read_manifest = || -> Value {
        serde_json::from_slice(&fs::read(config.data_dir.join("manifest.json")).unwrap()).unwrap()
    };
    let prior_generation = read_manifest()["current"].clone();
    assert_eq!(prior_generation["number"], first_receipt.generation);
    let prior_path = config
        .data_dir
        .join(format!("snapshot-{}.json", first_receipt.generation));
    let prior_bytes = fs::read(&prior_path).unwrap();

    let request = consume(&first_state, second_player, 1);
    let mut expected = first_state;
    players[1].1.revision += 1;
    let player_revision = players[1].1.revision;
    // Change only the selected player's revision in the serialized section so
    // the expected snapshot also retains the original player ID high-water mark.
    let mut expected_players =
        serde_json::to_value(expected.native_players.take().unwrap()).unwrap();
    let record = expected_players["records"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|record| record["id"] == second_player.player_id)
        .unwrap();
    record["revision"] = json!(player_revision);
    let mut expected_players: PlayerSnapshot = serde_json::from_value(expected_players).unwrap();
    assert_eq!(
        expected_players
            .open(&prepared.context, &prepared.release)
            .unwrap(),
        Some(prepared.release.clone())
    );
    expected.native_players = Some(expected_players);
    let inventory = expected
        .player_inventory
        .as_mut()
        .unwrap()
        .as_v1_mut()
        .unwrap();
    inventory.revision += 1;
    let inventory_revision = inventory.revision;
    let bag = inventory
        .bags
        .iter_mut()
        .find(|bag| bag.owner.player_id == second_player.player_id)
        .unwrap();
    bag.revision += 1;
    let bag_revision = bag.revision;
    bag.inventories[0].slots[0].as_mut().unwrap().count = 1;
    bag.consumed[0].count = 2;

    let request_path = directory.path().join("consume.json");
    fs::write(&request_path, serde_json::to_vec(&request).unwrap()).unwrap();
    let result_path = directory.path().join("consume-result.json");
    let mut inventory_command = RunningServer::spawn_with_stdout(
        Command::new(env!("CARGO_BIN_EXE_icarus-server"))
            .arg("apply-player-inventory")
            .arg("--data-dir")
            .arg(&config.data_dir)
            .arg("--request")
            .arg(request_path),
        Stdio::from(fs::File::create(&result_path).unwrap()),
    );
    let status = inventory_command.wait_exit();
    inventory_command.drain();
    assert!(status.success(), "{:?}", inventory_command.seen);
    let result: Value = serde_json::from_slice(&fs::read(result_path).unwrap()).unwrap();
    let edited_receipt = SaveReceipt {
        generation: first_receipt.generation + 1,
        tick: first_receipt.tick,
    };
    assert_eq!(result["event"], "player_inventory_result");
    assert_eq!(result["outcome"], json!(InventoryActionOutcomeV1::Applied));
    assert_eq!(result["dry_run"], false);
    assert_eq!(result["published"], true);
    assert_eq!(result["player_revision"], player_revision);
    assert_eq!(result["bag_revision"], bag_revision);
    assert_eq!(result["inventory_revision"], inventory_revision);
    assert_eq!(result["receipt"], json!(&edited_receipt));

    // The restart must distinguish two intact generations with the same tick.
    assert_eq!(read_manifest()["previous"], prior_generation);
    assert_eq!(fs::read(prior_path).unwrap(), prior_bytes);
    assert_eq!(load_committed(&edited_receipt), expected);

    let (_, loaded) = run(&edited_receipt, expected);
    // Reattach only after both offline server processes have exited.
    let mut app = start_app(&loaded);
    let fresh_checkpoint = PlayerCheckpoint {
        location_cm: [0.; 3],
        vitals: prepared.initial_vitals,
    };
    for (epoch, (key, player)) in [10, 11].into_iter().zip(players.into_iter().rev()) {
        let reserved = app
            .world_mut()
            .resource_mut::<PlayerRegistry>()
            .reserve(key, epoch, fresh_checkpoint)
            .unwrap();
        assert_eq!(reserved, player);
        assert_eq!(activate_player(app.world_mut(), epoch).unwrap(), player);
        assert!(app.world().resource::<PlayerRegistry>().is_activated(epoch));
        assert_eq!(capture(app.world_mut()).unwrap(), loaded);
        assert!(
            app.world_mut()
                .resource_mut::<PlayerRegistry>()
                .detach(epoch)
        );
    }
    assert_eq!(capture(app.world_mut()).unwrap(), loaded);
}

#[test]
fn actual_offline_runner_refuses_release_bound_store_and_leaves_it_untouched() {
    use sha2::{Digest, Sha256};
    let (directory, network_config) = inputs();
    let state = directory.path().join("release-bound-state");
    fs::create_dir(&state).unwrap();
    // A store written by the retired release-bound player schema.
    let generation = format!(
        concat!(
            r#"{{"schema_version":13,"tick":3,"entities":[],"native_players":{{"context":{{"#,
            r#""prospect_id":[65],"map_url":"/Authored/Maps/Workshop","app_id":2089300,"#,
            r#""build_id":7,"project_version":"authored","network_checksum":{},"#,
            r#""recipe_sha256":{:?}}},"high_water":0,"records":[]}}}}"#
        ),
        icarus_bevy::experimental::release::network_checksum("authored"),
        [1_u8; 32],
    );
    let digest: String = Sha256::digest(generation.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let manifest =
        format!(r#"{{"schema_version":1,"current":{{"number":1,"sha256":"{digest}"}}}}"#);
    fs::write(state.join("snapshot-1.json"), &generation).unwrap();
    fs::write(state.join("manifest.json"), &manifest).unwrap();
    let config_path = directory.path().join("release-bound.toml");
    let config = ServerConfig {
        data_dir: state.clone(),
        network: network_config,
        ..Default::default()
    };
    fs::write(&config_path, toml::to_string_pretty(&config).unwrap()).unwrap();
    let mut server = RunningServer::spawn(
        Command::new(env!("CARGO_BIN_EXE_icarus-server"))
            .arg("run")
            .arg("--config")
            .arg(&config_path)
            .args(["--compressed", "--max-ticks", "3"]),
    );
    let status = server.wait_exit();
    server.drain();
    assert!(!status.success(), "{:?}", server.seen);
    let fatal = server
        .seen
        .iter()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|record| record["event"] == "fatal")
        .unwrap();
    let error = fatal["error"].as_str().unwrap();
    assert!(
        error.starts_with(
            "player store schema 13 predates the release-independent player store format (schema 14) and cannot be verified"
        ),
        "{error}"
    );
    assert!(
        !server
            .seen
            .iter()
            .any(|line| line.contains("\"event\":\"started\""))
    );
    assert_eq!(
        fs::read(state.join("snapshot-1.json")).unwrap(),
        generation.as_bytes()
    );
    assert_eq!(
        fs::read(state.join("manifest.json")).unwrap(),
        manifest.as_bytes()
    );
}

/// `network.begin_timeout_seconds` reaches the lab only through
/// `peer_lab_config` and live preparation, with or without player
/// persistence; absent (0), the lab has no limit and its session counts no
/// `closed_awaiting_begin`. A lab configuration not composed from the network
/// configuration never carries it.
#[test]
fn begin_timeout_reaches_the_lab_only_through_live_preparation() {
    let (_directory, mut config) = inputs();
    fs::write(
        config.data_pak.as_ref().unwrap(),
        pak_writer::fresh_join_pak_with(&[(
            "Prospects/D_ProspectList.json",
            pak_writer::table_json(&["AuthoredWorkshop"]),
        )]),
    )
    .unwrap();
    let occupied = UdpSocket::bind("127.0.0.1:0").unwrap();
    config.enabled = true;
    config.port = occupied.local_addr().unwrap().port();
    let declaration = config.player_persistence.as_ref().unwrap();
    config.hosting = Some(icarus_bevy::native_hosting::HostingConfig {
        query_bind: "127.0.0.1".parse().unwrap(),
        query_port: if config.port == 27015 { 27016 } else { 27015 },
        private_ip: "127.0.0.1".parse().unwrap(),
        seconds: 60,
        name: "Authored workshop".into(),
        map_url: declaration.map_url.clone(),
        prospect_id: declaration.prospect_id.clone(),
        prospect_row: declaration.prospect_row.clone(),
        lobby_name: "Workshop".into(),
        difficulty: declaration.difficulty,
    });
    assert_eq!(PeerLabConfig::default().begin_timeout, None);
    for persistence in [true, false] {
        if !persistence {
            // The plain session path: loopback, no hosting or player state.
            config.player_persistence = None;
            config.authored_world = None;
            config.hosting = None;
        }
        for seconds in [0, 5, 3_600] {
            config.begin_timeout_seconds = seconds;
            let expected = (seconds != 0).then(|| Duration::from_secs(seconds));
            let lab_config = network::peer_lab_config(&config);
            assert_eq!(lab_config.begin_timeout, expected);
            let (session, players) = network::prepare_run(&config, lab_config).unwrap();
            assert_eq!(players.is_some(), persistence);
            let mut session = session.unwrap();
            let lab = &session.session_mut().lab;
            assert_eq!(lab.begin_timeout(), expected, "{persistence} {seconds}");
            let counts = lab.session_counts();
            assert_eq!(counts.closed_awaiting_begin, expected.map(|_| 0));
            // Pure preparation: nothing bound.
            assert!(lab.local_addr().is_err());
            // The same preparation from a lab configuration that did not
            // come from the network configuration has no limit.
            let (session, _) = network::prepare_run(
                &config,
                PeerLabConfig {
                    begin_timeout: None,
                    ..lab_config
                },
            )
            .unwrap();
            assert_eq!(session.unwrap().session_mut().lab.begin_timeout(), None);
        }
    }
}

const DOOR: &str = r#"
id = 27
position_cm = [80, 60, 42]
door = { item = "Workshop", interactable = "Latch", interaction = "Swing" }
"#;

#[test]
fn door_requires_release_identities_and_a_refreshed_catalog_before_seeding() {
    let (directory, mut net) = inputs();
    net.shared_objects.push(toml::from_str(DOOR).unwrap());
    let prepare = |net: &NetworkConfig| network::prepare_run(net, network::peer_lab_config(net));
    let refused = |net: &NetworkConfig, cause: &str| {
        let error = prepare(net).err().expect("invalid door");
        assert!(format!("{error:#}").contains(cause), "{error:#}");
    };
    refused(&net, "install-official-data");
    let table = pak_writer::table_json;
    fs::write(
        net.data_pak.as_ref().unwrap(),
        pak_writer::fresh_join_pak_with(&[
            ("Door/D_ItemsStatic.json", table(&["Workshop"])),
            ("Door/D_Interactable.json", table(&["Latch"])),
            ("Door/D_Interactions.json", table(&["Swing"])),
        ]),
    )
    .unwrap();
    let mut invalid = net.clone();
    invalid.release_profile = Some(ReleaseProfile::fixture_path("3.0.38"));
    refused(&invalid, "[door]");
    for extra in ["movable = true", "checksum = 123", "package = '/Wrong'"] {
        let mut mixed = net.clone();
        mixed.shared_objects[0] = toml::from_str(&format!("{DOOR}\n{extra}")).unwrap();
        assert!(prepare(&mixed).is_err());
    }
    for name in ["Workshop", "Latch", "Swing"] {
        let mut missing = net.clone();
        missing.shared_objects[0] = toml::from_str(&DOOR.replace(name, "Missing")).unwrap();
        assert!(prepare(&missing).is_err());
    }
    // A long runtime class alone can overflow the unsplit export prefix.
    let mut huge = net.clone();
    let path = directory.path().join("oversize.toml");
    let source = fs::read_to_string(release_toml()).unwrap();
    fs::write(
        &path,
        source.replace("BP_Interactable_OpenClose_Door_C", &"B".repeat(900)),
    )
    .unwrap();
    huge.release_profile = Some(path);
    refused(&huge, "door export exceeds packet budget");

    let mut installed = net.clone();
    installed.installed_row_catalog = true;
    let pak = installed.data_pak.take().unwrap();
    let profile = ReleaseProfile::load(&release_toml()).unwrap();
    pak_writer::install_rows_without_pak(directory.path(), &fs::read(pak).unwrap(), &profile.pin)
        .unwrap();
    let (_, installed_players) = network::prepare_run_in_data_dir(
        &installed,
        network::peer_lab_config(&installed),
        30,
        directory.path(),
    )
    .unwrap();
    let seeded =
        network::fresh_configured_snapshot(installed_players.as_ref(), &installed).unwrap();
    let (_, prepared) = prepare(&net).unwrap();
    let fresh = network::fresh_configured_snapshot(prepared.as_ref(), &net).unwrap();
    assert_eq!(seeded, fresh);
    let mut json = serde_json::to_value(&fresh).unwrap();
    assert_eq!(json["entities"][0]["door"], "closed");
    let config = ServerConfig {
        network: net,
        ..Default::default()
    };
    let mut app = build_app(&config, &fresh).unwrap();
    let world = app.world_mut();
    let id = world
        .iter_entities()
        .find(|e| e.contains::<icarus_bevy::simulation::DoorState>())
        .unwrap()
        .id();
    world
        .entity_mut(id)
        .remove::<icarus_bevy::simulation::DoorState>();
    assert!(capture(world).is_err());
    let mut mismatch = fresh.clone();
    mismatch.entities[0].door = None;
    assert!(SnapshotStore::preflight(&mismatch).is_err());
    mismatch.entities[0].door = Some(icarus_bevy::simulation::DoorState::OpenA);
    mismatch.entities[0].id.0 += 1;
    assert!(SnapshotStore::preflight(&mismatch).is_err());
    json["entities"][0].as_object_mut().unwrap().remove("door");
    let mut missing = serde_json::from_value(json.clone()).unwrap();
    assert!(build_app(&config, &missing).is_err());
    assert!(network::open_player_snapshot(&mut missing, prepared.as_ref()).is_err());
    for bad in [Value::Null, Value::from(3), Value::from("unknown")] {
        json["entities"][0]["door"] = bad;
        assert!(serde_json::from_value::<WorldSnapshot>(json.clone()).is_err());
    }
    let legacy = WorldSnapshot {
        entities: fresh.entities,
        ..Default::default()
    };
    assert!(legacy.validate().is_err());
}
