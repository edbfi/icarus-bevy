use std::path::Path;

use icarus_bevy::experimental::{
    peer_lab::PeerLabConfig,
    release::{
        RELEASE_FIXTURE_DIR, ReleaseClassNetCacheBounds, ReleasePin, ReleaseProfile,
        ReleaseRowHandleProfile, ReleaseTagProfile, SECTIONS_QUALIFIED_FOR_BUILD_ID,
        network_checksum,
    },
    rep_layout::{ICARUS_ROW_HANDLE_NONE, TagEncoding, icarus_row_handle_width_bytes},
};

#[test]
fn checksums_match_the_logged_formula() {
    // 1.0.0 is observed in both builds' logs; the others follow the same rule.
    assert_eq!(network_checksum("1.0.0"), 1_447_163_286);
    assert_eq!(
        network_checksum("3.0.30.158174-rel-DangerousHorizons"),
        1_379_612_455
    );
    assert_eq!(
        network_checksum("3.0.31.158478-rel-DangerousHorizons"),
        2_406_501_229
    );
    assert_eq!(
        network_checksum("3.0.32.158743-rel-DangerousHorizons"),
        243_431_684
    );
}

/// Sections a release file must carry; the others are optional.
const REQUIRED_SECTIONS: [&str; 4] = ["release", "tags", "class_net_cache", "row_handles"];
/// Sections whose absence turns that open off.
const OPTIONAL_SECTIONS: [&str; 7] = [
    "player_controller",
    "player_state",
    "game_state",
    "pawn",
    "managers",
    "level_actors",
    "door",
];

fn release_table(text: &str) -> toml::Table {
    text.parse().unwrap()
}

/// The error a release file without required `section` fails with.
fn missing_section(section: &str) -> String {
    format!(
        "release profile lacks required section [{section}]; pin-only release files are no \
         longer accepted: use a complete profile (examples: tests/fixtures/releases/)"
    )
}

/// Frozen profile `name` re-pinned to `build_id`/`project_version` the way
/// `tools/release_watch.py pin` writes it: only `[release]` changes, and it
/// records the build the other sections were last qualified for.
fn repinned(name: &str, build_id: u64, project_version: &str) -> String {
    let mut table =
        release_table(&std::fs::read_to_string(ReleaseProfile::fixture_path(name)).unwrap());
    let release = table["release"].as_table_mut().unwrap();
    let qualified = release["build_id"].clone();
    release.insert("build_id".into(), i64::try_from(build_id).unwrap().into());
    release.insert("project_version".into(), project_version.into());
    release.insert(
        "network_checksum".into(),
        i64::from(network_checksum(project_version)).into(),
    );
    release.insert(SECTIONS_QUALIFIED_FOR_BUILD_ID.into(), qualified);
    toml::to_string(&table).unwrap()
}

/// A re-pinned file whose other sections are still the earlier build's is
/// refused as a profile, with an error naming both builds and the remedy,
/// whichever build it names and wherever it is loaded from; its identity
/// stays readable as a pin.
#[test]
fn a_repinned_file_with_unqualified_sections_is_refused() {
    let version = "3.0.36.159996-rel-DangerousHorizons";
    let text = repinned("3.0.35", 26_613_688, version);
    let expected = format!(
        "release file pins build 26613688 ({version}) but its other sections were last \
         qualified for build 26425113 (sections_qualified_for_build_id); qualify every \
         remaining section for build 26613688, then remove sections_qualified_for_build_id \
         from [release]"
    );
    assert_eq!(
        ReleaseProfile::parse(&text).unwrap_err().to_string(),
        expected
    );
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("release.toml");
    std::fs::write(&path, &text).unwrap();
    let loaded = ReleaseProfile::load(&path);
    let pin = ReleasePin::load(&path);
    assert_eq!(loaded.unwrap_err().to_string(), expected);
    let pin = pin.unwrap();
    assert_eq!(
        (pin.build_id, pin.project_version.as_str()),
        (26_613_688, version)
    );
    assert_eq!(pin.network_checksum, network_checksum(version));
    assert_eq!(ReleasePin::parse(&text).unwrap(), pin);

    // The key refuses the file even when it names the pinned build itself:
    // only removing it, after qualification, makes the file a profile.
    let with_key = |value: Option<toml::Value>| {
        let mut table = release_table(&text);
        let release = table["release"].as_table_mut().unwrap();
        match value {
            Some(value) => release.insert(SECTIONS_QUALIFIED_FOR_BUILD_ID.into(), value),
            None => release.remove(SECTIONS_QUALIFIED_FOR_BUILD_ID),
        };
        toml::to_string(&table).unwrap()
    };
    assert!(
        ReleaseProfile::parse(&with_key(Some(toml::Value::Integer(26_613_688))))
            .unwrap_err()
            .to_string()
            .contains("last qualified for build 26613688")
    );
    // Clearing the repin marker cannot transfer the old capabilities. They
    // must be removed or independently requalified against the new identity.
    let cleared = with_key(None);
    assert!(
        ReleaseProfile::parse(&cleared)
            .unwrap_err()
            .to_string()
            .contains("capability qualification")
    );
    let mut disabled = release_table(&cleared);
    disabled.remove("qualifications");
    ReleaseProfile::parse(&toml::to_string(&disabled).unwrap()).unwrap();

    // The key's value is a build id; anything else is no release file.
    let malformed = with_key(Some("26425113".into()));
    assert!(ReleaseProfile::parse(&malformed).is_err());
    assert!(ReleasePin::parse(&malformed).is_err());
}

/// `release` (a `[release]` table) plus the required sections of the frozen
/// 3.0.32 profile and no optional section.
fn required_only(release: &str) -> String {
    let fixture =
        release_table(&std::fs::read_to_string(ReleaseProfile::fixture_path("3.0.32")).unwrap());
    let mut required = toml::Table::new();
    for name in &REQUIRED_SECTIONS[1..] {
        required.insert((*name).to_owned(), fixture[*name].clone());
    }
    format!("{release}{}", toml::to_string(&required).unwrap())
}

/// The active release file is a complete, valid profile whose evidence-bound
/// values hold: its checksum is the one the version string derives, the pin
/// reader agrees with the profile, and no section is marked carried over
/// from an earlier build (`tools/release_watch.py pin`).
#[test]
fn the_tracked_pin_is_consistent() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let pin = ReleasePin::load(&path).unwrap();
    assert_eq!(pin.app_id, 2_089_300);
    assert_eq!(pin.network_checksum, network_checksum(&pin.project_version));

    let profile = ReleaseProfile::load(&path).unwrap();
    assert_eq!(profile.pin, pin);
    profile.validate().unwrap();
    assert_eq!(
        PeerLabConfig::default()
            .with_release_profile(&profile)
            .local_network_version,
        Some(network_checksum(&pin.project_version))
    );
    let text = std::fs::read_to_string(&path).unwrap();
    let table = release_table(&text);
    assert!(
        !table["release"]
            .as_table()
            .unwrap()
            .contains_key(SECTIONS_QUALIFIED_FOR_BUILD_ID),
        "unqualified carried-over sections"
    );
    for name in REQUIRED_SECTIONS {
        assert!(table.contains_key(name), "{name}");
    }
    for name in table.keys() {
        assert!(
            REQUIRED_SECTIONS.contains(&name.as_str())
                || OPTIONAL_SECTIONS.contains(&name.as_str())
                || name == "qualifications",
            "{name}"
        );
    }
    // The connected server opens every class the active release carries.
    for (name, present) in [
        ("player_controller", profile.player_controller.is_some()),
        ("player_state", profile.player_state.is_some()),
        ("game_state", profile.game_state.is_some()),
        ("pawn", profile.pawn.is_some()),
        ("managers", profile.managers.is_some()),
    ] {
        assert!(present, "{name}");
    }
}

/// Where a frozen fixture exists for the active release, the active profile
/// equals it, so an accidental edit of `config/release.toml` fails here. A
/// release without a fixture is not required to get one.
#[test]
fn the_tracked_pin_equals_its_frozen_fixture_where_one_exists() {
    let active =
        ReleaseProfile::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml"))
            .unwrap();
    let mut matching = Vec::new();
    for entry in std::fs::read_dir(RELEASE_FIXTURE_DIR).unwrap() {
        let path = entry.unwrap().path();
        if path
            .extension()
            .is_some_and(|extension| extension == "toml")
        {
            let fixture = ReleaseProfile::load(&path).unwrap();
            if fixture.pin == active.pin {
                matching.push(path.display().to_string());
                assert_eq!(active, fixture, "{}", path.display());
            }
        }
    }
    assert!(matching.len() <= 1, "{matching:?}");
}

/// Every frozen release file is complete: it carries each required section
/// and every class section, and `[level_actors]` exactly where those
/// identities were derived (3.0.34 and 3.0.35). The 3.0.31 client-build file
/// differs from 3.0.31 only in its build id. Removing a required section
/// fails with an error naming it; an optional identity can be disabled after
/// dropping capabilities bound to it, without falling back to other values.
#[test]
fn release_profile_files_are_complete() {
    for (name, build_id, level_actors) in [
        ("3.0.31", 25_793_607, false),
        ("3.0.31-client-25793767", 25_793_767, false),
        ("3.0.32", 25_956_137, false),
        ("3.0.34", 26_313_077, true),
        ("3.0.35", 26_425_113, true),
        ("3.0.36", 26_613_688, false),
        ("3.0.38", 26_860_960, false),
    ] {
        let profile = ReleaseProfile::fixture(name);
        assert_eq!(profile.pin.build_id, build_id, "{name}");
        assert_eq!(
            profile.pin.network_checksum,
            network_checksum(&profile.pin.project_version),
            "{name}"
        );
        assert_eq!(profile.level_actors.is_some(), level_actors, "{name}");
        let text = std::fs::read_to_string(ReleaseProfile::fixture_path(name)).unwrap();
        let table = release_table(&text);
        for section in REQUIRED_SECTIONS.iter().chain(&OPTIONAL_SECTIONS[..5]) {
            assert!(table.contains_key(*section), "{name} {section}");
        }
        for section in &REQUIRED_SECTIONS[1..] {
            let mut without = table.clone();
            without.remove(*section);
            let error = ReleaseProfile::parse(&toml::to_string(&without).unwrap()).unwrap_err();
            assert_eq!(error.to_string(), missing_section(section), "{name}");
        }
        // Historic profiles predate the optional door section. Exercise its
        // removal against the active profile below.
        for section in OPTIONAL_SECTIONS.into_iter().filter(|name| *name != "door") {
            let mut without = table.clone();
            without.remove(section);
            let dependent_leave = section == "player_controller"
                && profile
                    .qualifications
                    .as_ref()
                    .is_some_and(|q| q.controller_leave.is_some());
            if dependent_leave {
                // A codec qualification cannot survive removal of its bound
                // controller. Explicitly remove that capability to disable it.
                assert!(ReleaseProfile::parse(&toml::to_string(&without).unwrap()).is_err());
                without["qualifications"]
                    .as_table_mut()
                    .unwrap()
                    .remove("controller_leave");
            }
            let parsed = ReleaseProfile::parse(&toml::to_string(&without).unwrap()).unwrap();
            let mut expected = match section {
                "player_controller" => ReleaseProfile {
                    player_controller: None,
                    ..profile.clone()
                },
                "player_state" => ReleaseProfile {
                    player_state: None,
                    ..profile.clone()
                },
                "game_state" => ReleaseProfile {
                    game_state: None,
                    ..profile.clone()
                },
                "pawn" => ReleaseProfile {
                    pawn: None,
                    ..profile.clone()
                },
                "managers" => ReleaseProfile {
                    managers: None,
                    ..profile.clone()
                },
                _ => ReleaseProfile {
                    level_actors: None,
                    ..profile.clone()
                },
            };
            if dependent_leave {
                expected.qualifications.as_mut().unwrap().controller_leave = None;
            }
            assert_eq!(parsed, expected, "{name} {section}");
        }
    }
    let mut alias = ReleaseProfile::fixture("3.0.31-client-25793767");
    alias.pin.build_id = 25_793_607;
    alias.qualifications.as_mut().unwrap().pin.build_id = 25_793_607;
    assert_eq!(alias, ReleaseProfile::fixture("3.0.31"));
}

#[test]
fn historical_capability_declarations_are_explicit_and_bound() {
    for (name, quest, visibility, inbound) in [
        ("3.0.31", true, false, false),
        ("3.0.31-client-25793767", true, false, false),
        ("3.0.32", true, false, true),
        ("3.0.34", false, true, true),
        ("3.0.35", false, true, false),
        ("3.0.36", false, false, false),
        ("3.0.38", false, false, false),
    ] {
        let profile = ReleaseProfile::fixture(name);
        let q = profile.qualifications.as_ref();
        assert_eq!(q.and_then(|q| q.quest_catalog).is_some(), quest, "{name}");
        assert_eq!(
            q.and_then(|q| q.visibility_decode).is_some(),
            visibility,
            "{name}"
        );
        assert_eq!(
            q.and_then(|q| q.inbound_controller).is_some(),
            inbound,
            "{name}"
        );
        let table =
            release_table(&std::fs::read_to_string(ReleaseProfile::fixture_path(name)).unwrap());
        let mut without = table.clone();
        without.remove("qualifications");
        let without = ReleaseProfile::parse(&toml::to_string(&without).unwrap()).unwrap();
        assert!(without.qualifications.is_none());
        assert!(
            without
                .quest_open_base_plan("/Game/Maps/Test/Test")
                .unwrap()
                .is_none()
        );
        if q.is_none() {
            continue;
        }
        // All identity fields and all class bounds are bound, including values
        // that still satisfy the generic profile validator.
        for key in ["app_id", "build_id", "project_version", "network_checksum"] {
            let mut bad = table.clone();
            let value = &mut bad["qualifications"]["pin"][key];
            *value = if key == "project_version" {
                "other".into()
            } else {
                1.into()
            };
            assert!(
                ReleaseProfile::parse(&toml::to_string(&bad).unwrap()).is_err(),
                "{name} {key}"
            );
        }
        for key in table["class_net_cache"].as_table().unwrap().keys() {
            let mut bad = table.clone();
            bad["class_net_cache"][key] = 999.into();
            assert!(
                ReleaseProfile::parse(&toml::to_string(&bad).unwrap()).is_err(),
                "{name} {key}"
            );
        }
        for key in ["engine_network_version", "game_network_version"] {
            let mut bad = table.clone();
            bad["qualifications"][key] = 999.into();
            assert!(
                ReleaseProfile::parse(&toml::to_string(&bad).unwrap()).is_err(),
                "{name} {key}"
            );
        }
        for key in ["quest_catalog", "visibility_decode", "inbound_controller"] {
            let mut bad = table.clone();
            // Unknown revisions and boolean enabled flags never qualify.
            for value in [toml::Value::from("future_v2"), true.into()] {
                bad["qualifications"]
                    .as_table_mut()
                    .unwrap()
                    .insert(key.into(), value);
                assert!(
                    ReleaseProfile::parse(&toml::to_string(&bad).unwrap()).is_err(),
                    "{name} {key}"
                );
            }
            let mut missing = table.clone();
            missing["qualifications"]
                .as_table_mut()
                .unwrap()
                .remove(key);
            let parsed = ReleaseProfile::parse(&toml::to_string(&missing).unwrap()).unwrap();
            let q = parsed.qualifications.unwrap();
            assert!(match key {
                "quest_catalog" => q.quest_catalog.is_none(),
                "visibility_decode" => q.visibility_decode.is_none(),
                _ => q.inbound_controller.is_none(),
            });
        }
    }
}

#[test]
fn current_3_0_38_manager_metadata_does_not_enable_unqualified_quest_opens() {
    let profile = ReleaseProfile::fixture("3.0.38");
    assert!(
        profile
            .qualifications
            .as_ref()
            .and_then(|qualifications| qualifications.quest_catalog)
            .is_none()
    );
    assert!(
        profile
            .quest_open_base_plan("/Game/Maps/Test/Test")
            .unwrap()
            .is_none()
    );
}

#[test]
fn current_profile_qualifies_only_the_selected_leave_codec() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    let profile = ReleaseProfile::load(&path).unwrap();
    assert_eq!(profile.pin.build_id, 27_496_413);
    let plan = profile.controller_leave_plan().unwrap().unwrap();
    assert_eq!(plan.engine_net_version(), 17);
    assert_eq!(plan.field_index_bound(), 183);
    let qualifications = profile.qualifications.unwrap();
    assert!(qualifications.quest_catalog.is_none());
    assert!(qualifications.visibility_decode.is_none());
    assert!(qualifications.inbound_controller.is_none());
}

#[test]
fn controller_leave_capability_requires_an_explicit_complete_binding() {
    for name in [
        "3.0.31",
        "3.0.31-client-25793767",
        "3.0.32",
        "3.0.34",
        "3.0.35",
        "3.0.38",
    ] {
        assert!(
            ReleaseProfile::fixture(name)
                .controller_leave_plan()
                .unwrap()
                .is_none(),
            "{name} must not be qualified by its build id"
        );
    }
    let text = std::fs::read_to_string(ReleaseProfile::fixture_path("3.0.36")).unwrap();
    let table = release_table(&text);
    let parse = |table: &toml::Table| ReleaseProfile::parse(&toml::to_string(table).unwrap());
    let qualified = parse(&table).unwrap();
    // The 3.0.36 declaration qualifies the codecs. Dispatch requires an
    // explicit native policy opt-in, independently tested by preflight.
    let qualifications = qualified.qualifications.as_ref().unwrap();
    assert!(qualifications.quest_catalog.is_none());
    assert!(qualifications.visibility_decode.is_none());
    assert!(qualifications.inbound_controller.is_none());
    let plan = qualified.controller_leave_plan().unwrap().unwrap();
    assert_eq!(plan.engine_net_version(), 17);
    assert_eq!(plan.actor_layout().len(), 30);
    assert_eq!(
        plan.actor_layout()[25],
        icarus_bevy::experimental::rep_layout::RepCommand::Enum { bits: 3 }
    );

    let mut without_revision = table.clone();
    without_revision["qualifications"]
        .as_table_mut()
        .unwrap()
        .remove("controller_leave");
    assert!(
        parse(&without_revision)
            .unwrap()
            .controller_leave_plan()
            .unwrap()
            .is_none()
    );
    for value in [toml::Value::from("future_v2"), true.into()] {
        let mut bad = table.clone();
        bad["qualifications"]["controller_leave"]["revision"] = value;
        assert!(parse(&bad).is_err());
    }
    for key in ["app_id", "build_id", "project_version", "network_checksum"] {
        let mut bad = table.clone();
        bad["qualifications"]["pin"][key] = if key == "project_version" {
            "different".into()
        } else {
            1.into()
        };
        assert!(parse(&bad).is_err(), "pin {key}");
    }
    for key in ["engine_network_version", "game_network_version"] {
        let mut bad = table.clone();
        bad["qualifications"][key] = 999.into();
        assert!(parse(&bad).is_err(), "{key}");
    }
    for key in table["class_net_cache"].as_table().unwrap().keys() {
        let mut bad = table.clone();
        bad["class_net_cache"][key] = 999.into();
        assert!(parse(&bad).is_err(), "bound {key}");
    }
    // Even changing both class-bound snapshots cannot select another framing
    // bound for this revision.
    let mut bad_bound = table.clone();
    bad_bound["class_net_cache"]["bp_icarus_player_controller_survival"] = 156.into();
    bad_bound["qualifications"]["class_net_cache"]["bp_icarus_player_controller_survival"] =
        156.into();
    assert!(parse(&bad_bound).is_err());
    for target in ["player_controller", "qualified_controller"] {
        for segment_key in ["path", "checksum", "no_load"] {
            let mut bad = table.clone();
            let controller = if target == "player_controller" {
                &mut bad["player_controller"]
            } else {
                &mut bad["qualifications"]["controller_leave"]["player_controller"]
            };
            let segment = &mut controller["archetype"].as_array_mut().unwrap()[0];
            segment[segment_key] = match segment_key {
                "path" => "OtherController".into(),
                "checksum" => 123.into(),
                _ => true.into(),
            };
            assert!(parse(&bad).is_err(), "{target} {segment_key}");
        }
        for component_key in ["name", "checksum"] {
            let mut bad = table.clone();
            let controller = if target == "player_controller" {
                &mut bad["player_controller"]
            } else {
                &mut bad["qualifications"]["controller_leave"]["player_controller"]
            };
            let component = &mut controller["components"].as_array_mut().unwrap()[0];
            component[component_key] = if component_key == "name" {
                "OtherComponent".into()
            } else {
                123.into()
            };
            assert!(parse(&bad).is_err(), "{target} {component_key}");
        }
    }
    let mut missing_controller = qualified.clone();
    missing_controller.player_controller = None;
    assert!(missing_controller.controller_leave_plan().is_err());
    let mut wrong_profile = ReleaseProfile::fixture("3.0.35");
    wrong_profile.qualifications = qualified.qualifications;
    assert!(wrong_profile.controller_leave_plan().is_err());
}

#[test]
fn release_3_0_34_pin_selects_qualified_tags_and_pawn_schema() {
    use icarus_bevy::experimental::rep_layout::PawnLayoutVersion;
    let profile = ReleaseProfile::fixture("3.0.34");
    profile.validate().unwrap();
    assert_eq!(profile.pin.build_id, 26_313_077);
    assert_eq!(profile.pin.network_checksum, 4_087_436_304);
    assert_eq!(profile.tags.data_table_tag_count, 130);
    assert_eq!(profile.tags.ini_tag_count, 1_921);
    assert_eq!(profile.tags.unique_node_count, 2_335);
    assert_eq!(profile.tags.net_index_hash, 0x28cb_0f35);
    assert_eq!(
        (
            profile.tags.total_bits,
            profile.tags.effective_first_segment,
            profile.tags.container_bits
        ),
        (12, 0, 6)
    );
    let pawn = profile.pawn.as_ref().unwrap();
    assert_eq!(pawn.layout_version, PawnLayoutVersion::ReworkedCharacter);
    assert_eq!(pawn.archetype[0].checksum, 537_502_963);
    let previous = ReleaseProfile::fixture("3.0.32");
    assert_eq!(pawn.components, previous.pawn.as_ref().unwrap().components);
    assert_eq!(profile.player_controller, previous.player_controller);
    assert_eq!(profile.player_state, previous.player_state);
    // 3.0.34 adds only the connected-player record chain derived for it.
    let mut game_state = profile.game_state.clone().unwrap();
    assert_eq!(
        game_state.connected_player_record.take(),
        Some(
            ReleaseProfile::fixture("3.0.35")
                .game_state
                .unwrap()
                .connected_player_record
                .unwrap()
        )
    );
    assert_eq!(Some(game_state), previous.game_state);
    assert_eq!(profile.managers, previous.managers);
    assert!(
        profile
            .quest_open_base_plan("/Game/Maps/Test/Test")
            .unwrap()
            .is_none()
    );
}

#[test]
fn release_3_0_35_selects_new_tags_and_retained_class_profiles() {
    let profile = ReleaseProfile::fixture("3.0.35");
    profile.validate().unwrap();
    assert_eq!(profile.pin.build_id, 26_425_113);
    assert_eq!(profile.pin.network_checksum, 1_299_872_271);
    assert_eq!(profile.tags.data_table_tag_count, 130);
    assert_eq!(profile.tags.ini_tag_count, 1_932);
    assert_eq!(profile.tags.unique_node_count, 2_346);
    assert_eq!(profile.tags.net_index_hash, 0xbf0f_c0d8);
    let previous = ReleaseProfile::fixture("3.0.34");
    assert_eq!(profile.tags.total_bits, previous.tags.total_bits);
    assert_eq!(
        profile.tags.effective_first_segment,
        previous.tags.effective_first_segment
    );
    assert_eq!(profile.tags.container_bits, previous.tags.container_bits);
    assert_eq!(profile.player_controller, previous.player_controller);
    assert_eq!(profile.player_state, previous.player_state);
    assert_eq!(profile.game_state, previous.game_state);
    assert_eq!(profile.pawn, previous.pawn);
    assert_eq!(profile.managers, previous.managers);
    assert_eq!(profile.class_net_cache, previous.class_net_cache);
    assert_eq!(profile.row_handles.table_count, 296);
    assert_eq!(profile.row_handles.zero_row_tables, [63, 166, 183]);
    assert_eq!(profile.row_handles.row_width_bytes(63).unwrap(), 0);
    assert_eq!(profile.row_handles.row_width_bytes(30).unwrap(), 2);
    assert_eq!(profile.row_handles.row_width_bytes(295).unwrap(), 1);
    assert!(profile.row_handles.row_width_bytes(296).is_err());
    assert_eq!(
        PeerLabConfig::default()
            .with_release_profile(&profile)
            .local_network_version,
        Some(1_299_872_271)
    );
    assert!(
        profile
            .quest_open_base_plan("/Game/Maps/Test/Test")
            .unwrap()
            .is_none()
    );
}

#[test]
fn release_3_0_36_pin_selects_its_tags_and_profile_defaults() {
    let profile = ReleaseProfile::fixture("3.0.36");
    profile.validate().unwrap();
    assert_eq!(profile.pin.build_id, 26_613_688);
    assert_eq!(
        profile.pin.project_version,
        "3.0.36.159996-rel-DangerousHorizons"
    );
    assert_eq!(profile.pin.network_checksum, 3_984_737_729);
    assert_eq!(profile.tags.data_table_tag_count, 130);
    assert_eq!(profile.tags.ini_tag_count, 1_929);
    assert_eq!(profile.tags.unique_node_count, 2_343);
    assert_eq!(profile.tags.net_index_hash, 0x3cc9_3081);
    assert_eq!(
        (
            profile.tags.total_bits,
            profile.tags.effective_first_segment,
            profile.tags.container_bits
        ),
        (12, 0, 6)
    );
    let previous = ReleaseProfile::fixture("3.0.35");
    assert_ne!(profile.tags.net_index_hash, previous.tags.net_index_hash);
    assert_ne!(
        profile.tags.unique_node_count,
        previous.tags.unique_node_count
    );
    assert_eq!(profile.player_controller, previous.player_controller);
    assert_eq!(profile.player_state, previous.player_state);
    assert_eq!(profile.game_state, previous.game_state);
    assert_eq!(profile.pawn, previous.pawn);
    assert_eq!(profile.managers, previous.managers);
    assert!(profile.level_actors.is_none());
    assert_eq!(profile.class_net_cache, previous.class_net_cache);
    // The 3.0.36 ordered registry and widths match 3.0.35 (F-1178).
    assert_eq!(profile.row_handles, previous.row_handles);
    // A build id selects no other values. Its complete codec qualification
    // must still be rebound explicitly; changing the release alone refuses.
    let text = std::fs::read_to_string(ReleaseProfile::fixture_path("3.0.36")).unwrap();
    let mut release_only = release_table(&text);
    release_only["release"]["build_id"] = 26_613_689.into();
    assert!(ReleaseProfile::parse(&toml::to_string(&release_only).unwrap()).is_err());
    let mut relabelled = ReleaseProfile::parse(&text.replace("26613688", "26613689")).unwrap();
    assert_eq!(relabelled.pin.build_id, 26_613_689);
    relabelled.pin = profile.pin.clone();
    relabelled.qualifications.as_mut().unwrap().pin = profile.pin.clone();
    assert_eq!(relabelled, profile);
    assert!(ReleaseProfile::parse(&text.replace("3984737729", "1299872271")).is_err());
    use icarus_bevy::experimental::visibility::{
        VisibilityArchiveProfile, VisibilityDecodeProfile,
    };
    assert!(
        VisibilityDecodeProfile::qualify(
            &profile,
            VisibilityArchiveProfile::NormalLittleEndianPackageMapCustom
        )
        .is_err()
    );
    assert!(
        profile
            .quest_open_base_plan("/Game/Maps/Test/Test")
            .unwrap()
            .is_none()
    );
}

#[test]
fn release_3_0_36_rejects_previous_hello_and_accepts_its_own() {
    use icarus_bevy::experimental::{
        control_messages::{ControlCodec, ControlMessage},
        packet::{PacketConfig, Receiver},
        peer_lab::PeerLab,
        probe_client::{ProbeClient, ProbeConfig},
    };
    use std::{
        net::UdpSocket,
        thread,
        time::{Duration, Instant},
    };
    let profile = ReleaseProfile::fixture("3.0.36");
    let mut lab =
        PeerLab::bind(0, PeerLabConfig::default().with_release_profile(&profile)).unwrap();
    for (version, accepted) in [
        (
            ReleaseProfile::fixture("3.0.35").pin.network_checksum,
            false,
        ),
        (profile.pin.network_checksum, true),
    ] {
        let address = lab.local_addr().unwrap();
        let worker = thread::spawn(move || {
            let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
            socket.connect(address).unwrap();
            let mut client = ProbeClient::connect(
                socket,
                ProbeConfig {
                    packet: PacketConfig {
                        magic_bits: 0,
                        receiver: Receiver::Server,
                        limits: PeerLabConfig::default().packet.packet.limits,
                    },
                    codec: ControlCodec::default(),
                    handshake_timeout: Duration::from_millis(500),
                    handshake_attempts: 2,
                    reply_window: Duration::from_millis(250),
                    max_datagrams: 8,
                },
            )
            .unwrap();
            client
                .hello(version, "")
                .unwrap()
                .messages()
                .cloned()
                .collect::<Vec<_>>()
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while !worker.is_finished() && Instant::now() < deadline {
            lab.poll();
            thread::sleep(Duration::from_millis(1));
        }
        assert!(worker.is_finished(), "bounded authored Hello exchange");
        let messages = worker.join().unwrap();
        if accepted {
            assert!(matches!(
                messages.as_slice(),
                [ControlMessage::Challenge { .. }]
            ));
        } else {
            assert_eq!(
                messages,
                vec![ControlMessage::Upgrade {
                    version: profile.pin.network_checksum
                }]
            );
        }
    }
}

#[test]
fn release_row_widths_bind_trait_layouts_and_can_be_rebound() {
    use icarus_bevy::experimental::rep_layout::RepCommand;
    fn count_rows(layout: &[RepCommand], profiled: bool) -> usize {
        layout
            .iter()
            .map(|command| match command {
                RepCommand::RowHandle => {
                    assert!(!profiled, "new release retained a legacy row codec");
                    1
                }
                RepCommand::RowHandleWithWidths { widths } => {
                    assert!(profiled);
                    assert_eq!(widths.len(), 296);
                    assert_eq!(widths[63], 0);
                    assert_eq!(widths[30], 2);
                    1
                }
                RepCommand::DynamicArray { element } => count_rows(element, profiled),
                _ => 0,
            })
            .sum()
    }
    let profile = ReleaseProfile::fixture("3.0.35");
    let original = icarus_bevy::experimental::rep_layout::trait_component_rep_layout();
    let mut layout = original.clone();
    profile.apply_row_handle_profile(&mut layout).unwrap();
    assert_eq!(count_rows(&layout, true), 1);
    let mut nested = vec![RepCommand::DynamicArray { element: layout }];
    let previous = ReleaseProfile::fixture("3.0.34");
    previous.apply_row_handle_profile(&mut nested).unwrap();
    assert_eq!(nested, vec![RepCommand::DynamicArray { element: original }]);
    assert_eq!(count_rows(&nested, false), 1);
    profile.apply_row_handle_profile(&mut nested).unwrap();
    assert_eq!(count_rows(&nested, true), 1);
}

#[test]
fn fixture_profiles_match_observed_3_0_31_and_3_0_32_metadata() {
    let p31 = ReleaseProfile::fixture("3.0.31");
    assert!(p31.validate().is_ok());
    assert_eq!(p31.pin.build_id, 25_793_607);
    assert_eq!(p31.pin.network_checksum, 2_406_501_229);
    assert_eq!(p31.tags.data_table_tag_count, 130);
    assert_eq!(p31.tags.ini_tag_count, 1_886);
    assert_eq!(p31.tags.unique_node_count, 2_299);
    assert_eq!(p31.tags.total_bits, 12);
    assert_eq!(p31.tags.container_bits, 6);
    assert_eq!(p31.tags.net_index_hash, 0xdc78_0a27);
    assert_eq!(
        p31.tags.tag_encoding(),
        TagEncoding::NetIndex {
            first_segment: 0,
            total_bits: 12,
        }
    );

    let p32 = ReleaseProfile::fixture("3.0.32");
    assert!(p32.validate().is_ok());
    assert_eq!(p32.pin.build_id, 25_956_137);
    assert_eq!(p32.pin.network_checksum, 243_431_684);
    assert_eq!(p32.tags.data_table_tag_count, 130);
    assert_eq!(p32.tags.ini_tag_count, 1_889);
    assert_eq!(p32.tags.unique_node_count, 2_302);
    assert_eq!(p32.tags.net_index_hash, 0x6d0f_676f);

    assert_eq!(
        p32.class_net_cache.actor_bound("BP_IcarusPlayerState_C"),
        Some(38)
    );
    assert_eq!(p32.class_net_cache.actor_bound("BP_Mount_Base_C"), Some(84));
    assert_eq!(
        p32.class_net_cache.actor_bound("BP_Mount_Horse_C"),
        Some(85)
    );
    assert_eq!(p32.class_net_cache.actor_bound("BP_Tame_Base_C"), Some(86));
    assert_eq!(
        p32.class_net_cache
            .actor_bound("AIcarusPlayerControllerSurvival"),
        Some(183)
    );
    assert_eq!(p32.class_net_cache.actor_bound("AActor"), None);

    for index in 0..p32.row_handles.table_count {
        assert_eq!(
            p32.row_handles.row_width_bytes(index).unwrap(),
            icarus_row_handle_width_bytes(index).unwrap()
        );
    }
    assert_eq!(
        p32.row_handles
            .row_width_bytes(ICARUS_ROW_HANDLE_NONE)
            .unwrap(),
        0
    );
    assert!(
        p32.row_handles
            .row_width_bytes(p32.row_handles.table_count)
            .is_err()
    );

    let lab = PeerLabConfig::default().with_release_profile(&p32);
    assert_eq!(lab.local_network_version, Some(243_431_684));
}

#[test]
fn explicit_toml_profile_sections_parse_and_validate() {
    let toml_text = r#"
[release]
app_id = 2089300
build_id = 25956137
project_version = "3.0.32.158743-rel-DangerousHorizons"
network_checksum = 243431684

[tags]
data_table_tag_count = 130
ini_tag_count = 1889
unique_node_count = 2302
total_bits = 12
configured_first_segment = 16
effective_first_segment = 0
container_bits = 6
net_index_hash = 1829726063

[class_net_cache]
stat_container = 5
inventory = 11
ui_projection_mount_status = 7
bp_icarus_player_state = 38
bp_mount_base = 84
bp_mount_horse = 85
bp_tame_base = 86
bp_icarus_player_controller_survival = 183

[row_handles]
table_count = 293
zero_row_tables = [62, 164, 181]
two_byte_row_tables = [0, 29, 54, 64, 65, 73, 80, 84, 92, 112, 134, 135, 136, 148, 152, 177, 178, 201, 207, 209, 215, 230, 234, 237, 248, 252, 254, 278]
"#;
    // The required sections alone parse to the 3.0.32 values with every
    // optional open off: nothing is filled in from the build id.
    let parsed = ReleaseProfile::parse(toml_text).unwrap();
    assert_eq!(
        parsed,
        ReleaseProfile {
            player_controller: None,
            player_state: None,
            game_state: None,
            pawn: None,
            managers: None,
            level_actors: None,
            qualifications: None,
            ..ReleaseProfile::fixture("3.0.32")
        }
    );
    assert!(
        parsed
            .player_controller_open_plan("/Game/Maps/Test/Test", [0.0; 3])
            .unwrap()
            .is_none()
    );
}

#[test]
fn invalid_profile_bounds_and_tables_fail_closed() {
    let mut bad_tags = ReleaseTagProfile {
        total_bits: 11,
        ..ReleaseProfile::fixture("3.0.32").tags
    };
    assert!(bad_tags.validate().is_err());
    bad_tags.total_bits = 13;
    assert!(bad_tags.validate().is_err());

    let bad_bounds = ReleaseClassNetCacheBounds {
        stat_container: 0,
        ..ReleaseProfile::fixture("3.0.32").class_net_cache
    };
    assert!(bad_bounds.validate().is_err());

    let bad_rows = ReleaseRowHandleProfile {
        zero_row_tables: vec![164, 62],
        ..ReleaseProfile::fixture("3.0.32").row_handles
    };
    assert!(bad_rows.validate().is_err());

    let overlap_rows = ReleaseRowHandleProfile {
        zero_row_tables: vec![0, 62],
        ..ReleaseProfile::fixture("3.0.32").row_handles
    };
    assert!(overlap_rows.validate().is_err());

    let mut out_of_range_rows = ReleaseProfile::fixture("3.0.32").row_handles;
    out_of_range_rows.two_byte_row_tables.push(293);
    assert!(out_of_range_rows.validate().is_err());
}

#[test]
fn a_stale_checksum_or_unknown_field_is_rejected() {
    let good = "[release]\napp_id = 2089300\nbuild_id = 1\nproject_version = \"1.0.0\"\nnetwork_checksum = 1447163286\n";
    assert!(ReleasePin::parse(good).is_ok());
    // A pin alone is no profile, whatever its build id; the error says so.
    assert_eq!(
        ReleaseProfile::parse(good).unwrap_err().to_string(),
        missing_section("tags")
    );
    let stale = good.replace("1447163286", "1447163287");
    assert!(
        ReleasePin::parse(&stale)
            .unwrap_err()
            .to_string()
            .contains("does not match")
    );
    assert!(ReleasePin::parse(&format!("{good}extra = 1\n")).is_err());
    assert!(ReleasePin::parse(&good.replace("\"1.0.0\"", "\"\"")).is_err());
}

#[test]
fn fixture_player_controller_profiles_compose_the_captured_export_prefix() {
    use icarus_bevy::experimental::{
        actor_channel::{ActorChannelCodec, ActorChannelLimits},
        archive::ByteOrder,
        session_open::{ConnectionExports, NetGuidCache, PathSegment, encode_exports},
    };
    use sha2::{Digest, Sha256};
    let p31 = ReleaseProfile::fixture("3.0.31").player_controller.unwrap();
    assert_eq!(
        ReleaseProfile::fixture("3.0.32").player_controller.as_ref(),
        Some(&p31)
    );
    assert!(p31.validate().is_ok());
    // The capture's map chain (F-778); the level is the caller's, not release data.
    let level = vec![
        PathSegment::new("PersistentLevel", 0, true),
        PathSegment::new("Terrain_016", 0, true),
        PathSegment::new("/Game/Maps/Terrain_016_OLY/Terrain_016", 0, true),
    ];
    let profile = p31.session_profile(level);
    let mut cache = NetGuidCache::new();
    cache.register_level(&profile.level);
    let (guids, references) = cache
        .player_controller_exports(&mut ConnectionExports::new(), &profile)
        .unwrap();
    assert_eq!(guids.components, vec![6, 8, 10, 12, 14, 16, 18]);
    let codec = ActorChannelCodec {
        engine_net_version: 17,
        exports_enabled: false,
        has_level: true,
        order: ByteOrder::Little,
        limits: ActorChannelLimits::default(),
    };
    // F-778/F-779: the captured first part's export prefix is these 3,793
    // bits (SHA-256 of its 475 bytes in the M-707 capture, pinned by M-819),
    // so any wrong path, flag or checksum in the profile identifiers fails.
    let payload = encode_exports(&references, &codec).unwrap();
    assert_eq!(payload.bit_len(), 3_793);
    let digest: String = Sha256::digest(payload.bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(
        digest,
        "927793245d9f2a5801c56ba40acb482570729030d5f53643760c4a12a7c02399"
    );
}

#[test]
fn player_controller_sections_parse_and_fail_closed() {
    let release = required_only(
        "[release]\napp_id = 2089300\nbuild_id = 25956137\nproject_version = \"3.0.32.158743-rel-DangerousHorizons\"\nnetwork_checksum = 243431684\n",
    );
    let release = release.as_str();
    let section = r#"
[player_controller]
archetype = [
    { path = "Default__Test_C", checksum = 7 },
    { path = "/Game/Test", checksum = 0 },
]
components = [
    { name = "A", checksum = 1, block = "rep_bools", rep_bools = [[2, true]] },
    { name = "B", checksum = 2 },
    { name = "C", checksum = 3, block = "create" },
]
"#;
    let parsed = ReleaseProfile::parse(&format!("{release}{section}")).unwrap();
    let player_controller = parsed.player_controller.unwrap();
    assert_eq!(player_controller.components[0].rep_bools, vec![(2, true)]);
    assert_ne!(
        Some(player_controller),
        ReleaseProfile::fixture("3.0.32").player_controller
    );
    // Without the section there are no identifiers, even for a build whose
    // frozen profile carries them, and an unknown build parses alike.
    assert_eq!(
        ReleaseProfile::parse(release).unwrap().player_controller,
        None
    );
    let unknown = release
        .replace("25956137", "1")
        .replace("3.0.32.158743-rel-DangerousHorizons", "1.0.0")
        .replace("243431684", "1447163286");
    assert_eq!(
        ReleaseProfile::parse(&unknown).unwrap().player_controller,
        None
    );
    for bad in [
        section.replace(
            "block = \"create\"",
            "block = \"create\", rep_bools = [[1, true]]",
        ),
        section.replace("[[2, true]]", "[[3, true]]"),
        section.replace("[[2, true]]", "[[2, true], [1, false]]"),
        section.replace("[[2, true]]", "[]"),
        section.replace("name = \"B\"", "name = \"a\""),
        section.replace("checksum = 7", "checksum = 0"),
        section.replace("checksum = 0 }", "checksum = 5 }"),
        section.replace(
            "    { name = \"C\", checksum = 3, block = \"create\" },\n",
            "",
        ),
        section.replace("block = \"create\"", "block = \"spawn\""),
        section.replace("checksum = 2 }", "checksum = 2, extra = 1 }"),
    ] {
        assert_ne!(bad, section);
        assert!(
            ReleaseProfile::parse(&format!("{release}{bad}")).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn fixture_player_state_identifiers_compose_the_captured_export_prefix() {
    use icarus_bevy::experimental::{
        archive::ByteOrder,
        control_messages::{ArchiveText, NetIdType, NetIdValue, UniqueNetId},
        session_open::{
            ConnectionExports, NetGuidCache, PathSegment, PlayerStateOpenState,
            compose_player_state_open,
        },
    };
    use sha2::{Digest, Sha256};
    let p31 = ReleaseProfile::fixture("3.0.31");
    assert_eq!(
        ReleaseProfile::fixture("3.0.32").player_state,
        p31.player_state
    );
    let plan = p31
        .player_state_open_plan("/Game/Maps/Terrain_016_OLY/Terrain_016")
        .unwrap()
        .unwrap();
    // The capture had exported the level and 16 other static paths to this
    // connection first, so the archetype took GUID 41 (F-784).
    let mut cache = NetGuidCache::new();
    let mut exports = ConnectionExports::new();
    cache.export_static(&mut exports, &plan.level).unwrap();
    for index in 0..16 {
        cache
            .export_static(
                &mut exports,
                &[PathSegment::new(&format!("other{index}"), 0, false)],
            )
            .unwrap();
    }
    // The client had acked them (F-796).
    exports.commit_bunch(1);
    exports.received_ack(1);
    // The capture's values: the authored probe's synthetic Login id and name
    // (`examples/handshake_probe.rs`), PlayerId 256, owner 2, host.
    let state = PlayerStateOpenState {
        player_state: 4,
        owner: 2,
        player_id: 256,
        unique_id: UniqueNetId {
            kind: NetIdType::Indexed(1),
            value: NetIdValue::Text(ArchiveText::text("IcarusProbe-0001").unwrap()),
        },
        player_name: ArchiveText::text("IcarusProbe").unwrap(),
        is_host: true,
    };
    let open =
        compose_player_state_open(&mut cache, &mut exports, &plan, &state, ByteOrder::Little)
            .unwrap();
    let hex_digest = |bytes: &[u8]| -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    };
    // SHA-256 of the capture's 96-byte, 761-bit PlayerState export prefix and
    // of its 58-byte, 462-bit body (M-823).
    let payload = open.exports.unwrap();
    assert_eq!(payload.bit_len(), 761);
    assert_eq!(
        hex_digest(payload.bytes()),
        "f65a6aea3492ebf6b3082a530a4adfd8379634320f1201f059d3ce1b6e46a9df"
    );
    assert_eq!(open.bunch.payload.bit_len(), 462);
    assert_eq!(
        hex_digest(open.bunch.payload.bytes()),
        "531bb7b3e9a59fa4f7423e5718a48238ffb93219c32dafb96f4826459daebd09"
    );
}

#[test]
fn fixture_game_state_identifiers_compose_the_captured_export_prefix() {
    use icarus_bevy::experimental::{
        archive::ByteOrder,
        game_state_open::{GameStateManagers, GameStateOpenState, compose_game_state_open},
        session_open::{ActorKey, ConnectionExports, NetGuidCache, PathSegment},
    };
    use sha2::{Digest, Sha256};
    let p31 = ReleaseProfile::fixture("3.0.31");
    assert_eq!(ReleaseProfile::fixture("3.0.32").game_state, p31.game_state);
    let plan = p31
        .game_state_open_plan("/Game/Maps/Terrain_016_OLY/Terrain_016")
        .unwrap()
        .unwrap();
    // The capture had exported the level and 8 other static paths and
    // assigned 33 dynamic GUIDs first, so the GameState took 68 and its
    // archetype 25 (F-794).
    let mut cache = NetGuidCache::new();
    let mut exports = ConnectionExports::new();
    cache.export_static(&mut exports, &plan.level).unwrap();
    for index in 0..8 {
        cache
            .export_static(
                &mut exports,
                &[PathSegment::new(&format!("other{index}"), 0, false)],
            )
            .unwrap();
    }
    for _ in 0..33 {
        cache.assign_dynamic().unwrap();
    }
    // The client had acked them (F-796).
    exports.commit_bunch(1);
    exports.received_ack(1);
    // All seven managers are named, so the weather component takes 88.
    let manager = |id| Some(ActorKey::World(id));
    let state = GameStateOpenState {
        key: ActorKey::Session(0),
        managers: GameStateManagers {
            quest_manager: manager(1),
            world_talent_manager: manager(2),
            radiation_manager: manager(3),
            inventory_container_manager: manager(4),
            player_history_tracker: manager(5),
            flod: manager(6),
            disaster_controller: manager(7),
        },
        values: std::collections::BTreeMap::new(),
        weather: Vec::new(),
    };
    let open = compose_game_state_open(
        &mut cache,
        &mut exports,
        &plan,
        &state,
        4,
        ByteOrder::Little,
    )
    .unwrap();
    assert_eq!(cache.actor_guid(ActorKey::Session(0)).unwrap(), 68);
    assert_eq!(cache.actor_guid(ActorKey::World(6)).unwrap(), 84);
    // SHA-256 of the capture's 298-byte, 2,377-bit GameState export prefix.
    let payload = open.exports.unwrap();
    assert_eq!(payload.bit_len(), 2_377);
    let digest: String = Sha256::digest(payload.bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(
        digest,
        "7a403039925761dec0575e9e96c396321337399a17ac7c2f38c041da1e75f767"
    );
}

#[test]
fn game_state_sections_parse_and_fail_closed() {
    let release = "[release]\napp_id = 2089300\nbuild_id = 1\nproject_version = \"1.0\"\n";
    let release = release.replace(
        "\"1.0\"\n",
        &format!(
            "\"1.0\"\nnetwork_checksum = {}\n",
            icarus_bevy::experimental::release::network_checksum("1.0")
        ),
    );
    let section = "[game_state]\n\
        archetype = [{ path = \"Default__G_C\", checksum = 1 }, { path = \"/Game/G\", checksum = 0 }]\n\
        game_mode_class = [{ path = \"M_C\", checksum = 2 }, { path = \"/Game/M\", checksum = 0 }]\n\
        spectator_class = [{ path = \"S\", checksum = 3 }, { path = \"/Script/E\", checksum = 0 }]\n\
        connected_players = { name = \"A\", checksum = 4 }\n\
        dialogue_system = { name = \"B\", checksum = 5 }\n\
        weather = { name = \"C\", checksum = 6 }\n";
    let base = required_only(&release);
    // Without the section there are no identifiers.
    assert!(ReleaseProfile::parse(&base).unwrap().game_state.is_none());
    let parsed = ReleaseProfile::parse(&format!("{base}{section}")).unwrap();
    let plan = parsed
        .game_state_open_plan("/Game/Maps/Test/Test")
        .unwrap()
        .unwrap();
    assert_eq!(plan.components.weather.name, "C");
    assert_eq!(plan.spectator_class[1].path, "/Script/E");
    for bad in [
        section.replace("checksum = 4", "checksum = 0"),
        section.replace("name = \"B\"", "name = \"a\""),
        section.replace("name = \"C\"", "name = \"\""),
        section.replace(
            "{ path = \"M_C\", checksum = 2 }",
            "{ path = \"M_C\", checksum = 0 }",
        ),
        section.replace(", { path = \"/Script/E\", checksum = 0 }", ""),
        section.replace("checksum = 6 }", "checksum = 6, extra = 1 }"),
    ] {
        assert_ne!(bad, section);
        assert!(
            ReleaseProfile::parse(&format!("{base}{bad}")).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn fixture_pawn_identifiers_compose_the_archetype_and_components() {
    use icarus_bevy::experimental::{
        actor_channel::{ActorChannelCodec, ActorChannelLimits, PackageMapState},
        archive::ByteOrder,
        pawn_open::{PawnContent, PawnOpenState, compose_pawn_open},
        session_open::{ActorKey, ConnectionExports, NetGuidCache},
    };
    let p31 = ReleaseProfile::fixture("3.0.31");
    assert!(p31.pawn.is_some());
    assert_eq!(ReleaseProfile::fixture("3.0.32").pawn, p31.pawn);
    let plan = p31
        .pawn_open_plan("/Game/Maps/Terrain_016_OLY/Terrain_016")
        .unwrap()
        .unwrap();
    assert_eq!(plan.components.len(), 16);
    assert_eq!(
        (
            plan.stat_container,
            plan.actor_state,
            plan.inventory_component
        ),
        (0, 4, 1)
    );
    assert_eq!(plan.components[0].name, "Stat Container");
    assert_eq!(plan.components[4].name, "ActorState");
    assert_eq!(plan.components[1].name, "InventoryComponent");
    // The level went out first and the client acked it (F-796).
    let mut cache = NetGuidCache::new();
    let mut exports = ConnectionExports::new();
    cache.export_static(&mut exports, &plan.level).unwrap();
    exports.commit_bunch(1);
    exports.received_ack(1);
    let state = PawnOpenState {
        key: ActorKey::Session(0),
        controller: 2,
        player_state: 4,
        location: [0.0, 0.0, 0.0],
        content: PawnContent::default(),
    };
    let open = compose_pawn_open(
        &mut cache,
        &mut exports,
        &plan,
        &state,
        5,
        ByteOrder::Little,
    )
    .unwrap();
    let codec = ActorChannelCodec {
        engine_net_version: 17,
        exports_enabled: false,
        has_level: true,
        order: ByteOrder::Little,
        limits: ActorChannelLimits::default(),
    };
    // The prefix carries the archetype, then the 16 components.
    let mut map = PackageMapState::new();
    let decoded = map
        .consume_export_prefix(&mut open.exports.unwrap().reader(), &codec)
        .unwrap();
    assert_eq!(decoded.len(), 17);
    assert_eq!(
        map.resolve_full_path(decoded[0].guid).as_deref(),
        Some(
            "/Game/BP/Player/BP_IcarusPlayerCharacterSurvival.Default__BP_IcarusPlayerCharacterSurvival_C"
        )
    );
    let mut component_paths: Vec<&str> = decoded[1..]
        .iter()
        .map(|reference| map.resolve_path(reference.guid).unwrap())
        .collect();
    let mut names: Vec<&str> = plan
        .components
        .iter()
        .map(|component| component.name.as_str())
        .collect();
    component_paths.sort_unstable();
    names.sort_unstable();
    assert_eq!(component_paths, names);
}

#[test]
fn fixture_pawn_content_composes_every_block() {
    use icarus_bevy::experimental::{
        actor_channel::{
            ActorChannelCodec, ActorChannelLimits, BlockTarget, PackageMapState, SubObjectClass,
            read_actor_bunch_body,
        },
        archive::ByteOrder,
        pawn_open::{
            CharacterVitals, FastArrayContent, INVENTORY_SLOTS_FIELD_INDEX, InventorySlot,
            PawnContent, PawnInventory, PawnOpenState, STAT_ARRAY_FIELD_INDEX, compose_pawn_open,
        },
        rep_layout::{
            GameplayTag, RepLayoutCodec, RepLayoutLimits, RepValue, StatPairRepState,
            actor_component_rep_layout, inventory_rep_layout, player_character_state_rep_layout,
            read_rep_properties,
        },
        rep_rpc::{
            FAST_ARRAY_COUNT_CAP, FastArrayItem, FastArrayItemLayout, read_custom_delta_header,
            read_fast_array_delta, read_field_header,
        },
        session_open::{ActorKey, ConnectionExports, NetGuidCache},
    };
    let profile = ReleaseProfile::fixture("3.0.32");
    let plan = profile
        .pawn_open_plan("/Game/Maps/Terrain_016_OLY/Terrain_016")
        .unwrap()
        .unwrap();
    // Authored values in the captured shapes (F-797), not release data.
    let vitals = CharacterVitals {
        health: 90,
        max_health: 120,
        stamina: 40,
        max_stamina: 50,
        oxygen: 7,
        max_oxygen: 8,
        water: 9,
        max_water: 10,
        food: 11,
        max_food: 12,
        biome_row: 3,
        growth_row: 4,
    };
    let content = PawnContent {
        icarus_uid: Some(4_242),
        gameplay_tags: vec![5, 1_000],
        frozen_movement: true,
        character_state: vitals.values(),
        stats: Some(FastArrayContent {
            replication_key: 3,
            items: vec![
                StatPairRepState { stat: 1, value: 25 },
                StatPairRepState {
                    stat: 9,
                    value: -400,
                },
            ],
        }),
        inventories: vec![
            PawnInventory {
                info_row: 6,
                current_weight: None,
                slots: FastArrayContent {
                    replication_key: 2,
                    items: (0..3)
                        .map(|index| InventorySlot::empty(30 + index as u16, index))
                        .collect(),
                },
            },
            PawnInventory {
                info_row: 7,
                current_weight: None,
                slots: FastArrayContent::default(),
            },
        ],
    };
    let mut cache = NetGuidCache::new();
    let mut exports = ConnectionExports::new();
    let state = PawnOpenState {
        key: ActorKey::Session(0),
        controller: 2,
        player_state: 4,
        location: [1.0, 2.0, 3.0],
        content: content.clone(),
    };
    let open = compose_pawn_open(
        &mut cache,
        &mut exports,
        &plan,
        &state,
        3,
        ByteOrder::Little,
    )
    .unwrap();
    let codec = ActorChannelCodec {
        engine_net_version: profile.engine_network_version,
        exports_enabled: false,
        has_level: true,
        order: ByteOrder::Little,
        limits: ActorChannelLimits::default(),
    };
    let rep_codec = RepLayoutCodec {
        actor: codec,
        checksums: false,
        limits: RepLayoutLimits::default(),
    };
    // The inventory class is exported once, after the components.
    let mut map = PackageMapState::new();
    let decoded = map
        .consume_export_prefix(&mut open.exports.unwrap().reader(), &codec)
        .unwrap();
    assert_eq!(
        map.resolve_full_path(decoded.last().unwrap().guid)
            .as_deref(),
        Some("/Script/Icarus.Inventory")
    );
    let body = read_actor_bunch_body(&mut open.bunch.payload.reader(), true, &codec).unwrap();
    assert_eq!(body.blocks.len(), 1 + 16 + 2);
    let actor = read_rep_properties(
        &mut body.blocks[0].payload.reader(),
        &plan.layout,
        &rep_codec,
    )
    .unwrap();
    let value = |handle: u32| {
        actor
            .entries
            .iter()
            .find(|entry| entry.handle == handle)
            .map(|entry| entry.value.clone())
    };
    assert_eq!(value(46), Some(RepValue::Int(4_242)));
    assert_eq!(
        value(50),
        Some(RepValue::GameplayTagContainer(Some(vec![
            GameplayTag::NetIndex(5),
            GameplayTag::NetIndex(1_000)
        ])))
    );
    assert_eq!(value(67), Some(RepValue::Bool(true)));
    let Some(RepValue::Object(inventory_component)) = value(56) else {
        panic!("InventoryComponent");
    };
    // Component blocks: the eight active ones carry only `bIsActive`, the
    // state its values, the stat container its one field, the rest nothing.
    let components = &body.blocks[1..17];
    for (index, (component, block)) in plan.components.iter().zip(components).enumerate() {
        if index == plan.stat_container {
            assert!(!block.has_rep_layout);
            let mut reader = block.payload.reader();
            let field =
                read_field_header(&mut reader, plan.content.stat_container_bound, 4096).unwrap();
            assert!(reader.at_end());
            assert_eq!(field.index, STAT_ARRAY_FIELD_INDEX);
            let mut field_reader = field.payload.reader();
            let header =
                read_custom_delta_header(&mut field_reader, profile.engine_network_version, 1)
                    .unwrap();
            assert_eq!(header.struct_delta, Some(true));
            let delta = read_fast_array_delta(
                &mut field_reader,
                &FastArrayItemLayout::Delta(vec![
                    icarus_bevy::experimental::rep_layout::RepCommand::StatPairRepState,
                ]),
                &rep_codec,
                FAST_ARRAY_COUNT_CAP,
            )
            .unwrap();
            assert!(field_reader.at_end());
            assert_eq!(
                (delta.array_replication_key, delta.base_replication_key),
                (3, 0)
            );
            let ids: Vec<i32> = delta.changed.iter().map(|(id, _)| *id).collect();
            assert_eq!(ids, [1, 2]);
            let FastArrayItem::Delta(second) = &delta.changed[1].1 else {
                panic!("delta item");
            };
            assert_eq!(
                second.entries[0].value,
                RepValue::StatPairRepState(StatPairRepState {
                    stat: 9,
                    value: -400
                })
            );
        } else if index == plan.actor_state {
            assert!(block.has_rep_layout);
            let state = read_rep_properties(
                &mut block.payload.reader(),
                &player_character_state_rep_layout(),
                &rep_codec,
            )
            .unwrap();
            let decoded: std::collections::BTreeMap<u32, RepValue> = state
                .entries
                .into_iter()
                .map(|entry| (entry.handle, entry.value))
                .collect();
            assert_eq!(decoded, vitals.values());
        } else if component.rep_bools.is_empty() {
            assert!(!block.has_rep_layout && block.payload.bit_len() == 0);
        } else {
            let bools = read_rep_properties(
                &mut block.payload.reader(),
                &actor_component_rep_layout(),
                &rep_codec,
            )
            .unwrap();
            assert_eq!(bools.entries.len(), 1);
            assert_eq!(bools.entries[0].value, RepValue::Bool(true));
        }
    }
    assert_eq!(
        plan.components
            .iter()
            .filter(|component| !component.rep_bools.is_empty())
            .count(),
        8
    );
    // Inventories: class-named, owned by the InventoryComponent, then slots.
    for (block, inventory) in body.blocks[17..].iter().zip(&content.inventories) {
        let BlockTarget::SubObject {
            class: SubObjectClass::Class(_),
            ..
        } = &block.target
        else {
            panic!("a runtime subobject");
        };
        let mut reader = block.payload.reader();
        let properties =
            read_rep_properties(&mut reader, &inventory_rep_layout(), &rep_codec).unwrap();
        let handles: Vec<(u32, RepValue)> = properties
            .entries
            .into_iter()
            .map(|entry| (entry.handle, entry.value))
            .collect();
        assert_eq!(handles[0], (2, RepValue::Bool(true)));
        assert_eq!(
            handles[1],
            (3, RepValue::Object(inventory_component.clone()))
        );
        assert_eq!(handles[2], (7, RepValue::Byte(inventory.info_row)));
        let field = read_field_header(&mut reader, plan.content.inventory_bound, 1 << 16).unwrap();
        assert!(reader.at_end());
        assert_eq!(field.index, INVENTORY_SLOTS_FIELD_INDEX);
        let mut field_reader = field.payload.reader();
        read_custom_delta_header(&mut field_reader, profile.engine_network_version, 1).unwrap();
        let delta = read_fast_array_delta(
            &mut field_reader,
            &FastArrayItemLayout::Delta(plan.content.slot_layout.clone()),
            &rep_codec,
            FAST_ARRAY_COUNT_CAP,
        )
        .unwrap();
        assert!(field_reader.at_end());
        assert_eq!(delta.changed.len(), inventory.slots.items.len());
        for ((_, item), slot) in delta.changed.iter().zip(&inventory.slots.items) {
            let FastArrayItem::Delta(stream) = item else {
                panic!("delta item");
            };
            let slot_handles: Vec<u32> = stream.entries.iter().map(|entry| entry.handle).collect();
            assert_eq!(slot_handles, [2, 10, 11, 12, 13, 14, 15, 16, 17, 18]);
            assert_eq!(stream.entries[5].value, RepValue::UInt16(slot.query_row));
            assert_eq!(stream.entries[9].value, RepValue::Int(slot.index));
        }
    }
    // Character state handles outside 3..=32 fail closed.
    let mut bad = state;
    bad.content.character_state.insert(2, RepValue::Bool(true));
    assert!(
        compose_pawn_open(
            &mut NetGuidCache::new(),
            &mut ConnectionExports::new(),
            &plan,
            &bad,
            3,
            ByteOrder::Little,
        )
        .is_err()
    );
}

#[test]
fn pawn_sections_parse_and_fail_closed() {
    let release = "[release]\napp_id = 2089300\nbuild_id = 1\nproject_version = \"1.0\"\n";
    let release = release.replace(
        "\"1.0\"\n",
        &format!(
            "\"1.0\"\nnetwork_checksum = {}\n",
            icarus_bevy::experimental::release::network_checksum("1.0")
        ),
    );
    let components = "components = [{ name = \"S\", checksum = 2 }, { name = \"I\", checksum = 3, rep_bools = [[2, true]] }, { name = \"A\", checksum = 4 }]\n";
    let section = format!(
        "[pawn]\n\
        layout_version = \"legacy\"\n\
        archetype = [{{ path = \"Default__P_C\", checksum = 1 }}, {{ path = \"/Game/P\", checksum = 0 }}]\n\
        {components}\
        stat_container = \"S\"\n\
        actor_state = \"A\"\n\
        inventory_component = \"I\"\n\
        inventory_class = [{{ path = \"Bag\", checksum = 9 }}, {{ path = \"/Script/P\", checksum = 0 }}]\n"
    );
    let base = required_only(&release);
    // Without the section there are no identifiers.
    let without = ReleaseProfile::parse(&base).unwrap();
    assert!(without.pawn.is_none());
    assert!(
        without
            .pawn_open_plan("/Game/Maps/Test/Test")
            .unwrap()
            .is_none()
    );
    let parsed = ReleaseProfile::parse(&format!("{base}{section}")).unwrap();
    assert_ne!(parsed.pawn, ReleaseProfile::fixture("3.0.32").pawn);
    // The section round-trips through the plan.
    let pawn = parsed.pawn.as_ref().unwrap();
    assert_eq!(
        pawn.layout_version,
        icarus_bevy::experimental::rep_layout::PawnLayoutVersion::Legacy
    );
    assert_eq!(pawn.archetype[0].path, "Default__P_C");
    assert_eq!(pawn.components.len(), 3);
    let plan = parsed
        .pawn_open_plan("/Game/Maps/Test/Test")
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            plan.stat_container,
            plan.actor_state,
            plan.inventory_component
        ),
        (0, 2, 1)
    );
    assert_eq!(plan.components[2].name, "A");
    assert_eq!(plan.components[2].checksum, 4);
    assert_eq!(plan.archetype[1].path, "/Game/P");
    assert_eq!(plan.components[1].rep_bools, [(2, true)]);
    assert!(plan.components[0].rep_bools.is_empty());
    assert_eq!(plan.content.inventory_class[0].path, "Bag");
    let versioned = section.replace(
        "layout_version = \"legacy\"",
        "layout_version = \"reworked_character\"",
    );
    let versioned = ReleaseProfile::parse(&format!("{base}{versioned}")).unwrap();
    let new_plan = versioned
        .pawn_open_plan("/Game/Maps/Test/Test")
        .unwrap()
        .unwrap();
    assert_eq!(
        new_plan.layout_version,
        icarus_bevy::experimental::rep_layout::PawnLayoutVersion::ReworkedCharacter
    );
    assert_eq!(new_plan.layout.len(), 90);
    assert_eq!(plan.layout.len(), 89);
    let invalid = section.replace("\"legacy\"", "\"future\"");
    assert!(ReleaseProfile::parse(&format!("{base}{invalid}")).is_err());
    for bad in [
        section.replace("rep_bools = [[2, true]]", "rep_bools = [[3, true]]"),
        section.replace(
            "rep_bools = [[2, true]]",
            "rep_bools = [[2, true], [1, false]]",
        ),
        section.replace(
            "{ path = \"Bag\", checksum = 9 }",
            "{ path = \"Bag\", checksum = 0 }",
        ),
        section.replace(", { path = \"/Script/P\", checksum = 0 }", ""),
        section
            .lines()
            .filter(|line| !line.starts_with("inventory_class"))
            .map(|line| format!("{line}\n"))
            .collect(),
        section.replace("checksum = 3", "checksum = 0"),
        section.replace(
            "checksum = 4 }]",
            "checksum = 4 }, { name = \"a\", checksum = 5 }]",
        ),
        section.replace("name = \"A\"", "name = \"\""),
        section.replace("actor_state = \"A\"", "actor_state = \"X\""),
        section.replace("actor_state = \"A\"", "actor_state = \"S\""),
        section.replace(", { path = \"/Game/P\", checksum = 0 }", ""),
        section.replace("checksum = 4 }", "checksum = 4, extra = 1 }"),
        format!("{section}extra = 1\n"),
        section.replace(components, "components = []\n"),
        // The layout is never inherited: a pawn must name its own.
        section.replace("layout_version = \"legacy\"\n", ""),
    ] {
        assert_ne!(bad, section);
        assert!(
            ReleaseProfile::parse(&format!("{base}{bad}")).is_err(),
            "{bad}"
        );
    }
}

/// World manager identifiers (F-859): carried by the frozen profiles, none
/// without `[managers]`, parsed from `[managers]` and validated.
#[test]
fn manager_sections_parse_and_fail_closed() {
    use icarus_bevy::experimental::manager_open::ManagerSlot;
    let fixture = ReleaseProfile::fixture("3.0.32");
    let plans = fixture.manager_open_plans("/Game/Maps/Test/Test").unwrap();
    let slots: Vec<ManagerSlot> = plans.iter().map(|(slot, _)| *slot).collect();
    assert_eq!(
        slots,
        [
            ManagerSlot::WorldTalent,
            ManagerSlot::Radiation,
            ManagerSlot::Disaster
        ]
    );
    assert_eq!(plans[1].1.archetype[0].path, "Default__RadiationManager");
    assert_eq!(plans[1].1.archetype[1].path, "/Script/Icarus");
    assert_eq!(plans[1].1.components.len(), 2);
    assert_eq!(plans[2].1.components.len(), 1);
    assert_eq!(plans[2].1.level[2].path, "/Game/Maps/Test/Test");
    let release = "[release]\napp_id = 2089300\nbuild_id = 1\nproject_version = \"1.0\"\n";
    let release = release.replace(
        "\"1.0\"\n",
        &format!(
            "\"1.0\"\nnetwork_checksum = {}\n",
            icarus_bevy::experimental::release::network_checksum("1.0")
        ),
    );
    let base = required_only(&release);
    let unknown = ReleaseProfile::parse(&base).unwrap();
    assert!(unknown.managers.is_none());
    assert!(
        unknown
            .manager_open_plan(ManagerSlot::Quest, "/Game/Maps/Test/Test")
            .unwrap()
            .is_none()
    );
    assert!(
        unknown
            .manager_open_plans("/Game/Maps/Test/Test")
            .unwrap()
            .is_empty()
    );
    let section = "[managers]\n\
        quest_manager = [{ path = \"Default__Q\", checksum = 6 }, { path = \"/Script/I\", checksum = 0 }]\n\
        inventory_container_manager = [{ path = \"Default__C\", checksum = 8 }, { path = \"/Script/I\", checksum = 0 }]\n\
        player_history_tracker = [{ path = \"Default__H\", checksum = 7 }, { path = \"/Script/I\", checksum = 0 }]\n\
        flod = [{ path = \"Default__F_C\", checksum = 9 }, { path = \"/Game/F\", checksum = 0 }]\n\
        radiation_manager = [{ path = \"Default__R\", checksum = 1 }, { path = \"/Script/I\", checksum = 0 }]\n\
        world_talent_manager = [{ path = \"Default__W\", checksum = 2 }, { path = \"/Script/I\", checksum = 0 }]\n\
        disaster_controller = [{ path = \"Default__D_C\", checksum = 3 }, { path = \"/Game/D\", checksum = 0 }]\n\
        stat_container_checksum = 4\n\
        actor_state_checksum = 5\n";
    let parsed = ReleaseProfile::parse(&format!("{base}{section}")).unwrap();
    let plans = parsed.manager_open_plans("/Game/Maps/Test/Test").unwrap();
    assert_eq!(plans[0].1.archetype[0].path, "Default__W");
    assert_eq!(plans[0].1.components[0].checksum, 4);
    assert_eq!(plans[0].1.components[1].checksum, 5);
    let quest = parsed
        .manager_open_plan(ManagerSlot::Quest, "/Game/Maps/Test/Test")
        .unwrap()
        .unwrap();
    assert_eq!(quest.archetype[0].path, "Default__Q");
    // Without `[pawn]` the container manager has no inventory layouts and
    // no plan; the others keep theirs.
    assert!(parsed.pawn.is_none());
    assert!(
        parsed
            .manager_open_plan(ManagerSlot::InventoryContainer, "/Game/Maps/Test/Test")
            .unwrap()
            .is_none()
    );
    assert_eq!(quest.components.len(), 2);
    assert!(quest.values.is_empty() && quest.actors.is_empty());
    for bad in [
        section.replace("checksum = 6 }", "checksum = 0 }"),
        section.replace("checksum = 1 }", "checksum = 0 }"),
        section.replace(", { path = \"/Game/D\", checksum = 0 }", ""),
        section.replace("actor_state_checksum = 5\n", ""),
        format!("{section}extra = 1\n"),
    ] {
        assert_ne!(bad, section);
        assert!(
            ReleaseProfile::parse(&format!("{base}{bad}")).is_err(),
            "{bad}"
        );
    }
}

/// The `ReplicatedConnectedPlayer` chain was derived from 3.0.34 on: the
/// older frozen profiles (and the 3.0.31 client-build file) carry none, so
/// they send no connected-player record, and a `[game_state]` without the
/// chain sends none whatever the build.
#[test]
fn connected_player_record_chain_is_carried_only_where_derived() {
    for (name, derived) in [
        ("3.0.31", false),
        ("3.0.31-client-25793767", false),
        ("3.0.32", false),
        ("3.0.34", true),
        ("3.0.35", true),
        ("3.0.36", true),
    ] {
        let profile = ReleaseProfile::fixture(name);
        let chain = profile
            .game_state
            .as_ref()
            .unwrap()
            .connected_player_record
            .clone();
        assert_eq!(chain.is_some(), derived, "{name}");
        assert_eq!(
            profile.connected_players_plan().unwrap().is_some(),
            derived,
            "{name}"
        );
        if let Some(chain) = chain {
            assert_eq!(
                (chain[0].path.as_str(), chain[0].checksum),
                ("ReplicatedConnectedPlayer", 3_049_816_867)
            );
            assert_eq!(
                (chain[1].path.as_str(), chain[1].checksum),
                ("/Script/Icarus", 0)
            );
            let mut table = release_table(
                &std::fs::read_to_string(ReleaseProfile::fixture_path(name)).unwrap(),
            );
            table["game_state"]
                .as_table_mut()
                .unwrap()
                .remove("connected_player_record");
            let without = ReleaseProfile::parse(&toml::to_string(&table).unwrap()).unwrap();
            assert!(
                without.connected_players_plan().unwrap().is_none(),
                "{name}"
            );
            assert!(
                without
                    .game_state_open_plan("/Game/Maps/Test/Test")
                    .unwrap()
                    .is_some()
            );
        }
    }
}

/// Level visibility actor identities are carried by the 3.0.34 and 3.0.35
/// profiles only; an explicit `[level_actors]` names any others, and invalid
/// sections fail to parse.
#[test]
fn level_actors_are_carried_only_where_derived_and_overridable() {
    use icarus_bevy::experimental::release::ReleaseLevelActorsProfile;
    for (name, derived) in [
        ("3.0.31", false),
        ("3.0.32", false),
        ("3.0.34", true),
        ("3.0.35", true),
        ("3.0.36", false),
    ] {
        let profile = ReleaseProfile::fixture(name);
        assert_eq!(profile.level_actors.is_some(), derived, "{name}");
        if let Some(actors) = &profile.level_actors {
            assert_eq!(
                actors.names,
                ["IcarusWorldSettings_0", "BP_IcarusWorldSettings_C"]
            );
            assert_eq!(actors.checksum, 3_401_274_505);
        }
    }
    let pin = ReleaseProfile::fixture("3.0.32").pin;
    let base = required_only(&format!(
        "[release]\napp_id = {}\nbuild_id = {}\nproject_version = \"{}\"\nnetwork_checksum = {}\n",
        pin.app_id, pin.build_id, pin.project_version, pin.network_checksum
    ));
    assert_eq!(ReleaseProfile::parse(&base).unwrap().level_actors, None);
    let explicit = ReleaseProfile::parse(&format!(
        "{base}[level_actors]\nnames = [\"AuthoredSettings_0\"]\nchecksum = 7\n"
    ))
    .unwrap();
    assert_eq!(
        explicit.level_actors,
        Some(ReleaseLevelActorsProfile {
            names: vec!["AuthoredSettings_0".to_owned()],
            checksum: 7,
        })
    );
    for bad in [
        "[level_actors]\nnames = []\nchecksum = 7\n",
        "[level_actors]\nnames = [\"A\", \"B\", \"C\", \"D\", \"E\"]\nchecksum = 7\n",
        "[level_actors]\nnames = [\"A\", \"a\"]\nchecksum = 7\n",
        "[level_actors]\nnames = [\"/Game/A\"]\nchecksum = 7\n",
        "[level_actors]\nnames = [\"A.B\"]\nchecksum = 7\n",
        "[level_actors]\nnames = [\"\"]\nchecksum = 7\n",
        "[level_actors]\nnames = [\"A\"]\nchecksum = 0\n",
        "[level_actors]\nnames = [\"A\"]\n",
        "[level_actors]\nnames = [\"A\"]\nchecksum = 7\nextra = 1\n",
    ] {
        assert!(
            ReleaseProfile::parse(&format!("{base}{bad}")).is_err(),
            "{bad}"
        );
    }
    // The chain the opens export: actor, PersistentLevel, world, package.
    let actors = ReleaseProfile::fixture("3.0.35").level_actors.unwrap();
    let chain = actors
        .actor_chain(1, "/Game/Authored/Sublevels/Tile_x0_y0")
        .unwrap();
    let segments: Vec<_> = chain
        .iter()
        .map(|segment| (segment.path.as_str(), segment.checksum, segment.no_load))
        .collect();
    assert_eq!(
        segments,
        [
            ("BP_IcarusWorldSettings_C", 3_401_274_505, true),
            ("PersistentLevel", 0, true),
            ("Tile_x0_y0", 0, true),
            ("/Game/Authored/Sublevels/Tile_x0_y0", 0, true),
        ]
    );
    assert!(actors.actor_chain(2, "/Game/Authored/Tile").is_err());
}

#[test]
fn door_release_is_optional_strict_and_supplies_its_own_class_paths() {
    let source = include_str!("../../config/release.toml");
    let profile = ReleaseProfile::parse(source).unwrap();
    assert!(
        profile
            .server_package_paths()
            .iter()
            .any(|name| name.ends_with("/BP_Door_Wood"))
    );
    let mut doc: toml::Value = toml::from_str(source).unwrap();
    let door = doc.as_table_mut().unwrap().remove("door").unwrap();
    let without = ReleaseProfile::parse(&toml::to_string(&doc).unwrap()).unwrap();
    assert_eq!(
        without,
        ReleaseProfile {
            door: None,
            ..profile
        }
    );
    for field in [
        "archetype",
        "interaction_class",
        "behaviour_class",
        "primitive",
    ] {
        let mut bad = door.clone();
        bad.as_table_mut().unwrap().remove(field).unwrap();
        doc.as_table_mut().unwrap().insert("door".into(), bad);
        assert!(ReleaseProfile::parse(&toml::to_string(&doc).unwrap()).is_err());
    }
    for invalid in [
        source.replace("3943037141", "0"),
        source.replace("[door]", "[door]\nunknown = 1"),
    ] {
        assert!(ReleaseProfile::parse(&invalid).is_err());
    }
}
