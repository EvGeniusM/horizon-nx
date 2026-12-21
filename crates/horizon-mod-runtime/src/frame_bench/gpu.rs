//! Correlate existing frame timer results without requesting or waiting for a GPU slot.
use super::CaptureError;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunId {
    bytes: [u8; 43],
    len: u8,
}
impl RunId {
    pub fn new(capture: &str) -> Result<Self, CaptureError> {
        let mut bytes = [0; 43];
        if capture.is_empty()
            || capture.len() > bytes.len()
            || !capture
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(CaptureError::InvalidState);
        }
        bytes[..capture.len()].copy_from_slice(capture.as_bytes());
        Ok(Self {
            bytes,
            len: capture.len() as u8,
        })
    }
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..usize::from(self.len)]).expect("ASCII capture ID")
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pass {
    FrameTotal,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GpuKey {
    pub run_id: RunId,
    pub frame_id: u32,
    pub pass: Pass,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuStatus {
    Pending,
    Ok,
    Unsupported,
    Busy,
    Cancelled,
    ReadError,
    InvalidTicks,
    PendingAtClose,
}
#[derive(Clone, Copy, Debug)]
pub struct GpuRecord {
    pub frame_id: u32,
    pub submit_id: Option<u64>,
    pub duration_us: Option<u64>,
    pub status: GpuStatus,
    pub received_in: Option<u32>,
}

pub struct GpuLedger {
    pub(super) run_id: RunId,
    pub(super) entries: super::Buffer<GpuRecord>,
    pub(super) sealed: bool,
    pending: usize,
}
impl GpuLedger {
    pub fn new(run_id: RunId, capacity: usize) -> Self {
        Self {
            run_id,
            entries: super::Buffer::new(capacity),
            sealed: false,
            pending: 0,
        }
    }
    /// Issue once at each opening boundary, including frames without a timer slot.
    pub fn issue(&mut self, frame_id: u32, submit_id: Option<u64>) -> Result<GpuKey, CaptureError> {
        if self.sealed || u64::from(frame_id) != self.entries.rows.len() as u64 + self.entries.lost
        {
            return Err(CaptureError::InvalidState);
        }
        self.entries.push(GpuRecord {
            frame_id,
            submit_id,
            duration_us: None,
            status: GpuStatus::Pending,
            received_in: None,
        })?;
        self.pending += 1;
        Ok(GpuKey {
            run_id: self.run_id,
            frame_id,
            pass: Pass::FrameTotal,
        })
    }

    pub fn resolve(
        &mut self,
        key: GpuKey,
        received_in: Option<u32>,
        result: Result<u64, GpuStatus>,
    ) -> Result<(), CaptureError> {
        if self.sealed
            || key.run_id != self.run_id
            || received_in.is_some_and(|id| id < key.frame_id)
        {
            return Err(CaptureError::InvalidState);
        }
        let row = self
            .entries
            .rows
            .get_mut(key.frame_id as usize)
            .ok_or(CaptureError::InvalidState)?;
        if row.status != GpuStatus::Pending {
            return Err(CaptureError::InvalidState);
        }
        row.status = match result {
            Ok(us) => {
                row.duration_us = Some(us);
                GpuStatus::Ok
            }
            Err(GpuStatus::Ok | GpuStatus::Pending | GpuStatus::PendingAtClose) => {
                return Err(CaptureError::InvalidState);
            }
            Err(reason) => reason,
        };
        row.received_in = received_in;
        self.pending -= 1;
        Ok(())
    }

    /// Outstanding replies, excluding lost rows and requests sealed at the deadline.
    pub fn pending(&self) -> usize {
        self.pending
    }

    /// Slots owned by a lost device will never resolve on the replacement.
    pub fn cancel_pending(&mut self, received_in: Option<u32>) {
        for row in &mut self.entries.rows {
            if row.status == GpuStatus::Pending {
                row.status = GpuStatus::Cancelled;
                row.received_in = received_in;
            }
        }
        self.pending = 0;
    }

    /// Only closed intervals survive an interruption. A useful answer may
    /// already have arrived during the discarded interval.
    pub(super) fn truncate(&mut self, frames: usize) {
        self.entries.rows.truncate(frames);
        self.pending = 0;
        for row in &mut self.entries.rows {
            if row.received_in.is_some_and(|id| id as usize >= frames) {
                row.received_in = None;
            }
            self.pending += usize::from(row.status == GpuStatus::Pending);
        }
    }

    pub fn seal(&mut self) {
        if self.sealed {
            return;
        }
        for record in &mut self.entries.rows {
            if record.status == GpuStatus::Pending {
                record.status = GpuStatus::PendingAtClose;
            }
        }
        self.pending = 0;
        self.sealed = true;
    }
    pub fn records(&self) -> &[GpuRecord] {
        &self.entries.rows
    }
}
