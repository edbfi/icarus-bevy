use super::*;
use crate::{
    config::ServerConfig,
    native_player_runtime::consumption_tests::{attach, registry},
    simulation::{SNAPSHOT_SCHEMA_PLAYERS, SimulationClock, build_app},
};
use bevy::{prelude::App, time::TimeUpdateStrategy};

fn key(account: u64) -> PlayerKey {
    PlayerKey::new(account, 3).unwrap()
}
fn app() -> App {
    let mut registry = registry();
    attach(&mut registry, 1, 1);
    attach(&mut registry, 2, 2);
    let snapshot = WorldSnapshot {
        schema_version: SNAPSHOT_SCHEMA_PLAYERS,
        native_players: Some(registry.snapshot()),
        ..Default::default()
    };
    let mut app = build_app(&ServerConfig::default(), &snapshot).unwrap();
    app.insert_resource(registry);
    app
}
fn request(app: &mut App, account: u64, epoch: u64) -> LeaveStatus {
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    let revision = registry.projection(epoch).unwrap().revision;
    registry
        .request_leave(key(account), epoch, revision, Instant::now(), MAX_ATTEMPT)
        .unwrap()
}
fn phase(app: &App, account: u64, epoch: u64) -> LeavePhase {
    app.world()
        .resource::<PlayerRegistry>()
        .leave_status(key(account), epoch)
        .unwrap()
        .phase
}
fn writer() -> (tempfile::TempDir, CheckpointWriter) {
    let directory = tempfile::tempdir().unwrap();
    let writer = CheckpointWriter::spawn(SnapshotStore::open(directory.path()).unwrap()).unwrap();
    (directory, writer)
}
fn finish(writer: &mut CheckpointWriter, app: &mut App) -> SaveReceipt {
    writer
        .finish_before(app.world_mut(), Instant::now() + Duration::from_secs(5))
        .unwrap()
        .unwrap()
}

fn reopen_after_writer(writer: CheckpointWriter, directory: &tempfile::TempDir) -> SnapshotStore {
    drop(writer);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match SnapshotStore::open_existing(directory.path()) {
            Ok(store) => break store,
            Err(_) if Instant::now() < deadline => std::thread::yield_now(),
            Err(error) => panic!("writer did not exit: {error:#}"),
        }
    }
}

#[test]
fn operator_cannot_borrow_a_reversible_controller_cutoff() {
    let mut app = app();
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    registry.request_controller_leave(key(1), 1).unwrap();
    let revision = registry.projection(1).unwrap().revision;
    assert_eq!(
        registry.request_leave(key(1), 1, revision, Instant::now(), MAX_ATTEMPT),
        Err(PlayerError::Conflict)
    );
    registry.expire_leaves(Instant::now() + MAX_ATTEMPT);
    assert_eq!(
        registry.retry_leave(key(1), 1, Instant::now(), MAX_ATTEMPT),
        Err(PlayerError::Conflict)
    );
    assert!(registry.resume_controller_leave(key(1), 1));
}

#[test]
fn detached_controller_keeps_the_cutoff_on_either_side_of_expiry() {
    let mut app = app();
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    for epoch in [1, 2] {
        registry
            .request_controller_leave(key(epoch), epoch)
            .unwrap();
    }
    let before = registry.snapshot();
    registry
        .consume_activated(ConsumptionRates::new(1, 1, 1).unwrap())
        .unwrap();
    assert!(registry.detach(2));
    registry.expire_leaves(Instant::now() + MAX_ATTEMPT);
    assert!(registry.cancel(1));
    assert_eq!(registry.snapshot(), before);
    for epoch in [1, 2] {
        assert_eq!(
            registry.leave_status(key(epoch), epoch).unwrap().phase,
            LeavePhase::Failed(LeaveFailure::Deadline)
        );
    }
    registry
        .retry_leave(key(2), 2, Instant::now(), MAX_ATTEMPT)
        .unwrap();
    assert!(registry.checkpoint_save_needed(Instant::now()));
}

#[test]
fn detached_controller_recovers_on_a_periodic_save_while_an_operator_waits() {
    let mut app = app();
    let (directory, mut writer) = writer();
    writer.submit(app.world_mut()).unwrap();
    let seed = finish(&mut writer, &mut app);
    let blocked = directory
        .path()
        .join(format!("snapshot-{}.json", seed.generation + 1));
    std::fs::create_dir(&blocked).unwrap();
    request(&mut app, 2, 2);
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    let initial = registry.projection(1).unwrap();
    let mut checkpoint = initial.checkpoint;
    checkpoint.location_cm = [12.5, -81., 47.];
    checkpoint.vitals.health = 37;
    let frozen = registry.edit(key(1), initial.revision, checkpoint).unwrap();
    registry.request_controller_leave(key(1), 1).unwrap();
    writer.submit_autosave(app.world_mut()).unwrap();
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    for epoch in [1, 2] {
        assert!(registry.detach(epoch));
    }
    let blocked_return = |app: &mut App| {
        let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
        assert_eq!(registry.settle_detached_durable_leaves(), 0);
        assert_eq!(
            registry.reserve(key(1), 3, initial.checkpoint),
            Err(PlayerError::Conflict)
        );
    };
    blocked_return(&mut app);
    let failure = writer
        .settle_before(app.world_mut(), Instant::now() + Duration::from_secs(5))
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(failure.to_string(), "publish snapshot file");
    blocked_return(&mut app);
    assert_eq!(
        app.world()
            .resource::<PlayerRegistry>()
            .leave_counts()
            .storage_failed,
        2
    );
    std::fs::remove_dir(blocked).unwrap();
    // The failed save never replaced the previous generation.
    let store = reopen_after_writer(writer, &directory);
    let old = store.load_current().unwrap().snapshot;
    assert_eq!(
        old.native_players
            .unwrap()
            .projection(key(1))
            .unwrap()
            .checkpoint,
        initial.checkpoint
    );
    let mut writer = CheckpointWriter::spawn(store).unwrap();
    // A periodic submission may precede the next prompt retry.
    writer.submit_autosave(app.world_mut()).unwrap();
    blocked_return(&mut app);
    let recovered = finish(&mut writer, &mut app);
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    assert_eq!(registry.settle_detached_durable_leaves(), 1);
    assert_eq!(
        registry.reserve(key(1), 3, initial.checkpoint).unwrap(),
        frozen
    );
    assert_eq!(registry.activate(3).unwrap(), frozen);
    assert_eq!(
        registry.leave_counts().last_durable.unwrap().generation,
        recovered.generation
    );
    assert!(!registry.checkpoint_save_needed(Instant::now() + MAX_ATTEMPT));
    assert_eq!(
        registry.reserve(key(2), 4, initial.checkpoint),
        Err(PlayerError::Conflict)
    );
    registry
        .retry_leave(key(2), 2, Instant::now(), MAX_ATTEMPT)
        .unwrap();
    assert_eq!(registry.leave_counts().retries_accepted, 2);
    writer.submit_autosave(app.world_mut()).unwrap();
    finish(&mut writer, &mut app);
    assert_eq!(
        app.world_mut()
            .resource_mut::<PlayerRegistry>()
            .settle_detached_durable_leaves(),
        1
    );
}

#[test]
fn attached_controller_failure_waits_for_the_player_during_an_unrelated_save() {
    let mut app = app();
    let (_directory, mut writer) = writer();
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    registry.request_controller_leave(key(1), 1).unwrap();
    let expired = registry.leaves[&key(1)].deadline;
    registry.expire_leaves(expired);
    let failed = registry.leave_status(key(1), 1).unwrap();
    assert_eq!(failed.phase, LeavePhase::Failed(LeaveFailure::Deadline));
    assert!(!registry.checkpoint_save_needed(expired + CHECKPOINT_RETRY_INTERVAL));
    request(&mut app, 2, 2);
    writer.submit_autosave(app.world_mut()).unwrap();
    finish(&mut writer, &mut app);
    assert!(matches!(phase(&app, 2, 2), LeavePhase::Durable { .. }));
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    assert_eq!(registry.leave_status(key(1), 1), Some(failed));
    assert_eq!(registry.leave_counts().retries_accepted, 0);
    assert!(registry.resume_controller_leave(key(1), 1));
}

#[test]
fn detached_controller_refused_capture_keeps_the_failure_until_a_complete_snapshot() {
    let mut app = app();
    let (_directory, mut writer) = writer();
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    registry.request_controller_leave(key(1), 1).unwrap();
    assert!(registry.detach(1));
    let snapshot = capture(app.world_mut()).unwrap();
    let submission = Submission::capture(app.world_mut(), &snapshot).unwrap();
    let failed_at = Instant::now();
    submission.complete(app.world_mut(), Err(LeaveFailure::Storage), failed_at);
    let incomplete = app.world_mut().spawn(crate::simulation::DomainId(42)).id();
    let original = app.world().resource::<PlayerRegistry>().leaves[&key(1)].deadline;
    for now in [
        failed_at + CHECKPOINT_RETRY_INTERVAL,
        original + MAX_ATTEMPT,
    ] {
        assert!(
            app.world_mut()
                .resource_mut::<PlayerRegistry>()
                .checkpoint_save_needed(now)
        );
        assert!(
            writer
                .submit_autosave(app.world_mut())
                .unwrap_err()
                .is::<IncompleteDomainEntity>()
        );
        assert!(!writer.is_busy());
        let registry = app.world().resource::<PlayerRegistry>();
        let op = &registry.leaves[&key(1)];
        assert_eq!(op.phase, LeavePhase::Failed(LeaveFailure::Storage));
        assert_eq!(
            (op.attempt, op.deadline, op.failed_at),
            (1, original, Some(failed_at))
        );
        assert_eq!(registry.leave_counts().retries_accepted, 0);
        assert_eq!(registry.leave_counts().deadline_failed, 0);
    }
    app.world_mut().despawn(incomplete);
    writer.submit_autosave(app.world_mut()).unwrap();
    let receipt = finish(&mut writer, &mut app);
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    assert_eq!(registry.leave_counts().retries_accepted, 1);
    assert_eq!(
        registry.leave_counts().last_durable.unwrap().generation,
        receipt.generation
    );
    assert_eq!(registry.settle_detached_durable_leaves(), 1);
    assert_eq!(capture(app.world_mut()).unwrap(), snapshot);
}

#[test]
fn detached_controller_pin_mismatch_does_not_start_any_retry() {
    let mut app = app();
    let (_directory, mut writer) = writer();
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    for epoch in [1, 2] {
        registry
            .request_controller_leave(key(epoch), epoch)
            .unwrap();
        assert!(registry.detach(epoch));
    }
    registry.fail_pending(LeaveFailure::Storage);
    let before = registry.leave_counts();
    let failed_at = registry.leaves[&key(1)].failed_at;
    // The second row still validates, but differs from its cutoff. Even
    // the first player's matching record must wait for the full check.
    registry.snapshot.records[1].revision += 1;
    let error = writer.submit_autosave(app.world_mut()).unwrap_err();
    assert_eq!(
        error.to_string(),
        "leave cutoff differs from captured player record"
    );
    assert!(!writer.is_busy());
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    assert_eq!(registry.leave_counts(), before);
    for op in registry.leaves.values() {
        assert_eq!(op.phase, LeavePhase::Failed(LeaveFailure::Storage));
        assert_eq!((op.attempt, op.failed_at), (1, failed_at));
    }
    registry.snapshot.records[1].revision -= 1;
    writer.submit_autosave(app.world_mut()).unwrap();
    finish(&mut writer, &mut app);
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    assert_eq!(registry.leave_counts().retries_accepted, 2);
    assert_eq!(registry.settle_detached_durable_leaves(), 2);
}

#[test]
fn detached_controller_deadline_rejects_late_success_and_waits_for_a_new_attempt() {
    let mut app = app();
    let (_directory, mut writer) = writer();
    app.world_mut()
        .resource_mut::<PlayerRegistry>()
        .request_controller_leave(key(1), 1)
        .unwrap();
    writer.submit_autosave(app.world_mut()).unwrap();
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    assert!(registry.detach(1));
    let deadline = Instant::now();
    registry.leaves.get_mut(&key(1)).unwrap().deadline = deadline;
    registry.expire_leaves(deadline);
    let late = finish(&mut writer, &mut app);
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    assert_eq!(registry.settle_detached_durable_leaves(), 0);
    assert_eq!(registry.leave_counts().deadline_failed, 1);
    assert_eq!(registry.leave_counts().durable, 0);
    assert!(
        !registry
            .checkpoint_save_needed(deadline + CHECKPOINT_RETRY_INTERVAL - Duration::from_nanos(1))
    );
    assert!(registry.checkpoint_save_needed(deadline + CHECKPOINT_RETRY_INTERVAL));
    let start = Instant::now();
    writer.submit_autosave(app.world_mut()).unwrap();
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    let retry = &registry.leaves[&key(1)];
    assert_eq!(retry.attempt, 2);
    assert!((start + MAX_ATTEMPT..=Instant::now() + MAX_ATTEMPT).contains(&retry.deadline));
    assert_eq!(registry.settle_detached_durable_leaves(), 0);
    let fresh = finish(&mut writer, &mut app);
    assert!(fresh.generation > late.generation);
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    assert_eq!(registry.settle_detached_durable_leaves(), 1);
    assert_eq!(
        registry.leave_counts().last_durable.unwrap().generation,
        fresh.generation
    );
}

#[test]
fn detached_controller_retries_coalesce_at_capacity_and_back_off_on_repeated_failure() {
    let mut app = app();
    let (directory, mut writer) = writer();
    let blocked = directory.path().join("manifest.json");
    std::fs::create_dir(&blocked).unwrap();
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    for epoch in 1..=64 {
        if epoch > 2 {
            attach(&mut registry, epoch, epoch);
        }
        registry
            .request_controller_leave(key(epoch), epoch)
            .unwrap();
        assert!(registry.detach(epoch));
    }
    attach(&mut registry, 65, 65);
    for attempt in 1..=3 {
        writer.submit_autosave(app.world_mut()).unwrap();
        let before = Instant::now();
        writer
            .settle_before(app.world_mut(), before + Duration::from_secs(5))
            .unwrap()
            .unwrap()
            .unwrap_err();
        let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
        assert_eq!(registry.leave_counts().storage_failed, 64 * attempt);
        assert_eq!(registry.settle_detached_durable_leaves(), 0);
        assert_eq!(
            registry.request_controller_leave(key(65), 65),
            Err(PlayerError::Limit)
        );
        assert!(
            !registry.checkpoint_save_needed(
                before + CHECKPOINT_RETRY_INTERVAL - Duration::from_nanos(1)
            )
        );
        assert!(registry.checkpoint_save_needed(Instant::now() + CHECKPOINT_RETRY_INTERVAL));
    }
    std::fs::remove_dir(blocked).unwrap();
    writer.submit_autosave(app.world_mut()).unwrap();
    finish(&mut writer, &mut app);
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    assert_eq!(registry.settle_detached_durable_leaves(), 64);
    assert!(!registry.checkpoint_save_needed(Instant::now()));
    registry.request_controller_leave(key(65), 65).unwrap();
}

#[test]
fn older_inflight_equal_tick_and_duplicate_cutoff_do_not_ack_later_leave() {
    let mut app = app();
    let (_directory, mut writer) = writer();
    writer.submit(app.world_mut()).unwrap();
    let first = request(&mut app, 1, 1);
    // A duplicate returns the same status even with a different timeout.
    assert_eq!(
        app.world_mut()
            .resource_mut::<PlayerRegistry>()
            .request_leave(
                key(1),
                1,
                first.revision,
                Instant::now(),
                Duration::from_secs(1)
            )
            .unwrap(),
        first
    );
    let older = finish(&mut writer, &mut app);
    assert_eq!(phase(&app, 1, 1), LeavePhase::Pending);
    assert_eq!(
        app.world()
            .resource::<PlayerRegistry>()
            .leave_counts()
            .cutoffs_accepted,
        1
    );
    assert_eq!(
        app.world()
            .resource::<PlayerRegistry>()
            .leave_counts()
            .durable,
        0
    );
    assert!(
        app.world_mut()
            .resource_mut::<PlayerRegistry>()
            .checkpoint_save_needed(Instant::now())
    );
    writer.submit(app.world_mut()).unwrap();
    // Second player arrived after capture: this receipt cannot cross-complete it.
    request(&mut app, 2, 2);
    let first_save = finish(&mut writer, &mut app);
    assert_eq!(older.tick, first_save.tick);
    assert_eq!(
        phase(&app, 1, 1),
        LeavePhase::Durable {
            generation: first_save.generation,
            tick: first_save.tick
        }
    );
    assert_eq!(phase(&app, 2, 2), LeavePhase::Pending);
    writer.submit(app.world_mut()).unwrap();
    let second_save = finish(&mut writer, &mut app);
    assert!(second_save.generation > first_save.generation);
    assert_eq!(
        phase(&app, 2, 2),
        LeavePhase::Durable {
            generation: second_save.generation,
            tick: second_save.tick
        }
    );
    // Polling completion repeatedly/backpressure cannot resubmit or undo it.
    for _ in 0..8 {
        assert!(writer.poll(app.world_mut()).unwrap().is_none());
    }
    assert!(
        !app.world_mut()
            .resource_mut::<PlayerRegistry>()
            .checkpoint_save_needed(Instant::now())
    );
    let counts = app.world().resource::<PlayerRegistry>().leave_counts();
    assert_eq!(
        (
            counts.cutoffs_accepted,
            counts.durable,
            counts.durable_unsettled
        ),
        (2, 2, 2)
    );
    assert_eq!(
        counts.last_durable.unwrap().generation,
        second_save.generation
    );
}

#[test]
fn cancelled_cutoff_ignores_a_failed_batch_but_its_neighbor_resumes() {
    let mut app = app();
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    for epoch in [1, 2] {
        registry
            .request_controller_leave(key(epoch), epoch)
            .unwrap();
    }
    let snapshot = capture(app.world_mut()).unwrap();
    let batch = Submission::capture(app.world_mut(), &snapshot).unwrap();
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    assert!(!registry.resume_controller_leave(key(1), 2));
    assert!(registry.resume_controller_leave(key(1), 1));
    registry.request_controller_leave(key(1), 1).unwrap();
    batch.complete(app.world_mut(), Err(LeaveFailure::Storage), Instant::now());
    assert_eq!(phase(&app, 1, 1), LeavePhase::Pending);
    assert_eq!(phase(&app, 2, 2), LeavePhase::Failed(LeaveFailure::Storage));
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    assert!(registry.resume_controller_leave(key(2), 2));
    assert_eq!(registry.activated_epochs(), [2]);
    assert_eq!(registry.leave_counts().storage_failed, 1);
    let (_directory, mut writer) = writer();
    writer.submit(app.world_mut()).unwrap();
    let receipt = finish(&mut writer, &mut app);
    assert_eq!(
        phase(&app, 1, 1),
        LeavePhase::Durable {
            generation: receipt.generation,
            tick: receipt.tick
        }
    );
}

#[test]
fn concurrent_leaves_batch_and_restart_exact_acknowledged_authored_state() {
    let mut app = app();
    let checkpoint = {
        let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
        let before = registry.projection(1).unwrap();
        let mut checkpoint = before.checkpoint;
        checkpoint.location_cm = [123., -456., 789.];
        checkpoint.vitals.health = 37;
        registry.edit(key(1), before.revision, checkpoint).unwrap();
        checkpoint
    };
    request(&mut app, 1, 1);
    request(&mut app, 2, 2);
    let expected = capture(app.world_mut()).unwrap();
    let (directory, mut writer) = writer();
    writer.submit(app.world_mut()).unwrap();
    let receipt = finish(&mut writer, &mut app);
    for (account, epoch) in [(1, 1), (2, 2)] {
        assert_eq!(
            phase(&app, account, epoch),
            LeavePhase::Durable {
                generation: receipt.generation,
                tick: receipt.tick
            }
        );
    }
    // Reads do not require the still-live worker's single writer lock.
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(directory.path().join("manifest.json")).unwrap())
            .unwrap();
    assert_eq!(manifest["current"]["number"], receipt.generation);
    // Drop the sender and wait boundedly for the worker to release its lock.
    let store = reopen_after_writer(writer, &directory);
    let loaded = store.load().unwrap().unwrap().snapshot;
    assert_eq!(loaded, expected);
    assert_eq!(
        loaded
            .native_players
            .as_ref()
            .unwrap()
            .projection(key(1))
            .unwrap()
            .checkpoint,
        checkpoint
    );
    let mut restarted = build_app(&ServerConfig::default(), &loaded).unwrap();
    let mut registry = restarted.world_mut().resource_mut::<PlayerRegistry>();
    let projection = registry.reserve(key(1), 1, checkpoint).unwrap();
    assert_eq!(projection.revision, 2);
    assert_eq!(projection.checkpoint, checkpoint);
    assert!(!projection.is_new);
}

#[test]
fn zero_fixed_tick_cutoff_blocks_edit_debit_activation_and_reattach_until_settled() {
    let mut app = app();
    request(&mut app, 1, 1);
    let pinned = app
        .world()
        .resource::<PlayerRegistry>()
        .projection(1)
        .unwrap();
    app.insert_resource(TimeUpdateStrategy::ManualDuration(Duration::ZERO));
    app.update();
    assert_eq!(app.world().resource::<SimulationClock>().tick, 0);
    {
        let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
        assert_eq!(registry.activated_epochs(), vec![2]);
        assert!(registry.activate(1).is_err());
        let mut edit = pinned.checkpoint;
        edit.vitals.health = 2;
        assert!(registry.edit(key(1), pinned.revision, edit).is_err());
        registry
            .consume_activated(ConsumptionRates::new(1, 1, 1).unwrap())
            .unwrap();
        assert_eq!(registry.projection(1).unwrap(), pinned);
        registry.detach(1);
        assert!(registry.reserve(key(1), 3, pinned.checkpoint).is_err());
        assert!(registry.settle_leave(key(1), 1).is_err());
    }
    let (_directory, mut writer) = writer();
    writer.submit(app.world_mut()).unwrap();
    finish(&mut writer, &mut app);
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    assert!(registry.reserve(key(1), 3, pinned.checkpoint).is_err());
    registry.settle_leave(key(1), 1).unwrap();
    registry.reserve(key(1), 3, pinned.checkpoint).unwrap();
    registry.activate(3).unwrap();
}

#[test]
fn bounded_disconnected_obligations_refuse_new_cutoff_without_mutating_it() {
    let mut registry = registry();
    for epoch in 1..=64 {
        attach(&mut registry, epoch, epoch);
        registry
            .request_leave(key(epoch), epoch, 1, Instant::now(), MAX_ATTEMPT)
            .unwrap();
        registry.detach(epoch);
    }
    attach(&mut registry, 100, 65);
    let before = registry.snapshot();
    assert_eq!(
        registry.request_leave(key(100), 65, 1, Instant::now(), MAX_ATTEMPT),
        Err(PlayerError::Limit)
    );
    assert_eq!(registry.snapshot(), before);
    assert_eq!(registry.activated_epochs(), vec![65]);
    assert_eq!(registry.leaves.len(), 64);
}

#[test]
fn busy_capture_fault_and_explicit_retry_preserve_cutoff() {
    let mut app = app();
    let (_directory, mut writer) = writer();
    writer.submit(app.world_mut()).unwrap();
    request(&mut app, 1, 1);
    assert!(writer.submit(app.world_mut()).is_err());
    assert_eq!(phase(&app, 1, 1), LeavePhase::Pending);
    finish(&mut writer, &mut app);
    let owner = app
        .world_mut()
        .remove_resource::<SimulationClock>()
        .unwrap();
    assert!(writer.submit(app.world_mut()).is_err());
    assert_eq!(phase(&app, 1, 1), LeavePhase::Failed(LeaveFailure::Capture));
    app.insert_resource(owner);
    // Periodic success is not explicit recovery of a failed operation.
    writer.submit(app.world_mut()).unwrap();
    finish(&mut writer, &mut app);
    assert_eq!(phase(&app, 1, 1), LeavePhase::Failed(LeaveFailure::Capture));
    app.world_mut()
        .resource_mut::<PlayerRegistry>()
        .retry_leave(key(1), 1, Instant::now(), MAX_ATTEMPT)
        .unwrap();
    writer.submit(app.world_mut()).unwrap();
    finish(&mut writer, &mut app);
    assert!(matches!(phase(&app, 1, 1), LeavePhase::Durable { .. }));
    let counts = app.world().resource::<PlayerRegistry>().leave_counts();
    assert_eq!(
        (
            counts.cutoffs_accepted,
            counts.retries_accepted,
            counts.capture_failed,
            counts.durable
        ),
        (1, 1, 1, 1)
    );
}

#[test]
fn refused_autosave_retries_the_original_leave_before_its_deadline() {
    let mut app = app();
    let (_directory, mut writer) = writer();
    let cutoff = request(&mut app, 1, 1);
    let registry = app.world().resource::<PlayerRegistry>();
    let original = &registry.leaves[&key(1)];
    let (attempt, deadline) = (original.attempt, original.deadline);
    let revision = registry.projection(2).unwrap().revision;
    let short_timeout = Duration::from_secs(2);
    app.world_mut()
        .resource_mut::<PlayerRegistry>()
        .request_leave(key(2), 2, revision, Instant::now(), short_timeout)
        .unwrap();
    let incomplete = app.world_mut().spawn(crate::simulation::DomainId(42)).id();
    assert!(
        writer
            .submit_autosave(app.world_mut())
            .unwrap_err()
            .is::<IncompleteDomainEntity>()
    );
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    assert_eq!(registry.leave_status(key(1), 1), Some(cutoff));
    let current = &registry.leaves[&key(1)];
    assert_eq!((current.attempt, current.deadline), (attempt, deadline));
    let retry = registry.checkpoint_capture_refused_at.unwrap() + CHECKPOINT_RETRY_INTERVAL;
    let short_deadline = registry.leaves[&key(2)].deadline;
    assert!(short_deadline < retry);
    assert!(!registry.checkpoint_save_needed(short_deadline));
    assert_eq!(
        registry.leave_status(key(2), 2).unwrap().phase,
        LeavePhase::Failed(LeaveFailure::Deadline)
    );
    assert!(!registry.checkpoint_save_needed(retry - Duration::from_nanos(1)));
    assert!(registry.checkpoint_save_needed(retry));

    app.world_mut().despawn(incomplete);
    writer.submit_autosave(app.world_mut()).unwrap();
    let receipt = finish(&mut writer, &mut app);
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    assert!(matches!(registry.leave_status(key(1), 1).unwrap().phase,
        LeavePhase::Durable { generation, .. } if generation == receipt.generation));
    assert_eq!(registry.leave_counts().cutoffs_accepted, 2);
    assert_eq!(registry.leave_counts().retries_accepted, 0);
    assert!(registry.detach(1));
    registry.settle_leave(key(1), 1).unwrap();
    assert!(registry.leave_status(key(1), 1).is_none());
}

#[test]
fn door_saves_coalesce_across_a_submission_without_delaying_a_close() {
    let mut app = app();
    let (_directory, mut writer) = writer();
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    registry.door_saves.changed();
    assert!(registry.checkpoint_save_needed(Instant::now()));
    writer.submit(app.world_mut()).unwrap();
    // A newer change while the first write is in flight must remain due.
    app.world_mut()
        .resource_mut::<PlayerRegistry>()
        .door_saves
        .changed();
    finish(&mut writer, &mut app);
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    let now = registry.door_saves.committed_at.unwrap();
    let due = now + Duration::from_secs(3);
    assert!(!registry.checkpoint_save_needed(due - Duration::from_nanos(1)));
    assert!(registry.checkpoint_save_needed(due));
    registry.request_orderly_close_save();
    assert!(registry.checkpoint_save_needed(now));
    writer.submit(app.world_mut()).unwrap();
    finish(&mut writer, &mut app);
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    let saved = registry.door_saves.committed_at.unwrap();
    assert!(!registry.checkpoint_save_needed(saved + Duration::from_secs(3)));
    registry.door_saves.changed();
    assert!(!registry.checkpoint_save_needed(saved));
    request(&mut app, 1, 1);
    assert!(
        app.world_mut()
            .resource_mut::<PlayerRegistry>()
            .checkpoint_save_needed(Instant::now())
    );
}

#[test]
fn door_saves_and_detached_leave_retries_cooperate_across_deadline_and_storage_failure() {
    // Case A: a detached leave that expired without a storage fault can ride
    // along with a prompt door save inside the five-second retry delay.
    {
        let mut app = app();
        let (_directory, mut writer) = writer();
        let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
        registry.request_controller_leave(key(1), 1).unwrap();
        assert!(registry.detach(1));
        let expired = registry.leaves[&key(1)].deadline;
        registry.expire_leaves(expired);
        assert!(!registry.checkpoint_save_needed(expired));
        registry.door_saves.changed();
        assert!(registry.checkpoint_save_needed(expired));
        writer.submit_autosave(app.world_mut()).unwrap();
        finish(&mut writer, &mut app);
        let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
        assert_eq!(registry.leave_counts().retries_accepted, 1);
        assert_eq!(registry.settle_detached_durable_leaves(), 1);
        assert!(registry.door_saves.pending.is_none());
        assert!(registry.door_saves.committed_at.is_some());
    }

    // Case B: a detached leave storage failure marks the writer unhealthy for
    // doors, and its later automatic retry restores writer health without
    // spacing the first subsequent door change.
    {
        let mut app = app();
        let (directory, mut writer) = writer();
        writer.submit(app.world_mut()).unwrap();
        let seed = finish(&mut writer, &mut app);
        let blocked = directory
            .path()
            .join(format!("snapshot-{}.json", seed.generation + 1));
        std::fs::create_dir(&blocked).unwrap();
        let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
        registry.request_controller_leave(key(1), 1).unwrap();
        assert!(registry.detach(1));
        writer.submit_autosave(app.world_mut()).unwrap();
        let failure = writer
            .settle_before(app.world_mut(), Instant::now() + Duration::from_secs(5))
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert_eq!(failure.to_string(), "publish snapshot file");
        std::fs::remove_dir(blocked).unwrap();
        let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
        let failed = registry.leaves[&key(1)].failed_at.unwrap();
        assert!(!registry.door_saves.due(failed));
        assert!(!registry.checkpoint_save_needed(failed));
        assert!(registry.checkpoint_save_needed(failed + CHECKPOINT_RETRY_INTERVAL));
        writer.submit_autosave(app.world_mut()).unwrap();
        finish(&mut writer, &mut app);
        let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
        assert_eq!(registry.leave_counts().retries_accepted, 1);
        assert_eq!(registry.settle_detached_durable_leaves(), 1);
        assert!(registry.door_saves.committed_at.is_none());
        registry.door_saves.changed();
        assert!(registry.checkpoint_save_needed(Instant::now()));
    }
}

#[test]
fn ordinary_failure_does_not_delay_a_new_client_close_save() {
    let mut app = app();
    let (directory, mut writer) = writer();
    writer.submit(app.world_mut()).unwrap();
    let seed = finish(&mut writer, &mut app);
    let blocked = directory
        .path()
        .join(format!("snapshot-{}.json", seed.generation + 1));
    std::fs::create_dir(&blocked).unwrap();
    writer.submit_autosave(app.world_mut()).unwrap();
    let failure = writer
        .settle_before(app.world_mut(), Instant::now() + Duration::from_secs(5))
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(failure.to_string(), "publish snapshot file");
    std::fs::remove_dir(blocked).unwrap();
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    registry.request_orderly_close_save();
    assert!(registry.checkpoint_save_needed(Instant::now()));
}

#[test]
fn client_close_save_request_survives_storage_failure_and_newer_edit() {
    let mut app = app();
    let (directory, mut writer) = writer();
    writer.submit(app.world_mut()).unwrap();
    let seed = finish(&mut writer, &mut app);
    let edit_and_request = |app: &mut App, location_cm| {
        let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
        let current = registry.projection(1).unwrap();
        let checkpoint = crate::native_players::PlayerCheckpoint {
            location_cm,
            ..current.checkpoint
        };
        let edited = registry.edit(key(1), current.revision, checkpoint).unwrap();
        registry.request_orderly_close_save();
        edited
    };
    let due = |app: &mut App| {
        app.world_mut()
            .resource_mut::<PlayerRegistry>()
            .checkpoint_save_needed(Instant::now())
    };
    edit_and_request(&mut app, [101., 200., 300.]);
    let blocked_generation = directory
        .path()
        .join(format!("snapshot-{}.json", seed.generation + 1));
    std::fs::create_dir(&blocked_generation).unwrap();
    writer.submit(app.world_mut()).unwrap();
    let failure = writer
        .settle_before(app.world_mut(), Instant::now() + Duration::from_secs(5))
        .unwrap()
        .unwrap();
    assert_eq!(failure.unwrap_err().to_string(), "publish snapshot file");
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    let failed = registry.close_write_failed_at.unwrap();
    let retry = failed + CHECKPOINT_RETRY_INTERVAL;
    assert!(!registry.checkpoint_save_needed(failed));
    registry.request_orderly_close_save();
    assert!(!registry.checkpoint_save_needed(retry - Duration::from_nanos(1)));
    assert!(registry.checkpoint_save_needed(retry));
    std::fs::remove_dir(&blocked_generation).unwrap();

    writer.submit(app.world_mut()).unwrap();
    let newest = edit_and_request(&mut app, [102., 200., 300.]);
    let older = finish(&mut writer, &mut app);
    assert!(due(&mut app));
    writer.submit(app.world_mut()).unwrap();
    let latest = finish(&mut writer, &mut app);
    assert!(!due(&mut app));
    assert_eq!(older.tick, latest.tick);
    let loaded = reopen_after_writer(writer, &directory)
        .load()
        .unwrap()
        .unwrap();
    assert!(!loaded.recovered_previous);
    assert_eq!(loaded.selected_generation, latest.generation);
    assert_eq!(
        loaded.snapshot.native_players.unwrap().projection(key(1)),
        Some(newest)
    );
}

#[test]
fn real_manifest_storage_failure_keeps_dirty_barrier_and_never_claims_success() {
    let mut app = app();
    request(&mut app, 1, 1);
    let (directory, mut writer) = writer();
    // A directory refuses atomic manifest replacement after generation sync.
    std::fs::create_dir(directory.path().join("manifest.json")).unwrap();
    writer.submit(app.world_mut()).unwrap();
    assert!(
        writer
            .finish_before(app.world_mut(), Instant::now() + Duration::from_secs(5))
            .is_err()
    );
    assert_eq!(phase(&app, 1, 1), LeavePhase::Failed(LeaveFailure::Storage));
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    let before = registry.snapshot();
    registry.detach(1);
    assert!(registry.settle_leave(key(1), 1).is_err());
    assert!(
        registry
            .reserve(key(1), 3, before.projection(key(1)).unwrap().checkpoint)
            .is_err()
    );
    assert_eq!(registry.snapshot(), before);
}

#[test]
fn recoverable_periodic_failure_keeps_same_account_slot_leaves_isolated() {
    let slot_a = key(1);
    let slot_b = PlayerKey::new(1, 4).unwrap();
    let mut players = registry();
    attach(&mut players, 1, 1);
    let seed_checkpoint = players.projection(1).unwrap().checkpoint;
    players.reserve(slot_b, 2, seed_checkpoint).unwrap();
    let activated_b = players.activate(2).unwrap();
    let mut moved_b = activated_b.checkpoint;
    moved_b.location_cm = [-100., 200., 300.];
    let initial_b = players.edit(slot_b, activated_b.revision, moved_b).unwrap();
    assert_eq!(initial_b.revision, 2);
    let initial = WorldSnapshot {
        schema_version: SNAPSHOT_SCHEMA_PLAYERS,
        native_players: Some(players.snapshot()),
        ..Default::default()
    };
    let mut app = build_app(&ServerConfig::default(), &initial).unwrap();
    app.insert_resource(players);

    let edit_and_leave = |app: &mut App, key, epoch, health| {
        let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
        let before = registry.projection(epoch).unwrap();
        let mut checkpoint = before.checkpoint;
        checkpoint.vitals.health = health;
        let edited = registry.edit(key, before.revision, checkpoint).unwrap();
        assert_eq!(edited.checkpoint, checkpoint);
        let cutoff = registry
            .request_leave(key, epoch, edited.revision, Instant::now(), MAX_ATTEMPT)
            .unwrap();
        assert_eq!(cutoff.phase, LeavePhase::Pending);
        (cutoff, edited)
    };
    let status = |app: &App, key, epoch| {
        app.world()
            .resource::<PlayerRegistry>()
            .leave_status(key, epoch)
            .unwrap()
    };

    let (directory, mut writer) = writer();
    writer.submit(app.world_mut()).unwrap();
    let seed = finish(&mut writer, &mut app);
    let manifest = directory.path().join("manifest.json");
    let committed = std::fs::read(&manifest).unwrap();
    // Block the next generation's rename while leaving the committed manifest readable.
    let generation_a_path = directory
        .path()
        .join(format!("snapshot-{}.json", seed.generation + 1));
    std::fs::create_dir(&generation_a_path).unwrap();

    writer.submit(app.world_mut()).unwrap();
    let (pending_a, edited_a) = edit_and_leave(&mut app, slot_a, 1, 37);
    assert_eq!((pending_a.revision, edited_a.revision), (2, 2));
    let error = writer
        .settle_before(app.world_mut(), Instant::now() + Duration::from_secs(5))
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(error.to_string(), "publish snapshot file");
    assert_eq!(std::fs::read(&manifest).unwrap(), committed);
    assert_eq!(status(&app, slot_a, 1), pending_a);

    std::fs::remove_dir(&generation_a_path).unwrap();
    writer.submit(app.world_mut()).unwrap();
    let (pending_b, edited_b) = edit_and_leave(&mut app, slot_b, 2, 61);
    assert_eq!((pending_b.revision, edited_b.revision), (3, 3));
    let receipt_a = finish(&mut writer, &mut app);
    assert_eq!(receipt_a.generation, seed.generation + 1);
    assert_eq!(receipt_a.tick, seed.tick);
    let published: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
    assert_eq!(published["current"]["number"], receipt_a.generation);
    let durable_a = LeaveStatus {
        phase: LeavePhase::Durable {
            generation: receipt_a.generation,
            tick: receipt_a.tick,
        },
        ..pending_a
    };
    assert_eq!(status(&app, slot_a, 1), durable_a);
    assert_eq!(status(&app, slot_b, 2), pending_b);

    // The worker still owns the lock, but this completed generation can be read.
    let saved_a: WorldSnapshot =
        serde_json::from_slice(&std::fs::read(&generation_a_path).unwrap()).unwrap();
    assert_eq!(saved_a.tick, receipt_a.tick);
    let players = saved_a.native_players.unwrap();
    assert_eq!(players.projection(slot_a).unwrap(), edited_a);
    assert_eq!(players.projection(slot_b).unwrap(), initial_b);

    writer.submit(app.world_mut()).unwrap();
    let receipt_b = finish(&mut writer, &mut app);
    assert_eq!(receipt_b.generation, receipt_a.generation + 1);
    assert_eq!(receipt_b.tick, receipt_a.tick);
    assert_eq!(status(&app, slot_a, 1), durable_a);
    assert_eq!(
        status(&app, slot_b, 2),
        LeaveStatus {
            phase: LeavePhase::Durable {
                generation: receipt_b.generation,
                tick: receipt_b.tick,
            },
            ..pending_b
        }
    );

    let store = reopen_after_writer(writer, &directory);
    let loaded = store.load().unwrap().unwrap();
    assert_eq!(loaded.selected_generation, receipt_b.generation);
    assert!(!loaded.recovered_previous);
    assert_eq!(loaded.snapshot.tick, receipt_b.tick);
    let players = loaded.snapshot.native_players.unwrap();
    assert_eq!(players.projection(slot_a).unwrap(), edited_a);
    assert_eq!(players.projection(slot_b).unwrap(), edited_b);
}

#[test]
fn timeout_cannot_cancel_write_or_allow_old_attempt_receipt_to_finish_retry() {
    let mut app = app();
    request(&mut app, 1, 1);
    let (_directory, mut writer) = writer();
    writer.submit(app.world_mut()).unwrap();
    assert!(
        writer
            .settle_before(app.world_mut(), Instant::now())
            .is_err()
    );
    assert_eq!(
        phase(&app, 1, 1),
        LeavePhase::Failed(LeaveFailure::Deadline)
    );
    assert!(
        writer.is_busy(),
        "deadline must not pretend the synchronous write was cancelled"
    );
    app.world_mut()
        .resource_mut::<PlayerRegistry>()
        .retry_leave(key(1), 1, Instant::now(), MAX_ATTEMPT)
        .unwrap();
    finish(&mut writer, &mut app);
    assert_eq!(phase(&app, 1, 1), LeavePhase::Pending);
    // Separate request deadline expiry also suppresses a late successful result.
    let counts = app.world().resource::<PlayerRegistry>().leave_counts();
    assert_eq!(
        (
            counts.deadline_failed,
            counts.retries_accepted,
            counts.durable
        ),
        (1, 1, 0)
    );
    let now = Instant::now();
    app.world_mut()
        .resource_mut::<PlayerRegistry>()
        .leaves
        .get_mut(&key(1))
        .unwrap()
        .deadline = now;
    assert!(
        !app.world_mut()
            .resource_mut::<PlayerRegistry>()
            .checkpoint_save_needed(now)
    );
    assert_eq!(
        phase(&app, 1, 1),
        LeavePhase::Failed(LeaveFailure::Deadline)
    );
    app.world_mut()
        .resource_mut::<PlayerRegistry>()
        .retry_leave(key(1), 1, Instant::now(), MAX_ATTEMPT)
        .unwrap();
    writer.submit(app.world_mut()).unwrap();
    finish(&mut writer, &mut app);
    assert!(matches!(phase(&app, 1, 1), LeavePhase::Durable { .. }));
}

#[test]
fn terminal_worker_loss_fails_submitted_and_waiting_obligations_and_refuses_new_work() {
    let mut app = app();
    request(&mut app, 1, 1);
    let (_directory, mut writer) = writer();
    writer.submit(app.world_mut()).unwrap();
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    registry.request_controller_leave(key(2), 2).unwrap();
    assert!(registry.detach(2));
    // Exercise the exact result observer used by a lost worker, including a
    // leave accepted after its current submission. Worker disconnection itself
    // is covered by persistence::worker tests using the channel harness.
    writer.observe(app.world_mut(), &Err(SaveWorkerDisconnected.into()));
    for (account, epoch) in [(1, 1), (2, 2)] {
        assert_eq!(
            phase(&app, account, epoch),
            LeavePhase::Failed(LeaveFailure::Worker)
        );
    }
    assert_eq!(
        app.world()
            .resource::<PlayerRegistry>()
            .leave_counts()
            .worker_failed,
        2
    );
    {
        let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
        assert!(!registry.checkpoint_save_needed(Instant::now() + CHECKPOINT_RETRY_INTERVAL));
        assert!(
            registry
                .retry_leave(key(1), 1, Instant::now(), MAX_ATTEMPT)
                .is_err()
        );
        attach(&mut registry, 3, 3);
        assert!(
            registry
                .request_leave(key(3), 3, 1, Instant::now(), MAX_ATTEMPT)
                .is_err()
        );
        assert_eq!(registry.activated_epochs(), vec![3]);
    }
    // Drain the real fixture's write before releasing its temporary directory;
    // its physical success cannot undo the injected terminal failure either.
    finish(&mut writer, &mut app);
    assert_eq!(phase(&app, 1, 1), LeavePhase::Failed(LeaveFailure::Worker));
    assert_eq!(
        app.world()
            .resource::<PlayerRegistry>()
            .leave_counts()
            .worker_failed,
        2
    );
}

#[test]
fn invalid_identity_revision_and_unactivated_request_never_quiesce_player() {
    let mut registry = registry();
    attach(&mut registry, 1, 1);
    let checkpoint = registry.projection(1).unwrap().checkpoint;
    for (account, epoch, revision) in [(2, 1, 1), (1, 2, 1), (1, 1, 2)] {
        assert!(
            registry
                .request_leave(key(account), epoch, revision, Instant::now(), MAX_ATTEMPT)
                .is_err()
        );
        assert_eq!(registry.activated_epochs(), vec![1]);
        assert!(registry.leaves.is_empty());
    }
    registry.reserve(key(2), 2, checkpoint).unwrap();
    assert!(
        registry
            .request_leave(key(2), 2, 1, Instant::now(), MAX_ATTEMPT)
            .is_err()
    );
}

#[test]
fn elapsed_operation_deadline_rejects_its_own_successful_write_receipt() {
    let mut app = app();
    request(&mut app, 1, 1);
    let before = app.world().resource::<PlayerRegistry>().snapshot();
    let (_directory, mut writer) = writer();
    writer.submit(app.world_mut()).unwrap();
    // Deterministically cross the operation deadline after submission, without
    // delaying the filesystem or relying on scheduler timing.
    app.world_mut()
        .resource_mut::<PlayerRegistry>()
        .leaves
        .get_mut(&key(1))
        .unwrap()
        .deadline = Instant::now();
    finish(&mut writer, &mut app);
    assert_eq!(
        phase(&app, 1, 1),
        LeavePhase::Failed(LeaveFailure::Deadline)
    );
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    assert_eq!(registry.snapshot(), before);
    registry.detach(1);
    assert!(registry.settle_leave(key(1), 1).is_err());
    assert!(
        registry
            .reserve(key(1), 3, before.projection(key(1)).unwrap().checkpoint)
            .is_err()
    );
}

#[test]
fn expired_writer_deadline_fails_pending_leave_without_enqueueing() {
    let mut app = app();
    request(&mut app, 1, 1);
    let before = app.world().resource::<PlayerRegistry>().snapshot();
    let (directory, mut writer) = writer();
    let error = writer
        .submit_before(app.world_mut(), Instant::now())
        .unwrap_err();
    assert_eq!(error.to_string(), "snapshot shutdown deadline exceeded");
    assert_eq!(
        phase(&app, 1, 1),
        LeavePhase::Failed(LeaveFailure::Deadline)
    );
    assert_eq!(app.world().resource::<PlayerRegistry>().snapshot(), before);
    assert!(!writer.is_busy());
    assert!(writer.poll(app.world_mut()).unwrap().is_none());
    assert!(!directory.path().join("manifest.json").exists());
}

#[test]
fn shutdown_teardown_keeps_cutoff_for_final_associated_save_without_destination() {
    let mut app = app();
    request(&mut app, 1, 1);
    let before = app.world().resource::<PlayerRegistry>().snapshot();
    crate::network::teardown(app.world_mut());
    assert!(
        app.world()
            .resource::<PlayerRegistry>()
            .active_epochs()
            .is_empty()
    );
    let (_directory, mut writer) = writer();
    let deadline = Instant::now() + Duration::from_secs(5);
    writer.submit_before(app.world_mut(), deadline).unwrap();
    let receipt = writer
        .finish_before(app.world_mut(), deadline)
        .unwrap()
        .unwrap();
    assert_eq!(app.world().resource::<PlayerRegistry>().snapshot(), before);
    assert_eq!(
        phase(&app, 1, 1),
        LeavePhase::Durable {
            generation: receipt.generation,
            tick: receipt.tick
        }
    );
    app.world_mut()
        .resource_mut::<PlayerRegistry>()
        .settle_leave(key(1), 1)
        .unwrap();
    let counts = app.world().resource::<PlayerRegistry>().leave_counts();
    assert_eq!(
        (
            counts.durable,
            counts.detached_settled,
            counts.durable_unsettled
        ),
        (1, 1, 0)
    );
}

#[test]
fn shutdown_teardown_retries_failed_detached_leave_before_prompt_delay_expires() {
    let mut app = app();
    let (directory, mut writer) = writer();
    writer.submit(app.world_mut()).unwrap();
    let seed = finish(&mut writer, &mut app);
    let blocked = directory
        .path()
        .join(format!("snapshot-{}.json", seed.generation + 1));
    std::fs::create_dir(&blocked).unwrap();

    let before = {
        let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
        registry.request_controller_leave(key(1), 1).unwrap();
        assert!(registry.detach(1));
        registry.snapshot()
    };

    writer.submit_autosave(app.world_mut()).unwrap();
    let failure = writer
        .settle_before(app.world_mut(), Instant::now() + Duration::from_secs(5))
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(failure.to_string(), "publish snapshot file");
    assert_eq!(phase(&app, 1, 1), LeavePhase::Failed(LeaveFailure::Storage));
    std::fs::remove_dir(blocked).unwrap();

    let failed = app.world().resource::<PlayerRegistry>().leaves[&key(1)]
        .failed_at
        .unwrap();
    assert!(
        !app.world_mut()
            .resource_mut::<PlayerRegistry>()
            .checkpoint_save_needed(failed)
    );

    crate::network::teardown(app.world_mut());
    assert!(
        app.world()
            .resource::<PlayerRegistry>()
            .active_epochs()
            .is_empty()
    );

    let deadline = Instant::now() + Duration::from_secs(5);
    writer.submit_before(app.world_mut(), deadline).unwrap();
    let receipt = writer
        .finish_before(app.world_mut(), deadline)
        .unwrap()
        .unwrap();
    assert_eq!(app.world().resource::<PlayerRegistry>().snapshot(), before);
    assert_eq!(
        phase(&app, 1, 1),
        LeavePhase::Durable {
            generation: receipt.generation,
            tick: receipt.tick
        }
    );
    assert_eq!(
        app.world()
            .resource::<PlayerRegistry>()
            .leave_counts()
            .retries_accepted,
        1
    );
}

#[test]
fn detached_settlement_requires_exact_durability_and_retains_live_or_failed_cutoffs() {
    let mut app = app();
    request(&mut app, 1, 1);
    request(&mut app, 2, 2);
    let (_directory, mut writer) = writer();
    writer.submit(app.world_mut()).unwrap();
    {
        let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
        registry.detach(1);
        assert_eq!(registry.settle_detached_durable_leaves(), 0);
        assert!(registry.leave_status(key(1), 1).is_some());
    }
    finish(&mut writer, &mut app);
    let mut registry = app.world_mut().resource_mut::<PlayerRegistry>();
    let snapshot = registry.snapshot();
    assert_eq!(registry.settle_detached_durable_leaves(), 1);
    assert!(registry.leave_status(key(1), 1).is_none());
    assert!(registry.leave_status(key(2), 2).is_some());
    assert_eq!(registry.settle_detached_durable_leaves(), 0);
    attach(&mut registry, 3, 3);
    registry
        .request_leave(key(3), 3, 1, Instant::now(), MAX_ATTEMPT)
        .unwrap();
    registry.detach(3);
    assert!(!registry.checkpoint_save_needed(Instant::now() + MAX_ATTEMPT));
    assert_eq!(registry.settle_detached_durable_leaves(), 0);
    assert_eq!(
        registry.leave_status(key(3), 3).unwrap().phase,
        LeavePhase::Failed(LeaveFailure::Deadline)
    );
    assert!(
        registry
            .reserve(key(3), 4, snapshot.projection(key(1)).unwrap().checkpoint)
            .is_err()
    );
    registry.detach(2);
    assert_eq!(registry.settle_detached_durable_leaves(), 1);
    assert!(registry.leave_status(key(2), 2).is_none());
    assert!(registry.leave_status(key(3), 3).is_some());
}

#[test]
fn inventory_submission_requires_exact_player_local_pin_and_complete_validation() {
    use crate::{
        native_inventory::{InventoryDefinitionV1, ItemDefinitionV1, SlotRuleV1},
        native_player_inventory::{
            CompiledPlayerInventoryRecipe, PlayerInventoryRecipeV1, PlayerStarterItemV1,
        },
        simulation::SNAPSHOT_SCHEMA_PLAYER_INVENTORY,
    };
    let recipe = CompiledPlayerInventoryRecipe::compile(PlayerInventoryRecipeV1 {
        format: 1,
        items: vec![ItemDefinitionV1 {
            key: "authored".into(),
            stack_limit: 10,
        }],
        inventories: vec![InventoryDefinitionV1 {
            key: "bag".into(),
            initial_slots: 1,
            slot_rules: vec![SlotRuleV1 {
                allowed_items: vec!["authored".into()],
            }],
            overflow_limit: 0,
            force_add_when_zero: false,
        }],
        starter: vec![PlayerStarterItemV1 {
            inventory: "bag".into(),
            requested_slot: 0,
            item: "authored".into(),
            count: 3,
        }],
    })
    .unwrap();
    let mut old = registry();
    attach(&mut old, 1, 1);
    let initial = old.projection(1).unwrap().checkpoint;
    let state = WorldSnapshot {
        schema_version: SNAPSHOT_SCHEMA_PLAYER_INVENTORY,
        native_players: Some(PlayerSnapshot::empty(old.snapshot().context().clone())),
        player_inventory: Some(recipe.empty().into()),
        ..Default::default()
    };
    let mut app = build_app(&ServerConfig::default(), &state).unwrap();
    app.world_mut()
        .resource_mut::<PlayerRegistry>()
        .reserve(key(1), 1, initial)
        .unwrap();
    super::super::activate_player(app.world_mut(), 1).unwrap();
    request(&mut app, 1, 1);
    let state = capture(app.world_mut()).unwrap();
    assert!(matches!(
        inventory_pin(
            state.player_inventory.as_ref(),
            u64::MAX,
            state
                .native_players
                .as_ref()
                .unwrap()
                .context()
                .declaration_digest()
        ),
        Err(PlayerError::Missing)
    ));
    let mut wrong = state.clone();
    let inventory = wrong
        .player_inventory
        .as_mut()
        .unwrap()
        .as_v1_mut()
        .unwrap();
    let stack = inventory.bags[0].inventories[0].slots[0].as_mut().unwrap();
    stack.count -= 1;
    inventory.bags[0].consumed[0].count += 1;
    wrong.validate().unwrap();
    assert!(
        Submission::capture(app.world_mut(), &wrong).is_err(),
        "a different valid bag cannot certify this cutoff"
    );
    let mut wrong = state.clone();
    wrong
        .player_inventory
        .as_mut()
        .unwrap()
        .as_v1_mut()
        .unwrap()
        .bags[0]
        .inventories[0]
        .slots[0]
        .as_mut()
        .unwrap()
        .count += 1;
    assert!(Submission::capture(app.world_mut(), &wrong).is_err());
    let submission = Submission::capture(app.world_mut(), &state).unwrap();
    let receipt = SaveReceipt {
        generation: 99,
        tick: state.tick,
    };
    submission.complete(app.world_mut(), Ok(&receipt), Instant::now());
    assert!(matches!(
        phase(&app, 1, 1),
        LeavePhase::Durable { generation: 99, .. }
    ));
}

#[test]
fn versioned_pin_keeps_legacy_layout_and_charges_v2_roots() {
    eprintln!(
        "pin v1={} carrier={} v2={} bag_v2={} v2_overhead={}",
        std::mem::size_of::<PlayerInventoryPinV1>(),
        std::mem::size_of::<PlayerInventoryPin>(),
        std::mem::size_of::<PlayerInventoryPinV2>(),
        std::mem::size_of::<crate::native_inventory::PlayerBagV2>(),
        inventory_pin_v2_overhead_bytes()
    );
    assert_eq!(
        std::mem::size_of::<PlayerInventoryPin>(),
        std::mem::size_of::<PlayerInventoryPinV1>()
    );
    assert_eq!(std::mem::size_of::<PlayerInventoryPinV1>(), 120);
    assert!(
        inventory_pin_v2_overhead_bytes()
            >= std::mem::size_of::<PlayerInventoryPinV2>()
                - std::mem::size_of::<crate::native_inventory::PlayerBagV2>()
    );
}

#[test]
fn transfers_cutoff_pins_flows_and_context_but_not_global_revision_allocator() {
    use crate::native_player_inventory::*;
    let recipe=CompiledPlayerInventoryRecipe::parse(r#"{"format":1,"items":[{"key":"authored","stack_limit":10}],"inventories":[{"key":"bag","initial_slots":1,"slot_rules":[{"allowed_items":["authored"]}],"overflow_limit":0,"force_add_when_zero":false}],"starter":[{"inventory":"bag","requested_slot":0,"item":"authored","count":3}]}"#).unwrap();
    let mut old = registry();
    attach(&mut old, 1, 1);
    let initial = old.projection(1).unwrap().checkpoint;
    let state = WorldSnapshot {
        schema_version: crate::simulation::SNAPSHOT_SCHEMA_PLAYER_TRANSFERS,
        native_players: Some(PlayerSnapshot::empty(old.snapshot().context().clone())),
        player_inventory: Some(recipe.empty_v2().into()),
        ..Default::default()
    };
    let mut app = build_app(&ServerConfig::default(), &state).unwrap();
    app.world_mut()
        .resource_mut::<PlayerRegistry>()
        .reserve(key(1), 1, initial)
        .unwrap();
    super::super::activate_player(app.world_mut(), 1).unwrap();
    request(&mut app, 1, 1);
    let state = capture(app.world_mut()).unwrap();
    let mut unrelated = state.clone();
    let section = unrelated
        .player_inventory
        .as_mut()
        .unwrap()
        .as_v2_mut()
        .unwrap();
    section.revision += 1;
    section.next_stack_id += 100;
    unrelated.validate().unwrap();
    Submission::capture(app.world_mut(), &unrelated).unwrap();
    let mut different = state.clone();
    let bag = &mut different
        .player_inventory
        .as_mut()
        .unwrap()
        .as_v2_mut()
        .unwrap()
        .bags[0];
    let row = crate::native_inventory::ItemTotalV1 {
        item: "authored".into(),
        count: 1,
    };
    bag.received.push(row.clone());
    bag.sent.push(row);
    different.validate().unwrap();
    assert!(Submission::capture(app.world_mut(), &different).is_err());
    let digest = state
        .native_players
        .as_ref()
        .unwrap()
        .context()
        .declaration_digest();
    let mut changed = digest;
    changed[0] ^= 1;
    assert!(
        inventory_pin(state.player_inventory.as_ref(), 1, digest).unwrap()
            != inventory_pin(state.player_inventory.as_ref(), 1, changed).unwrap()
    );

    // The same recipe grants three items to new players, but this returning
    // owner started empty. Freeze that balance when the player leaves.
    let mut transfers = state
        .player_inventory
        .as_ref()
        .unwrap()
        .as_v2()
        .unwrap()
        .clone();
    transfers.format = 3;
    let bag = &mut transfers.bags[0];
    bag.inventories[0].slots[0] = None;
    let starting = vec![PlayerStartingTotals {
        owner: bag.owner,
        items: Vec::new(),
    }];
    let assigned = WorldSnapshot {
        schema_version: crate::simulation::SNAPSHOT_SCHEMA_PLAYER_ASSIGNMENTS,
        player_inventory: Some(
            PlayerInventorySnapshotV3 {
                transfers,
                starting,
            }
            .into(),
        ),
        ..state
    };
    let mut app = build_app(&ServerConfig::default(), &assigned).unwrap();
    app.world_mut()
        .resource_mut::<PlayerRegistry>()
        .reserve(key(1), 1, initial)
        .unwrap();
    assert!(
        !super::super::activate_player(app.world_mut(), 1)
            .unwrap()
            .is_new
    );
    request(&mut app, 1, 1);
    let registry = app.world().resource::<PlayerRegistry>();
    let Some(PlayerInventoryPin::V2(pin)) = &registry.leaves[&key(1)].inventory else {
        panic!("missing transfer pin")
    };
    assert_eq!(pin.mode, PlayerInventoryMode::AssignmentsV3);
    assert_eq!(pin.baseline.items[0].count, 0);
    assert!(pin.bag.inventories[0].slots[0].is_none());
    Submission::capture(app.world_mut(), &assigned).unwrap();
}
