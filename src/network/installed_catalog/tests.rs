use super::{transaction::reserve_only, *};

fn pak_bytes(row: &str) -> Vec<u8> {
    let table = crate::pak_writer::table_json(&[row]);
    crate::pak_writer::write_pak(&[("Flags/D_SessionFlags.json", &table, false)])
}

fn installed_rows(official: &Path, profile: &ReleaseProfile) -> Result<Vec<String>> {
    match open_installed_catalog(official, profile, false)? {
        InstalledCatalog::Pak(mut pak) => pak.table_rows(SESSION_FLAGS_TABLE),
        InstalledCatalog::Rows(catalog) => {
            let recipe = br#"{"schema_version":2,"tables":{}}"#;
            let mut tables = DataTables::runtime_catalog_bytes(catalog, recipe)?;
            Ok(tables.rows(SESSION_FLAGS_TABLE)?.to_vec())
        }
    }
}

fn explicit_rows(official: &Path, profile: &ReleaseProfile) -> Result<Vec<String>> {
    let path = official.join(OFFICIAL_DATA_PAK);
    let mut pak = open_configured_data_pak(&path, || Ok(Some(profile.pin.clone())))?;
    pak.table_rows(SESSION_FLAGS_TABLE)
}

fn exclusive(official: &Path) -> fs::File {
    fs::File::from(lock_official_data(official, FlockOperation::NonBlockingLockExclusive).unwrap())
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum StopAfter {
    Reservation,
    Hardlink,
    Prepared,
    Projection,
    Pak,
    Receipt,
}

#[test]
fn interrupted_publication_preserves_the_receipt_selected_install_until_commit() {
    use StopAfter::*;
    let old_profile = ReleaseProfile::load(&ReleaseProfile::fixture_path("3.0.38")).unwrap();
    let new_profile = ReleaseProfile::parse(include_str!("../../../config/release.toml")).unwrap();
    let old = pak_bytes("Old");
    let new = pak_bytes("New");
    let other = pak_bytes("Other");
    let old_source = crate::pak_writer::official_install_record(&old, &old_profile.pin);
    let new_source = crate::pak_writer::official_install_record(&new, &new_profile.pin);
    let other_source = crate::pak_writer::official_install_record(&other, &new_profile.pin);
    for (existing, had_pak) in [
        (None, false),
        (Some(InstalledCatalogKind::Pak), true),
        (Some(InstalledCatalogKind::Rows), true),
        (Some(InstalledCatalogKind::Rows), false),
    ] {
        for stop in [Reservation, Hardlink, Prepared, Projection, Pak, Receipt] {
            let root = tempfile::tempdir().unwrap();
            let official = root.path().join(OFFICIAL_DIR);
            let staged = root.path().join("download.pak");
            let pak = official.join(OFFICIAL_DATA_PAK);
            fs::create_dir_all(pak.parent().unwrap()).unwrap();
            match existing {
                Some(InstalledCatalogKind::Pak) => {
                    fs::write(&pak, &old).unwrap();
                    write_install_record(&official, &old_source).unwrap();
                }
                Some(InstalledCatalogKind::Rows) => {
                    fs::write(&staged, &old).unwrap();
                    publish_official_row_catalog(&official, &staged, old_source.clone()).unwrap();
                    if !had_pak {
                        fs::rename(&pak, root.path().join("preserved.pak")).unwrap();
                    }
                }
                None => {}
            }
            fs::write(&staged, &new).unwrap();
            let StagedInstall {
                projection,
                receipt,
                digest,
                ..
            } = stage_install(&official, &staged, new_source.clone()).unwrap();
            let directory = exclusive(&official);
            if stop < Prepared {
                reserve_only(&official, &directory, digest, stop == Hardlink).unwrap();
            } else {
                begin_publication(&official, &directory, digest)
                    .unwrap()
                    .unwrap();
            }
            if stop >= Projection {
                publish_official_file(projection, &official.join(OFFICIAL_ROW_CATALOG)).unwrap();
                directory.sync_all().unwrap();
            }
            if stop >= Pak {
                fs::rename(&staged, &pak).unwrap();
                sync_parent(&pak).unwrap();
            }
            if stop == Receipt {
                publish_official_file(receipt, &official.join(OFFICIAL_INSTALL_RECORD)).unwrap();
                directory.sync_all().unwrap();
            }
            if matches!(stop, Prepared | Receipt)
                && let Some(kind) = existing
            {
                // A failed sync on retry must keep the visible marker and
                // backup until both recorded renames are known to be durable.
                let marker = official.join(INSTALL_TRANSACTION);
                let before = fs::read(&marker).unwrap();
                let failed_sync = fs::File::open("/dev/null").unwrap();
                assert!(begin_publication(&official, &failed_sync, digest).is_err());
                assert_eq!(fs::read(marker).unwrap(), before);
                assert!(kind.backup_path(&official).exists());
            }
            drop(directory);

            if stop == Receipt {
                assert!(installed_rows(&official, &old_profile).is_err());
                assert!(explicit_rows(&official, &old_profile).is_err());
                assert_eq!(installed_rows(&official, &new_profile).unwrap(), ["New"]);
                assert_eq!(explicit_rows(&official, &new_profile).unwrap(), ["New"]);
                if let Some(kind) = existing {
                    let backup = kind.backup_path(&official);
                    fs::remove_file(&backup).unwrap();
                    sync_parent(&backup).unwrap();
                    assert_eq!(installed_rows(&official, &new_profile).unwrap(), ["New"]);
                }
                fs::write(official.join(OFFICIAL_ROW_CATALOG), b"corrupt").unwrap();
                assert!(installed_rows(&official, &new_profile).is_err());
            } else {
                let old_visible = || {
                    assert!(installed_rows(&official, &new_profile).is_err());
                    if existing.is_some() {
                        assert_eq!(installed_rows(&official, &old_profile).unwrap(), ["Old"]);
                    } else {
                        assert!(installed_rows(&official, &old_profile).is_err());
                    }
                    assert!(explicit_rows(&official, &new_profile).is_err());
                    if had_pak {
                        assert_eq!(explicit_rows(&official, &old_profile).unwrap(), ["Old"]);
                    } else {
                        assert!(explicit_rows(&official, &old_profile).is_err());
                    }
                };
                old_visible();
                // Fail again with a different staged update. The original
                // receipt must still select the same backup, if any.
                fs::write(&staged, &other).unwrap();
                let alternate = stage_install(&official, &staged, other_source.clone()).unwrap();
                let directory = exclusive(&official);
                begin_publication(&official, &directory, alternate.digest)
                    .unwrap()
                    .unwrap();
                publish_official_file(alternate.projection, &official.join(OFFICIAL_ROW_CATALOG))
                    .unwrap();
                directory.sync_all().unwrap();
                drop(directory);
                old_visible();
            }

            fs::write(&staged, &new).unwrap();
            publish_official_row_catalog(&official, &staged, new_source.clone()).unwrap();
            assert_eq!(installed_rows(&official, &new_profile).unwrap(), ["New"]);
            assert_eq!(explicit_rows(&official, &new_profile).unwrap(), ["New"]);
            assert_eq!(fs::read(&pak).unwrap(), new);
            assert!(!official.join(INSTALL_TRANSACTION).exists());
            for kind in [InstalledCatalogKind::Rows, InstalledCatalogKind::Pak] {
                assert!(!kind.backup_path(&official).exists());
            }
        }
    }
}

#[test]
fn configured_tables_and_player_preparation_select_the_committed_pak() {
    use crate::{
        authored_world_bootstrap::AuthoredWorldBootstrap,
        config::{NetworkConfig, PlayerPersistenceConfig},
        gameplay_profile::{FreshPlayerValues, fresh_player_profile},
        network::{data_tables, peer_lab_config, prepare_run_in_data_dir},
    };

    let root = tempfile::tempdir().unwrap();
    let official = root.path().join(OFFICIAL_DIR);
    fs::create_dir(&official).unwrap();
    let published_pak = official.join(OFFICIAL_DATA_PAK);
    let staged = root.path().join("download.pak");
    let gameplay = root.path().join("authored.json");
    let old_release = ReleaseProfile::fixture_path("3.0.38");
    let new_release = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let old = ReleaseProfile::load(&old_release).unwrap();
    let new = ReleaseProfile::load(&new_release).unwrap();

    let make_pak = |growth| {
        crate::pak_writer::fresh_join_pak_with(&[(
            "Character/D_CharacterGrowth.json",
            crate::pak_writer::table_json(growth),
        )])
    };
    let old_bytes = make_pak(&["Creature", "Player"]);
    fs::write(&staged, &old_bytes).unwrap();
    let recipe = fresh_player_profile(
        &mut DataPak::open(&staged).unwrap(),
        &FreshPlayerValues::default(),
    )
    .unwrap();
    fs::write(&gameplay, serde_json::to_vec(&recipe).unwrap()).unwrap();
    let old_source = crate::pak_writer::official_install_record(&old_bytes, &old.pin);
    publish_official_row_catalog(&official, &staged, old_source).unwrap();

    let alias = root.path().join("explicit-pak-alias");
    std::os::unix::fs::symlink(&published_pak, &alias).unwrap();
    let network = NetworkConfig {
        release_profile: Some(old_release),
        authored_gameplay: Some(gameplay),
        data_pak: Some(alias),
        player_persistence: Some(PlayerPersistenceConfig {
            prospect_id: "authored".into(),
            map_url: "/Authored/Maps/Workshop".into(),
            prospect_row: "AuthoredWorkshop".into(),
            difficulty: 2,
        }),
        authored_world: Some(AuthoredWorldBootstrap {
            seed: 42,
            seed_initialised: true,
            flod_tile_count: 0,
            clock: None,
        }),
        ..Default::default()
    };
    let next_network = NetworkConfig {
        release_profile: Some(new_release),
        ..network.clone()
    };
    let tables = |network| {
        let mut tables = data_tables(network)?.context("missing configured tables")?;
        Ok::<_, anyhow::Error>(tables.rows(CHARACTER_GROWTH_TABLE)?.to_vec())
    };
    let prepare = |network| {
        let (_, players) =
            prepare_run_in_data_dir(network, peer_lab_config(network), 30, root.path())?;
        Ok::<_, anyhow::Error>(
            players
                .context("missing prepared players")?
                .initial_vitals
                .growth_row,
        )
    };
    assert_eq!(tables(&network).unwrap(), ["Creature", "Player"]);
    assert_eq!(prepare(&network).unwrap(), 1);

    let new_bytes = make_pak(&["Player", "Creature"]);
    fs::write(&staged, &new_bytes).unwrap();
    let new_source = crate::pak_writer::official_install_record(&new_bytes, &new.pin);
    let staged_install = stage_install(&official, &staged, new_source).unwrap();
    let directory = exclusive(&official);
    let transaction = begin_publication(&official, &directory, staged_install.digest).unwrap();
    publish_official_file(
        staged_install.projection,
        &official.join(OFFICIAL_ROW_CATALOG),
    )
    .unwrap();
    directory.sync_all().unwrap();
    fs::rename(&staged, &published_pak).unwrap();
    sync_parent(&published_pak).unwrap();
    assert!(tables(&network).is_err());
    assert!(prepare(&network).is_err());
    drop(directory);

    assert_eq!(tables(&network).unwrap(), ["Creature", "Player"]);
    assert_eq!(prepare(&network).unwrap(), 1);
    assert!(tables(&next_network).is_err());
    assert!(prepare(&next_network).is_err());

    let directory = exclusive(&official);
    publish_official_file(
        staged_install.receipt,
        &official.join(OFFICIAL_INSTALL_RECORD),
    )
    .unwrap();
    directory.sync_all().unwrap();
    drop(directory);
    assert!(tables(&network).is_err());
    assert!(prepare(&network).is_err());
    assert_eq!(tables(&next_network).unwrap(), ["Player", "Creature"]);
    assert_eq!(prepare(&next_network).unwrap(), 0);

    let directory = exclusive(&official);
    finish_publication(&official, &directory, transaction, staged_install.digest).unwrap();
}

#[test]
fn identical_receipt_can_repair_a_damaged_or_interrupted_install() {
    let profile = ReleaseProfile::parse(include_str!("../../../config/release.toml")).unwrap();
    let root = tempfile::tempdir().unwrap();
    let official = root.path().join(OFFICIAL_DIR);
    fs::create_dir(&official).unwrap();
    let staged = root.path().join("download.pak");
    let original = pak_bytes("Original");
    let source = crate::pak_writer::official_install_record(&original, &profile.pin);
    let install = || {
        fs::write(&staged, &original).unwrap();
        publish_official_row_catalog(&official, &staged, source.clone()).unwrap()
    };
    fs::write(official.join(OFFICIAL_INSTALL_RECORD), [0xff]).unwrap();
    let installed = install();
    assert_eq!(installed_rows(&official, &profile).unwrap(), ["Original"]);
    let projection = official.join(OFFICIAL_ROW_CATALOG);
    fs::write(&projection, b"corrupt").unwrap();
    assert!(installed_rows(&official, &profile).is_err());
    assert_eq!(install(), installed);

    let other = pak_bytes("Other");
    let other_source = crate::pak_writer::official_install_record(&other, &profile.pin);
    fs::write(&staged, &other).unwrap();
    let alternate = stage_install(&official, &staged, other_source).unwrap();
    let directory = exclusive(&official);
    begin_publication(&official, &directory, alternate.digest)
        .unwrap()
        .unwrap();
    publish_official_file(alternate.projection, &projection).unwrap();
    directory.sync_all().unwrap();
    drop(directory);
    assert_eq!(installed_rows(&official, &profile).unwrap(), ["Original"]);

    assert_eq!(install(), installed);
    assert_eq!(installed_rows(&official, &profile).unwrap(), ["Original"]);
    assert!(!official.join(INSTALL_TRANSACTION).exists());
    assert!(!InstalledCatalogKind::Rows.backup_path(&official).exists());
}

#[test]
fn projection_publication_checks_the_whole_pair_and_never_resurrects_the_pak() {
    let profile = ReleaseProfile::parse(include_str!("../../../config/release.toml")).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let official = directory.path().join(OFFICIAL_DIR);
    let pak = official.join(OFFICIAL_DATA_PAK);
    let staged = directory.path().join("download.pak");
    let projection = official.join(OFFICIAL_ROW_CATALOG);
    fs::create_dir_all(pak.parent().unwrap()).unwrap();

    let old = pak_bytes("Old");
    let new = pak_bytes("New");
    let legacy = crate::pak_writer::official_install_record(&old, &profile.pin);
    let replacement = crate::pak_writer::official_install_record(&new, &profile.pin);
    fs::write(&pak, &old).unwrap();
    fs::write(&staged, &new).unwrap();
    write_install_record(&official, &legacy).unwrap();

    let open = || open_installed_catalog(&official, &profile, false);
    assert!(matches!(open().unwrap(), InstalledCatalog::Pak(_)));
    assert!(open_installed_catalog(&official, &profile, true).is_err());
    assert!(publish_official_row_catalog(&official, &staged, legacy).is_err());
    let shared = lock_official_data(&official, FlockOperation::NonBlockingLockShared).unwrap();
    let error = publish_official_row_catalog(&official, &staged, replacement.clone()).unwrap_err();
    assert!(format!("{error:#}").contains("lock official data directory"));
    drop(shared);
    assert!(matches!(open().unwrap(), InstalledCatalog::Pak(_)));
    assert_eq!(fs::read(&pak).unwrap(), old);
    assert!(!projection.exists());

    let record = publish_official_row_catalog(&official, &staged, replacement.clone()).unwrap();
    assert_eq!(fs::read(&pak).unwrap(), new);
    assert!(!staged.exists());
    assert!(matches!(open().unwrap(), InstalledCatalog::Rows(_)));

    let bytes = fs::read(&projection).unwrap();
    let mut tampered = bytes.clone();
    tampered[0] ^= 1;
    fs::write(&projection, tampered).unwrap();
    assert!(open().is_err(), "same-size projection replacement");
    fs::rename(&projection, &staged).unwrap();
    assert!(open().is_err(), "missing projection with modern receipt");
    fs::write(&projection, bytes).unwrap();

    let mut wrong_provenance = record.clone();
    wrong_provenance["sha256"] = serde_json::json!("0".repeat(64));
    write_install_record(&official, &wrong_provenance).unwrap();
    assert!(open().is_err(), "projection source differs from receipt");

    write_install_record(&official, &replacement).unwrap();
    assert!(
        open().is_err(),
        "legacy receipt with uncommitted projection"
    );
    write_install_record(&official, &record).unwrap();
    fs::rename(&pak, directory.path().join("preserved.pak")).unwrap();
    assert!(matches!(open().unwrap(), InstalledCatalog::Rows(_)));
}
