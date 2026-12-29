//! Keep each verified parent open through the operation. SD has no directory
//! descriptors, so the caller holds the shared filesystem lock for the walk.
use super::super::{
    Binding, ConfigPath, DataOp, DataReply, DataStage, Listing, REPLACED_SUFFIX, backup_name,
    check_spelling,
    files::{self, Entry, Folder},
    is_temp,
};
#[cfg(not(target_os = "horizon"))]
use cap_fs_ext::{DirExt, MetadataExt};
#[cfg(not(target_os = "horizon"))]
use cap_std::fs::Dir;
use std::io::ErrorKind;
#[cfg(any(test, target_os = "horizon"))]
use std::{fs, path::PathBuf};

pub(super) enum Directory {
    #[cfg(not(target_os = "horizon"))]
    Desktop(Dir),
    #[cfg(any(test, target_os = "horizon"))]
    Sd(PathBuf),
}

impl Directory {
    pub(super) fn root(binding: &Binding) -> Result<Self, DataStage> {
        #[cfg(not(target_os = "horizon"))]
        let root = {
            let (_, identity) = files::open_profile(&binding.root.path)?;
            if identity != binding.writer.0 {
                return Err(DataStage::Binding);
            }
            let dir = binding
                .directory
                .try_clone()
                .map_err(|_| DataStage::Binding)?;
            Self::Desktop(dir)
        };
        #[cfg(target_os = "horizon")]
        let root = Self::Sd(binding.root.path.clone());

        root.require_exact(".native-profile")?;
        match &root {
            #[cfg(not(target_os = "horizon"))]
            Self::Desktop(dir) => files::check_marker(dir)?,
            #[cfg(any(test, target_os = "horizon"))]
            Self::Sd(path) => files::check_marker(path)?,
        }
        Ok(root)
    }

    #[cfg(test)]
    pub(super) fn sd(path: PathBuf) -> Self {
        Self::Sd(path)
    }

    fn folder(&self) -> &dyn Folder {
        match self {
            #[cfg(not(target_os = "horizon"))]
            Self::Desktop(dir) => dir,
            #[cfg(any(test, target_os = "horizon"))]
            Self::Sd(path) => path,
        }
    }

    fn listing(&self, name: &str) -> Result<Listing, DataStage> {
        if !ConfigPath::is_valid_name(name) || backup_name(name).is_some() || is_temp(name) {
            return Err(DataStage::Path);
        }
        let listed = match self {
            #[cfg(not(target_os = "horizon"))]
            Self::Desktop(dir) => {
                let entries = dir.entries().map_err(|_| DataStage::Path)?;
                check_spelling(name, entries.map(|e| e.map(|e| e.file_name())))
            }
            #[cfg(any(test, target_os = "horizon"))]
            Self::Sd(path) => {
                let entries = fs::read_dir(path).map_err(|_| DataStage::Path)?;
                check_spelling(name, entries.map(|e| e.map(|e| e.file_name())))
            }
        }
        .map_err(|_| DataStage::Path)?;

        // A filesystem alias can resolve even if its spelling was never listed.
        let missing =
            |key| matches!(self.folder().inspect(key), Err(e) if e.kind() == ErrorKind::NotFound);
        if (!listed.current && !missing(name))
            || (!listed.backup && !missing(&format!("{name}{REPLACED_SUFFIX}")))
        {
            return Err(DataStage::Path);
        }
        Ok(listed)
    }

    fn require_exact(&self, name: &str) -> Result<(), DataStage> {
        let listed = self.listing(name).map_err(|_| DataStage::Binding)?;
        if !listed.current || listed.backup {
            return Err(DataStage::Binding);
        }
        Ok(())
    }

    pub(super) fn manifest(&self) -> Result<Vec<u8>, DataStage> {
        const NAME: &str = ".native-bindings.json";
        const LIMIT: usize = 256 * 1024;
        self.require_exact(NAME)?;
        let folder = self.folder();
        let Ok(Entry::File(size)) = folder.inspect(NAME) else {
            return Err(DataStage::Binding);
        };
        if size > LIMIT as u64 {
            return Err(DataStage::Limit);
        }
        let file = folder.open_read(NAME).map_err(|_| DataStage::Binding)?;
        files::read_exact_file(file, size, LIMIT).map_err(|_| DataStage::Binding)
    }

    pub(super) fn child(&self, name: &str) -> Result<Option<Self>, DataStage> {
        let listed = self.listing(name)?;
        if listed.backup {
            return Err(DataStage::Path);
        }
        if !listed.current {
            return Ok(None);
        }
        match self {
            #[cfg(not(target_os = "horizon"))]
            Self::Desktop(dir) => dir
                .open_dir_nofollow(name)
                .map(|child| Some(Self::Desktop(child)))
                .map_err(|_| DataStage::Path),
            #[cfg(any(test, target_os = "horizon"))]
            Self::Sd(path) => match path.inspect(name) {
                Ok(Entry::Directory) => Ok(Some(Self::Sd(path.join(name)))),
                _ => Err(DataStage::Path),
            },
        }
    }

    pub(super) fn create_child(&self, name: &str) -> Result<Self, DataStage> {
        let listed = self.listing(name)?;
        if listed.current || listed.backup {
            return Err(DataStage::Create);
        }
        match self {
            #[cfg(not(target_os = "horizon"))]
            Self::Desktop(dir) => dir.create_dir(name),
            #[cfg(any(test, target_os = "horizon"))]
            Self::Sd(path) => fs::create_dir(path.join(name)),
        }
        .map_err(|_| DataStage::Create)?;
        self.child(name)?.ok_or(DataStage::Create)
    }

    pub(super) fn same(&self, other: &Self) -> Result<bool, DataStage> {
        match (self, other) {
            #[cfg(not(target_os = "horizon"))]
            (Self::Desktop(a), Self::Desktop(b)) => {
                let a = a.dir_metadata().map_err(|_| DataStage::Binding)?;
                let b = b.dir_metadata().map_err(|_| DataStage::Binding)?;
                Ok((a.dev(), a.ino()) == (b.dev(), b.ino()))
            }
            #[cfg(any(test, target_os = "horizon"))]
            (Self::Sd(a), Self::Sd(b)) => Ok(a == b),
            #[cfg(all(test, not(target_os = "horizon")))]
            _ => Ok(false),
        }
    }

    pub(super) fn perform(&self, name: &str, op: DataOp) -> Result<DataReply, DataStage> {
        let listed = self.listing(name)?;
        match self {
            #[cfg(not(target_os = "horizon"))]
            Self::Desktop(dir) => {
                let parent = dir.try_clone().map_err(|_| DataStage::Path)?;
                files::perform(Ok((parent, name.to_owned(), listed)), op)
            }
            #[cfg(any(test, target_os = "horizon"))]
            Self::Sd(path) => files::perform(Ok((path.clone(), name.to_owned(), listed)), op),
        }
    }
}
