//! One stack per owner. Only window edges cut spans.
use super::CaptureError;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    Main,
    Server,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Phase {
    Frame = 1,
    Render,
    Tick,
    Control,
    Events = 10,
    HudPrepare,
    ModCall,
    Present,
    MemorySnapshot,
    ServerTick = 20,
}
#[derive(Clone, Copy, Debug)]
pub struct SpanMeta {
    pub id: u64,
    pub phase: Phase,
    pub start_frame_id: Option<u32>,
    pub tick_id: Option<u64>,
    pub mod_id: Option<u32>,
    pub hook_id: Option<u32>,
    pub request_id: Option<u64>,
}
impl SpanMeta {
    pub fn new(id: u64, phase: Phase) -> Self {
        Self {
            id,
            phase,
            start_frame_id: None,
            tick_id: None,
            mod_id: None,
            hook_id: None,
            request_id: None,
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub struct Span {
    pub meta: SpanMeta,
    pub parent_id: Option<u64>,
    pub start_us: u64,
    pub end_us: u64,
    pub clipped_start: bool,
    pub clipped_end: bool,
}
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub spans: usize,
    pub depth: usize,
    pub transition: usize,
}
#[derive(Clone, Copy, Debug)]
pub enum Edge {
    Open,
    Close,
    Cancel,
}

use super::Buffer;

/// IDs increase within the disjoint range assigned to this lane by the caller.
pub struct Track {
    pub lane: Lane,
    stack: Buffer<Span>,
    pending: Buffer<Span>,
    output: Buffer<Span>,
    last_id: Option<u64>,
    last_us: u64,
    transition_floor: Option<u64>,
    pub(super) start_us: Option<u64>,
    pub(super) end_us: Option<u64>,
    pub(super) timed_out: bool,
    invalid: bool,
}

impl Track {
    pub fn new(lane: Lane, limits: Limits) -> Self {
        Self {
            lane,
            stack: Buffer::new(limits.depth),
            pending: Buffer::new(limits.transition),
            output: Buffer::new(limits.spans),
            last_id: None,
            last_us: 0,
            transition_floor: None,
            start_us: None,
            end_us: None,
            timed_out: false,
            invalid: false,
        }
    }

    pub fn spans(&self) -> &[Span] {
        &self.output.rows
    }
    pub fn lost(&self) -> u64 {
        self.stack
            .lost
            .saturating_add(self.pending.lost)
            .saturating_add(self.output.lost)
    }
    pub fn complete(&self) -> bool {
        self.end_us.is_some() && self.lost() == 0 && !self.timed_out && !self.invalid
    }

    fn event(&mut self, at_us: u64) -> Result<(), CaptureError> {
        if at_us < self.last_us {
            self.invalid = true;
            return Err(CaptureError::TimeReversed);
        }
        self.last_us = at_us;
        Ok(())
    }

    pub fn enter(&mut self, at_us: u64, meta: SpanMeta) -> Result<(), CaptureError> {
        if self.end_us.is_some() || self.timed_out || self.last_id.is_some_and(|id| id >= meta.id) {
            self.invalid = true;
            return Err(CaptureError::InvalidState);
        }
        self.event(at_us)?;
        self.last_id = Some(meta.id);
        self.stack.push(Span {
            meta,
            parent_id: self.stack.rows.last().map(|s| s.meta.id),
            start_us: at_us,
            end_us: at_us,
            clipped_start: false,
            clipped_end: false,
        })
    }

    pub fn leave(&mut self, id: u64, at_us: u64) -> Result<(), CaptureError> {
        if self.stack.rows.last().map(|s| s.meta.id) != Some(id) {
            self.invalid = true;
            return Err(CaptureError::InvalidState);
        }
        self.event(at_us)?;
        let mut span = self.stack.rows.pop().expect("checked stack top");
        // A leave delivered after publication can still round to the exact
        // close time. Only the active stack was appended at finalization.
        if self.end_us == Some(at_us)
            && let Some(saved) = self
                .output
                .rows
                .iter_mut()
                .rev()
                .take(self.stack.rows.capacity())
                .find(|s| s.meta.id == id)
        {
            saved.clipped_end = false;
        }
        if self.end_us.is_some() || self.timed_out || span.start_us == at_us {
            return Ok(());
        }
        span.end_us = at_us;
        if self.transition_floor.is_some() {
            self.pending.push(span)
        } else {
            self.record(span)
        }
    }

    pub fn begin_transition(&mut self) -> Result<(), CaptureError> {
        if self.transition_floor.is_some() || self.end_us.is_some() || self.timed_out {
            return Err(CaptureError::InvalidState);
        }
        self.transition_floor = Some(self.last_us);
        Ok(())
    }

    /// Events since begin_transition may already be later than the published edge.
    pub fn publish(&mut self, edge: Edge, at_us: u64) -> Result<(), CaptureError> {
        let floor = self.transition_floor.ok_or(CaptureError::InvalidState)?;
        if !matches!(edge, Edge::Cancel) && at_us < floor {
            return Err(CaptureError::TimeReversed);
        }
        match edge {
            Edge::Open if self.start_us.is_none() => self.start_us = Some(at_us),
            Edge::Close if self.start_us.is_some() => self.end_us = Some(at_us),
            Edge::Cancel => {}
            _ => return Err(CaptureError::InvalidState),
        }
        self.transition_floor = None;
        if !matches!(edge, Edge::Cancel) {
            self.last_us = self.last_us.max(at_us);
        }
        // Process the entire batch so every loss counts, even when output is full.
        let before = self.output.lost;
        for i in 0..self.pending.rows.len() {
            let _ = self.record(self.pending.rows[i]);
        }
        self.pending.rows.clear();
        if self.end_us.is_some() {
            for i in 0..self.stack.rows.len() {
                let mut span = self.stack.rows[i];
                span.end_us = at_us;
                span.clipped_end = true;
                let _ = self.record(span);
            }
        }
        if self.output.lost != before {
            Err(CaptureError::Overflow)
        } else {
            Ok(())
        }
    }

    fn record(&mut self, mut span: Span) -> Result<(), CaptureError> {
        let Some(start) = self.start_us else {
            return Ok(());
        };
        if span.start_us < start {
            span.start_us = start;
            span.clipped_start = true;
            span.meta.start_frame_id = None;
        }
        if let Some(end) = self.end_us
            && span.end_us > end
        {
            span.end_us = end;
            span.clipped_end = true;
        }
        if span.start_us < span.end_us {
            self.output.push(span)?;
        }
        Ok(())
    }

    pub fn timeout(&mut self) {
        self.timed_out = true;
        self.transition_floor = None;
    }
}
