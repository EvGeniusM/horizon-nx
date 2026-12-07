//! Bulk data on the Switch's SD filesystem, which has no symlink support.
use super::{
    CONFIG_LIST_MAX, ConfigEntry, ConfigEntryKind, ConfigFileError, ConfigPath, ConfigStat,
    FileRoot, io, is_write_temp,
};
use std::{
    collections::BTreeMap,
    fs::{self, File, Metadata, OpenOptions},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
    sync::{
        PoisonError, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    time::UNIX_EPOCH,
};

const REPLACED_SUFFIX: &str = ".bh-replaced";
static FILES: RwLock<()> = RwLock::new(());
static WRITES: AtomicU64 = AtomicU64::new(0);

fn backup_name(name: &str) -> Option<&str> {
    let split = name.len().checked_sub(REPLACED_SUFFIX.len())?;
    let (base, suffix) = name.split_at_checked(split)?;
    suffix.eq_ignore_ascii_case(REPLACED_SUFFIX).then_some(base)
}

fn is_temp(name: &str) -> bool {
    if name.ends_with(".tmp") {
        return is_write_temp(name);
    }
    let Some((_, ext)) = name.rsplit_once('.') else {
        return false;
    };
    ext.eq_ignore_ascii_case("tmp") && is_write_temp(&name.to_ascii_lowercase())
}

fn backup_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(REPLACED_SUFFIX);
    name.into()
}

fn metadata(path: &Path) -> Result<Metadata, ConfigFileError> {
    let meta = fs::symlink_metadata(path).map_err(io)?;
    if meta.is_symlink() {
        Err(ConfigFileError::Symlink)
    } else {
        Ok(meta)
    }
}

fn resolve(root: &FileRoot, path: &ConfigPath, create: bool) -> Result<PathBuf, ConfigFileError> {
    let owner =
        mod_api::content::crash::current_native_mod().ok_or(ConfigFileError::NoCallingMod)?;
    if !root.bulk || !ConfigPath::is_valid_name(owner) {
        return Err(ConfigFileError::NotOwned);
    }
    let path = path.as_str();
    let parts = path.split('/').filter(|part| !part.is_empty());
    if parts
        .clone()
        .any(|part| backup_name(part).is_some() || is_temp(part))
    {
        return Err(ConfigFileError::InvalidPath);
    }
    let mut parts = ["horizon-mod-data", owner]
        .into_iter()
        .chain(parts)
        .peekable();
    let mut result = root.path.clone();
    while let Some(part) = parts.next() {
        result.push(part);
        if parts.peek().is_none() {
            break;
        }
        if create {
            match fs::create_dir(&result) {
                Ok(()) => {}
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(io(error)),
            }
        }
        if !metadata(&result)?.is_dir() {
            return Err(ConfigFileError::NotAFolder);
        }
    }
    Ok(result)
}

/// The rename shim moves the previous file aside before installing its
/// replacement. Recover it if the process stopped between those two moves.
fn readable(path: PathBuf) -> Result<(PathBuf, Metadata), ConfigFileError> {
    match metadata(&path) {
        Ok(meta) => Ok((path, meta)),
        Err(ConfigFileError::NotFound) => {
            let backup = backup_path(&path);
            let meta = metadata(&backup)?;
            if !meta.is_file() {
                return Err(ConfigFileError::NotFound);
            }
            Ok((backup, meta))
        }
        Err(error) => Err(error),
    }
}

fn stat_of(meta: &Metadata) -> ConfigStat {
    let (kind, len) = if meta.is_dir() {
        (ConfigEntryKind::Folder, 0)
    } else {
        (ConfigEntryKind::File, meta.len())
    };
    let modified_millis = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |time| time.as_millis() as u64);
    ConfigStat::from(mod_api::__private::built::ConfigStat {
        kind,
        len,
        modified_millis,
    })
}

pub(super) fn read(root: &FileRoot, path: &ConfigPath) -> Result<Vec<u8>, ConfigFileError> {
    let _locked = FILES.read().unwrap_or_else(PoisonError::into_inner);
    let (path, meta) = readable(resolve(root, path, false)?)?;
    if !meta.is_file() {
        return Err(ConfigFileError::NotAFile);
    }
    if meta.len() > root.cap() {
        return Err(ConfigFileError::TooLarge);
    }
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(io)?
        .take(root.cap() + 1)
        .read_to_end(&mut bytes)
        .map_err(io)?;
    if bytes.len() as u64 > root.cap() {
        return Err(ConfigFileError::TooLarge);
    }
    Ok(bytes)
}

pub(super) fn write(
    root: &FileRoot,
    path: &ConfigPath,
    bytes: &[u8],
) -> Result<(), ConfigFileError> {
    if bytes.len() as u64 > root.cap() {
        return Err(ConfigFileError::TooLarge);
    }
    if path.as_str().is_empty() {
        return Err(ConfigFileError::NotAFile);
    }
    let _locked = FILES.write().unwrap_or_else(PoisonError::into_inner);
    let path = resolve(root, path, true)?;
    match metadata(&path) {
        Ok(meta) if !meta.is_file() => return Err(ConfigFileError::NotAFile),
        Ok(_) | Err(ConfigFileError::NotFound) => {}
        Err(error) => return Err(error),
    }
    let (temp, mut file) = loop {
        let count = WRITES.fetch_add(1, Ordering::Relaxed);
        let temp = path.with_file_name(format!(".{}-{count}.tmp", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(file) => break (temp, file),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(io(error)),
        }
    };
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    let result = written.and_then(|()| fs::rename(&temp, &path));
    if result.is_ok() {
        let _ = fs::remove_file(backup_path(&path));
    } else {
        let _ = fs::remove_file(temp);
    }
    result.map_err(io)
}

pub(super) fn list(
    root: &FileRoot,
    folder: &ConfigPath,
    after: Option<&str>,
    limit: u32,
) -> Result<Vec<ConfigEntry>, ConfigFileError> {
    if !(1..=CONFIG_LIST_MAX).contains(&(limit as usize))
        || after.is_some_and(|name| !ConfigPath::is_valid_name(name))
    {
        return Err(ConfigFileError::InvalidPage);
    }
    let _locked = FILES.read().unwrap_or_else(PoisonError::into_inner);
    let folder = resolve(root, folder, false)?;
    if !metadata(&folder)?.is_dir() {
        return Err(ConfigFileError::NotAFolder);
    }
    let mut page = BTreeMap::<String, ConfigStat>::new();
    for entry in fs::read_dir(&folder).map_err(io)? {
        let entry = entry.map_err(io)?;
        let Ok(raw_name) = entry.file_name().into_string() else {
            continue;
        };
        let backup = backup_name(&raw_name);
        let name = backup.unwrap_or(&raw_name);
        if !ConfigPath::is_valid_name(name)
            || is_temp(name)
            || backup_name(name).is_some()
            || after.is_some_and(|cursor| name <= cursor)
            || (page.len() >= limit as usize
                && page
                    .last_key_value()
                    .is_some_and(|(last, _)| name >= last.as_str()))
        {
            continue;
        }
        if backup.is_some() {
            // A real entry wins if an old backup was left next to it.
            match fs::symlink_metadata(folder.join(name)) {
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Ok(_) => continue,
                Err(error) => return Err(io(error)),
            }
        }
        let meta = fs::symlink_metadata(entry.path()).map_err(io)?;
        if !meta.is_file() && !(meta.is_dir() && backup.is_none()) {
            continue;
        }
        page.insert(name.to_owned(), stat_of(&meta));
        if page.len() > limit as usize {
            page.pop_last();
        }
    }
    Ok(page
        .into_iter()
        .map(|(name, stat)| {
            ConfigEntry::from(mod_api::__private::built::ConfigEntry { name, stat })
        })
        .collect())
}

pub(super) fn stat(
    root: &FileRoot,
    path: &ConfigPath,
) -> Result<Option<ConfigStat>, ConfigFileError> {
    let _locked = FILES.read().unwrap_or_else(PoisonError::into_inner);
    match resolve(root, path, false).and_then(readable) {
        Ok((_, meta)) => Ok(Some(stat_of(&meta))),
        Err(ConfigFileError::NotFound) => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use horizon_client::crash::{ModCall, enter_native_mod};
    use std::{fs, path::Path};

    fn as_mod<R>(id: &'static str, action: impl FnOnce() -> R) -> R {
        mod_platform::__private::initialize().unwrap();
        let _call = enter_native_mod(ModCall {
            id,
            hook: "client_tick_post",
            part: None,
        });
        action()
    }

    fn bulk_root(path: &Path) -> FileRoot {
        FileRoot {
            path: path.to_owned(),
            bulk: true,
        }
    }

    #[test]
    fn atlas_bulk_data_survives_reopen_and_stays_with_its_owner() {
        let scratch = tempfile::tempdir().unwrap();
        let folder = ConfigPath::new("sp/new").unwrap();
        let waypoint = ConfigPath::new("sp/new/waypoints.txt").unwrap();
        let legend = ConfigPath::new("sp/new/legend.txt").unwrap();
        as_mod("world_atlas", || {
            let root = bulk_root(scratch.path());
            assert_eq!(stat(&root, &waypoint), Ok(None));
            assert_eq!(read(&root, &waypoint), Err(ConfigFileError::NotFound));
            write(&root, &waypoint, b"First waypoint").unwrap();
            write(&root, &waypoint, b"Updated waypoint").unwrap();
            write(&root, &legend, b"stone").unwrap();
        });

        let root = bulk_root(scratch.path());
        as_mod("world_atlas", || {
            assert_eq!(read(&root, &waypoint).unwrap(), b"Updated waypoint");
            assert_eq!(stat(&root, &waypoint).unwrap().unwrap().len, 16);
            assert_eq!(list(&root, &folder, None, 1).unwrap()[0].name, "legend.txt");
            assert_eq!(
                list(&root, &folder, Some("legend.txt"), 1).unwrap()[0].name,
                "waypoints.txt"
            );
            assert!(
                list(&root, &folder, Some("waypoints.txt"), 1)
                    .unwrap()
                    .is_empty()
            );
        });
        as_mod("other_mod", || {
            assert_eq!(read(&root, &waypoint), Err(ConfigFileError::NotFound));
            write(&root, &waypoint, b"Other mod").unwrap();
        });
        assert_eq!(
            fs::read(
                scratch
                    .path()
                    .join("horizon-mod-data/world_atlas/sp/new/waypoints.txt")
            )
            .unwrap(),
            b"Updated waypoint"
        );
    }

    #[test]
    fn atlas_can_read_a_waypoint_after_an_interrupted_replacement() {
        let scratch = tempfile::tempdir().unwrap();
        let root = bulk_root(scratch.path());
        let waypoint = ConfigPath::new("waypoints.txt").unwrap();
        let directory = scratch.path().join("horizon-mod-data/world_atlas");
        fs::create_dir_all(&directory).unwrap();
        fs::write(
            directory.join("waypoints.txt.bh-replaced"),
            b"Saved waypoint",
        )
        .unwrap();
        fs::write(directory.join("waypoints.txt.123-0.tmp"), b"incomplete").unwrap();
        as_mod("world_atlas", || {
            assert_eq!(read(&root, &waypoint), Ok(b"Saved waypoint".to_vec()));
            let page = list(&root, &ConfigPath::root(), None, 4).unwrap();
            assert_eq!(
                page.iter()
                    .map(|item| item.name.as_str())
                    .collect::<Vec<_>>(),
                ["waypoints.txt"]
            );
            write(&root, &waypoint, b"New waypoint").unwrap();
            assert_eq!(read(&root, &waypoint), Ok(b"New waypoint".to_vec()));
            assert!(!directory.join("waypoints.txt.bh-replaced").exists());
        });
    }
}
