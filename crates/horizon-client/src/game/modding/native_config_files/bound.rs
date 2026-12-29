//! Host-owned access to one active factory's bulk files. A worker owns the
//! binding until it has stopped using the profile, even if its client exits.
use super::{ConfigFileError, ConfigPath, DATA_FILE_MAX, FileRoot, is_write_temp};
use horizon_hooks::native::{
    Registry,
    data::{DataHost, DataOp, DataReply, DataStage, RequestId},
};
#[cfg(any(test, target_os = "horizon"))]
use std::path::PathBuf;
use std::{
    collections::BTreeSet,
    ffi::OsString,
    path::{Component, Path},
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TryRecvError, TrySendError},
    },
    thread::{self, JoinHandle},
    time::Instant,
};

#[path = "bound/files.rs"]
pub(super) mod files;
#[cfg(test)]
use files::{FAIL_AT, read_exact_file};
#[cfg(test)]
#[path = "bound/tests.rs"]
mod tests;

pub(super) const REPLACED_SUFFIX: &str = ".bh-replaced";

pub(super) fn backup_name(name: &str) -> Option<&str> {
    let split = name.len().checked_sub(REPLACED_SUFFIX.len())?;
    let (base, suffix) = name.split_at_checked(split)?;
    suffix.eq_ignore_ascii_case(REPLACED_SUFFIX).then_some(base)
}

pub(super) fn is_temp(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, ext)| {
        ext.eq_ignore_ascii_case("tmp") && is_write_temp(&name.to_ascii_lowercase())
    })
}

/// If a name disappears between enumeration and inspection, fail the
/// operation instead of treating it as absent and recovering an older file.
#[derive(Clone, Copy, Default)]
pub(super) struct Listing {
    pub(super) current: bool,
    backup: bool,
}

// Stream raw names, one at a time. A filtered page would hide links and backups,
// and stopping at the first page could miss a conflicting spelling.
pub(super) fn check_spelling(
    name: &str,
    entries: impl Iterator<Item = std::io::Result<OsString>>,
) -> Result<Listing, ConfigFileError> {
    let lower = name.to_lowercase();
    let mut found = Listing::default();
    for entry in entries {
        let raw = entry.map_err(scan_error)?;
        let Some(actual) = raw.to_str() else { continue };
        if actual == name {
            found.current = true;
        } else if actual.strip_suffix(REPLACED_SUFFIX) == Some(name) {
            found.backup = true;
        } else if actual.to_lowercase() == lower
            || backup_name(actual).is_some_and(|base| {
                base.to_lowercase() == lower && (base != name || !actual.ends_with(REPLACED_SUFFIX))
            })
        {
            return Err(ConfigFileError::InvalidPath);
        }
    }
    Ok(found)
}

// Losing a directory we are already enumerating is not proof of absence.
pub(super) fn scan_error(error: std::io::Error) -> ConfigFileError {
    ConfigFileError::Io(error.to_string())
}

#[cfg(any(test, target_os = "horizon"))]
fn sd_key(profile: &Path) -> Result<PathBuf, DataStage> {
    let path = profile.to_str().ok_or(DataStage::Binding)?;
    let absolute = path.strip_prefix("sdmc:").unwrap_or(path);
    let path = Path::new(absolute);
    if !absolute.starts_with('/')
        || path.file_name().is_none()
        || path.components().any(|c| matches!(c, Component::ParentDir))
    {
        return Err(DataStage::Binding);
    }
    Ok(PathBuf::from(absolute.to_lowercase()))
}

#[cfg(not(target_os = "horizon"))]
type ProfileId = (u64, u64);
#[cfg(target_os = "horizon")]
type ProfileId = PathBuf;

type Writer = (ProfileId, &'static str);
// One primary client per process. Isolated profiles are never shared between processes.
static WRITERS: Mutex<BTreeSet<Writer>> = Mutex::new(BTreeSet::new());

struct Binding {
    root: FileRoot,
    writer: Writer,
    revoked: AtomicBool,
    #[cfg(not(target_os = "horizon"))]
    directory: cap_std::fs::Dir,
}

impl Binding {
    fn claim(
        profile: &Path,
        registry: &Registry,
        active: &[&str],
        id: &str,
    ) -> Result<Self, DataStage> {
        let owner = registry
            .selected_ids(active)
            .map_err(|_| DataStage::Binding)?
            .into_iter()
            .find(|&selected| selected == id)
            .ok_or(DataStage::Binding)?;
        if !ConfigPath::is_valid_name(owner)
            || profile.file_name().is_none()
            || profile
                .components()
                .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(DataStage::Binding);
        }
        #[cfg(not(target_os = "horizon"))]
        let (directory, identity) = files::open_profile(profile)?;
        // The SD devoptab has no directory descriptors or symlinks. Startup
        // checks the NRO directory. Leave all further SD I/O to the worker.
        #[cfg(target_os = "horizon")]
        let identity = sd_key(profile)?;
        let writer = (identity, owner);
        if !WRITERS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(writer.clone())
        {
            return Err(DataStage::Busy);
        }
        Ok(Self {
            root: FileRoot {
                path: profile.to_owned(),
                bulk: true,
            },
            writer,
            revoked: AtomicBool::new(false),
            #[cfg(not(target_os = "horizon"))]
            directory,
        })
    }

    fn revoke(&self) {
        if !self.revoked.swap(true, Ordering::AcqRel) {
            WRITERS
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&self.writer);
        }
    }
}

impl Drop for Binding {
    fn drop(&mut self) {
        self.revoke();
    }
}

fn execute(binding: &Binding, op: DataOp) -> DataReply {
    if binding.revoked.load(Ordering::Acquire) {
        return DataReply::Failed(DataStage::Binding);
    }
    let path = match &op {
        DataOp::Probe { path } if path.is_empty() => ConfigPath::root(),
        DataOp::Probe { path } | DataOp::Read { path, .. } | DataOp::Replace { path, .. } => {
            let Ok(path) = ConfigPath::new(path) else {
                return DataReply::Failed(DataStage::Path);
            };
            if path
                .as_str()
                .split('/')
                .any(|part| backup_name(part).is_some() || is_temp(part))
            {
                return DataReply::Failed(DataStage::Path);
            }
            path
        }
    };
    if matches!(&op, DataOp::Replace { bytes, .. } if bytes.len() as u64 > DATA_FILE_MAX) {
        return DataReply::Failed(DataStage::Limit);
    }
    files::run(binding, &path, op).unwrap_or_else(DataReply::Failed)
}

/// The worker never borrows a world or the thread-local hook context.
pub(in crate::game) struct Service {
    clock: Instant,
    requests: Option<SyncSender<DataOp>>,
    replies: Receiver<DataReply>,
    worker: Option<JoinHandle<()>>,
    pending: Option<RequestId>,
    next: u64,
}

impl Service {
    /// A stopped worker may have delivered its last receipt but cannot
    /// admit new work. Only an uncollected receipt blocks a profile switch.
    pub(in crate::game) fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(in crate::game) fn start(
        profile: &Path,
        registry: &Registry,
        active: &[&str],
        id: &str,
    ) -> Result<Self, DataStage> {
        let binding = Binding::claim(profile, registry, active, id)?;
        let (requests, jobs) = mpsc::sync_channel(1);
        let (results, replies) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("native-data".into())
            .spawn(move || {
                while let Ok(op) = jobs.recv() {
                    if results.send(execute(&binding, op)).is_err() {
                        break;
                    }
                }
            })
            .map_err(|_| DataStage::Worker)?;
        Ok(Self {
            clock: Instant::now(),
            requests: Some(requests),
            replies,
            worker: Some(worker),
            pending: None,
            next: 1,
        })
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.requests.take();
        // An idle worker only has to leave recv and release its claim. Never
        // block a client tick on SD if a client exits with work in flight.
        if self.pending.is_none()
            && let Some(worker) = self.worker.take()
        {
            let _ = worker.join();
        }
    }
}

impl DataHost for Service {
    fn monotonic_us(&self) -> u64 {
        self.clock.elapsed().as_micros() as u64
    }

    fn ready(&self) -> bool {
        self.pending.is_none()
            && self
                .worker
                .as_ref()
                .is_some_and(|worker| !worker.is_finished())
    }

    fn submit(&mut self, op: DataOp) -> Result<RequestId, DataStage> {
        if self.pending.is_some() {
            return Err(DataStage::Busy);
        }
        self.requests
            .as_ref()
            .ok_or(DataStage::Worker)?
            .try_send(op)
            .map_err(|e| match e {
                TrySendError::Full(_) => DataStage::Busy,
                TrySendError::Disconnected(_) => DataStage::Worker,
            })?;
        let id = RequestId(self.next);
        self.next = self.next.wrapping_add(1);
        self.pending = Some(id);
        Ok(id)
    }

    fn receive(&mut self) -> Option<(RequestId, DataReply)> {
        let id = self.pending?;
        let reply = match self.replies.try_recv() {
            Ok(reply) => reply,
            Err(TryRecvError::Disconnected)
                if self.worker.as_ref().is_some_and(JoinHandle::is_finished) =>
            {
                DataReply::Failed(DataStage::Worker)
            }
            Err(_) => return None,
        };
        self.pending = None;
        Some((id, reply))
    }
}
