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
