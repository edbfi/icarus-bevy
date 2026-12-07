use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    process::Command,
};

use icarus_bevy::{
    authored_world_bootstrap::AuthoredWorldBootstrap,
    config::{NetworkConfig, PlayerPersistenceConfig},
    data_pak::DataPak,
    experimental::release::ReleaseProfile,
    gameplay_profile::{FreshPlayerValues, fresh_player_profile},
    network::{
        CHARACTER_GROWTH_TABLE, OFFICIAL_DATA_PAK, OFFICIAL_DIR, data_tables, peer_lab_config,
        prepare_run_in_data_dir, write_install_record,
    },
};

use super::pak_writer;

#[test]
fn relative_managed_catalog_keeps_direct_suffix_spellings() {
    const CASE: &str = "ICARUS_TEST_RELATIVE_MANAGED_CATALOG";
    if let Some(case) = std::env::var_os(CASE) {
        let (network, path, state): (NetworkConfig, String, std::path::PathBuf) =
            serde_json::from_slice(case.as_encoded_bytes()).unwrap();
        // The child has already entered the install. Relative opens can still
        // succeed after an ancestor becomes unsearchable by absolute name.
        if path == OFFICIAL_DATA_PAK {
            fs::set_permissions(&state, fs::Permissions::from_mode(0o000)).unwrap();
            assert!(fs::File::open(&path).is_ok());
            assert!(fs::File::open("install.json").is_ok());
        }
        let results = ["", "/", "/."].map(|suffix| {
            let path = format!("{path}{suffix}");
            if !suffix.is_empty() {
                assert_eq!(
                    fs::File::open(&path).unwrap_err().kind(),
                    std::io::ErrorKind::NotADirectory
                );
            }
            let config = NetworkConfig {
                data_pak: Some(path.clone().into()),
                ..network.clone()
            };
            let rows = data_tables(&config)
                .and_then(|tables| Ok(tables.unwrap().rows(CHARACTER_GROWTH_TABLE)?.to_vec()));
            let growth = prepare_run_in_data_dir(&config, peer_lab_config(&config), 30, &state)
                .map(|(_, players)| players.unwrap().initial_vitals.growth_row);
            (
                path,
                rows.map_err(|error| format!("{error:#}")),
                growth.map_err(|error| format!("{error:#}")),
            )
        });
        for (_, rows, growth) in &results {
            assert_eq!(
                rows,
                &Ok(vec!["Creature".into(), "Player".into()]),
                "{results:?}"
            );
            assert_eq!(growth, &Ok(1), "{results:?}");
        }
        if path == "Content/Data/data.pak" {
            // An alias that resolves inside this installation must honor the
            // publisher's lock, even without a matching install hint.
            symlink(".", "Icarus").unwrap();
            let directory = fs::File::open("..").unwrap();
            rustix::fs::flock(
                &directory,
                rustix::fs::FlockOperation::NonBlockingLockExclusive,
            )
            .unwrap();
            let aliased = NetworkConfig {
                data_pak: Some(OFFICIAL_DATA_PAK.into()),
                ..network.clone()
            };
            let rows = data_tables(&aliased).map(|_| ());
            let players = prepare_run_in_data_dir(
                &aliased,
                peer_lab_config(&aliased),
                30,
                Path::new("other-state"),
            )
            .map(|_| ());
            rustix::fs::flock(&directory, rustix::fs::FlockOperation::Unlock).unwrap();
            for result in [rows, players] {
                let error = result.expect_err("the publisher holds the install lock");
                assert!(
                    format!("{error:#}").contains("lock official data directory"),
                    "{error:#}"
                );
            }
        }
        if path == OFFICIAL_DATA_PAK {
            fs::remove_file("install.json").unwrap();
            let config = NetworkConfig {
                data_pak: Some(path.into()),
                ..network
            };
            assert!(data_tables(&config).unwrap().is_some());
            prepare_run_in_data_dir(&config, peer_lab_config(&config), 30, &state).unwrap();
        }
        return;
    }

    let temp = tempfile::tempdir().unwrap();
    let state = temp.path().join("server-state");
    let official = state.join(OFFICIAL_DIR);
    let pak = official.join(OFFICIAL_DATA_PAK);
    let data = pak.parent().unwrap();
    let payload = temp.path().join("shared-payload");
    fs::create_dir_all(data.parent().unwrap()).unwrap();
    fs::create_dir(&payload).unwrap();
    symlink(payload, data).unwrap();
    let bytes = pak_writer::fresh_join_pak_with(&[(
        "Character/D_CharacterGrowth.json",
        pak_writer::table_json(&["Creature", "Player"]),
    )]);
    fs::write(&pak, &bytes).unwrap();
    let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let profile = ReleaseProfile::load(&release).unwrap();
    write_install_record(
        &official,
        &pak_writer::official_install_record(&bytes, &profile.pin),
    )
    .unwrap();
    let recipe = fresh_player_profile(
        &mut DataPak::open(&pak).unwrap(),
        &FreshPlayerValues::default(),
    )
    .unwrap();
    let gameplay = temp.path().join("authored.json");
    fs::write(&gameplay, serde_json::to_vec(&recipe).unwrap()).unwrap();
    let network = NetworkConfig {
        release_profile: Some(release),
        authored_gameplay: Some(gameplay),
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
    // The test child gets a real working directory without sharing the
    // library test process that holds the publication fixture locks.
    let runs = [
        ("Icarus", "Content/Data/data.pak"),
        ("Icarus/Content", "Data/data.pak"),
        ("", OFFICIAL_DATA_PAK),
    ]
    .map(|(cwd, path)| {
        let case = serde_json::to_string(&(&network, path, &state)).unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .current_dir(official.join(cwd))
            .env(CASE, case)
            .args([
                "--exact",
                "relative_catalog::relative_managed_catalog_keeps_direct_suffix_spellings",
            ])
            .output()
            .unwrap();
        if path == OFFICIAL_DATA_PAK {
            fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
        }
        (
            cwd,
            output.status,
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    });
    for (_, status, stdout, _) in &runs {
        assert!(
            stdout.contains("running 1 test") && status.success(),
            "{runs:?}"
        );
    }
}
