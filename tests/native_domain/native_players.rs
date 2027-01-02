//! Authored checkpoint authority and storage, not client or gameplay qualification.
use icarus_bevy::{
    config::ServerConfig,
    experimental::{
        pawn_open::CharacterVitals,
        release::{ReleasePin, ReleaseProfile, network_checksum},
    },
    native_player_runtime::{CheckpointWriter, LeavePhase, LeaveStatus, PlayerRegistry, install},
    native_players::{
        InstalledRowsRefusal, MAX_PLAYERS_PER_ACCOUNT, PlayerCheckpoint, PlayerContext,
        PlayerError, PlayerInputs, PlayerKey, PlayerProjection, PlayerSnapshot, RowsDefect,
        StoreRefusal, check_installed_growth_rows,
    },
    persistence::{SaveWorker, SnapshotStore},
    simulation::{
        DomainId, EntityRecord, Position, SNAPSHOT_SCHEMA_PLAYERS, WorldSnapshot, build_app,
        capture,
    },
};
use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};

fn inputs(byte: u8) -> PlayerInputs {
    PlayerInputs {
        authored_gameplay: [byte; 32],
        spawn: [byte; 32],
        authored_world: [byte; 32],
        declaration: [byte; 32],
        initial_values: [byte; 32],
    }
}
fn rows() -> Vec<String> {
    vec!["Player".into()]
}
fn context() -> PlayerContext {
    context_with_rows(rows())
}
fn context_with_rows(rows: Vec<String>) -> PlayerContext {
    PlayerContext::new(
        "authored-prospect".encode_utf16().collect(),
        "/Authored/Checkpoint".into(),
        inputs(1),
        rows,
    )
    .unwrap()
}
fn checkpoint() -> PlayerCheckpoint {
    PlayerCheckpoint {
        location_cm: [100., 200., 300.],
        vitals: CharacterVitals {
            health: 100,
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
    }
}
fn snapshot() -> WorldSnapshot {
    WorldSnapshot {
        schema_version: SNAPSHOT_SCHEMA_PLAYERS,
        native_players: Some(PlayerSnapshot::empty(context())),
        entities: vec![EntityRecord {
            door: None,
            id: DomainId(42),
            position: Position([1., 2., 3.]),
        }],
        ..Default::default()
    }
}
fn registry() -> PlayerRegistry {
    PlayerRegistry::new(PlayerSnapshot::empty(context()), &context(), 64).unwrap()
}

pub(super) fn reopen_after_worker_drop(path: &Path) -> SnapshotStore {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match SnapshotStore::open_existing(path) {
            Ok(store) => break store,
            Err(error) => {
                let contention = error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|error| error.kind() == std::io::ErrorKind::WouldBlock);
                assert!(
                    contention && Instant::now() < deadline,
                    "reopen failed: {error:#}"
                );
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
}

#[test]
fn checkpoint_survives_capture_teardown_independence_and_same_generation_reload() {
    let key = PlayerKey::new(123456789, 3).unwrap();
    let location = [123.456_789_012_345_67, 500., 600.];
    let mut app = build_app(&ServerConfig::default(), &snapshot()).unwrap();
    install(app.world_mut(), &context(), 2).unwrap();
    {
        let mut players = app.world_mut().resource_mut::<PlayerRegistry>();
        let initial = players.reserve(key, 1, checkpoint()).unwrap();
        assert!(initial.is_new);
        assert_eq!(players.snapshot().len(), 0);
        players.activate(1).unwrap();
        let mut next = checkpoint();
        next.vitals.health = 37;
        next.location_cm = location;
        assert_eq!(players.edit(key, 1, next).unwrap().revision, 2);
        players.detach(1);
    }
    let state = capture(app.world_mut()).unwrap();
    let directory = tempfile::tempdir().unwrap();
    {
        let mut store = SnapshotStore::open(directory.path()).unwrap();
        assert_eq!(store.save(&state).unwrap().generation, 1);
    }
    let store = SnapshotStore::open_existing(directory.path()).unwrap();
    let loaded = store.load().unwrap().unwrap().snapshot;
    assert_eq!(loaded.entities, state.entities);
    assert_eq!(loaded.native_players, state.native_players);
    let mut app = build_app(&ServerConfig::default(), &loaded).unwrap();
    let mut players = app.world_mut().resource_mut::<PlayerRegistry>();
    let restored = players.reserve(key, 1, checkpoint()).unwrap();
    assert!(!restored.is_new);
    assert_eq!(restored.revision, 2);
    assert_eq!(restored.checkpoint.vitals.health, 37);
    assert_eq!(restored.checkpoint.location_cm, location);
}

#[test]
fn same_account_slots_keep_distinct_checkpoints_after_leave_and_reverse_reselect() {
    let account = 123456789;
    let first_key = PlayerKey::new(account, 0).unwrap();
    let second_key = PlayerKey::new(account, 3).unwrap();
    let mut first_saved = checkpoint();
    first_saved.location_cm = [400., 500., 600.];
    first_saved.vitals.health = 37;
    first_saved.vitals.water = 46;
    let mut second_saved = checkpoint();
    second_saved.location_cm = [-700., 800., 900.];
    second_saved.vitals.health = 73;
    second_saved.vitals.water = 64;

    let mut app = build_app(&ServerConfig::default(), &snapshot()).unwrap();
    install(app.world_mut(), &context(), 2).unwrap();
    let (first_id, second_id) = {
        let mut players = app.world_mut().resource_mut::<PlayerRegistry>();
        let first = players.reserve(first_key, 1, checkpoint()).unwrap();
        let second = players.reserve(second_key, 2, second_saved).unwrap();
        players.activate(1).unwrap();
        players.activate(2).unwrap();
        assert_ne!(first.player_id, second.player_id);
        (first.player_id, second.player_id)
    };
    let first_expected = PlayerProjection {
        player_id: first_id,
        revision: 2,
        checkpoint: first_saved,
        is_new: false,
    };
    let second_expected = PlayerProjection {
        player_id: second_id,
        revision: 1,
        checkpoint: second_saved,
        is_new: false,
    };

    let directory = tempfile::tempdir().unwrap();
    let mut writer =
        CheckpointWriter::spawn(SnapshotStore::open(directory.path()).unwrap()).unwrap();
    writer.submit(app.world_mut()).unwrap();
    let before_leave = writer
        .finish_before(app.world_mut(), Instant::now() + Duration::from_secs(5))
        .unwrap()
        .unwrap();

    let pending = {
        let mut players = app.world_mut().resource_mut::<PlayerRegistry>();
        assert_eq!(
            players.edit(first_key, 1, first_saved).unwrap(),
            first_expected
        );
        let pending = players
            .request_leave(
                first_key,
                1,
                first_expected.revision,
                Instant::now(),
                Duration::from_secs(30),
            )
            .unwrap();
        assert_eq!(pending.phase, LeavePhase::Pending);
        assert_eq!(pending.revision, first_expected.revision);
        assert!(!players.is_activated(1));
        assert!(players.is_activated(2));
        pending
    };
    let expected = capture(app.world_mut()).unwrap();
    writer.submit(app.world_mut()).unwrap();
    let receipt = writer
        .finish_before(app.world_mut(), Instant::now() + Duration::from_secs(5))
        .unwrap()
        .unwrap();
    assert!(receipt.generation > before_leave.generation);
    assert_eq!(receipt.tick, expected.tick);
    {
        let mut players = app.world_mut().resource_mut::<PlayerRegistry>();
        assert_eq!(
            players.leave_status(first_key, 1),
            Some(LeaveStatus {
                phase: LeavePhase::Durable {
                    generation: receipt.generation,
                    tick: receipt.tick,
                },
                ..pending
            })
        );
        assert!(players.leave_status(second_key, 2).is_none());
        assert!(players.detach(1));
        players.settle_leave(first_key, 1).unwrap();
    }
    drop(writer);
    drop(app);

    // The worker releases the store lock asynchronously after its sender drops.
    let store = reopen_after_worker_drop(directory.path());
    let loaded = store.load().unwrap().unwrap();
    assert_eq!(loaded.selected_generation, receipt.generation);
    assert!(!loaded.recovered_previous);
    let saved = loaded.snapshot.native_players.as_ref().unwrap();
    assert_eq!(saved.len(), 2);
    assert_eq!(saved.projection(first_key), Some(first_expected));
    assert_eq!(saved.projection(second_key), Some(second_expected));
    assert_eq!(loaded.snapshot, expected);

    let mut reopened = build_app(&ServerConfig::default(), &loaded.snapshot).unwrap();
    let mut players = reopened.world_mut().resource_mut::<PlayerRegistry>();
    // Use the other slot's checkpoint as the seed to detect fallback to it.
    for (key, epoch, initial, expected) in [
        (second_key, 1, first_saved, second_expected),
        (first_key, 2, second_saved, first_expected),
    ] {
        assert_eq!(players.reserve(key, epoch, initial).unwrap(), expected);
        assert_eq!(players.activate(epoch).unwrap(), expected);
    }
}

#[test]
fn pending_leave_rejects_checkpoint_edit_without_mutating_authoritative_snapshot() {
    let key = PlayerKey::new(1, 0).unwrap();
    let mut players = registry();
    let initial = players.reserve(key, 1, checkpoint()).unwrap();
    players.activate(1).unwrap();
    let pending = players
        .request_leave(
            key,
            1,
            initial.revision,
            Instant::now(),
            Duration::from_secs(30),
        )
        .unwrap();
    assert_eq!(pending.phase, LeavePhase::Pending);

    let before = players.snapshot();
    let mut changed = checkpoint();
    changed.location_cm = [700.0, 800.0, 900.0];
    assert_eq!(
        players.edit(key, initial.revision, changed),
        Err(PlayerError::Conflict)
    );
    assert_eq!(players.snapshot(), before);
    assert_eq!(players.leave_status(key, 1), Some(pending));
}

#[test]
fn atomic_revisions_reservations_and_epoch_conflicts_preserve_records() {
    let key = PlayerKey::new(1, 0).unwrap();
    let mut players = registry();
    let first = players.reserve(key, 1, checkpoint()).unwrap();
    assert_eq!(players.reserve(key, 1, checkpoint()).unwrap(), first);
    assert_eq!(
        players.reserve(key, 2, checkpoint()),
        Err(PlayerError::Conflict)
    );
    players.activate(1).unwrap();
    let before = players.snapshot();
    let mut bad = checkpoint();
    bad.vitals.health = 101;
    assert_eq!(players.edit(key, 1, bad), Err(PlayerError::InvalidState));
    assert_eq!(
        players.edit(key, 0, checkpoint()),
        Err(PlayerError::StaleRevision)
    );
    let mut changed = checkpoint();
    changed.vitals.max_health = 200;
    assert_eq!(
        players.edit(key, 1, changed),
        Err(PlayerError::InvalidContext)
    );
    assert_eq!(players.snapshot(), before);
    players.detach(1);
    assert_eq!(
        players.reserve(key, 1, checkpoint()),
        Err(PlayerError::Conflict)
    );
    let restored = players.reserve(key, 2, checkpoint()).unwrap();
    assert_eq!(restored.player_id, first.player_id);
    assert!(!players.cancel(1));
    assert_eq!(players.projection(2).unwrap().revision, 1);
}

#[test]
fn per_account_limit_counts_pending_and_cancelled_ids_are_never_reused() {
    let mut players = registry();
    let first = players
        .reserve(PlayerKey::new(1, 0).unwrap(), 1, checkpoint())
        .unwrap();
    players.cancel(1);
    for slot in 0..MAX_PLAYERS_PER_ACCOUNT {
        players
            .reserve(
                PlayerKey::new(1, slot as i32).unwrap(),
                slot as u64 + 2,
                checkpoint(),
            )
            .unwrap();
        players.activate(slot as u64 + 2).unwrap();
        players.detach(slot as u64 + 2);
    }
    let before = players.snapshot();
    assert_eq!(
        players.reserve(PlayerKey::new(1, 64).unwrap(), 100, checkpoint()),
        Err(PlayerError::Limit)
    );
    assert_eq!(players.snapshot(), before);
    let next = players
        .reserve(PlayerKey::new(2, 0).unwrap(), 101, checkpoint())
        .unwrap();
    assert!(next.player_id > first.player_id);
    assert!(
        players
            .reserve(PlayerKey::new(2, 1).unwrap(), 102, checkpoint())
            .is_ok()
    );
}

#[test]
fn capture_refuses_missing_or_unexpected_registry_instead_of_downgrading() {
    let mut app = build_app(&ServerConfig::default(), &snapshot()).unwrap();
    app.world_mut().remove_resource::<PlayerRegistry>();
    assert!(capture(app.world_mut()).is_err());
    let mut app = build_app(&ServerConfig::default(), &WorldSnapshot::default()).unwrap();
    app.insert_resource(registry());
    assert!(capture(app.world_mut()).is_err());
    assert!(install(app.world_mut(), &context(), 0).is_err());
}

#[test]
fn legacy_schemas_reject_present_checkpoint_field_even_null() {
    let private = serde_json::to_value(PlayerSnapshot::empty(context())).unwrap();
    for schema in 1..=12 {
        for value in [serde_json::Value::Null, private.clone()] {
            let input = serde_json::json!({"schema_version":schema,"tick":0,"entities":[],"native_players":value});
            assert!(serde_json::from_value::<WorldSnapshot>(input).is_err());
        }
    }
    let legacy = WorldSnapshot {
        native_players: Some(PlayerSnapshot::empty(context())),
        ..Default::default()
    };
    assert!(legacy.validate().is_err());
}

#[test]
fn malformed_identity_duplicate_records_and_diagnostics_are_private() {
    let key = PlayerKey::new(123456789, 3).unwrap();
    let mut players = registry();
    players.reserve(key, 1, checkpoint()).unwrap();
    players.activate(1).unwrap();
    let good = serde_json::to_value(players.snapshot()).unwrap();
    for field in ["account", "slot", "id", "revision"] {
        let mut bad = good.clone();
        bad["records"][0][field] = serde_json::json!("SECRET_PLAYER_SENTINEL");
        let error = serde_json::from_value::<PlayerSnapshot>(bad)
            .unwrap_err()
            .to_string();
        assert!(!error.contains("SECRET_PLAYER_SENTINEL"));
    }
    let mut duplicate = good.clone();
    let record = duplicate["records"][0].clone();
    duplicate["records"].as_array_mut().unwrap().push(record);
    assert!(serde_json::from_value::<PlayerSnapshot>(duplicate).is_err());
    for field in ["id", "revision"] {
        let mut bad = good.clone();
        bad["records"][0][field] = serde_json::json!(0);
        assert!(serde_json::from_value::<PlayerSnapshot>(bad).is_err());
    }
    assert!(!format!("{key:?} {:?} {:?}", players, players.snapshot()).contains("123456789"));
    assert!(PlayerKey::new(0, 0).is_err());
    assert!(PlayerKey::new(1, -1).is_err());
}

#[test]
fn worker_receipt_does_not_ack_later_in_memory_revision() {
    let key = PlayerKey::new(1, 0).unwrap();
    let mut players = registry();
    players.reserve(key, 1, checkpoint()).unwrap();
    players.activate(1).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let store = SnapshotStore::open(directory.path()).unwrap();
    let mut worker = SaveWorker::spawn(store).unwrap();
    let mut first = snapshot();
    first.native_players = Some(players.snapshot());
    worker.submit(first).unwrap();
    let mut next = checkpoint();
    next.vitals.health = 37;
    players.edit(key, 1, next).unwrap();
    let receipt = worker
        .finish_before(Instant::now() + Duration::from_secs(5))
        .unwrap()
        .unwrap();
    assert_eq!(receipt.generation, 1);
    // Inspect the exact committed generation while the worker retains its store lock.
    let old: WorldSnapshot =
        serde_json::from_slice(&std::fs::read(directory.path().join("snapshot-1.json")).unwrap())
            .unwrap();
    assert_eq!(
        old.native_players
            .unwrap()
            .projection(key)
            .unwrap()
            .revision,
        1
    );
    let mut second = snapshot();
    second.native_players = Some(players.snapshot());
    worker.submit(second).unwrap();
    worker
        .finish_before(Instant::now() + Duration::from_secs(5))
        .unwrap()
        .unwrap();
    let next: WorldSnapshot =
        serde_json::from_slice(&std::fs::read(directory.path().join("snapshot-2.json")).unwrap())
            .unwrap();
    assert_eq!(
        next.native_players
            .unwrap()
            .projection(key)
            .unwrap()
            .revision,
        2
    );
}

#[test]
fn current_release_player_checkpoint_reopens_after_worker_drop() {
    let release_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let release = ReleaseProfile::load(&release_path).unwrap();
    let context = context();
    let key = PlayerKey::new(987654321, 2).unwrap();
    let mut players = PlayerRegistry::new(
        PlayerSnapshot::fresh(context.clone(), &release.pin).unwrap(),
        &context,
        64,
    )
    .unwrap();
    players.reserve(key, 1, checkpoint()).unwrap();
    players.activate(1).unwrap();
    let mut changed = checkpoint();
    changed.location_cm = [-700., 800., 900.];
    changed.vitals.health = 41;
    players.edit(key, 1, changed).unwrap();
    let expected_players = players.snapshot();
    let expected_bytes = serde_json::to_vec(&expected_players).unwrap();

    let mut state = snapshot();
    state.native_players = Some(expected_players);
    let directory = tempfile::tempdir().unwrap();
    let mut worker = SaveWorker::spawn(SnapshotStore::open(directory.path()).unwrap()).unwrap();
    worker.submit(state).unwrap();
    let receipt = worker
        .finish_before(Instant::now() + Duration::from_secs(5))
        .unwrap()
        .unwrap();
    assert_eq!(receipt.generation, 1);
    // The checkpoint is usable immediately after its durable receipt. A later
    // clean save is not required after the worker drops.
    drop(worker);

    let store = reopen_after_worker_drop(directory.path());
    let loaded = store.load().unwrap().unwrap();
    assert_eq!(loaded.selected_generation, receipt.generation);
    assert!(!loaded.recovered_previous);
    let mut restored = loaded.snapshot.native_players.unwrap();
    assert_eq!(serde_json::to_vec(&restored).unwrap(), expected_bytes);
    assert_eq!(
        restored.open(&context, &release.pin).unwrap(),
        Some(release.pin)
    );
    assert_eq!(restored.projection(key).unwrap().checkpoint, changed);
}

#[test]
fn total_bound_and_id_revision_exhaustion_are_atomic() {
    let key = PlayerKey::new(1, 0).unwrap();
    let mut players = registry();
    players.reserve(key, 1, checkpoint()).unwrap();
    players.activate(1).unwrap();
    let seed = serde_json::to_value(players.snapshot()).unwrap();
    let mut full = seed.clone();
    let records = (0..4096u64)
        .map(|index| {
            let mut record = seed["records"][0].clone();
            record["account"] = serde_json::json!(index + 1);
            record["id"] = serde_json::json!(index + 1);
            record
        })
        .collect::<Vec<_>>();
    full["high_water"] = serde_json::json!(4096);
    full["records"] = serde_json::json!(records);
    let snapshot = serde_json::from_value::<PlayerSnapshot>(full.clone()).unwrap();
    let mut registry = PlayerRegistry::new(snapshot.clone(), &context(), 64).unwrap();
    assert_eq!(
        registry.reserve(PlayerKey::new(5000, 0).unwrap(), 1, checkpoint()),
        Err(PlayerError::Limit)
    );
    assert_eq!(registry.snapshot(), snapshot);
    let duplicate = full["records"][0].clone();
    full["records"].as_array_mut().unwrap().push(duplicate);
    assert!(serde_json::from_value::<PlayerSnapshot>(full).is_err());
    let mut exhausted = seed.clone();
    exhausted["high_water"] = serde_json::json!(u64::MAX);
    let state = serde_json::from_value::<PlayerSnapshot>(exhausted).unwrap();
    let mut registry = PlayerRegistry::new(state.clone(), &context(), 64).unwrap();
    assert_eq!(
        registry.reserve(PlayerKey::new(2, 0).unwrap(), 1, checkpoint()),
        Err(PlayerError::Exhausted)
    );
    assert_eq!(registry.snapshot(), state);
    let mut exhausted = seed;
    exhausted["records"][0]["revision"] = serde_json::json!(u64::MAX);
    let state = serde_json::from_value::<PlayerSnapshot>(exhausted).unwrap();
    let mut registry = PlayerRegistry::new(state.clone(), &context(), 64).unwrap();
    assert_eq!(
        registry.edit(key, u64::MAX, checkpoint()),
        Err(PlayerError::Exhausted)
    );
    assert_eq!(registry.snapshot(), state);
}

#[test]
fn live_limit_context_and_checkpoint_bounds_refuse_without_state_changes() {
    let empty = PlayerSnapshot::empty(context());
    let mut players = PlayerRegistry::new(empty, &context(), 1).unwrap();
    players
        .reserve(PlayerKey::new(1, 0).unwrap(), 1, checkpoint())
        .unwrap();
    let before = players.snapshot();
    assert_eq!(
        players.reserve(PlayerKey::new(2, 0).unwrap(), 2, checkpoint()),
        Err(PlayerError::Limit)
    );
    assert_eq!(players.snapshot(), before);
    players.cancel(1);
    let mut invalid = checkpoint();
    invalid.location_cm[0] = f64::NAN;
    assert_eq!(
        players.reserve(PlayerKey::new(2, 0).unwrap(), 2, invalid),
        Err(PlayerError::InvalidState)
    );
    assert_eq!(players.snapshot(), before);
    let mut biome = checkpoint();
    biome.vitals.biome_row = 1;
    let mut growth = checkpoint();
    growth.vitals.growth_row = 1;
    for unstorable in [biome, growth] {
        assert_eq!(
            players.reserve(PlayerKey::new(2, 0).unwrap(), 3, unstorable),
            Err(PlayerError::InvalidState)
        );
    }
    assert_eq!(players.snapshot(), before);
    let changed = PlayerContext::new(vec![65], "/Other/Map".into(), inputs(2), rows()).unwrap();
    assert!(matches!(
        PlayerRegistry::new(before, &changed, 1),
        Err(PlayerError::InvalidContext)
    ));
    assert!(PlayerContext::new(vec![0xd800], "/Other/Map".into(), inputs(2), rows()).is_err());
    assert!(PlayerContext::new(vec![65], "/Other/Map".into(), inputs(0), rows()).is_err());
}

#[test]
fn reservation_epochs_follow_readiness_not_connection_creation_order() {
    let mut players = registry();
    // Connection created second becomes ready first; registry epochs follow readiness.
    let second_connection_key = PlayerKey::new(2, 0).unwrap();
    let first_connection_key = PlayerKey::new(1, 0).unwrap();
    players
        .reserve(second_connection_key, 1, checkpoint())
        .unwrap();
    players
        .reserve(first_connection_key, 2, checkpoint())
        .unwrap();
    players.activate(2).unwrap();
    players.activate(1).unwrap();
    assert_eq!(players.snapshot().len(), 2);
    players.detach(1);
    players.detach(2);
    assert_eq!(
        players.reserve(second_connection_key, 1, checkpoint()),
        Err(PlayerError::Conflict)
    );
    assert!(
        players
            .reserve(second_connection_key, 3, checkpoint())
            .is_ok()
    );
}

#[test]
fn programmatic_context_rejects_spare_capacity_and_unbounded_rows_before_copying() {
    let mut prospect = Vec::with_capacity(100_000);
    prospect.push(65);
    assert!(matches!(
        PlayerContext::new(prospect, "/Authored/Map".into(), inputs(1), rows()),
        Err(PlayerError::Limit)
    ));
    let mut map = String::with_capacity(100_000);
    map.push_str("/Authored/Map");
    assert!(matches!(
        PlayerContext::new(vec![65], map, inputs(1), rows()),
        Err(PlayerError::Limit)
    ));
    let new = |rows| PlayerContext::new(vec![65], "/Authored/Map".into(), inputs(1), rows);
    assert!(matches!(
        new(vec!["A".repeat(1025)]),
        Err(PlayerError::Limit)
    ));
    assert!(matches!(
        new((0..65_537).map(|row| row.to_string()).collect()),
        Err(PlayerError::Limit)
    ));
    // A duplicate or empty name could not resolve back to one row.
    for invalid in [vec!["Player".into(), "Player".into()], vec![String::new()]] {
        assert!(matches!(new(invalid), Err(PlayerError::InvalidContext)));
    }
}

#[test]
fn installed_row_refusal_names_the_table_and_the_defect() {
    let refusal = |rows: Vec<String>| check_installed_growth_rows(&rows).unwrap_err();
    for (rows, defect, reason) in [
        (
            vec!["Player".into(), "Player".into()],
            RowsDefect::Duplicate("Player".into()),
            "row name \"Player\" appears more than once",
        ),
        (
            vec!["Player".into(), String::new()],
            RowsDefect::EmptyName(1),
            "row 1 has an empty name",
        ),
        (
            vec!["Player".into(), "A".repeat(1025)],
            RowsDefect::LongName(1),
            "the name of row 1 exceeds 1024 bytes",
        ),
        (
            (0..65_537).map(|row| row.to_string()).collect(),
            RowsDefect::TooMany(65_537),
            "it has 65537 rows, over the 65536-row limit",
        ),
    ] {
        let refused = refusal(rows);
        assert_eq!(
            refused,
            InstalledRowsRefusal {
                table: "D_CharacterGrowth",
                defect,
            }
        );
        assert_eq!(
            refused.to_string(),
            format!(
                "installed game data table D_CharacterGrowth cannot back player checkpoints: {reason}; checkpoints store rows by name, so names must be non-empty, unique and bounded"
            )
        );
    }
    check_installed_growth_rows(&rows()).unwrap();
}

#[test]
fn current_release_is_validated_provenance_and_never_part_of_the_binding() {
    let mut release = ReleasePin {
        app_id: 2089300,
        build_id: 7,
        project_version: "authored".into(),
        network_checksum: network_checksum("authored"),
    };
    let fresh = PlayerSnapshot::fresh(context(), &release).unwrap();
    assert_eq!(fresh.written_under(), Some(&release));
    // Same binding under any release: the registry accepts it unchanged.
    PlayerRegistry::new(fresh, &context(), 1).unwrap();
    // The release being recorded now must be valid; stored provenance need not
    // be (stored_provenance_never_makes_a_store_unreadable).
    release.project_version = "A".repeat(513);
    release.network_checksum = network_checksum(&release.project_version);
    assert_eq!(
        PlayerSnapshot::fresh(context(), &release).err(),
        Some(PlayerError::InvalidContext)
    );
}

#[test]
fn stored_provenance_never_makes_a_store_unreadable() {
    let release = ReleasePin {
        app_id: 2089300,
        build_id: 7,
        project_version: "authored".into(),
        network_checksum: network_checksum("authored"),
    };
    let mut players = PlayerRegistry::new(
        PlayerSnapshot::fresh(context(), &release).unwrap(),
        &context(),
        64,
    )
    .unwrap();
    let key = PlayerKey::new(1, 0).unwrap();
    let mut edited = checkpoint();
    edited.vitals.health = 37;
    players.reserve(key, 1, edited).unwrap();
    players.activate(1).unwrap();
    let mut stored = serde_json::to_value(players.snapshot()).unwrap();
    // Provenance inconsistent with today's formula and constants: a checksum
    // that does not match its version, another app id and build zero.
    stored["written_under"] = serde_json::json!({
        "app_id": 1,
        "build_id": 0,
        "project_version": "9.9.999",
        "network_checksum": network_checksum("authored"),
    });
    let mut snapshot = serde_json::from_value::<PlayerSnapshot>(stored).unwrap();
    let previous = snapshot.open(&context(), &release).unwrap().unwrap();
    assert_eq!(
        (
            previous.app_id,
            previous.build_id,
            previous.project_version.as_str()
        ),
        (1, 0, "9.9.999")
    );
    assert_eq!(snapshot.written_under(), Some(&release));
    assert_eq!(snapshot, players.snapshot());
    let projection = snapshot.projection(key).unwrap();
    assert_eq!(projection.checkpoint, edited);
    assert_eq!(projection, players.snapshot().projection(key).unwrap());
}

#[test]
fn active_release_reopens_prior_fixture_provenance_without_changing_checkpoint_bytes() {
    let prior = ReleaseProfile::fixture("3.0.36").pin;
    let active_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let active = ReleaseProfile::load(&active_path).unwrap().pin;
    assert_ne!(prior, active);
    let key = PlayerKey::new(1, 0).unwrap();
    let mut players = PlayerRegistry::new(
        PlayerSnapshot::fresh(context(), &prior).unwrap(),
        &context(),
        64,
    )
    .unwrap();
    players.reserve(key, 1, checkpoint()).unwrap();
    players.activate(1).unwrap();
    let serialized = serde_json::to_vec(&players.snapshot()).unwrap();
    let before: serde_json::Value = serde_json::from_slice(&serialized).unwrap();
    let before_state = serde_json::to_vec(&serde_json::json!({
        "high_water": before["high_water"],
        "records": before["records"],
    }))
    .unwrap();

    let mut reopened = serde_json::from_slice::<PlayerSnapshot>(&serialized).unwrap();
    let previous = reopened.open(&context(), &active).unwrap().unwrap();
    assert_eq!(previous, prior);
    assert_eq!(reopened.written_under(), Some(&active));
    let after = serde_json::to_value(&reopened).unwrap();
    let after_state = serde_json::to_vec(&serde_json::json!({
        "high_water": after["high_water"],
        "records": after["records"],
    }))
    .unwrap();
    assert_eq!(after_state, before_state);
}

#[test]
fn current_release_player_snapshot_recovers_previous_generation_without_fallback() {
    let release_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let release = ReleaseProfile::load(&release_path).unwrap().pin;
    let context = context();
    let key = PlayerKey::new(1, 0).unwrap();
    let mut players = PlayerRegistry::new(
        PlayerSnapshot::fresh(context.clone(), &release).unwrap(),
        &context,
        64,
    )
    .unwrap();
    players.reserve(key, 1, checkpoint()).unwrap();
    players.activate(1).unwrap();

    let snapshot = |players: PlayerSnapshot| WorldSnapshot {
        schema_version: SNAPSHOT_SCHEMA_PLAYERS,
        native_players: Some(players),
        entities: vec![EntityRecord {
            door: None,
            id: DomainId(42),
            position: Position([1., 2., 3.]),
        }],
        ..Default::default()
    };
    let directory = tempfile::tempdir().unwrap();
    let mut store = SnapshotStore::open(directory.path()).unwrap();
    let first = snapshot(players.snapshot());
    store.save(&first).unwrap();
    let mut changed = checkpoint();
    changed.vitals.health = 37;
    players.edit(key, 1, changed).unwrap();
    let second = snapshot(players.snapshot());
    assert_ne!(first, second);
    store.save(&second).unwrap();

    fs::write(directory.path().join("snapshot-2.json"), b"partial").unwrap();
    let loaded = store.load().unwrap().unwrap();
    assert!(loaded.recovered_previous);
    assert_eq!(loaded.snapshot, first);
    assert_eq!(
        loaded
            .snapshot
            .native_players
            .as_ref()
            .and_then(PlayerSnapshot::written_under),
        Some(&release)
    );
    assert_eq!(
        fs::read(directory.path().join("snapshot-2.json")).unwrap(),
        b"partial"
    );
}

#[test]
fn stored_row_moved_past_the_row_handle_range_refuses_instead_of_truncating() {
    let mut players = registry();
    players
        .reserve(PlayerKey::new(1, 0).unwrap(), 1, checkpoint())
        .unwrap();
    players.activate(1).unwrap();
    let stored =
        serde_json::from_value::<PlayerSnapshot>(serde_json::to_value(players.snapshot()).unwrap())
            .unwrap();
    let mut moved = (0..300)
        .map(|row| format!("Inserted_{row}"))
        .collect::<Vec<_>>();
    moved.push("Player".into());
    let release = ReleasePin {
        app_id: 2089300,
        build_id: 7,
        project_version: "authored".into(),
        network_checksum: network_checksum("authored"),
    };
    let mut snapshot = stored.clone();
    assert_eq!(
        snapshot.open(&context_with_rows(moved), &release),
        Err(StoreRefusal::RowOutOfRange {
            table: "D_CharacterGrowth",
            row: "Player".into(),
            index: 300,
        })
    );
    assert_eq!(snapshot, stored);
    // The same store opens where the row stays representable.
    snapshot.open(&context(), &release).unwrap();
}
