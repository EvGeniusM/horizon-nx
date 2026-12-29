//! Shared receipt rules for descriptor-relative host files and the SD devoptab.
use super::{
    Binding, ConfigFileError, ConfigPath, DATA_FILE_MAX, DataOp, DataReply, DataStage,
    REPLACED_SUFFIX,
};
use std::{
    fs::File,
    io::{self, ErrorKind, Read, Write},
    sync::atomic::{AtomicU64, Ordering},
};

const MARKER: &str = ".native-profile";
const PROFILE: &[u8] = b"horizon-nx-native-v1\n";

pub(in crate::game::native_config_files) enum Entry {
    Directory,
    File(u64),
}

/// The parent stays open through validation, creation and installation on PC.
pub(in crate::game::native_config_files) trait Folder {
    fn inspect(&self, name: &str) -> io::Result<Entry>;
    fn open_read(&self, name: &str) -> io::Result<File>;
    fn create_new(&self, name: &str) -> io::Result<File>;
    fn install(&self, temp: &str, name: &str) -> io::Result<()>;
    fn remove(&self, name: &str) -> io::Result<()>;
}

#[cfg(not(target_os = "horizon"))]
mod desktop {
    use super::*;
    use cap_fs_ext::{DirExt, FollowSymlinks, MetadataExt, OpenOptionsFollowExt};
    use cap_std::fs::{Dir, OpenOptions};
    use std::path::Path;

    pub(in super::super) fn open_profile(path: &Path) -> Result<(Dir, (u64, u64)), DataStage> {
        if !path.is_absolute() {
            return Err(DataStage::Binding);
        }
        let parent = path.parent().ok_or(DataStage::Binding)?;
        let name = path.file_name().ok_or(DataStage::Binding)?;
        let dir = Dir::open_ambient_dir(parent, cap_std::ambient_authority())
            .and_then(|parent| parent.open_dir_nofollow(name))
            .map_err(|_| DataStage::Binding)?;
        let info = dir.dir_metadata().map_err(|_| DataStage::Binding)?;
        Ok((dir, (info.dev(), info.ino())))
    }

    impl Folder for Dir {
        fn inspect(&self, name: &str) -> io::Result<Entry> {
            let meta = self.symlink_metadata(name)?;
            if meta.is_file() {
                Ok(Entry::File(meta.len()))
            } else if meta.is_dir() {
                Ok(Entry::Directory)
            } else {
                Err(io::ErrorKind::InvalidInput.into())
            }
        }

        fn open_read(&self, name: &str) -> io::Result<File> {
            let mut options = OpenOptions::new();
            options.read(true).follow(FollowSymlinks::No);
            Ok(self.open_with(name, &options)?.into_std())
        }

        fn create_new(&self, name: &str) -> io::Result<File> {
            let mut options = OpenOptions::new();
            options
                .write(true)
                .create_new(true)
                .follow(FollowSymlinks::No);
            Ok(self.open_with(name, &options)?.into_std())
        }

        fn install(&self, temp: &str, name: &str) -> io::Result<()> {
            self.rename(temp, self, name)
        }

        fn remove(&self, name: &str) -> io::Result<()> {
            self.remove_file(name)
        }
    }
}

#[cfg(not(target_os = "horizon"))]
pub(super) use desktop::open_profile;

pub(super) fn run(
    binding: &Binding,
    path: &ConfigPath,
    op: DataOp,
) -> Result<DataReply, DataStage> {
    #[cfg(target_os = "horizon")]
    {
        super::super::switch_bulk::bound_op(&binding.root, binding.writer.1, path, op)
    }
    #[cfg(not(target_os = "horizon"))]
    {
        let (_, identity) = open_profile(&binding.root.path)?;
        if binding.writer.0 != identity {
            return Err(DataStage::Binding);
        }
        let directory = binding
            .directory
            .try_clone()
            .map_err(|_| DataStage::Binding)?;
        check_marker(&directory)?;
        let target = super::super::resolve_in(
            directory,
            true,
            binding.writer.1,
            path,
            matches!(op, DataOp::Replace { .. }),
            true,
        );
        perform(target, op)
    }
}

pub(in crate::game::native_config_files) fn check_marker(
    dir: &impl Folder,
) -> Result<(), DataStage> {
    if !matches!(dir.inspect(MARKER), Ok(Entry::File(n)) if n == PROFILE.len() as u64) {
        return Err(DataStage::Binding);
    }
    let file = dir.open_read(MARKER).map_err(|_| DataStage::Binding)?;
    if read_exact_file(file, PROFILE.len() as u64, PROFILE.len()).as_deref() != Ok(PROFILE) {
        return Err(DataStage::Binding);
    }
    Ok(())
}

pub(in crate::game::native_config_files) fn perform(
    target: Result<(impl Folder, String, super::Listing), ConfigFileError>,
    op: DataOp,
) -> Result<DataReply, DataStage> {
    let (parent, name, listed) = match target {
        Ok(target) => target,
        Err(ConfigFileError::NotFound) if !matches!(op, DataOp::Replace { .. }) => {
            return Ok(DataReply::Missing);
        }
        Err(_) => return Err(DataStage::Path),
    };
    let inspect = |file: &str, observed: bool| match parent.inspect(file) {
        Ok(entry) => Ok(Some(entry)),
        Err(error) if !observed && error.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err(DataStage::Probe),
    };
    let current = inspect(&name, listed.current)?;
    match op {
        DataOp::Verify { .. } => Err(DataStage::Binding),
        DataOp::Probe { .. } => match current {
            Some(Entry::Directory) => Ok(DataReply::Directory),
            None => Ok(DataReply::Missing),
            _ => Err(DataStage::Probe),
        },
        DataOp::Read { limit, .. } => {
            let (file, entry) = match current {
                Some(entry) => (name, entry),
                None => {
                    let backup = format!("{name}{REPLACED_SUFFIX}");
                    let Some(entry) = inspect(&backup, listed.backup)? else {
                        return Ok(DataReply::Missing);
                    };
                    (backup, entry)
                }
            };
            let Entry::File(size) = entry else {
                return Err(DataStage::Read);
            };
            // Once an entry was seen, even ENOENT on open is a failed read.
            let opened = parent.open_read(&file).map_err(|_| DataStage::Read)?;
            read_exact_file(opened, size, limit).map(DataReply::Read)
        }
        DataOp::Replace { bytes, .. } => {
            if matches!(current, Some(Entry::Directory)) {
                return Err(DataStage::Path);
            }
            replace(&parent, &name, &bytes)?;
            Ok(DataReply::Replaced)
        }
    }
}

pub(super) fn read_exact_file(
    mut file: impl Read,
    size: u64,
    limit: usize,
) -> Result<Vec<u8>, DataStage> {
    if size > DATA_FILE_MAX.min(limit as u64) {
        return Err(DataStage::Limit);
    }
    let mut bytes = vec![0; size as usize];
    file.read_exact(&mut bytes).map_err(|_| DataStage::Read)?;
    if file.read(&mut [0]).map_err(|_| DataStage::Read)? != 0 {
        return Err(DataStage::Read);
    }
    Ok(bytes)
}

#[cfg(any(test, all(feature = "test-native-data", not(target_os = "horizon"))))]
thread_local! {
    pub(in super::super) static FAIL_AT: std::cell::Cell<Option<DataStage>> = const { std::cell::Cell::new(None) };
}

fn checkpoint(stage: DataStage) -> Result<(), DataStage> {
    #[cfg(any(test, all(feature = "test-native-data", not(target_os = "horizon"))))]
    if FAIL_AT.get() == Some(stage) {
        return Err(stage);
    }
    let _ = stage;
    Ok(())
}

fn replace(parent: &impl Folder, name: &str, bytes: &[u8]) -> Result<(), DataStage> {
    static WRITES: AtomicU64 = AtomicU64::new(0);
    checkpoint(DataStage::Create)?;
    let (temp, mut file) = loop {
        let n = WRITES.fetch_add(1, Ordering::Relaxed);
        let temp = format!(".{}-{n}.tmp", std::process::id());
        match parent.create_new(&temp) {
            Ok(file) => break (temp, file),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
            Err(_) => return Err(DataStage::Create),
        }
    };
    let result = (|| {
        #[cfg(any(test, all(feature = "test-native-data", not(target_os = "horizon"))))]
        if FAIL_AT.get() == Some(DataStage::Write) {
            let _ = file.write_all(&bytes[..bytes.len() / 2]);
            return Err(DataStage::Write);
        }
        file.write_all(bytes).map_err(|_| DataStage::Write)?;
        checkpoint(DataStage::Sync)?;
        file.sync_all().map_err(|_| DataStage::Sync)?;
        // std::fs::File closes on drop and does not report close errors.
        drop(file);
        checkpoint(DataStage::Close)?;
        checkpoint(DataStage::Replace)?;
        parent.install(&temp, name).map_err(|_| DataStage::Replace)
    })();
    if result.is_err() {
        let _ = parent.remove(&temp);
    }
    result
}
