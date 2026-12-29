//! One outstanding operation per native owner. The host supplies the profile
//! and factory identity independently of the caller and the current world.

#[derive(Debug)]
pub enum DataOp {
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
    fn receive(&mut self) -> Option<(RequestId, DataReply)>;
}
