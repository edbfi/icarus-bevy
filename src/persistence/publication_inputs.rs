// SPDX-License-Identifier: AGPL-3.0-or-later
//! Read-only inspection of explicit inputs before initial snapshot publication.

use std::{
    collections::BTreeSet,
    ffi::{OsStr, OsString},
    fs::File,
    io::ErrorKind,
    os::unix::ffi::OsStrExt,
    path::{Component, Path},
};

use anyhow::{Result, ensure};
use rustix::fs::{Dir, Mode, OFlags, open, openat, readlinkat};

use crate::{preservation::SectionReference, simulation::WorldSnapshot};

use super::{FileIdentity, SnapshotStore, file_identity, generation_filename, managed_store_name};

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
            InitialInputOverlap::None => Ok(()),
        }
    }
}

enum InitialInputOverlap {
    None,
    Input,
    OutputLink,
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
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(InitialInputOverlap::None),
        Err(error) => return Err(error.into()),
    };
    let root_identity = file_identity(&directory.metadata()?);
    let generation = generation_filename(1);
    let sidecar = snapshot
        .preserved_prospect
        .as_ref()
        .map(|section| SectionReference::of(section).sidecar_name());
    let mut managed = BTreeSet::new();
    let mut managed_output_link = false;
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
        managed_output_link |= metadata.file_type().is_symlink();
        managed.insert(file_identity(&metadata));
    }
    let mut in_root_inputs = BTreeSet::new();
    let source_identity = file_identity(&source.1.metadata()?);
    for (path, expected) in std::iter::once((source.0, Some(source_identity)))
        .chain(companion_paths.into_iter().map(|path| (path, None)))
    {
        if input_path_overlaps(path, expected, root_identity, &managed, &mut in_root_inputs)? {
            return Ok(InitialInputOverlap::Input);
        }
    }
    // Check same-directory hard links to files eligible for retention. Read
    // the opened directory so aliases of the destination resolve identically.
    if !in_root_inputs.is_empty() {
        for entry in Dir::read_from(&directory)? {
            let entry = entry?;
            if in_root_inputs.contains(&(root_identity.0, entry.ino()))
                && managed_store_name(&entry.file_name().to_string_lossy())
            {
                return Ok(InitialInputOverlap::Input);
            }
        }
    }
    if managed_output_link {
        return Ok(InitialInputOverlap::OutputLink);
    }
    Ok(InitialInputOverlap::None)
}

/// Inspect each pathname dependency, including intermediate symbolic links.
/// A final canonical path alone misses an input that reaches its file through
/// a managed link that publication would replace.
fn input_path_overlaps(
    path: &Path,
    expected: Option<FileIdentity>,
    root: FileIdentity,
    managed: &BTreeSet<FileIdentity>,
    in_root_inputs: &mut BTreeSet<FileIdentity>,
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
            if managed.contains(&identity) {
                return Ok(true);
            }
            if metadata.is_file() {
                if managed_store_name(&name.to_string_lossy()) {
                    return Ok(true);
                }
                in_root_inputs.insert(identity);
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
