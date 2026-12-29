//! `rename` onto an existing file, on file systems that refuse it.
//!
//! Horizon's file systems won't rename onto an existing file (libnx turns `PathAlreadyExists`
//! into `EEXIST`), where POSIX, and std's `fs::rename` docs on Unix, replace it. compat's
//! `__wrap_rename` sends every `rename` here with the device's own rename; the logic is plain
//! Rust, tested on any Unix host against a rename that refuses the same way.
//!
//! When both paths are files, the old destination moves aside to `<new>.bh-replaced`, `old` is
//! renamed to `new`, then the aside is deleted, or moved back if that rename failed. Unlike
//! POSIX it isn't atomic: if the app dies in between, `<new>` is missing and its old contents
//! are in `<new>.bh-replaced`.

use std::{
    ffi::{CStr, CString, OsStr},
    fs,
    os::unix::ffi::OsStrExt,
    path::Path,
    sync::{Mutex, PoisonError},
};

/// newlib's `EEXIST`.
pub(crate) const EEXIST: i32 = 17;
/// Added to the destination's name while it is moved aside.
const REPLACED_SUFFIX: &[u8] = b".bh-replaced";

/// Held for every rename, so no aside in this process belongs to a rename in progress: one
/// found is the leftover of a replace an earlier run was cut off in (or whose way back failed).
/// Two threads replacing the same file take turns, and one's plain rename can't land on a
/// destination another has moved aside.
static RENAMING: Mutex<()> = Mutex::new(());

/// `rename(old, new)`, replacing a file at `new`. `rename` is the file system's own, which
/// fails with [`EEXIST`] onto an existing file; errors are errno values.
pub(crate) fn rename_replacing(
    old: &CStr,
    new: &CStr,
    rename: impl Fn(&CStr, &CStr) -> Result<(), i32>,
) -> Result<(), i32> {
    let _renaming = RENAMING.lock().unwrap_or_else(PoisonError::into_inner);
    match rename(old, new) {
        Err(EEXIST) => replace_file(old, new, &rename),
        result => result,
    }
}

fn path(c: &CStr) -> &Path {
    Path::new(OsStr::from_bytes(c.to_bytes()))
}

fn replace_file(
    old: &CStr,
    new: &CStr,
    rename: &impl Fn(&CStr, &CStr) -> Result<(), i32>,
) -> Result<(), i32> {
    let is_file = |c: &CStr| fs::symlink_metadata(path(c)).is_ok_and(|m| m.is_file());
    if !is_file(old) || !is_file(new) {
        return Err(EEXIST);
    }
    let mut aside = new.to_bytes().to_vec();
    aside.extend_from_slice(REPLACED_SUFFIX);
    let aside = CString::new(aside).map_err(|_| EEXIST)?;
    // A leftover aside holds an older `new`, from before the file now there was written. Kept,
    // it failed every later replace of `new`: a world with a `game_rules.dat_old.bh-replaced`
    // could no longer save, its game rules rotating through `game_rules.dat_old`.
    if fs::symlink_metadata(path(&aside)).is_ok() && fs::remove_file(path(&aside)).is_err() {
        return Err(EEXIST);
    }
    rename(new, &aside).map_err(|_| EEXIST)?;
    match rename(old, new) {
        Ok(()) => {
            let _ = fs::remove_file(path(&aside));
            Ok(())
        }
        // Also the way out when `old` and `new` name the same file: it is now `aside`.
        Err(errno) => {
            let _ = rename(&aside, new);
            Err(errno)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{EEXIST, path, rename_replacing};
    use std::{
        ffi::{CStr, CString},
        fs,
        os::unix::ffi::OsStrExt,
        path::{Path, PathBuf},
    };

    /// The Switch's rename: it refuses an existing destination.
    fn refusing(from: &CStr, to: &CStr) -> Result<(), i32> {
        if fs::symlink_metadata(path(to)).is_ok() {
            return Err(EEXIST);
        }
        fs::rename(path(from), path(to)).map_err(|e| e.raw_os_error().unwrap_or(EEXIST))
    }

    fn c(path: &Path) -> CString {
        CString::new(path.as_os_str().as_bytes()).unwrap()
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "horizon-nx-replace-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    /// A save's rotation, `game_rules.dat` → `game_rules.dat_old`, with a
    /// `game_rules.dat_old.bh-replaced` an earlier run left: the old file is replaced, the
    /// leftover goes.
    #[test]
    fn a_leftover_aside_does_not_stop_the_replace() {
        let dir = scratch("leftover");
        let (current, old) = (dir.join("game_rules.dat"), dir.join("game_rules.dat_old"));
        fs::write(&current, "current").unwrap();
        fs::write(&old, "old").unwrap();
        fs::write(dir.join("game_rules.dat_old.bh-replaced"), "older").unwrap();
        assert_eq!(rename_replacing(&c(&current), &c(&old), refusing), Ok(()));
        assert_eq!(fs::read_to_string(&old).unwrap(), "current");
        assert_eq!(names(&dir), ["game_rules.dat_old"]);
        // And the next rotation as well.
        fs::write(&current, "newer").unwrap();
        assert_eq!(rename_replacing(&c(&current), &c(&old), refusing), Ok(()));
        assert_eq!(fs::read_to_string(&old).unwrap(), "newer");
        assert_eq!(names(&dir), ["game_rules.dat_old"]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[ignore = "daily"]
    fn interrupted_replace_leaves_the_last_complete_file() {
        const CHILD: &str = "HORIZON_RENAME_GAP";
        const STOPPED: i32 = 72;
        if let Some(dir) = std::env::var_os(CHILD) {
            let dir = Path::new(&dir);
            let current = c(&dir.join("sample.bin"));
            let pending = c(&dir.join("pending"));
            let aside = c(&dir.join("sample.bin.bh-replaced"));
            let result = rename_replacing(&pending, &current, |from, to| {
                refusing(from, to)?;
                if from == current.as_c_str() && to == aside.as_c_str() {
                    std::process::exit(STOPPED);
                }
                Ok(())
            });
            panic!("did not interrupt replacement: {result:?}");
        }

        let dir = scratch("gap");
        fs::write(dir.join("sample.bin"), b"last complete").unwrap();
        fs::write(dir.join("pending"), b"next").unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--include-ignored",
                "--exact",
                "replace::tests::interrupted_replace_leaves_the_last_complete_file",
            ])
            .env(CHILD, &dir)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(STOPPED));
        assert_eq!(names(&dir), ["pending", "sample.bin.bh-replaced"]);
        assert_eq!(
            fs::read(dir.join("sample.bin.bh-replaced")).unwrap(),
            b"last complete"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    /// A rename that can't replace leaves both files as they were: a folder in the way, a
    /// missing source, the same file twice.
    #[test]
    fn a_refused_replace_leaves_the_files_as_they_were() {
        let dir = scratch("refused");
        let (a, b) = (c(&dir.join("a.dat")), c(&dir.join("b")));
        fs::write(path(&a), "a").unwrap();
        fs::create_dir(path(&b)).unwrap();
        assert_eq!(rename_replacing(&a, &b, refusing), Err(EEXIST));
        assert_eq!(rename_replacing(&c(&dir.join("missing")), &a, refusing), Err(EEXIST));
        assert!(rename_replacing(&a, &a, refusing).is_err());
        assert_eq!(fs::read_to_string(path(&a)).unwrap(), "a");
        assert_eq!(names(&dir), ["a.dat", "b"]);
        fs::remove_dir_all(&dir).unwrap();
    }
}
