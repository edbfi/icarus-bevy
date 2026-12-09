// SPDX-License-Identifier: AGPL-3.0-or-later
//! Read-only inspection of explicit inputs before initial snapshot publication.

use std::{
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::ErrorKind,
    os::fd::AsRawFd,
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
};

use anyhow::{Result, ensure};
use rustix::fs::{Dir, Mode, OFlags, open, openat, readlinkat};

use crate::{preservation::SectionReference, simulation::WorldSnapshot};

use super::{
    FileIdentity, SnapshotStore, ensure_no_orphan_generations, file_identity, generation_filename,
    managed_store_name,
};

impl SnapshotStore {
    /// Before an initial publication, check the explicit inputs without
    /// creating any destination files. Keep the decoded envelope's open
    /// identity bound to the path being checked.
    pub(crate) fn ensure_initial_inputs_preserved<'a>(
        root: &Path,
        snapshot: &WorldSnapshot,
        source: (&'a Path, &File),
        companion_paths: impl IntoIterator<Item = &'a Path>,
    ) -> Result<()> {
        let overlap = initial_input_overlap(root, snapshot, source, companion_paths)
            .map_err(|_| anyhow::anyhow!("could not verify publication input paths"))?;
        match overlap {
            InitialInputOverlap::Input => {
                anyhow::bail!("publication input overlaps managed snapshot store files")
            }
            InitialInputOverlap::OutputLink => {
                anyhow::bail!("publication destination has a managed symbolic link")
            }
            InitialInputOverlap::AmbiguousCreation => {
                anyhow::bail!("publication destination creation path is ambiguous")
            }
            InitialInputOverlap::UnlockedManifest => {
                anyhow::bail!("destination already contains a world; refusing to overwrite it")
            }
            InitialInputOverlap::UnlockedDestination => ensure_no_orphan_generations(root),
            InitialInputOverlap::None => Ok(()),
        }
    }
}

enum InitialInputOverlap {
    None,
    UnlockedManifest,
    UnlockedDestination,
    AmbiguousCreation,
    Input,
    OutputLink,
}

// create_dir_all can change how a path resolves by creating a missing
// component before a parent traversal. Permit a missing suffix only if it
// consists of ordinary names following an existing directory.
fn unambiguous_creation_path(root: &Path) -> Result<bool> {
    // Drop trailing separators and dot components so symlink_metadata can
    // inspect a dangling last component without implicitly following it.
    let normalized: PathBuf = root.components().collect();
    let mut prefix = normalized.as_path();
    loop {
        match fs::symlink_metadata(prefix) {
            Ok(metadata) if metadata.is_dir() => return Ok(true),
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return match fs::metadata(prefix) {
                    Ok(target) => Ok(target.is_dir()),
                    Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
                    Err(error) => Err(error.into()),
                };
            }
            Ok(_) => return Ok(false),
            Err(error) if error.kind() == ErrorKind::NotFound => {
                if !matches!(prefix.components().next_back(), Some(Component::Normal(_))) {
                    return Ok(false);
                }
                prefix = prefix
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                    .unwrap_or_else(|| Path::new("."));
            }
            Err(error) => return Err(error.into()),
        }
    }
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Entry {
    identity: FileIdentity,
    name: OsString,
}

fn initial_input_overlap<'a>(
    root: &Path,
    snapshot: &WorldSnapshot,
    source: (&'a Path, &File),
    companion_paths: impl IntoIterator<Item = &'a Path>,
) -> Result<InitialInputOverlap> {
    let directory = match open(
        root,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(directory) => File::from(directory),
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Ok(if unambiguous_creation_path(root)? {
                InitialInputOverlap::None
            } else {
                InitialInputOverlap::AmbiguousCreation
            });
        }
        Err(error) => return Err(error.into()),
    };
    let root_identity = file_identity(&directory.metadata()?);
    let generation = generation_filename(1);
    let sidecar = snapshot
        .preserved_prospect
        .as_ref()
        .map(|section| SectionReference::of(section).sidecar_name());
    let mut outputs = BTreeSet::new();
    let mut lock_exists = false;
    let mut lock_is_link = false;
    let mut manifest_exists = false;
    let nofollow = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    // The writer's exact spellings also find aliases on case-insensitive
    // filesystems. In particular, the sidecar name depends on the new payload.
    for name in ["server.lock", "manifest.json", generation.as_str()]
        .into_iter()
        .chain(sidecar.as_deref())
    {
        let output = match openat(&directory, name, nofollow, Mode::empty()) {
            Ok(output) => File::from(output),
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        let metadata = output.metadata()?;
        if name == "server.lock" {
            lock_exists = true;
            lock_is_link = metadata.file_type().is_symlink();
        }
        manifest_exists |= name == "manifest.json";
        // A case-folding directory may store another spelling. Only an exact
        // directory entry seen by input_alias_overlaps can prove that it is
        // independent of a same-inode input. Without procfs, stay conservative.
        let entry_name = fs::read_link(format!("/proc/self/fd/{}", output.as_raw_fd()))
            .ok()
            .and_then(|path| path.file_name().map(OsStr::to_owned))
            .unwrap_or_else(|| name.into());
        outputs.insert(Entry {
            identity: file_identity(&metadata),
            name: entry_name,
        });
    }
    let mut in_root_inputs = BTreeSet::new();
    let source_identity = file_identity(&source.1.metadata()?);
    for (path, expected) in std::iter::once((source.0, Some(source_identity)))
        .chain(companion_paths.into_iter().map(|path| (path, None)))
    {
        if input_path_overlaps(path, expected, root_identity, &outputs, &mut in_root_inputs)? {
            return Ok(InitialInputOverlap::Input);
        }
    }
    if input_alias_overlaps(&directory, root_identity.0, &outputs, &in_root_inputs)? {
        return Ok(InitialInputOverlap::Input);
    }
    if lock_is_link {
        return Ok(InitialInputOverlap::OutputLink);
    }
    Ok(if lock_exists {
        InitialInputOverlap::None
    } else if manifest_exists {
        // Presence suffices to refuse new publication. Do not follow a
        // manifest link or create a lock to decide how the store would load.
        InitialInputOverlap::UnlockedManifest
    } else {
        InitialInputOverlap::UnlockedDestination
    })
}

fn input_alias_overlaps(
    directory: &File,
    device: u64,
    outputs: &BTreeSet<Entry>,
    inputs: &BTreeSet<Entry>,
) -> Result<bool> {
    if inputs.is_empty() {
        return Ok(false);
    }
    let relevant: BTreeSet<_> = inputs.iter().map(|input| input.identity).collect();
    let mut exact_inputs = BTreeSet::new();
    let mut exact_outputs = BTreeSet::new();
    let mut managed_identities = BTreeSet::new();
    for entry in Dir::read_from(directory)? {
        let entry = entry?;
        let identity = (device, entry.ino());
        if !relevant.contains(&identity) {
            continue;
        }
        let name = OsStr::from_bytes(entry.file_name().to_bytes());
        let entry = Entry {
            identity,
            name: name.into(),
        };
        if inputs.contains(&entry) {
            exact_inputs.insert(entry.clone());
        }
        if managed_store_name(&name.to_string_lossy()) {
            managed_identities.insert(identity);
        }
        if outputs.contains(&entry) {
            exact_outputs.insert(entry);
        }
    }
    for input in inputs {
        let exact_input = exact_inputs.contains(input);
        if !exact_input && managed_identities.contains(&input.identity) {
            return Ok(true);
        }
        for output in outputs
            .iter()
            .filter(|entry| entry.identity == input.identity)
        {
            // Separate exact names prove independent directory entries, even
            // when those entries share an inode. Otherwise an open could have
            // selected a case alias of an entry the writer uses.
            if output.name == input.name || !exact_input || !exact_outputs.contains(output) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Inspect each pathname dependency, including intermediate symbolic links.
/// A final canonical path alone misses an input that reaches its file through
/// a managed link that publication would replace.
fn input_path_overlaps(
    path: &Path,
    expected: Option<FileIdentity>,
    root: FileIdentity,
    outputs: &BTreeSet<Entry>,
    in_root_inputs: &mut BTreeSet<Entry>,
) -> Result<bool> {
    let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let directory_flags = flags | OFlags::DIRECTORY;
    let mut parent = File::from(open(".", directory_flags, Mode::empty())?);
    let mut parts: Vec<OsString> = path
        .components()
        .rev()
        .map(|part| part.as_os_str().to_os_string())
        .collect();
    let mut followed_links = 0;
    while let Some(name) = parts.pop() {
        if name.as_os_str() == OsStr::new("/") {
            parent = File::from(open("/", directory_flags, Mode::empty())?);
            continue;
        }
        let handle = File::from(openat(&parent, &name, flags, Mode::empty())?);
        let metadata = handle.metadata()?;
        let identity = file_identity(&metadata);
        // Test the parent too: removing a sibling hard link in the storage
        // directory does not affect a separate link elsewhere.
        if file_identity(&parent.metadata()?) == root {
            if (metadata.is_file() || metadata.file_type().is_symlink())
                && outputs.iter().any(|entry| entry.name == name)
            {
                return Ok(true);
            }
            if metadata.is_file() && managed_store_name(&name.to_string_lossy()) {
                return Ok(true);
            }
            if metadata.is_file()
                || (metadata.file_type().is_symlink()
                    && outputs.iter().any(|entry| entry.identity == identity))
            {
                in_root_inputs.insert(Entry {
                    identity,
                    name: name.clone(),
                });
            }
        }
        if metadata.file_type().is_symlink() {
            followed_links += 1;
            ensure!(
                followed_links <= 40,
                "publication input symbolic link limit"
            );
            let target = readlinkat(&handle, "", Vec::new())?;
            parts.extend(
                Path::new(OsStr::from_bytes(target.to_bytes()))
                    .components()
                    .rev()
                    .filter(|part| *part != Component::CurDir)
                    .map(|part| part.as_os_str().to_os_string()),
            );
        } else if parts.is_empty() {
            ensure!(
                metadata.is_file() && expected.is_none_or(|expected| identity == expected),
                "publication input changed"
            );
            return Ok(false);
        } else {
            ensure!(metadata.is_dir(), "publication input directory changed");
            parent = handle;
        }
    }
    anyhow::bail!("publication input has no file")
}
