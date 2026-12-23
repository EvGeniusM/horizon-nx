//! Sparse staged mod-content roots: which base root a staged root falls back to.
//!
//! A content mod's staged root is normally the whole prepared folder relinked
//! (symlinks or hard links on the desktop). libnx has neither, so on Switch the
//! staged root holds only the files the mod build writes (~30 tables and
//! markers) and every read of a base file answers from the base folder instead
//! of a 23,069-file copy (about 15 min of SD writes per mod set and NRO
//! version, #12774).
//!
//! The pairs are registered by [`super::super::horizon-client`] when a staged
//! root is built or reused with the sparse marker; readers in this crate
//! ([`prepared_files::find`], `json_folder`, `json_file`) and the `fs::*`
//! helpers here translate paths under a sparse root to the base's. An old
//! full (copied or linked) root registers nothing and keeps working as before.
use std::{
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    sync::Mutex,
};

/// One staged root and the base it overlays. Registered once per build/reuse;
/// roots live as long as the process's readers of them do, so the table never
/// needs removing (a handful of pairs per run at most).
static PAIRS: Mutex<Vec<(PathBuf, PathBuf)>> = Mutex::new(Vec::new());

/// `staged` answers base-file reads from `base`; no-op for an empty pair or a
/// staged root that is the base itself (no content mods).
pub fn register(staged: &Path, base: &Path) {
    if staged == base {
        return;
    }
    let mut pairs = PAIRS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !pairs.iter().any(|(s, _)| s == staged) {
        pairs.push((staged.to_owned(), base.to_owned()));
    }
}

/// Whether `path` lies under a registered sparse staged root.
pub fn is_sparse(path: &Path) -> bool {
    lookup(path).is_some()
}

/// `path`'s base-folder equivalent: the same path with a registered sparse
/// staged root swapped for its base, or `None` when `path` is not under one.
pub fn base(path: &Path) -> Option<PathBuf> {
    let (staged, base) = lookup(path)?;
    Some(base.join(path.strip_prefix(staged).ok()?))
}

fn lookup(path: &Path) -> Option<(PathBuf, PathBuf)> {
    let pairs = PAIRS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    pairs
        .iter()
        .find(|(staged, _)| path.starts_with(staged))
        .cloned()
}

/// [`fs::read`] for a possibly-sparse root: the staged copy when there is one,
/// else the base's file through [`prepared_files::read`] (so a base file the
/// prepared data bundle holds comes from the bundle, as it does on the base).
pub fn read(path: impl AsRef<Path>) -> io::Result<Vec<u8>> {
    let path = path.as_ref();
    read_at(path, |p| fs::read(p))
}

/// [`read`] as UTF-8 text, validating as [`fs::read_to_string`] does.
pub fn read_to_string(path: impl AsRef<Path>) -> io::Result<String> {
    let named = path.as_ref().to_path_buf();
    match read(path) {
        Ok(bytes) => String::from_utf8(bytes).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{}: {e}", named.display()),
            )
        }),
        Err(e) => Err(e),
    }
}

/// [`prepared_files::read_head`] for a possibly-sparse root: the staged copy's
/// head when it is there, else the base's (bundle first, as
/// [`prepared_files::read_head`] does).
pub fn read_head(path: &Path, max: u64) -> io::Result<Vec<u8>> {
    match crate::prepared_files::read_head_disk(path, max) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => match base(path) {
            Some(b) => crate::prepared_files::read_head(&b, max),
            None => Err(e),
        },
        other => other,
    }
}

/// [`std::fs::metadata`] falling back to the base's file.
pub fn metadata(path: impl AsRef<Path>) -> io::Result<fs::Metadata> {
    let path = path.as_ref();
    match fs::metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => match base(path) {
            Some(b) => fs::metadata(b),
            None => Err(e),
        },
        other => other,
    }
}

/// [`Path::exists`] counting the base's file too.
pub fn exists(path: impl AsRef<Path>) -> bool {
    let path = path.as_ref();
    path.exists() || base(path).is_some_and(|b| b.exists())
}

/// [`Path::is_dir`] counting the base's folder too.
pub fn is_dir(path: impl AsRef<Path>) -> bool {
    let path = path.as_ref();
    path.is_dir() || base(path).is_some_and(|b| b.is_dir())
}

/// [`Path::is_file`] counting the base's file too.
pub fn is_file(path: impl AsRef<Path>) -> bool {
    let path = path.as_ref();
    path.is_file() || base(path).is_some_and(|b| b.is_file())
}

/// [`fs::read_dir`] for a possibly-sparse root: the staged folder's entries,
/// then the base folder's entries the staged root doesn't carry, deduplicated
/// by name (the staged copy wins). An error only when neither folder can be
/// listed; a base folder that is missing is simply nothing to add.
pub fn read_dir(path: impl AsRef<Path>) -> io::Result<Vec<PathBuf>> {
    let path = path.as_ref();
    let mut out: Vec<(OsString, PathBuf)> = Vec::new();
    let staged_ok = match fs::read_dir(path) {
        Ok(read) => {
            for entry in read.flatten() {
                out.push((entry.file_name(), entry.path()));
            }
            true
        }
        Err(e) if matches!(e.kind(), io::ErrorKind::NotFound) => false,
        Err(e) => return Err(e),
    };
    if let Some(b) = base(path)
        && let Ok(read) = fs::read_dir(b)
    {
        for entry in read.flatten() {
            let name = entry.file_name();
            if !out.iter().any(|(n, _)| *n == name) {
                out.push((name, entry.path()));
            }
        }
    }
    if out.is_empty() && !staged_ok {
        // Nothing anywhere listed: report the staged folder's own error.
        return fs::read_dir(path).map(|read| read.flatten().map(|e| e.path()).collect());
    }
    Ok(out.into_iter().map(|(_, path)| path).collect())
}

fn read_at(
    path: &Path,
    read_staged: impl FnOnce(&Path) -> io::Result<Vec<u8>>,
) -> io::Result<Vec<u8>> {
    match read_staged(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => match base(path) {
            Some(b) => crate::prepared_files::read(&b),
            None => Err(e),
        },
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_fall_back_to_the_base_once() {
        let id = std::process::id();
        let lower = std::env::temp_dir().join(format!("hz-sparse-base-{id}"));
        let staged = std::env::temp_dir().join(format!("hz-sparse-staged-{id}"));
        let _ = fs::remove_dir_all(&lower);
        let _ = fs::remove_dir_all(&staged);
        fs::create_dir_all(lower.join("data/minecraft/tags/fluid")).unwrap();
        fs::create_dir_all(staged.join("data/minecraft/tags/fluid")).unwrap();
        fs::write(lower.join("tables.json"), b"{\"b\":1}").unwrap();
        fs::write(lower.join("data/minecraft/tags/fluid/water.json"), b"{}").unwrap();
        fs::write(staged.join("data/minecraft/tags/fluid/lava.json"), b"{}").unwrap();
        fs::write(staged.join("tables.json"), b"{\"s\":1}").unwrap();
        register(&staged, &lower);
        assert!(is_sparse(&staged.join("tables.json")));
        // A staged write wins; a base-only read answers from the base.
        assert_eq!(read(staged.join("tables.json")).unwrap(), b"{\"s\":1}");
        assert_eq!(
            read_to_string(staged.join("data/minecraft/tags/fluid/water.json")).unwrap(),
            "{}"
        );
        assert_eq!(
            base(&staged.join("tables.json")).unwrap(),
            lower.join("tables.json")
        );
        assert_eq!(
            read(lower.join("nothing.json")).unwrap_err().kind(),
            io::ErrorKind::NotFound,
            "the base itself falls back to nothing"
        );
        assert!(exists(staged.join("data")));
        let mut names: Vec<_> = read_dir(staged.join("data/minecraft/tags/fluid"))
            .unwrap()
            .iter()
            .map(|p| p.file_name().unwrap().to_owned())
            .collect();
        names.sort();
        names.dedup();
        assert_eq!(names, ["lava.json", "water.json"]);
        assert_eq!(
            read_dir(staged.join("data/minecraft/tags/fluid"))
                .unwrap()
                .iter()
                .filter(|p| p.file_name().unwrap() == "water.json")
                .count(),
            1,
            "a base file listed once even with the staged folder present"
        );
        assert_eq!(
            metadata(staged.join("data/minecraft/tags/fluid/water.json"))
                .unwrap()
                .len(),
            2
        );
        fs::remove_dir_all(&lower).unwrap();
        fs::remove_dir_all(&staged).unwrap();
    }
}
