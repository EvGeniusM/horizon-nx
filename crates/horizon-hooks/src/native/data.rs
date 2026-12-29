//! One outstanding operation per native owner. The host supplies the profile
//! and factory identity independently of the caller and the current world.

use super::Session;

#[derive(Debug)]
pub enum DataOp {
    /// Ask the host to compare both directory spellings with the trusted
    /// source for this connection. The caller cannot supply a source.
    Verify {
        session: Session,
        candidates: [String; 2],
        dimension_dir: String,
    },
    /// An empty path denotes the owner's data directory.
    Probe {
        path: String,
    },
    Read {
        path: String,
        limit: usize,
    },
    Replace {
        path: String,
        bytes: Vec<u8>,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum DataReply {
    Verified { directory: String, existed: bool },
    Directory,
    Missing,
    Read(Vec<u8>),
    Replaced,
    Failed(DataStage),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataStage {
    Binding,
    Busy,
    Worker,
    Path,
    Probe,
    Limit,
    Read,
    Create,
    Write,
    Sync,
    Close,
    Replace,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SaveState {
    #[default]
    Open,
    Closing,
    Closed,
    Discarded,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SaveAction {
    /// Stop accepting new edits while draining accepted work.
    Freeze,
    Retry,
    /// Resume issuing requests after a hold.
    Resume,
    /// Stop issuing requests but continue collecting receipts.
    Hold,
    Close,
    /// Release remaining edits after explicit confirmation.
    Discard,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SaveStatus {
    /// Last world save serial whose edits have reached storage.
    pub confirmed: u64,
    pub files: usize,
    pub snapshots: usize,
    pub active: bool,
    /// Local work such as encoding can be pending without an outstanding request.
    pub processing: bool,
    pub stalled_ms: u64,
    pub error: Option<DataStage>,
    pub retryable: bool,
    pub state: SaveState,
}

impl SaveStatus {
    pub(super) fn passive() -> Self {
        Self {
            state: SaveState::Closed,
            ..Default::default()
        }
    }

    pub fn pending(&self) -> bool {
        self.active
            || self.processing
            || self.files > 0
            || self.snapshots > 0
            || self.state == SaveState::Closing
    }

    /// Keep the first failure and the longest stall across owners.
    /// A zero file count alone cannot establish that shutdown is complete.
    pub fn merge(&mut self, other: Self) {
        use SaveState::*;
        // Owners without storage do not participate in checkpoint acknowledgements.
        // An open writer with no acknowledgement yet still contributes zero.
        if other == Self::passive() {
            return;
        }
        if *self == Self::passive() {
            *self = other;
            return;
        }
        self.confirmed = self.confirmed.min(other.confirmed);
        self.files = self.files.saturating_add(other.files);
        self.snapshots = self.snapshots.saturating_add(other.snapshots);
        self.active |= other.active;
        self.processing |= other.processing;
        self.stalled_ms = self.stalled_ms.max(other.stalled_ms);
        self.error = self.error.or(other.error);
        self.retryable |= other.retryable;
        self.state = match (self.state, other.state) {
            (Closing, _) | (_, Closing) => Closing,
            (Open, _) | (_, Open) => Open,
            (Discarded, _) | (_, Discarded) => Discarded,
            (Closed, Closed) => Closed,
        };
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RequestId(pub u64);

pub trait DataHost: Send {
    fn monotonic_us(&self) -> u64;
    /// False until the previous receipt was collected, or if the worker stopped.
    fn ready(&self) -> bool;
    /// A returned ID acknowledges admission only. Poll for the actual result.
    fn submit(&mut self, op: DataOp) -> Result<RequestId, DataStage>;
    /// Continue a storage job under the session that verified its directory.
    /// Hosts without session-scoped storage use the ordinary queue.
    fn submit_for(&mut self, _session: Session, op: DataOp) -> Result<RequestId, DataStage> {
        self.submit(op)
    }
    /// Release a previous session after its final storage job has settled.
    fn release_session(&mut self, _session: Session) {}
    fn receive(&mut self) -> Option<(RequestId, DataReply)>;
}
