//! Shared assertion for an authored declaration stored at a reserved output path.
use std::{fs, os::unix::fs::symlink, path::Path, process::Output};

pub(crate) fn assert_companion_refusal(
    world: &Path,
    companion: &Path,
    run: impl Fn(bool) -> Output,
) {
    fs::create_dir(world).unwrap();
    let managed = world.join("manifest.json");
    let bytes = fs::read(companion).unwrap();
    fs::rename(companion, &managed).unwrap();
    symlink(&managed, companion).unwrap();

    let preview = run(true);
    assert!(preview.status.success(), "{:?}", preview.stderr);
    let refused = run(false);
    assert_eq!(refused.status.code(), Some(1));
    assert!(refused.stdout.is_empty());
    let fatal: serde_json::Value = serde_json::from_slice(&refused.stderr).unwrap();
    assert_eq!(
        fatal["error"],
        "publication input overlaps managed snapshot store files"
    );
    assert_eq!(fs::read(companion).unwrap(), bytes);
    assert_eq!(fs::read_link(companion).unwrap(), managed);
    assert_eq!(fs::read_dir(world).unwrap().count(), 1);
}
