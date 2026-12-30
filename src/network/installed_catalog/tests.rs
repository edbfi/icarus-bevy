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
    let mut pak = open_configured_data_pak(&path, None, || Ok(Some(profile.pin.clone())))?;
    pak.table_rows(SESSION_FLAGS_TABLE)
}

#[test]
fn catalog_surveys_the_table_groups_used_for_join_and_restore() {
    for table in crate::gameplay_profile::FRESH_JOIN_TABLES
        .iter()
        .chain(&crate::network::INVENTORY_RESTORE_TABLES)
        .chain(&crate::network::STAT_RESTORE_TABLES)
    {
        assert!(
            RUNTIME_ROW_TABLES.contains(table),
            "unsurveyed table {table}"
        );
    }
}

#[test]
fn projection_only_reader_rejects_a_pak_receipt_before_opening_its_transaction() {
    let root = tempfile::tempdir().unwrap();
    let official = root.path().join(OFFICIAL_DIR);
    fs::create_dir(&official).unwrap();
    let profile = ReleaseProfile::parse(include_str!("../../../config/release.toml")).unwrap();
    let receipt = crate::pak_writer::official_install_record(&pak_bytes("Old"), &profile.pin);
    write_install_record(&official, &receipt).unwrap();
    fs::write(official.join(INSTALL_TRANSACTION), b"invalid transaction").unwrap();

    let error = crate::network::installed_row_catalog(root.path(), &profile).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("install record has no row catalog")
    );
}

#[test]
fn explicit_pak_without_install_metadata_needs_only_directory_search_access() {
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().unwrap();
    let official = root.path().join(OFFICIAL_DIR);
    let path = official.join(OFFICIAL_DATA_PAK);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let original = pak_bytes("Unmanaged");
    fs::write(&path, &original).unwrap();

    // This is also the first-install window before the publisher creates its
    // marker. The reader can use the pak it opened before probing metadata.
    let lock = exclusive(&official);
    let permissions = fs::metadata(&official).unwrap().permissions();
    fs::set_permissions(&official, fs::Permissions::from_mode(0o100)).unwrap();
    let read = |hint| {
        open_configured_data_pak(&path, hint, || panic!("ordinary explicit pak"))?
            .table_rows(SESSION_FLAGS_TABLE)
    };
    let results = [read(None), read(Some(official.as_path()))];
    fs::set_permissions(&official, permissions).unwrap();
    for rows in results {
        assert_eq!(rows.unwrap(), ["Unmanaged"]);
    }

    let profile = ReleaseProfile::parse(include_str!("../../../config/release.toml")).unwrap();
    let record = crate::pak_writer::official_install_record(&original, &profile.pin);
    write_install_record(&official, &record).unwrap();
    let error = explicit_rows(&official, &profile).unwrap_err();
    assert!(error.to_string().contains("lock official data directory"));
    drop(lock);
    assert_eq!(explicit_rows(&official, &profile).unwrap(), ["Unmanaged"]);
}

fn exclusive(official: &Path) -> OfficialDataLock {
    lock_official_data(official, FlockOperation::NonBlockingLockExclusive).unwrap()
}

#[test]
fn dropping_official_lock_releases_ownership_with_a_duplicate_open() {
    let official = tempfile::tempdir().unwrap();
    let path = official.path();
    for operation in [
        FlockOperation::NonBlockingLockShared,
        FlockOperation::NonBlockingLockExclusive,
    ] {
        let owner = lock_official_data(path, operation).unwrap();
        let inherited = owner.file.try_clone().unwrap();
        assert!(lock_official_data(path, FlockOperation::NonBlockingLockExclusive).is_err());
        drop(owner);

        let successor = exclusive(path);
        drop(inherited);
        assert!(lock_official_data(path, FlockOperation::NonBlockingLockExclusive).is_err());
        drop(successor);
        exclusive(path);
    }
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
        (None, true),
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
                None if had_pak => fs::write(&pak, &old).unwrap(),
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
                reserve_only(&official, &directory.file, digest, stop == Hardlink).unwrap();
            } else {
                begin_publication(&official, &directory.file, digest)
                    .unwrap()
                    .unwrap();
            }
            if stop >= Projection {
                publish_official_file(projection, &official.join(OFFICIAL_ROW_CATALOG)).unwrap();
                directory.file.sync_all().unwrap();
            }
            if stop >= Pak {
                fs::rename(&staged, &pak).unwrap();
                sync_parent(&pak).unwrap();
            }
            if stop == Receipt {
                publish_official_file(receipt, &official.join(OFFICIAL_INSTALL_RECORD)).unwrap();
                directory.file.sync_all().unwrap();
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
                    if existing.is_some() && had_pak {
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
                begin_publication(&official, &directory.file, alternate.digest)
                    .unwrap()
                    .unwrap();
                publish_official_file(alternate.projection, &official.join(OFFICIAL_ROW_CATALOG))
                    .unwrap();
                directory.file.sync_all().unwrap();
                drop(directory);
                old_visible();
                let directory = exclusive(&official);
                fs::rename(&staged, &pak).unwrap();
                sync_parent(&pak).unwrap();
                drop(directory);
                old_visible();

                if matches!(existing, Some(InstalledCatalogKind::Rows)) && had_pak && stop == Pak {
                    // Return to the original build while another receipt is still pending.
                    fs::write(&staged, &old).unwrap();
                    publish_official_row_catalog(&official, &staged, old_source.clone()).unwrap();
                    assert_eq!(installed_rows(&official, &old_profile).unwrap(), ["Old"]);
                    assert_eq!(explicit_rows(&official, &old_profile).unwrap(), ["Old"]);
                    assert!(!official.join(INSTALL_TRANSACTION).exists());
                } else {
                    let directory = exclusive(&official);
                    publish_official_file(
                        alternate.receipt,
                        &official.join(OFFICIAL_INSTALL_RECORD),
                    )
                    .unwrap();
                    directory.file.sync_all().unwrap();
                    drop(directory);
                    assert_eq!(installed_rows(&official, &new_profile).unwrap(), ["Other"]);
                    assert_eq!(explicit_rows(&official, &new_profile).unwrap(), ["Other"]);
                }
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
    use std::os::unix::fs::{PermissionsExt, symlink};

    use crate::{
        authored_world_bootstrap::AuthoredWorldBootstrap,
        config::{NetworkConfig, PlayerPersistenceConfig},
        gameplay_profile::{FreshPlayerValues, fresh_player_profile},
        network::{data_tables, peer_lab_config, prepare_run_in_data_dir},
    };

    let tables = |network: &NetworkConfig| {
        let mut tables = data_tables(network)?.context("missing configured tables")?;
        Ok::<_, anyhow::Error>(tables.rows(CHARACTER_GROWTH_TABLE)?.to_vec())
    };
    let prepare = |network: &NetworkConfig, data_dir: &Path| {
        let (_, players) =
            prepare_run_in_data_dir(network, peer_lab_config(network), 30, data_dir)?;
        Ok::<_, anyhow::Error>(
            players
                .context("missing prepared players")?
                .initial_vitals
                .growth_row,
        )
    };
    let root = tempfile::tempdir().unwrap();
    let official = root.path().join(OFFICIAL_DIR);
    let managed_directory = root.path().join("managed-content");
    fs::create_dir(&managed_directory).unwrap();
    symlink(&managed_directory, &official).unwrap();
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
    let data_directory = published_pak.parent().unwrap();
    let payload_directory = root.path().join("shared-payload");
    fs::rename(data_directory, &payload_directory).unwrap();
    symlink(&payload_directory, data_directory).unwrap();

    let unmanaged = root
        .path()
        .join("unmanaged-content")
        .join(OFFICIAL_DATA_PAK);
    fs::create_dir_all(unmanaged.parent().unwrap()).unwrap();
    fs::hard_link(&published_pak, &unmanaged).unwrap();
    let mut unmanaged_pak = open_configured_data_pak(&unmanaged, Some(&official), || {
        panic!("ordinary explicit pak")
    })
    .unwrap();
    assert_eq!(
        unmanaged_pak.table_rows(CHARACTER_GROWTH_TABLE).unwrap(),
        ["Creature", "Player"]
    );

    let physical = managed_directory.join(OFFICIAL_DATA_PAK);
    let alias = root.path().join("links/compatibility.pak");
    fs::create_dir_all(alias.parent().unwrap()).unwrap();
    symlink(
        Path::new("..").join(OFFICIAL_DIR).join(OFFICIAL_DATA_PAK),
        &alias,
    )
    .unwrap();
    let parent_alias = alias.with_file_name("parent-component.pak");
    symlink(
        "../official/Icarus/Content/../Content/Data/data.pak",
        &parent_alias,
    )
    .unwrap();
    fs::create_dir(payload_directory.join("subdir")).unwrap();
    let data_detour = alias.with_file_name("data-detour.pak");
    symlink(
        "../official/Icarus/Content/Data/subdir/../data.pak",
        &data_detour,
    )
    .unwrap();
    let private = official.join("Icarus/Content/private");
    fs::create_dir(&private).unwrap();
    let inaccessible_alias = alias.with_file_name("inaccessible-parent.pak");
    symlink(
        "../official/Icarus/Content/private/../Data/data.pak",
        &inaccessible_alias,
    )
    .unwrap();
    let unmanaged_anchor = root.path().join("unmanaged-content/Icarus/anchor");
    fs::create_dir(&unmanaged_anchor).unwrap();
    symlink(&unmanaged_anchor, official.join("Icarus/displaced")).unwrap();
    let unmanaged_alias = alias.with_file_name("parent-after-link.pak");
    symlink(
        "../official/Icarus/displaced/../Content/Data/data.pak",
        &unmanaged_alias,
    )
    .unwrap();
    let conventional_alias = root
        .path()
        .join("unmanaged")
        .join(OFFICIAL_DIR)
        .join(OFFICIAL_DATA_PAK);
    fs::create_dir_all(conventional_alias.parent().unwrap()).unwrap();
    symlink(&physical, &conventional_alias).unwrap();
    let cycle = root.path().join("cycle.pak");
    symlink("cycle.pak", &cycle).unwrap();
    let mut link_limit = published_pak.clone();
    // The aliases, the official symlink and Data together take 40 links.
    for step in 0..38 {
        let next = root.path().join(format!("link-{step}.pak"));
        symlink(link_limit, &next).unwrap();
        link_limit = next;
    }
    let excess_links = root.path().join("excess-links.pak");
    symlink(&link_limit, &excess_links).unwrap();

    // Both installations expose the same physical pak, but the explicit
    // path traverses their compatibility slots in a definite order.
    let other_data_dir = root.path().join("other");
    let other_official = other_data_dir.join(OFFICIAL_DIR);
    let other_pak = other_official.join(OFFICIAL_DATA_PAK);
    let other_data = other_pak.parent().unwrap();
    fs::create_dir_all(other_data.parent().unwrap()).unwrap();
    symlink(data_directory, other_data).unwrap();
    let network = NetworkConfig {
        release_profile: Some(old_release),
        authored_gameplay: Some(gameplay),
        data_pak: Some(alias.clone()),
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
    let managed_paths = [
        alias,
        physical,
        conventional_alias,
        parent_alias,
        data_detour,
        link_limit,
    ];
    let configured_paths = |base: &NetworkConfig| {
        managed_paths.each_ref().map(|path| NetworkConfig {
            data_pak: Some(path.clone()),
            ..base.clone()
        })
    };
    let old_networks = configured_paths(&network);
    let next_networks = configured_paths(&next_network);
    let relative_paths = [
        ("Icarus", "Content/Data/data.pak"),
        ("Icarus/Content", "Data/data.pak"),
    ];
    for network in &old_networks {
        assert_eq!(tables(network).unwrap(), ["Creature", "Player"]);
        assert_eq!(prepare(network, root.path()).unwrap(), 1);
    }

    let new_bytes = make_pak(&["Player", "Creature"]);
    fs::write(&staged, &new_bytes).unwrap();
    let new_source = crate::pak_writer::official_install_record(&new_bytes, &new.pin);
    write_install_record(&other_official, &new_source).unwrap();
    let staged_install = stage_install(&official, &staged, new_source).unwrap();
    let directory = exclusive(&official);
    let transaction = begin_publication(&official, &directory.file, staged_install.digest).unwrap();
    publish_official_file(
        staged_install.projection,
        &official.join(OFFICIAL_ROW_CATALOG),
    )
    .unwrap();
    directory.file.sync_all().unwrap();
    fs::rename(&staged, &published_pak).unwrap();
    sync_parent(&published_pak).unwrap();
    let while_locked = (tables(&network), prepare(&network, &other_data_dir));
    drop(directory);

    assert_eq!(
        fs::read(network.data_pak.as_ref().unwrap()).unwrap(),
        new_bytes
    );
    assert_eq!(
        fs::read(InstalledCatalogKind::Pak.backup_path(&official)).unwrap(),
        old_bytes
    );
    // Direct slot spellings with directory suffixes predate alias discovery.
    for path in [published_pak.join("."), published_pak.join("")] {
        assert_eq!(
            fs::File::open(&path).unwrap_err().kind(),
            io::ErrorKind::NotADirectory
        );
        let direct = NetworkConfig {
            data_pak: Some(path),
            ..network.clone()
        };
        assert_eq!(tables(&direct).unwrap(), ["Creature", "Player"]);
        assert_eq!(prepare(&direct, &other_data_dir).unwrap(), 1);
    }
    for (cwd, path) in relative_paths {
        for hint in [None, Some(other_official.as_path())] {
            let path = Path::new(path);
            let directory = managed_directory.join(cwd);
            let relative = configured_slot(path, Some(&directory)).unwrap();
            assert_eq!(
                fs::canonicalize(directory.join(relative)).unwrap(),
                fs::canonicalize(&managed_directory).unwrap()
            );
            let selected = configured_pak_root(&directory.join(path), hint, None);
            assert_eq!(
                selected.unwrap().as_deref(),
                Some(managed_directory.as_path())
            );
        }
    }
    for network in &old_networks {
        assert_eq!(
            tables(network).unwrap(),
            ["Creature", "Player"],
            "{:?}",
            network.data_pak
        );
        assert_eq!(prepare(network, &other_data_dir).unwrap(), 1);
    }
    for error in [while_locked.0.unwrap_err(), while_locked.1.unwrap_err()] {
        assert!(format!("{error:#}").contains("lock official data directory"));
    }
    for network in &next_networks {
        assert!(tables(network).is_err());
        assert!(prepare(network, &other_data_dir).is_err());
    }

    let other_network = NetworkConfig {
        data_pak: Some(other_pak),
        ..next_network.clone()
    };
    assert_eq!(tables(&other_network).unwrap(), ["Player", "Creature"]);
    assert_eq!(prepare(&other_network, root.path()).unwrap(), 0);

    for path in [unmanaged, unmanaged_alias] {
        let unmanaged_network = NetworkConfig {
            data_pak: Some(path),
            ..next_network.clone()
        };
        assert_eq!(tables(&unmanaged_network).unwrap(), ["Creature", "Player"]);
        assert_eq!(prepare(&unmanaged_network, root.path()).unwrap(), 1);
    }

    let alias_as_directory = network.data_pak.as_ref().unwrap().join(".");
    let path_errors = |path| {
        let invalid = NetworkConfig {
            data_pak: Some(path),
            ..network.clone()
        };
        [
            tables(&invalid).err(),
            prepare(&invalid, &other_data_dir).err(),
        ]
        .map(|error| {
            let error = error.as_ref()?;
            error.downcast_ref::<io::Error>()?.raw_os_error()
        })
    };
    for (path, errno) in [
        (cycle, rustix::io::Errno::LOOP),
        (excess_links, rustix::io::Errno::LOOP),
        (alias_as_directory, rustix::io::Errno::NOTDIR),
    ] {
        assert_eq!(path_errors(path), [Some(errno.raw_os_error()); 2]);
    }
    fs::set_permissions(&private, fs::Permissions::from_mode(0o000)).unwrap();
    let denied = fs::metadata(private.join(".."))
        .is_err_and(|error| error.kind() == io::ErrorKind::PermissionDenied);
    let errors = path_errors(inaccessible_alias);
    fs::set_permissions(&private, fs::Permissions::from_mode(0o700)).unwrap();
    if denied {
        assert_eq!(errors, [Some(rustix::io::Errno::ACCESS.raw_os_error()); 2]);
    }

    let directory = exclusive(&official);
    publish_official_file(
        staged_install.receipt,
        &official.join(OFFICIAL_INSTALL_RECORD),
    )
    .unwrap();
    directory.file.sync_all().unwrap();
    drop(directory);
    for network in &old_networks {
        assert!(tables(network).is_err());
        assert!(prepare(network, &other_data_dir).is_err());
    }
    for network in &next_networks {
        assert_eq!(tables(network).unwrap(), ["Player", "Creature"]);
        assert_eq!(prepare(network, &other_data_dir).unwrap(), 0);
    }
    let directory = exclusive(&official);
    finish_publication(
        &official,
        &directory.file,
        transaction,
        staged_install.digest,
    )
    .unwrap();
}

#[test]
fn committed_backup_cleanup_requires_the_linked_inode_even_for_identical_bytes() {
    let profile = ReleaseProfile::parse(include_str!("../../../config/release.toml")).unwrap();
    let root = tempfile::tempdir().unwrap();
    let official = root.path().join(OFFICIAL_DIR);
    fs::create_dir(&official).unwrap();
    let staged = root.path().join("download.pak");
    let initial = pak_bytes("Initial");
    let source = crate::pak_writer::official_install_record(&initial, &profile.pin);
    fs::write(&staged, &initial).unwrap();
    publish_official_row_catalog(&official, &staged, source).unwrap();

    let replacement = pak_bytes("Replacement");
    let next = crate::pak_writer::official_install_record(&replacement, &profile.pin);
    fs::write(&staged, &replacement).unwrap();
    let staged_install = stage_install(&official, &staged, next).unwrap();
    let directory = exclusive(&official);
    let transaction = begin_publication(&official, &directory.file, staged_install.digest).unwrap();
    let marker: serde_json::Value =
        serde_json::from_slice(&fs::read(official.join(INSTALL_TRANSACTION)).unwrap()).unwrap();
    let ownership = &marker["phase"]["publishing"]["backups"]["pak"];
    assert!(ownership["inode"].is_u64() && ownership["size"].is_u64());
    assert!(ownership.get("device").is_none());
    publish_official_file(
        staged_install.projection,
        &official.join(OFFICIAL_ROW_CATALOG),
    )
    .unwrap();
    directory.file.sync_all().unwrap();
    let pak = official.join(OFFICIAL_DATA_PAK);
    fs::rename(&staged, &pak).unwrap();
    sync_parent(&pak).unwrap();
    publish_official_file(
        staged_install.receipt,
        &official.join(OFFICIAL_INSTALL_RECORD),
    )
    .unwrap();
    directory.file.sync_all().unwrap();

    let backup = InstalledCatalogKind::Pak.backup_path(&official);
    let preserved = root.path().join("old-pak");
    fs::rename(&backup, &preserved).unwrap();
    fs::copy(&preserved, &backup).unwrap();
    assert!(
        finish_publication(
            &official,
            &directory.file,
            transaction,
            staged_install.digest
        )
        .is_err()
    );
    assert_eq!(fs::read(&backup).unwrap(), initial);
    drop(directory);
    assert_eq!(explicit_rows(&official, &profile).unwrap(), ["Replacement"]);
}

#[test]
fn refresh_repairs_damaged_previous_artifacts() {
    let profile = ReleaseProfile::parse(include_str!("../../../config/release.toml")).unwrap();
    let root = tempfile::tempdir().unwrap();
    let official = root.path().join(OFFICIAL_DIR);
    fs::create_dir(&official).unwrap();
    let staged = root.path().join("download.pak");
    let original = pak_bytes("Initial");
    let receipt = crate::pak_writer::official_install_record(&original, &profile.pin);
    fs::write(&staged, &original).unwrap();
    publish_official_row_catalog(&official, &staged, receipt).unwrap();
    fs::write(official.join(OFFICIAL_ROW_CATALOG), b"bad projection").unwrap();
    fs::write(official.join(OFFICIAL_DATA_PAK), b"bad pak").unwrap();
    assert!(installed_rows(&official, &profile).is_err());
    assert!(explicit_rows(&official, &profile).is_err());

    let replacement = pak_bytes("Replacement");
    let receipt = crate::pak_writer::official_install_record(&replacement, &profile.pin);
    fs::write(&staged, &replacement).unwrap();
    publish_official_row_catalog(&official, &staged, receipt).unwrap();
    assert_eq!(
        installed_rows(&official, &profile).unwrap(),
        ["Replacement"]
    );
    assert_eq!(explicit_rows(&official, &profile).unwrap(), ["Replacement"]);
    assert!(!official.join(INSTALL_TRANSACTION).exists());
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
    begin_publication(&official, &directory.file, alternate.digest)
        .unwrap()
        .unwrap();
    publish_official_file(alternate.projection, &projection).unwrap();
    directory.file.sync_all().unwrap();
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

#[test]
fn door_catalog_projects_only_ordered_names_and_keeps_old_installs_readable() {
    let profile = ReleaseProfile::parse(include_str!("../../../config/release.toml")).unwrap();
    let root = tempfile::tempdir().unwrap();
    let official = root.path().join(OFFICIAL_DIR);
    fs::create_dir_all(&official).unwrap();
    let staged = root.path().join("download.pak");
    let table = br#"{"Rows":[{"Name":"Second","Other":"excluded"},{"Name":"First"}]}"#;
    let bytes = crate::pak_writer::write_pak(&[
        ("Door/D_Interactable.json", table, false),
        ("Door/D_Interactions.json", table, false),
    ]);
    fs::write(&staged, &bytes).unwrap();
    let receipt = crate::pak_writer::official_install_record(&bytes, &profile.pin);
    let mut record = publish_official_row_catalog(&official, &staged, receipt).unwrap();
    let path = official.join(OFFICIAL_ROW_CATALOG);
    let raw = fs::read_to_string(&path).unwrap();
    assert!(!raw.contains("excluded") && !raw.contains("Other"));
    let mut legacy: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let InstalledCatalog::Rows(rows) = open_installed_catalog(&official, &profile, true).unwrap()
    else {
        panic!()
    };
    for table in ["D_Interactable", "D_Interactions"] {
        assert_eq!(rows.rows(table).unwrap(), ["Second", "First"]);
        legacy["tables"].as_object_mut().unwrap().remove(table);
    }
    let bytes = serde_json::to_vec(&legacy).unwrap();
    record["catalog"]["size"] = bytes.len().into();
    record["catalog"]["sha256"] = crate::hex_lower(&Sha256::digest(&bytes)).into();
    fs::write(path, bytes).unwrap();
    write_install_record(&official, &record).unwrap();
    assert!(open_installed_catalog(&official, &profile, true).is_ok());
}
