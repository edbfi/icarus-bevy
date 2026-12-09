use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    io::Write,
    os::unix::fs::{FileTypeExt, MetadataExt, symlink},
    path::{Path, PathBuf},
    process::{Child, Command, Output, Stdio},
    thread,
    time::{Duration, Instant},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::{Compression, write::ZlibEncoder};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};

const MODES: [&[&str]; 5] = [
    &[],
    &["--inner-tags"],
    &["--recorders"],
    &["--inner-tags", "--recorders"],
    &["--preserve-check"],
];
const MARKER: &str = "AUTHORED_INSPECT_VALUE_MARKER";

struct OwnedChild(Option<Child>);

impl Drop for OwnedChild {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn inspect_bounded(root: &Path, source: &Path, mode: &[&str]) -> Output {
    let mut child = OwnedChild(Some(
        Command::new(env!("CARGO_BIN_EXE_icarus-server"))
            .current_dir(root)
            .args(["inspect-save", "--source"])
            .arg(source)
            .args(mode)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    ));
    let deadline = Instant::now() + Duration::from_secs(5);
    while child.0.as_mut().unwrap().try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "inspection did not exit");
        thread::sleep(Duration::from_millis(1));
    }
    child.0.take().unwrap().wait_with_output().unwrap()
}

#[derive(Debug, PartialEq)]
struct Entry {
    kind: &'static str,
    device: u64,
    inode: u64,
    mode: u32,
    bytes: Option<Vec<u8>>,
    link: Option<PathBuf>,
}

fn inventory(root: &Path) -> BTreeMap<OsString, Entry> {
    fs::read_dir(root)
        .unwrap()
        .map(|entry| {
            let entry = entry.unwrap();
            let path = entry.path();
            let metadata = fs::symlink_metadata(&path).unwrap();
            let file_type = metadata.file_type();
            let kind = if file_type.is_symlink() {
                "symlink"
            } else if file_type.is_file() {
                "regular"
            } else if file_type.is_fifo() {
                "fifo"
            } else if file_type.is_dir() {
                assert_eq!(fs::read_dir(&path).unwrap().count(), 0);
                "directory"
            } else {
                panic!("unexpected authored source kind");
            };
            (
                entry.file_name(),
                Entry {
                    kind,
                    device: metadata.dev(),
                    inode: metadata.ino(),
                    mode: metadata.mode(),
                    bytes: file_type.is_file().then(|| fs::read(&path).unwrap()),
                    link: file_type
                        .is_symlink()
                        .then(|| fs::read_link(&path).unwrap()),
                },
            )
        })
        .collect()
}

fn string(value: &str) -> Vec<u8> {
    [
        i32::try_from(value.len() + 1)
            .unwrap()
            .to_le_bytes()
            .as_slice(),
        value.as_bytes(),
        &[0],
    ]
    .concat()
}

fn tag(name: &str, kind: &str, extra: &[u8], payload: &[u8]) -> Vec<u8> {
    [
        string(name).as_slice(),
        &string(kind),
        &i32::try_from(payload.len()).unwrap().to_le_bytes(),
        &[0; 4],
        extra,
        &[0],
        payload,
    ]
    .concat()
}

fn authored_envelope() -> Vec<u8> {
    // Manually authored recorder/root tags, not the production archive encoder.
    let fields = [
        tag("ComponentClassName", "StrProperty", &[], &string(MARKER)),
        tag(
            "BinaryData",
            "ArrayProperty",
            &string("ByteProperty"),
            &[
                i32::try_from(MARKER.len())
                    .unwrap()
                    .to_le_bytes()
                    .as_slice(),
                MARKER.as_bytes(),
            ]
            .concat(),
        ),
        string("None"),
    ]
    .concat();
    let shared = tag(
        "StateRecorderBlobs",
        "StructProperty",
        &[string("StateRecorderBlob"), vec![0; 16]].concat(),
        &fields,
    );
    let payload = [
        tag(
            "StateRecorderBlobs",
            "ArrayProperty",
            &string("StructProperty"),
            &[1_i32.to_le_bytes().as_slice(), &shared].concat(),
        ),
        string("None"),
    ]
    .concat();
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(&payload).unwrap();
    let compressed = encoder.finish().unwrap();
    let hash = Sha1::digest(&payload)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    serde_json::to_vec(&json!({"ProspectBlob": {
        "Hash":hash,"TotalLength":compressed.len(),"DataLength":0,
        "UncompressedLength":payload.len(),"BinaryBlob":STANDARD.encode(compressed)
    }}))
    .unwrap()
}

#[test]
fn special_sources_fail_in_every_inspection_mode_without_writes() {
    for mode in MODES {
        for kind in ["fifo", "fifo-symlink", "directory"] {
            let directory = tempfile::tempdir().unwrap();
            let source = directory.path().join("authored-source");
            if kind == "directory" {
                fs::create_dir(&source).unwrap();
            } else {
                rustix::fs::mkfifoat(
                    rustix::fs::CWD,
                    &source,
                    rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
                )
                .unwrap();
            }
            let link = directory.path().join("authored-link");
            let selected = if kind == "fifo-symlink" {
                symlink(&source, &link).unwrap();
                &link
            } else {
                &source
            };
            let before = inventory(directory.path());
            let output = inspect_bounded(directory.path(), selected, mode);
            assert_eq!(output.status.code(), Some(1), "accepted {kind}: {mode:?}");
            assert!(output.stdout.is_empty());
            let error: Value = serde_json::from_slice(&output.stderr).unwrap();
            assert_eq!(error["event"], "fatal");
            assert!(
                error["error"]
                    .as_str()
                    .unwrap()
                    .contains("source must be a regular file")
            );
            assert_eq!(inventory(directory.path()), before);
        }
    }
}

#[test]
fn regular_sources_and_regular_symlinks_preserve_private_values_and_files() {
    for mode in MODES {
        for linked in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let source = directory.path().join("authored.json");
            fs::write(&source, authored_envelope()).unwrap();
            let link = directory.path().join("authored-link.json");
            let selected = if linked {
                symlink(&source, &link).unwrap();
                &link
            } else {
                &source
            };
            let before = inventory(directory.path());
            let output = inspect_bounded(directory.path(), selected, mode);
            assert!(output.status.success(), "{:?}", output.stderr);
            assert!(output.stderr.is_empty());
            assert!(!String::from_utf8_lossy(&output.stdout).contains(MARKER));
            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(report["world_imported"], false);
            let validation = if mode.contains(&"--preserve-check") {
                let preservation = &report["preservation"];
                assert_eq!(preservation["recorder_count"], 1);
                assert_eq!(preservation["byte_identical"], true);
                assert_eq!(preservation["values_interpreted"], false);
                assert_eq!(report["native_schema"], 3);
                assert_eq!(report["native_round_trip"], true);
                assert!(report["native_generation_bytes"].as_u64().unwrap() > 0);
                assert!(report["native_second_generation_bytes"].as_u64().unwrap() > 0);
                assert!(report["native_sidecar_bytes"].as_u64().unwrap() > 0);
                assert_eq!(report["native_sidecar_rewritten"], false);
                assert!(report["second_save_ms"].is_u64());
                assert!(report["decode_ms"].is_u64());
                // The held section is its sidecar encoding plus a fixed constant.
                let held = report["held_section_bytes"].as_u64().unwrap();
                let sidecar = report["native_sidecar_bytes"].as_u64().unwrap();
                assert!(held > sidecar && held - sidecar <= 512, "{held} {sidecar}");
                // Linux reports VmRSS; other platforms report null.
                for key in ["section_only", "with_decoded_tree", "after_tree_dropped"] {
                    let resident = &report["resident_bytes"][key];
                    assert!(resident.is_u64() || resident.is_null(), "{key}");
                    if cfg!(target_os = "linux") {
                        assert!(resident.as_u64().unwrap() > 0, "{key}");
                    }
                }
                "experimental_lossless_preservation"
            } else if mode.contains(&"--recorders") {
                assert_eq!(report["recorders"]["recorder_count"], 1);
                assert_eq!(report["inner_tags"]["root_property_count"], 1);
                "experimental_recorder_framing_only"
            } else if mode.contains(&"--inner-tags") {
                assert_eq!(report["inner_tags"]["root_property_count"], 1);
                "experimental_root_tags_only"
            } else {
                assert_eq!(report["legacy_sha1_matches"], true);
                "experimental_envelope_only"
            };
            assert_eq!(report["validation"], validation);
            assert_eq!(inventory(directory.path()), before);
        }
    }
}

#[test]
fn regular_file_size_and_private_json_diagnostics_remain_bounded() {
    for mode in MODES {
        for oversized in [false, true] {
            let directory = tempfile::tempdir().unwrap();
            let source = directory.path().join("authored.json");
            let bytes = if oversized {
                let mut bytes = authored_envelope();
                bytes.resize(icarus_bevy::prospect::MAX_ENVELOPE_BYTES + 1, b' ');
                bytes
            } else {
                let mut envelope: Value = serde_json::from_slice(&authored_envelope()).unwrap();
                envelope["ProspectBlob"]["TotalLength"] = MARKER.into();
                serde_json::to_vec(&envelope).unwrap()
            };
            fs::write(&source, &bytes).unwrap();
            let before = inventory(directory.path());
            let output = inspect_bounded(directory.path(), &source, mode);
            assert_eq!(output.status.code(), Some(1));
            assert!(output.stdout.is_empty());
            let error: Value = serde_json::from_slice(&output.stderr).unwrap();
            assert_eq!(error["event"], "fatal");
            let message = error["error"].as_str().unwrap();
            let stage = if oversized {
                "envelope exceeds 4 MiB research limit"
            } else {
                "invalid prospect envelope JSON: Data at line"
            };
            assert!(message.contains(stage));
            assert!(!message.contains(MARKER));
            assert_eq!(inventory(directory.path()), before);
        }
    }
}

fn server_bounded(root: &Path, args: &[&std::ffi::OsStr]) -> Output {
    let mut child = OwnedChild(Some(
        Command::new(env!("CARGO_BIN_EXE_icarus-server"))
            .current_dir(root)
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    ));
    let deadline = Instant::now() + Duration::from_secs(20);
    while child.0.as_mut().unwrap().try_wait().unwrap().is_none() {
        assert!(Instant::now() < deadline, "server command did not exit");
        thread::sleep(Duration::from_millis(1));
    }
    child.0.take().unwrap().wait_with_output().unwrap()
}

fn preserve_bounded(root: &Path, source: &Path, world: &Path) -> Output {
    server_bounded(
        root,
        &[
            "preserve-save".as_ref(),
            "--source".as_ref(),
            source.as_os_str(),
            "--data-dir".as_ref(),
            world.as_os_str(),
        ],
    )
}

#[test]
fn source_preservation_refuses_managed_names_before_creating_a_store() {
    let bytes = authored_envelope();
    let sidecar = format!("preserved-{}.bin", "0".repeat(64));
    for (name, through_links) in [
        (".snapshot-write-authored-input", false),
        (sidecar.as_str(), false),
        (".snapshot-write-authored-input", true),
        ("manifest.json", true),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let world = root.join("world");
        fs::create_dir(&world).unwrap();
        let managed = world.join(name);
        if name == "manifest.json" {
            let ordinary = root.join("authored.json");
            fs::write(&ordinary, &bytes).unwrap();
            symlink("../authored.json", &managed).unwrap();
        } else {
            fs::write(&managed, &bytes).unwrap();
        }
        let source = if through_links {
            symlink(Path::new("world").join(name), root.join("source-target")).unwrap();
            symlink("source-target", root.join("source.json")).unwrap();
            root.join("source.json")
        } else {
            managed.clone()
        };
        let before = inventory(&world);

        let output = preserve_bounded(root, &source, &world);
        let input_preserved = fs::read(&source).is_ok_and(|actual| actual == bytes);
        let store_unchanged = inventory(&world) == before;

        assert_eq!(
            output.status.code(),
            Some(1),
            "input_preserved={input_preserved}, store_unchanged={store_unchanged}"
        );
        assert!(output.stdout.is_empty());
        let fatal: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(fatal["event"], "fatal");
        let error = fatal["error"].as_str().unwrap();
        assert!(
            error.contains("publication input overlaps managed snapshot store files"),
            "{error}"
        );
        for private in [MARKER, name, "source-target", root.to_str().unwrap()] {
            assert!(!error.contains(private));
        }
        assert!(input_preserved);
        assert!(store_unchanged);
        if through_links {
            assert_eq!(fs::read_link(&source).unwrap(), Path::new("source-target"));
            assert_eq!(
                fs::read_link(root.join("source-target")).unwrap(),
                Path::new("world").join(name)
            );
        }
    }
}

#[test]
fn source_preservation_accepts_ordinary_sources_and_safe_aliases() {
    use icarus_bevy::persistence::SnapshotStore;

    let bytes = authored_envelope();
    for route in [
        "sibling",
        "symlink",
        "external_hard_link",
        "sibling_hard_link",
    ] {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        let world = root.join("world");
        fs::create_dir(&world).unwrap();
        let sibling = world.join("authored.json");
        let alias = root.join("source.json");
        let source = match route {
            "sibling" => {
                fs::write(&sibling, &bytes).unwrap();
                sibling
            }
            "symlink" => {
                fs::write(&sibling, &bytes).unwrap();
                symlink("world/authored.json", &alias).unwrap();
                alias
            }
            "external_hard_link" => {
                let stale = world.join(".snapshot-write-authored-input");
                fs::write(&stale, &bytes).unwrap();
                fs::hard_link(&stale, &alias).unwrap();
                alias
            }
            "sibling_hard_link" => {
                let stale = world.join(".snapshot-write-authored-input");
                fs::write(&stale, &bytes).unwrap();
                fs::hard_link(&stale, &sibling).unwrap();
                sibling
            }
            _ => unreachable!(),
        };

        let output = preserve_bounded(root, &source, &world);

        assert!(output.status.success(), "{route}: {:?}", output.stderr);
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["event"], "preserved_world_created");
        assert_eq!(report["world_imported"], false);
        assert_eq!(fs::read(&source).unwrap(), bytes);
        if route == "symlink" {
            assert_eq!(
                fs::read_link(&source).unwrap(),
                Path::new("world/authored.json")
            );
            fs::remove_file(world.join("authored.json")).unwrap();
        }
        if matches!(route, "external_hard_link" | "sibling_hard_link") {
            assert!(!world.join(".snapshot-write-authored-input").exists());
        }
        fs::remove_file(&source).unwrap();
        let loaded = SnapshotStore::open_existing(&world)
            .unwrap()
            .load()
            .unwrap()
            .unwrap();
        assert_eq!(loaded.selected_generation, 1);
        assert_eq!(loaded.snapshot.schema_version, 3);
        assert!(loaded.snapshot.preserved_prospect.is_some());
    }
}

#[test]
fn source_preservation_accepts_missing_destination_and_replaces_stale_sidecar_link() {
    use icarus_bevy::{persistence::SnapshotStore, preservation::is_sidecar_name};

    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let source = root.join("authored.json");
    let bytes = authored_envelope();
    fs::write(&source, &bytes).unwrap();
    let new_parent = root.join("new");
    let new_world = new_parent.join("world");
    assert!(!new_parent.exists());
    let output = preserve_bounded(root, &source, &new_world);
    assert!(output.status.success(), "{:?}", output.stderr);
    assert_eq!(fs::read(&source).unwrap(), bytes);

    let sidecar = fs::read_dir(&new_world)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .find(|name| is_sidecar_name(&name.to_string_lossy()))
        .unwrap();
    let sidecar_bytes = fs::read(new_world.join(&sidecar)).unwrap();
    let target = root.join("unrelated.txt");
    fs::write(&target, &sidecar_bytes).unwrap();
    for kind in ["symlink", "hardlink"] {
        let world = root.join(kind);
        fs::create_dir(&world).unwrap();
        let stale = world.join(&sidecar);
        if kind == "symlink" {
            symlink("../unrelated.txt", &stale).unwrap();
        } else {
            fs::hard_link(&target, &stale).unwrap();
        }
        let output = preserve_bounded(root, &source, &world);
        assert!(output.status.success(), "{:?}", output.stderr);
        assert_eq!(fs::read(&source).unwrap(), bytes);
        assert_eq!(fs::read(&target).unwrap(), sidecar_bytes);
        let published = fs::symlink_metadata(&stale).unwrap();
        assert!(published.is_file());
        assert_ne!(published.ino(), target.metadata().unwrap().ino());
        assert_eq!(fs::read(&stale).unwrap(), sidecar_bytes);
        let loaded = SnapshotStore::open_existing(&world)
            .unwrap()
            .load()
            .unwrap()
            .unwrap();
        assert_eq!(loaded.selected_generation, 1);
        assert_eq!(loaded.snapshot.schema_version, 3);
    }

    for directory_input in [false, true] {
        let world = root.join(format!("input-dependency-{directory_input}"));
        fs::create_dir(&world).unwrap();
        let output_name = world.join(&sidecar);
        let input = if directory_input {
            fs::create_dir(&output_name).unwrap();
            let input = output_name.join("authored.json");
            fs::write(&input, &bytes).unwrap();
            input
        } else {
            symlink(&source, &output_name).unwrap();
            output_name.clone()
        };
        let refused = preserve_bounded(root, &input, &world);
        assert_eq!(refused.status.code(), Some(1));
        let fatal: Value = serde_json::from_slice(&refused.stderr).unwrap();
        assert_eq!(
            fatal["error"],
            "publication input overlaps managed snapshot store files"
        );
        assert_eq!(fs::read(&input).unwrap(), bytes);
        assert_eq!(fs::read_dir(&world).unwrap().count(), 1);
        if directory_input {
            assert_eq!(fs::read_dir(output_name).unwrap().count(), 1);
        } else {
            assert_eq!(fs::read_link(output_name).unwrap(), source);
        }
    }
}

#[test]
fn source_preservation_refuses_ambiguous_creation_paths_without_writes() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let source = root.join("authored.json");
    let bytes = authored_envelope();
    fs::write(&source, &bytes).unwrap();
    let existing = root.join("existing");
    fs::create_dir(&existing).unwrap();
    symlink("missing-target", existing.join("dangling")).unwrap();
    let before = inventory(&existing);

    for path in ["missing/../world", "dangling/world"] {
        let output = preserve_bounded(root, &source, &existing.join(path));

        assert_eq!(output.status.code(), Some(1), "{:?}", output.stderr);
        assert!(output.stdout.is_empty());
        let fatal: Value = serde_json::from_slice(&output.stderr).unwrap();
        assert_eq!(fatal["event"], "fatal");
        let error = fatal["error"].as_str().unwrap();
        assert_eq!(error, "publication destination creation path is ambiguous");
        assert_eq!(inventory(&existing), before);
        assert_eq!(fs::read(&source).unwrap(), bytes);
    }
}

#[test]
fn source_preservation_refuses_existing_store_controls_before_writing() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let source = root.join("authored.json");
    let bytes = authored_envelope();
    fs::write(&source, &bytes).unwrap();
    let target = root.join("absent-target");
    for (name, link) in [
        ("manifest.json", false),
        ("server.lock", true),
        ("manifest.json", true),
    ] {
        let world = root.join(format!("controls-{name}-{link}"));
        fs::create_dir(&world).unwrap();
        let control = world.join(name);
        let expected = if link {
            symlink(&target, &control).unwrap();
            if name == "manifest.json" {
                fs::write(world.join("server.lock"), []).unwrap();
            }
            "publication destination has a managed symbolic link"
        } else {
            fs::write(&control, b"existing manifest").unwrap();
            "destination already contains a world; refusing to overwrite it"
        };
        let before = inventory(&world);
        let refused = preserve_bounded(root, &source, &world);
        assert_eq!(refused.status.code(), Some(1));
        let fatal: Value = serde_json::from_slice(&refused.stderr).unwrap();
        assert_eq!(fatal["error"], expected);
        assert_eq!(inventory(&world), before);
        assert!(!target.exists());
        assert_eq!(fs::read(&source).unwrap(), bytes);
    }
}

#[test]
fn source_preservation_uses_the_directory_lookup_for_later_generation_names() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let source = root.join("authored.json");
    let bytes = authored_envelope();
    fs::write(&source, &bytes).unwrap();
    let world = root.join("world");
    fs::create_dir(&world).unwrap();
    let other = world.join("SNAPSHOT-27.JSON");
    fs::write(&other, b"existing entry").unwrap();
    let aliases_generation = world.join("snapshot-27.json").try_exists().unwrap();
    let before = inventory(&world);

    let output = preserve_bounded(root, &source, &world);
    if aliases_generation {
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(inventory(&world), before);
    } else {
        assert!(output.status.success(), "{:?}", output.stderr);
    }
    assert_eq!(fs::read(other).unwrap(), b"existing entry");
    assert_eq!(fs::read(source).unwrap(), bytes);
}

#[test]
fn source_preservation_orphan_generation_refusal_leaves_store_unmodified() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let source = root.join("authored.json");
    let bytes = authored_envelope();
    fs::write(&source, &bytes).unwrap();
    let world = root.join("world");
    fs::create_dir(&world).unwrap();
    fs::write(world.join("snapshot-2.json"), b"orphan generation").unwrap();
    let before = inventory(&world);

    let output = preserve_bounded(root, &source, &world);

    assert_eq!(output.status.code(), Some(1), "{:?}", output.stderr);
    assert!(output.stdout.is_empty());
    let fatal: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(fatal["event"], "fatal");
    let error = fatal["error"].as_str().unwrap();
    assert!(
        error.contains("manifest missing with existing snapshots"),
        "{error}"
    );
    assert_eq!(inventory(&world), before);
    assert_eq!(fs::read(&source).unwrap(), bytes);
}

#[test]
fn preserve_save_seeds_a_new_world_that_runs_and_never_overwrites() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("authored.json");
    fs::write(&source, authored_envelope()).unwrap();
    let world = directory.path().join("world");
    let preserve = |root: &Path| preserve_bounded(root, &source, &world);
    let output = preserve(directory.path());
    assert!(output.status.success(), "{:?}", output.stderr);
    assert!(!String::from_utf8_lossy(&output.stdout).contains(MARKER));
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(report["event"], "preserved_world_created");
    assert_eq!(report["native_schema"], 3);
    assert_eq!(report["world_imported"], false);
    assert_eq!(report["preservation"]["byte_identical"], true);
    let sidecars = || {
        fs::read_dir(&world)
            .unwrap()
            .filter(|entry| {
                let name = entry.as_ref().unwrap().file_name();
                name.to_string_lossy().starts_with("preserved-")
            })
            .count()
    };
    assert_eq!(sidecars(), 1);

    // A second preservation into the same world is refused without writes.
    let before = inventory(&world);
    let refused = preserve(directory.path());
    assert_eq!(refused.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("refusing to overwrite"));
    assert_eq!(inventory(&world), before);

    // Explicit authored bootstrap cannot overwrite a preserved prospect.
    let config = directory.path().join("bootstrap.toml");
    let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("config/release.toml");
    fs::write(&config, format!(
        "[network]\nenabled = true\nport = 0\nrelease_profile = {:?}\n[network.authored_world]\nseed = 1\nseed_initialised = true\nflod_tile_count = 0\n",
        release.to_str().unwrap()
    )).unwrap();
    let before = inventory(&world);
    let rejected = server_bounded(
        directory.path(),
        &[
            "run".as_ref(),
            "--config".as_ref(),
            config.as_os_str(),
            "--data-dir".as_ref(),
            world.as_os_str(),
            "--max-ticks".as_ref(),
            "1".as_ref(),
        ],
    );
    assert!(!rejected.status.success());
    let stderr = String::from_utf8_lossy(&rejected.stderr);
    assert!(
        stderr.contains("conflicts with a preserved prospect"),
        "{stderr}"
    );
    assert!(!stderr.contains("\"event\":\"started\""), "{stderr}");
    assert_eq!(inventory(&world), before);

    // The world runs, autosaves keep its section and report schema 3.
    let run = server_bounded(
        directory.path(),
        &[
            "run".as_ref(),
            "--data-dir".as_ref(),
            world.as_os_str(),
            "--max-ticks".as_ref(),
            "5".as_ref(),
        ],
    );
    assert!(run.status.success(), "{:?}", run.stderr);
    let started = String::from_utf8_lossy(&run.stderr)
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|event| event["event"] == "started")
        .unwrap();
    assert_eq!(started["native_schema"], 3);
    let committed = String::from_utf8_lossy(&run.stderr)
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .rfind(|event| event["event"] == "save_committed")
        .unwrap();
    assert!(committed["save_latency_micros"].as_u64().is_some());
    assert_eq!(sidecars(), 1);

    // Recovery of the previous generation still means this destination is
    // occupied: preservation must not replace its acknowledged world.
    let manifest: Value =
        serde_json::from_slice(&fs::read(world.join("manifest.json")).unwrap()).unwrap();
    let generation = manifest["current"]["number"].as_u64().unwrap();
    fs::write(
        world.join(format!("snapshot-{generation}.json")),
        b"corrupt",
    )
    .unwrap();
    let store = icarus_bevy::persistence::SnapshotStore::open(&world).unwrap();
    assert!(store.load().unwrap().unwrap().recovered_previous);
    drop(store);
    let before = inventory(&world);
    let refused = preserve(directory.path());
    assert_eq!(refused.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("refusing to overwrite"));
    assert_eq!(inventory(&world), before);
}
