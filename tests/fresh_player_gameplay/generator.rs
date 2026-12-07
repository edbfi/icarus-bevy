use std::{fs, path::Path};

use clap::Parser;
use icarus_bevy::{experimental::release::ReleaseProfile, network};
use serde_json::{Value, json};

use super::{Options, generate};

#[path = "../pak_writer/mod.rs"]
mod pak_writer;

const RELEASE_PROFILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/config/release.toml");

#[test]
fn installed_authoring_enforces_the_server_release_profile_size_limit() {
    let directory = tempfile::tempdir().unwrap();
    let profile = directory.path().join("release.toml");
    let mut bytes = fs::read(RELEASE_PROFILE).unwrap();
    bytes.resize(64 * 1024 + 1, b' ');
    fs::write(&profile, bytes).unwrap();
    let output = directory.path().join("gameplay.json");
    let options = Options::try_parse_from([
        "fresh_player_gameplay",
        "--installed-data-dir",
        directory.path().to_str().unwrap(),
        "--release-profile",
        profile.to_str().unwrap(),
        "--output",
        output.to_str().unwrap(),
    ])
    .unwrap();
    let error = generate(options).unwrap_err();
    assert!(format!("{error:#}").contains("configuration exceeds 64 KiB limit"));
    assert!(!output.exists());
}

fn generate_recipe(source: [&str; 2], output: &Path) -> anyhow::Result<Value> {
    let mut args = vec![
        "fresh_player_gameplay",
        source[0],
        source[1],
        "--output",
        output.to_str().unwrap(),
        "--walk-speed",
        "713",
        "--max-health",
        "431",
    ];
    if source[0] == "--installed-data-dir" {
        args.extend(["--release-profile", RELEASE_PROFILE]);
    }
    generate(Options::try_parse_from(args)?)
}

#[test]
fn installed_catalog_generates_and_verifies_fresh_player_recipe_without_pak() {
    let directory = tempfile::tempdir().unwrap();
    let data_dir = directory.path();
    let official = data_dir.join(network::OFFICIAL_DIR);
    fs::create_dir(&official).unwrap();

    let bytes = pak_writer::fresh_join_pak();
    let explicit_pak = data_dir.join("authored.pak");
    let staged_pak = data_dir.join("staged.pak");
    fs::write(&explicit_pak, &bytes).unwrap();
    fs::write(&staged_pak, &bytes).unwrap();
    let release = ReleaseProfile::load(Path::new(RELEASE_PROFILE)).unwrap();
    let receipt = pak_writer::official_install_record(&bytes, &release.pin);
    network::publish_official_row_catalog(&official, &staged_pak, receipt).unwrap();

    let explicit_profile = data_dir.join("explicit.json");
    let explicit_summary = generate_recipe(
        ["--data-pak", explicit_pak.to_str().unwrap()],
        &explicit_profile,
    )
    .unwrap();
    fs::remove_file(explicit_pak).unwrap();
    fs::remove_file(official.join(network::OFFICIAL_DATA_PAK)).unwrap();
    assert!(!staged_pak.exists());

    let source = ["--installed-data-dir", data_dir.to_str().unwrap()];
    let installed_profile = data_dir.join("installed.json");
    let summary = generate_recipe(source, &installed_profile).unwrap();
    let bytes = fs::read(installed_profile).unwrap();
    assert_eq!(bytes, fs::read(explicit_profile).unwrap());
    assert_eq!(summary, explicit_summary);
    assert_eq!(summary["fresh_pawn_stats"], 5);
    assert_eq!(
        summary["movement_stat_ids"],
        json!({
            "MovementSpeed_+": 58,
            "SprintSpeed_+": 61,
            "CrouchSpeed_+": 65,
            "SwimSpeed_+": 69,
            "SwimSprintSpeed_+": 73,
        })
    );

    let profile: Value = serde_json::from_slice(&bytes).unwrap();
    let grants = &profile["tables"]["D_CharacterStartingStats"][0]["StatsGranted"];
    assert_eq!(grants["(Value=\"BaseMovementSpeed_+\")"], 713);
    assert_eq!(grants["(Value=\"BaseMaximumHealth_+\")"], 431);

    let skeleton_path = data_dir.join("skeleton.json");
    let skeleton_summary = generate(
        Options::try_parse_from([
            "fresh_player_gameplay",
            source[0],
            source[1],
            "--release-profile",
            RELEASE_PROFILE,
            "--skeleton",
            "D_Inventory",
            "--output",
            skeleton_path.to_str().unwrap(),
        ])
        .unwrap(),
    )
    .unwrap();
    let skeleton: Value = serde_json::from_slice(&fs::read(skeleton_path).unwrap()).unwrap();
    assert_eq!(skeleton_summary["skeleton"], true);
    assert_eq!(skeleton["schema_version"], 1);
    let rows = skeleton["tables"]["D_Inventory"].as_array().unwrap();
    assert!(rows.iter().any(|row| row == &json!({"Name": "Player"})));
    assert!(rows.iter().all(|row| row.as_object().unwrap().len() == 1));

    let receipt_path = official.join("install.json");
    let mut receipt: Value = serde_json::from_slice(&fs::read(&receipt_path).unwrap()).unwrap();
    receipt["catalog"]["sha256"] = json!("0".repeat(64));
    fs::write(receipt_path, serde_json::to_vec(&receipt).unwrap()).unwrap();

    let refused_profile = data_dir.join("refused.json");
    let error = generate_recipe(source, &refused_profile).unwrap_err();
    assert!(
        format!("{error:#}").contains("row identity catalog SHA-256 differs from its receipt"),
        "{error:#}"
    );
    assert!(!refused_profile.exists());
}
