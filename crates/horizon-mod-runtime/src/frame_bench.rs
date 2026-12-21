//! Bounded, host-independent capture of adjacent frame intervals.
pub mod cpu;
pub mod gpu;
pub mod live;
pub mod spans;
pub mod wire;
use cpu::{CpuConfig, CpuDelta, Sample};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Performance,
    Frames,
    Diagnostics,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Draw {
    Drawn,
    Skipped,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureError {
    InvalidState,
    TimeReversed,
    Overflow,
}
#[derive(Clone, Copy, Debug)]
pub struct Boundary {
    pub at_us: u64,
    pub cpu: Sample,
}
#[derive(Clone, Copy, Debug)]
pub struct Outcome {
    pub draw: Draw,
    pub ticks: u32,
    pub flags: u32,
}
#[derive(Clone, Copy, Debug)]
pub struct Frame {
    pub id: u32,
    pub start_us: u64,
    pub end_us: u64,
    pub draw: Draw,
    pub ticks: u32,
    pub flags: u32,
    pub cpu: CpuDelta,
}

/// Only append while the preallocated storage has room. Preserve the prefix on loss.
struct Buffer<T> {
    rows: Vec<T>,
    lost: u64,
}
impl<T> Buffer<T> {
    fn new(capacity: usize) -> Self {
        Self {
            rows: Vec::with_capacity(capacity),
            lost: 0,
        }
    }
    fn reserved_bytes(&self) -> usize {
        self.rows.capacity() * size_of::<T>()
    }
    fn push(&mut self, row: T) -> Result<(), CaptureError> {
        if self.rows.len() == self.rows.capacity() {
            self.lost = self.lost.saturating_add(1);
            return Err(CaptureError::Overflow);
        }
        self.rows.push(row);
        Ok(())
    }
}

pub struct FrameClock {
    mode: Mode,
    cpu: CpuConfig,
    configured: bool,
    frames: Buffer<Frame>,
    current: Option<Boundary>,
    start_us: Option<u64>,
    end_us: Option<u64>,
}
impl FrameClock {
    pub fn new(mode: Mode, cpu: CpuConfig, capacity: usize) -> Self {
        Self {
            mode,
            cpu,
            configured: false,
            frames: Buffer::new(capacity),
            current: None,
            start_us: None,
            end_us: None,
        }
    }
    /// The frame thread selects the counter after allocation and farm setup.
    pub fn configure_cpu(&mut self, config: CpuConfig) -> Result<(), CaptureError> {
        if self.configured || self.start_us.is_some() || self.mode == Mode::Performance {
            return Err(CaptureError::InvalidState);
        }
        self.cpu = config;
        self.configured = true;
        Ok(())
    }

    pub fn open(&mut self, first: Boundary) -> Result<(), CaptureError> {
        if self.start_us.is_some() {
            return Err(CaptureError::InvalidState);
        }
        self.start_us = Some(first.at_us);
        self.current = Some(first);
        Ok(())
    }
    pub fn advance(&mut self, next: Boundary, previous: Outcome) -> Result<(), CaptureError> {
        self.finish(next, previous, false)
    }
    pub fn close(&mut self, last: Boundary, previous: Outcome) -> Result<(), CaptureError> {
        self.finish(last, previous, true)
    }
    fn finish(
        &mut self,
        next: Boundary,
        previous: Outcome,
        last: bool,
    ) -> Result<(), CaptureError> {
        let first = self.current.ok_or(CaptureError::InvalidState)?;
        if next.at_us < first.at_us {
            return Err(CaptureError::TimeReversed);
        }
        // Even a dropped record consumes this boundary.
        self.current = (!last).then_some(next);
        if last {
            self.end_us = Some(next.at_us);
        }
        let cpu = if self.mode == Mode::Performance {
            CpuDelta::missing(cpu::CpuStatus::Disabled)
        } else {
            cpu::pair(self.cpu, first, next)
        };
        let id = u32::try_from(self.frames.rows.len()).map_err(|_| CaptureError::Overflow)?;
        self.frames.push(Frame {
            id,
            start_us: first.at_us,
            end_us: next.at_us,
            draw: previous.draw,
            ticks: previous.ticks,
            flags: previous.flags,
            cpu,
        })
    }
    pub fn frames(&self) -> &[Frame] {
        &self.frames.rows
    }
}

/// Exclusions retained on every frame, including skipped draws.
pub mod flags {
    pub const PAUSED: u32 = 1;
    pub const WORLD_CHANGED: u32 = 1 << 1;
    pub const FOCUS_LOST: u32 = 1 << 2;
    pub const LOADING: u32 = 1 << 3;
    pub const FAILED: u32 = 1 << 4;
    pub const INTERVENTION: u32 = 1 << 5;
}
