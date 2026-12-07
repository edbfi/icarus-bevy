//! Make the install path reachable after a crash, including a retry after a failed fsync.
use std::{fs, io, path::Path};

use anyhow::{Context, Result, ensure};

use super::OFFICIAL_DATA_PAK;

pub(crate) fn prepare_official_directories(official: &Path) -> Result<()> {
    prepare_with_sync(official, |_, file| file.sync_all())
}

fn prepare_with_sync(
    official: &Path,
    mut sync: impl FnMut(&Path, &fs::File) -> io::Result<()>,
) -> Result<()> {
    let official = std::path::absolute(official)?;
    let data = official
        .parent()
        .context("official install parent missing")?;
    let mut missing = Vec::new();
    let mut anchor = data;
    loop {
        match fs::metadata(anchor) {
            Ok(meta) => {
                ensure!(meta.is_dir(), "{} is not a directory", anchor.display());
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                missing.push(anchor);
                anchor = anchor
                    .parent()
                    .context("install path has no existing parent")?;
            }
            Err(error) => return Err(error.into()),
        }
    }

    // A previous attempt can leave one newly created data-directory component
    // visible after its parent's sync failed. Confirm it before extending the path.
    if let Some(parent) = anchor.parent()
        && let Some(file) = open_install_parent(parent, anchor)?
    {
        sync(parent, &file).with_context(|| format!("sync install parent {}", parent.display()))?;
    }
    let mut ensure_directory = |dir: &Path| -> Result<()> {
        let parent = dir.parent().context("install directory parent missing")?;
        let Some(file) = open_install_parent(parent, dir)? else {
            return Ok(());
        };
        match fs::create_dir(dir) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists && dir.is_dir() => {}
            Err(error) => return Err(error).with_context(|| format!("create {}", dir.display())),
        }
        sync(parent, &file).with_context(|| format!("sync install parent {}", parent.display()))?;
        Ok(())
    };
    for dir in missing.into_iter().rev() {
        ensure_directory(dir)?;
    }
    ensure_directory(&official)?;
    let mut dir = official;
    let relative_dir = Path::new(OFFICIAL_DATA_PAK)
        .parent()
        .context("official pak parent missing")?;
    for component in relative_dir.components() {
        dir.push(component);
        ensure_directory(&dir)?;
    }
    Ok(())
}

// Open before mkdir so an unreadable parent never acquires an entry this
// installer cannot sync. Existing children of a search-only parent are
// operator-provisioned and can still be used by the installer.
fn open_install_parent(parent: &Path, child: &Path) -> Result<Option<fs::File>> {
    match fs::File::open(parent) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied && child.is_dir() => Ok(None),
        Err(error) => {
            Err(error).with_context(|| format!("open install parent {}", parent.display()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_installs_in_a_provisioned_directory_below_a_search_only_parent() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().unwrap();
        let host = root.path().join("host");
        let data = host.join("data");
        fs::create_dir_all(&data).unwrap();
        fs::set_permissions(&host, fs::Permissions::from_mode(0o111)).unwrap();
        let result = prepare_official_directories(&data.join("official"));
        fs::set_permissions(&host, fs::Permissions::from_mode(0o700)).unwrap();
        result.unwrap();
        assert!(
            data.join("official")
                .join(OFFICIAL_DATA_PAK)
                .parent()
                .unwrap()
                .is_dir()
        );
    }

    #[test]
    fn catalog_directory_retry_syncs_visible_entry_before_creating_its_child() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("nested/data");
        let official = data.join("official");
        let pak = official.join(OFFICIAL_DATA_PAK);
        let mut chain: Vec<_> = pak
            .parent()
            .unwrap()
            .ancestors()
            .take_while(|dir| dir.starts_with(root.path()))
            .collect();
        chain.reverse();

        for pair in chain.windows(2) {
            let (parent, child) = (pair[0], pair[1]);
            for _ in 0..2 {
                let mut hit = false;
                let result = prepare_with_sync(&official, |directory, _| {
                    if directory == parent {
                        hit = true;
                        return Err(io::Error::other("injected directory sync failure"));
                    }
                    Ok(())
                });
                assert!(hit && result.is_err());
                assert!(child.is_dir());
                if let Some(next) = chain.iter().find(|dir| dir.parent() == Some(child)) {
                    assert!(!next.exists());
                }
            }
        }
        prepare_official_directories(&official).unwrap();
    }
}
