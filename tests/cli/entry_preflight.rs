use std::{ffi::OsString, fs, net::UdpSocket, path::Path, process::Output};

use icarus_bevy::{
    authored_world_bootstrap::AuthoredWorldBootstrap,
    config::{NetworkConfig, ServerConfig},
    data_pak::DataPak,
    experimental::release::ReleaseProfile,
    gameplay_profile::{FreshPlayerValues, fresh_player_profile},
    native_hosting::HostingConfig,
    network,
    spawn_placement::SpawnPoint,
};
use serde_json::{Value, json};

use crate::{cli, pak_writer};

const PASSWORD: &str = "authored-entry-password-sentinel";

fn write_config(path: &Path, config: &ServerConfig) {
    let mut document = toml::Value::try_from(config).unwrap();
    document["network"]
        .as_table_mut()
        .unwrap()
        .insert("join_password".into(), toml::Value::String(PASSWORD.into()));
    fs::write(path, toml::to_string(&document).unwrap()).unwrap();
}

fn assert_failed_preflight(output: Output, stage: &str) {
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert_eq!(
        serde_json::from_slice::<Value>(&output.stderr).unwrap(),
        json!({"event": "fatal", "error": "entry preflight failed", "stage": stage})
    );
}

#[test]
fn entry_preflight_cli_redacts_rejected_arguments_and_configuration() {
    use std::os::unix::ffi::OsStringExt;

    let mut invalid_flag = format!("--preflight-entry={PASSWORD}").into_bytes();
    invalid_flag.push(0xff);
    let output = cli()
        .arg("check-config")
        .arg(OsString::from_vec(invalid_flag))
        .output()
        .unwrap();
    assert_failed_preflight(output, "arguments");

    let output = cli().args(["run", "--preflight-entry"]).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("unexpected argument"));

    let output = cli()
        .args(["check-config", "--preflight-entry", "--tick-hz", PASSWORD])
        .output()
        .unwrap();
    assert_failed_preflight(output, "arguments");

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("server.toml");
    fs::write(&path, format!("tick_hz = \"{PASSWORD}\"")).unwrap();
    let output = cli()
        .args(["check-config", "--preflight-entry", "--config"])
        .arg(path)
        .output()
        .unwrap();
    assert_failed_preflight(output, "configuration");
}

fn host_pak(prospects: &[&str]) -> Vec<u8> {
    pak_writer::fresh_join_pak_with(&[
        (
            "Prospects/D_ProspectList.json",
            pak_writer::table_json(prospects),
        ),
        (
            "Items/D_ItemsStatic.json",
            pak_writer::table_json(&["AuthoredWater"]),
        ),
        (
            "Modifiers/D_ModifierStates.json",
            pak_writer::table_json(&["Overburdened"]),
        ),
    ])
}

fn catalog_only_host(
    game_port: u16,
    query_port: u16,
) -> (tempfile::TempDir, ServerConfig, Value, Value) {
    let directory = tempfile::tempdir().unwrap();
    let data_dir = directory.path().join("state");
    let official = data_dir.join(network::OFFICIAL_DIR);
    fs::create_dir_all(&official).unwrap();
    let staged = directory.path().join("staged.pak");
    let bytes = host_pak(&["AuthoredWorkshop"]);
    fs::write(&staged, &bytes).unwrap();
    let release_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let release = ReleaseProfile::load(&release_path).unwrap();
    let gameplay = directory.path().join("gameplay.json");
    let mut recipe = fresh_player_profile(
        &mut DataPak::open(&staged).unwrap(),
        &FreshPlayerValues::default(),
    )
    .unwrap();
    let modifier_values = recipe["tables"]
        .as_object_mut()
        .unwrap()
        .remove(network::MODIFIER_STATES_TABLE)
        .unwrap();
    assert_eq!(modifier_values, json!([]));
    fs::write(&gameplay, serde_json::to_vec(&recipe).unwrap()).unwrap();
    network::publish_official_row_catalog(
        &official,
        &staged,
        pak_writer::official_install_record(&bytes, &release.pin),
    )
    .unwrap();
    let compatibility_pak = official.join(network::OFFICIAL_DATA_PAK);
    fs::remove_file(&compatibility_pak).unwrap();
    assert!(!staged.exists());

    let config = ServerConfig {
        data_dir,
        network: NetworkConfig {
            enabled: true,
            bind: "127.0.0.1".parse().unwrap(),
            port: game_port,
            max_players: 1,
            release_profile: Some(release_path),
            installed_row_catalog: true,
            authored_gameplay: Some(gameplay),
            authored_world: Some(AuthoredWorldBootstrap {
                seed: 42,
                seed_initialised: true,
                flod_tile_count: 0,
                clock: None,
            }),
            hosting: Some(HostingConfig {
                query_bind: "127.0.0.1".parse().unwrap(),
                query_port,
                private_ip: "127.0.0.1".parse().unwrap(),
                seconds: 60,
                name: "Authored Workshop".into(),
                map_url: "/Authored/Maps/Workshop".into(),
                prospect_id: "authored-workshop".into(),
                prospect_row: "AuthoredWorkshop".into(),
                lobby_name: "Workshop".into(),
                difficulty: 2,
            }),
            ..NetworkConfig::default()
        },
        ..ServerConfig::default()
    };
    (directory, config, recipe, modifier_values)
}

#[test]
fn entry_preflight_cli_checks_catalog_only_host_without_opening_state_or_listeners() {
    // Keep both addresses occupied throughout. This check must stop before bind.
    let game = UdpSocket::bind("127.0.0.1:0").unwrap();
    let query = UdpSocket::bind("127.0.0.1:0").unwrap();
    let (directory, mut config, recipe, modifier_values) = catalog_only_host(
        game.local_addr().unwrap().port(),
        query.local_addr().unwrap().port(),
    );
    let release = ReleaseProfile::load(config.network.release_profile.as_ref().unwrap()).unwrap();
    let data_dir = config.data_dir.clone();
    let official = data_dir.join(network::OFFICIAL_DIR);
    let compatibility_pak = official.join(network::OFFICIAL_DATA_PAK);
    let gameplay = config.network.authored_gameplay.clone().unwrap();
    let write_gameplay = |recipe: &Value| {
        fs::write(&gameplay, serde_json::to_vec(recipe).unwrap()).unwrap();
    };
    let config_file = directory.path().join("server.toml");
    let receipt_path = official.join("install.json");
    let initial_receipt = fs::read(&receipt_path).unwrap();
    let catalog_path = official.join(network::OFFICIAL_ROW_CATALOG);
    let initial_catalog = fs::read(&catalog_path).unwrap();
    let check = |config: &ServerConfig| {
        write_config(&config_file, config);
        let output = cli()
            .args(["check-config", "--preflight-entry", "--config"])
            .arg(&config_file)
            .output()
            .unwrap();
        assert!(!String::from_utf8_lossy(&output.stdout).contains(PASSWORD));
        assert!(!String::from_utf8_lossy(&output.stderr).contains(PASSWORD));
        let entries: Vec<_> = fs::read_dir(&data_dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(entries, [OsString::from(network::OFFICIAL_DIR)]);
        assert_eq!(fs::read(&catalog_path).unwrap(), initial_catalog);
        assert!(!compatibility_pak.exists());
        output
    };

    // Distinguish the default, one trial point and round-robin placement
    // without printing any coordinates.
    let point = |z| SpawnPoint {
        x: 12345.0,
        y: -6789.0,
        z,
        yaw: None,
    };
    let mut placed = config.clone();
    for (points, delay, acks) in [
        (vec![], 0, false),
        (vec![point(150.0)], 600_000, false),
        (vec![point(150.0), point(300.0)], 0, true),
    ] {
        placed.network.spawn.points = points;
        placed.network.server_frozen_movement_release_delay_ms = delay;
        placed.network.pawn_move_acks = acks;
        let success = check(&placed);
        assert!(
            success.status.success(),
            "{}",
            String::from_utf8_lossy(&success.stderr)
        );
        let report: Value = serde_json::from_slice(&success.stdout).unwrap();
        assert_eq!(
            report,
            json!({
                "event": "entry_preflight",
                "release_build_id": release.pin.build_id,
                "catalog_source": "installed_rows",
                "hosting": true,
                "spawn_points": placed.network.spawn.points.len(),
                "server_frozen_movement_release_delay_ms": delay,
                "pawn_move_acks": acks,
                "player_persistence": false,
                "icarus_compatible": false,
                "gameplay_ready": false,
            })
        );
    }
    assert_eq!(fs::read(&receipt_path).unwrap(), initial_receipt);

    // The recipe omits the prospect table. A matching row in a configured
    // pak must not hide a second occurrence or an empty name.
    assert!(recipe["tables"].get(network::PROSPECT_LIST_TABLE).is_none());
    let pak = directory.path().join("explicit.pak");
    let mut explicit = config.clone();
    explicit.network.installed_row_catalog = false;
    explicit.network.data_pak = Some(pak.clone());
    fs::write(&pak, host_pak(&["OtherWorkshop", "AuthoredWorkshop"])).unwrap();
    let valid = check(&explicit);
    assert!(valid.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&valid.stdout).unwrap()["catalog_source"],
        "configured_pak"
    );
    for extra in ["AuthoredWorkshop", ""] {
        fs::write(&pak, host_pak(&["AuthoredWorkshop", extra])).unwrap();
        assert_failed_preflight(check(&explicit), "inputs");
    }

    // The map and class exports share a static identity cache even when
    // there is no authored replication declaration. A level package uses
    // no_load, unlike the controller package with the same spelling.
    let mut conflicting = config.clone();
    conflicting.network.hosting.as_mut().unwrap().map_url = release
        .player_controller
        .as_ref()
        .unwrap()
        .archetype
        .last()
        .unwrap()
        .path
        .clone();
    assert_failed_preflight(check(&conflicting), "inputs");

    // A connected-player record can also conflict with the outer of a
    // different class. The disabled plan must not contribute any paths.
    let mut profile: toml::Value = toml::from_str(
        &fs::read_to_string(config.network.release_profile.as_ref().unwrap()).unwrap(),
    )
    .unwrap();
    let outer = &mut profile["game_state"]["connected_player_record"][1]["no_load"];
    *outer = toml::Value::Boolean(!outer.as_bool().unwrap());
    let profile_path = directory.path().join("conflicting.toml");
    fs::write(&profile_path, toml::to_string(&profile).unwrap()).unwrap();
    let mut records = config.clone();
    records.network.release_profile = Some(profile_path);
    assert_failed_preflight(check(&records), "inputs");
    records.network.connected_player_records = false;
    assert_failed_preflight(check(&records), "entry_plan");

    // Independent library callers may install legacy returning characters.
    // They still need modifier values when the catalog contains the table.
    let prepare_legacy = || {
        network::prepare_run_in_data_dir(
            &config.network,
            network::peer_lab_config(&config.network),
            config.tick_hz,
            &config.data_dir,
        )
    };
    let error = prepare_legacy().err().unwrap();
    assert!(
        format!("{error:#}").contains("missing authored gameplay table D_ModifierStates"),
        "{error:#}"
    );
    let mut complete = recipe.clone();
    complete["tables"][network::MODIFIER_STATES_TABLE] = modifier_values;
    write_gameplay(&complete);
    assert!(prepare_legacy().is_ok());

    // Startup still requires the authored inventory declaration.
    let mut incomplete = recipe.clone();
    incomplete["tables"]
        .as_object_mut()
        .unwrap()
        .remove(network::INVENTORY_TABLE)
        .unwrap();
    write_gameplay(&incomplete);
    assert_failed_preflight(check(&config), "inputs");
    write_gameplay(&recipe);

    config.network.server_frozen_movement_release = false;
    assert_failed_preflight(check(&config), "entry_plan");
    config.network.server_frozen_movement_release = true;

    config.network.hosting.as_mut().unwrap().prospect_row = "MissingAuthoredProspect".into();
    assert_failed_preflight(check(&config), "inputs");
    assert_eq!(fs::read(&receipt_path).unwrap(), initial_receipt);

    config.network.hosting.as_mut().unwrap().prospect_row = "AuthoredWorkshop".into();
    let mut damaged: Value = serde_json::from_slice(&initial_receipt).unwrap();
    damaged["catalog"]["sha256"] = Value::String("0".repeat(64));
    let damaged = serde_json::to_vec(&damaged).unwrap();
    fs::write(&receipt_path, &damaged).unwrap();
    assert_failed_preflight(check(&config), "inputs");
    assert_eq!(fs::read(receipt_path).unwrap(), damaged);
}

#[test]
fn entry_preflight_hosted_run_prioritizes_game_bind_and_releases_it_on_query_failure() {
    use icarus_bevy::persistence::SnapshotStore;

    let game = UdpSocket::bind("127.0.0.1:0").unwrap();
    // Backend startup always stops at its query bind, before external activity.
    let query = UdpSocket::bind("127.0.0.1:0").unwrap();
    let game_address = game.local_addr().unwrap();
    let (directory, config, _, _) =
        catalog_only_host(game_address.port(), query.local_addr().unwrap().port());
    let config_file = directory.path().join("server.toml");
    write_config(&config_file, &config);
    let run = |expected: &str| {
        let output = cli()
            .args(["run", "--max-ticks", "1", "--config"])
            .arg(&config_file)
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!stderr.contains(PASSWORD));
        let fatal: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(fatal["event"], "fatal");
        assert!(
            fatal["error"].as_str().unwrap().starts_with(expected),
            "{fatal}"
        );
        assert!(
            SnapshotStore::open_existing(&config.data_dir)
                .unwrap()
                .load()
                .unwrap()
                .is_none()
        );
    };

    run("bind session listener:");
    drop(game);
    run("bind hosting query listener:");
    drop(UdpSocket::bind(game_address).expect("game port released on query-listener failure"));
    drop(query);
}
