//! Write-once, offline inventory records. The manifest is deliberately
//! incompatible with a playable world, even if it is opened by mistake.
use std::{
    ffi::OsString,
    fs::{self, Permissions},
    io::Read,
    os::{
        fd::AsRawFd,
        unix::{ffi::OsStringExt, fs::PermissionsExt},
    },
    path::PathBuf,
};

use rustix::fs::{CWD, Mode, OFlags, RenameFlags, open, openat, renameat_with};

use super::{
    File, JsonObject, Path, SectionReference, SnapshotStore, atomic_write, check_private_file,
    private_directory_owner, read_private_contents, sync_directory,
};
use crate::{
    import_plan::{InventoryReplayReceipt, MAX_INVENTORY_REPLAY_BYTES},
    native_inventory::MAX_INVENTORY_STATE_BYTES,
    preservation::PreservedSection,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

const SLOTS: &str = "snapshot-inventories.jsonl";
const REPLAY: &str = "inventory-replay.json";

/// Keep path-based store operations relative to the directories we checked,
/// even if an operator changes a symlink during a long replay.
pub(crate) struct Directory(File);

pub(crate) struct Destination {
    parent: Directory,
    name: OsString,
}

impl Directory {
    pub(crate) fn open(path: &Path) -> Result<Self> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
        Ok(Self(open(path, flags, Mode::empty())?.into()))
    }

    pub(crate) fn path(&self) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", self.0.as_raw_fd()))
    }

    fn open_member(&self, name: &str) -> Result<File> {
        // Checkpoint members are single basenames. NOFOLLOW covers the
        // entire lookup even on systems without openat2.
        let flags = OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC | OFlags::NOFOLLOW;
        Ok(openat(&self.0, name, flags, Mode::empty())?.into())
    }

    fn mount_id(&self) -> Result<String> {
        let info = fs::read_to_string(format!("/proc/self/fdinfo/{}", self.0.as_raw_fd()))?;
        Ok(info
            .lines()
            .find_map(|line| line.strip_prefix("mnt_id:"))
            .context("missing mount ID")?
            .trim()
            .to_owned())
    }

    pub(crate) fn destination(&self, destination: &Path) -> Result<Destination> {
        let name = destination.file_name().context("missing checkpoint name")?;
        let parent = Self::open(parent_dir(destination))?;
        let source = self.path().canonicalize()?;
        let target = parent.path().canonicalize()?;
        ensure!(
            !target.starts_with(&source),
            "checkpoint inside snapshot store"
        );

        // A bind mount can start below the store. Its ancestors need not
        // include the store's inode. Compare paths on the backing filesystem,
        // including every filesystem mounted under the source.
        let mut mounts = Vec::new();
        const LIMIT: u64 = 16 * 1024 * 1024;
        File::open("/proc/self/mountinfo")?
            .take(LIMIT + 1)
            .read_to_end(&mut mounts)?;
        ensure!(mounts.len() as u64 <= LIMIT, "mount table too large");
        let target_id = parent.mount_id()?;
        let source_id = self.mount_id()?;
        let entries = || {
            mounts
                .split(|&b| b == b'\n')
                .filter(|line| !line.is_empty())
        };
        let target_mount = entries()
            .find(|line| line.split(|&b| b == b' ').next() == Some(target_id.as_bytes()))
            .context("missing parent mount")?;
        let (_, device, root, point) = mount_fields(target_mount)?;
        let location = mount_path(root)?.join(target.strip_prefix(mount_path(point)?)?);
        let mut found = false;
        for entry in entries() {
            let (id, dev, root, point) = mount_fields(entry)?;
            let is_source = id == source_id.as_bytes();
            found |= is_source;
            let point = mount_path(point)?;
            // Separate devices may expose the same files through stacked
            // filesystems (for example an overlay with its upperdir in the
            // store). Only compare paths within one filesystem.
            if !is_source && !point.starts_with(&source) {
                continue;
            }
            ensure!(dev == device, "cannot compare different filesystems");
            let inside = if is_source {
                mount_path(root)?.join(source.strip_prefix(point)?)
            } else {
                mount_path(root)?
            };
            ensure!(
                !location.starts_with(inside),
                "checkpoint inside snapshot store"
            );
        }
        ensure!(found, "missing source mount");
        Ok(Destination {
            parent,
            name: name.to_owned(),
        })
    }
}

type MountFields<'a> = (&'a [u8], &'a [u8], &'a [u8], &'a [u8]);

fn mount_fields(line: &[u8]) -> Result<MountFields<'_>> {
    let mut fields = line.split(|&b| b == b' ');
    let mut next = || fields.next().context("truncated mount entry");
    let id = next()?;
    let _parent_id = next()?;
    Ok((id, next()?, next()?, next()?))
}

// Linux escapes whitespace and backslashes as octal in mountinfo. Keep
// non-UTF-8 filenames intact, and never decode a literal backslash twice.
fn mount_path(bytes: &[u8]) -> Result<PathBuf> {
    let mut parts = bytes.split(|&b| b == b'\\');
    let mut path = parts.next().unwrap_or_default().to_vec();
    for part in parts {
        let (escape, rest) = part.split_at_checked(3).context("short mount escape")?;
        path.push(match escape {
            b"040" => b' ',
            b"011" => b'\t',
            b"012" => b'\n',
            b"134" => b'\\',
            _ => anyhow::bail!("invalid mount escape"),
        });
        path.extend_from_slice(rest);
    }
    let path = PathBuf::from(OsString::from_vec(path));
    ensure!(path.is_absolute(), "invalid mount path");
    Ok(path)
}

fn parent_dir(root: &Path) -> &Path {
    root.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Offline {
    inventory_checkpoint: u32,
    sha256: String,
    #[serde(deserialize_with = "crate::json::object")]
    source: SectionReference,
}

pub(crate) fn publish(
    destination: Destination,
    source: &PreservedSection,
    replay: &[u8],
    slots: &[u8],
    receipt: &InventoryReplayReceipt,
) -> Result<()> {
    let name = destination.name;
    let parent = &destination.parent.path();
    let manifest = Offline {
        inventory_checkpoint: receipt.format(),
        sha256: receipt.sha256().to_owned(),
        source: SectionReference::of(source),
    };
    let bytes = serde_json::to_vec(&manifest)?;
    let staged = tempfile::Builder::new()
        .prefix(".inventory-checkpoint-")
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(parent)?;
    let dir = staged.path();
    // A restrictive umask can leave a directory writable but unreadable.
    // Refuse it while empty, when cleanup still needs no directory read.
    let (uid, staging) =
        match Directory::open(dir).and_then(|d| Ok((private_directory_owner(&d.0)?, d))) {
            Ok(checked) => checked,
            Err(error) => {
                if let Err(cleanup) = fs::remove_dir(staged.keep()) {
                    return Err(error.context(format!(
                        "failed to remove refused staging directory: {cleanup}"
                    )));
                }
                return Err(error);
            }
        };
    // A stranded generation without its manifest also prevents fresh startup.
    for (member, contents) in [
        (SLOTS, slots),
        (REPLAY, replay),
        (&manifest.source.sidecar_name(), source.native_encoding()),
        ("server.lock", &[]),
        ("manifest.json", &bytes),
    ] {
        atomic_write(dir, member, contents)?;
        check_private_file(&staging.open_member(member)?, uid, contents.len())?;
    }
    renameat_with(CWD, dir, CWD, parent.join(name), RenameFlags::NOREPLACE)?;
    let _ = staged.keep();
    sync_directory(parent)
}

pub(crate) struct Record {
    pub format: u32,
    pub source: PreservedSection,
    pub replay: Vec<u8>,
    pub slots: Vec<u8>,
}

pub(crate) fn read(directory: &Directory, expected: &str) -> Result<Record> {
    let uid = private_directory_owner(&directory.0)?;
    let lock = directory.open_member("server.lock")?;
    check_private_file(&lock, uid, 0)?;
    let _store = SnapshotStore::lock_existing(&directory.path(), lock)?;
    let read_file = |name: &str, cap| read_private_contents(directory.open_member(name)?, uid, cap);
    let bytes = read_file("manifest.json", 16 * 1024)?;
    let JsonObject(manifest) = serde_json::from_slice::<JsonObject<Offline>>(&bytes)?;
    ensure!(
        matches!(manifest.inventory_checkpoint, 1 | 2) && manifest.sha256 == expected,
        "inventory checkpoint identity mismatch"
    );
    manifest.source.validate()?;
    let section = read_file(
        &manifest.source.sidecar_name(),
        usize::try_from(manifest.source.encoded_bytes())?,
    )?;
    Ok(Record {
        format: manifest.inventory_checkpoint,
        source: manifest.source.decode(section)?,
        replay: read_file(REPLAY, MAX_INVENTORY_REPLAY_BYTES as usize)?,
        slots: read_file(SLOTS, MAX_INVENTORY_STATE_BYTES)?,
    })
}

#[test]
fn mount_locations_preserve_bytes_and_decode_escapes_once() {
    let (id, dev, root, point) =
        mount_fields(b"12 1 8:2 /a\\040b\\134040 /x\\011\\012\xff rw - ext4 /dev/sda2 rw").unwrap();
    assert_eq!(id, b"12");
    assert_eq!(dev, b"8:2");
    assert_eq!(mount_path(root).unwrap(), Path::new(r"/a b\040"));
    assert_eq!(
        mount_path(point).unwrap().as_os_str().as_encoded_bytes(),
        b"/x\t\n\xff"
    );
    assert!(mount_fields(b"12 1 8:2 /").is_err());
    assert!(mount_path(br"/short\04").is_err());
    assert!(mount_path(br"/unknown\057").is_err());
}

#[test]
fn private_member_must_belong_to_the_directory_owner() {
    use std::os::unix::fs::MetadataExt;

    let file = tempfile::NamedTempFile::new().unwrap();
    let owner = file.as_file().metadata().unwrap().uid();
    check_private_file(file.as_file(), owner, 0).unwrap();
    assert!(check_private_file(file.as_file(), owner ^ 1, 0).is_err());
}
