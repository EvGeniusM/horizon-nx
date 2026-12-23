//! One stack per owner. Only window edges cut spans.
use super::CaptureError;
use std::sync::atomic::{AtomicU64, Ordering};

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
    Idle = 5,
    Events = 10,
    HudPrepare,
    ModCall,
    Present,
    MemorySnapshot,
    Packets,
    WorldUpdate,
    Chunks,
    Input,
    TickWork,
    ServerTick = 20,
    Visibility,
    WorldPrepare,
    Entities,
    Resources,
    Textures,
    Encode,
    FinishEncoder,
    Submit,
    Acquire,
    QueueWait,
    CompletionWait,
    Limiter,
    EventWait,
    ServerWait,
    Recovery,
    SceneControl,
    Results,
    Profiler,
    Scan = 40,
    Save,
    RadarTick,
    DrawBlips,
    AppletMessages = 44,
    FlushLogs,
    WorldEntry,
    ServerPacks,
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
    /// An accepted intermediate boundary, for recovering interrupted runs.
    Advance,
    Close,
    Cancel,
}

use super::Buffer;

// Six independent presence bits preserve both zero and the full ID range.
// Only completed rows use this layout. Mutable stacks keep ordinary spans.
#[derive(Clone, Copy)]
struct PackedSpan<T = u64, F = u32> {
    id: T,
    parent: T,
    start_us: T,
    end_us: T,
    tick: T,
    // Byte alignment keeps the request full-width even in 36-byte rows.
    request: [u8; 8],
    frame: F,
    module: F,
    hook: F,
    phase: Phase,
    flags: u8,
}

const _: () = assert!(size_of::<PackedSpan>() <= 64);

type MainSpan = PackedSpan<u32, u16>;
const _: () = assert!(size_of::<MainSpan>() == 36);

impl<T: Copy + TryFrom<u64> + Into<u64>, F: Copy + TryFrom<u32> + Into<u32>> PackedSpan<T, F> {
    const PARENT: u8 = 1;
    const FRAME: u8 = 1 << 1;
    const TICK: u8 = 1 << 2;
    const MODULE: u8 = 1 << 3;
    const HOOK: u8 = 1 << 4;
    const REQUEST: u8 = 1 << 5;
    const CLIPPED_START: u8 = 1 << 6;
    const CLIPPED_END: u8 = 1 << 7;

    fn pack(span: Span) -> Option<Self> {
        let m = span.meta;
        let mut flags = 0;
        for (present, bit) in [
            (span.parent_id.is_some(), Self::PARENT),
            (m.start_frame_id.is_some(), Self::FRAME),
            (m.tick_id.is_some(), Self::TICK),
            (m.mod_id.is_some(), Self::MODULE),
            (m.hook_id.is_some(), Self::HOOK),
            (m.request_id.is_some(), Self::REQUEST),
            (span.clipped_start, Self::CLIPPED_START),
            (span.clipped_end, Self::CLIPPED_END),
        ] {
            if present {
                flags |= bit;
            }
        }
        Some(Self {
            id: T::try_from(m.id).ok()?,
            parent: T::try_from(span.parent_id.unwrap_or_default()).ok()?,
            start_us: T::try_from(span.start_us).ok()?,
            end_us: T::try_from(span.end_us).ok()?,
            tick: T::try_from(m.tick_id.unwrap_or_default()).ok()?,
            request: m.request_id.unwrap_or_default().to_ne_bytes(),
            frame: F::try_from(m.start_frame_id.unwrap_or_default()).ok()?,
            module: F::try_from(m.mod_id.unwrap_or_default()).ok()?,
            hook: F::try_from(m.hook_id.unwrap_or_default()).ok()?,
            phase: m.phase,
            flags,
        })
    }

    fn unpack(&self) -> Span {
        let has = |bit| self.flags & bit != 0;
        Span {
            meta: SpanMeta {
                id: self.id.into(),
                phase: self.phase,
                start_frame_id: has(Self::FRAME).then_some(self.frame.into()),
                tick_id: has(Self::TICK).then_some(self.tick.into()),
                mod_id: has(Self::MODULE).then_some(self.module.into()),
                hook_id: has(Self::HOOK).then_some(self.hook.into()),
                request_id: has(Self::REQUEST).then_some(u64::from_ne_bytes(self.request)),
            },
            parent_id: has(Self::PARENT).then_some(self.parent.into()),
            start_us: self.start_us.into(),
            end_us: self.end_us.into(),
            clipped_start: has(Self::CLIPPED_START),
            clipped_end: has(Self::CLIPPED_END),
        }
    }

    fn push(output: &mut Buffer<Self>, span: Span) -> Result<(), CaptureError> {
        let Some(row) = Self::pack(span) else {
            output.lost = output.lost.saturating_add(1);
            return Err(CaptureError::Overflow);
        };
        output.push(row)
    }

    fn clear_end(rows: &mut [Self], id: u64, depth: usize) {
        if let Some(saved) = rows
            .iter_mut()
            .rev()
            .take(depth)
            .find(|s| s.id.into() == id)
        {
            saved.flags &= !Self::CLIPPED_END;
        }
    }

    fn trim(row: &mut Self, end: u64) -> bool {
        if row.start_us.into() >= end {
            return false;
        }
        if row.end_us.into() > end {
            // The replacement is smaller than the value already stored.
            row.end_us = T::try_from(end).ok().expect("smaller timestamp");
            row.flags |= Self::CLIPPED_END;
        }
        true
    }
}

// General callers and the server (bit 63 set) retain their full ID domains.
// Only the live main lane uses a 600-second epoch, local sequential IDs,
// 4096 frame IDs, three components and up to 256 named hooks. The checked
// conversions above charge any unexpected wider value as a visible loss.
enum Output {
    Full(Buffer<PackedSpan>),
    Main(Buffer<MainSpan>),
}

impl Output {
    fn push(&mut self, span: Span) -> Result<(), CaptureError> {
        match self {
            Self::Full(out) => PackedSpan::push(out, span),
            Self::Main(out) => MainSpan::push(out, span),
        }
    }
    fn len(&self) -> usize {
        match self {
            Self::Full(out) => out.rows.len(),
            Self::Main(out) => out.rows.len(),
        }
    }
    fn capacity(&self) -> usize {
        match self {
            Self::Full(out) => out.rows.capacity(),
            Self::Main(out) => out.rows.capacity(),
        }
    }
    fn lost(&self) -> u64 {
        match self {
            Self::Full(out) => out.lost,
            Self::Main(out) => out.lost,
        }
    }
    fn reserved_bytes(&self) -> usize {
        match self {
            Self::Full(out) => out.reserved_bytes(),
            Self::Main(out) => out.reserved_bytes(),
        }
    }
    fn clear_end(&mut self, id: u64, depth: usize) {
        match self {
            Self::Full(out) => PackedSpan::clear_end(&mut out.rows, id, depth),
            Self::Main(out) => MainSpan::clear_end(&mut out.rows, id, depth),
        }
    }
    fn trim(&mut self, end: u64) {
        match self {
            Self::Full(out) => out.rows.retain_mut(|r| PackedSpan::trim(r, end)),
            Self::Main(out) => out.rows.retain_mut(|r| MainSpan::trim(r, end)),
        }
    }
}

// Only the latest timestamp can still coincide with a future edge. Keep
// its calls separate until a later pair or the published bounds settle it.
#[derive(Default)]
pub(super) struct ZeroCalls {
    prior: u64,
    last_us: u64,
    at_last: u64,
}

impl ZeroCalls {
    pub(super) fn record(&mut self, at_us: u64, start: Option<u64>, end: Option<u64>) {
        if at_us != self.last_us {
            self.prior = self.count(start, end);
            self.last_us = at_us;
            self.at_last = 0;
        }
        self.at_last += 1;
    }

    pub(super) fn count(&self, start: Option<u64>, end: Option<u64>) -> u64 {
        if start.is_some_and(|s| s <= self.last_us) && end.is_none_or(|e| self.last_us < e) {
            self.prior + self.at_last
        } else {
            self.prior
        }
    }
}

/// IDs increase within the disjoint range assigned to this lane by the caller.
pub struct Track {
    pub lane: Lane,
    stack: Buffer<Span>,
    pending: Buffer<Span>,
    output: Output,
    // Optional live owner. Its even generation is valid for one run only.
    pub(crate) loss_signal: Option<(&'static AtomicU64, u64)>,
    positive_starts: u64,
    short: ZeroCalls,
    checkpoint_us: u64,
    checkpoint_short: u64,
    clipped_start: u64,
    stack_peak: usize,
    transition_peak: usize,
    last_id: Option<u64>,
    last_us: u64,
    transition_floor: Option<u64>,
    pub(super) start_us: Option<u64>,
    pub(super) end_us: Option<u64>,
    pub(super) timed_out: bool,
    invalid: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Counts {
    pub starts: u64,
    pub zero_us: u64,
    pub clipped_start: u64,
    pub rows: u64,
    pub lost: u64,
    pub stack_peak: usize,
    pub transition_peak: usize,
    pub output_peak: usize,
}

impl Track {
    pub const ROW_BYTES: usize = size_of::<PackedSpan>();
    pub const LIVE_MAIN_BYTES: usize = size_of::<MainSpan>();

    pub fn counts(&self) -> Counts {
        let rows = self.output.len();
        let zero_us = self.short.count(self.start_us, self.end_us);
        Counts {
            starts: self.positive_starts + zero_us,
            zero_us,
            clipped_start: self.clipped_start,
            rows: rows as u64,
            lost: self.lost(),
            stack_peak: self.stack_peak,
            transition_peak: self.transition_peak,
            output_peak: rows, // Append-only.
        }
    }

    pub fn new(lane: Lane, limits: Limits) -> Self {
        Self::allocated(lane, limits, Output::Full(Buffer::new(limits.spans)))
    }

    pub(super) fn live_main(limits: Limits) -> Self {
        Self::allocated(Lane::Main, limits, Output::Main(Buffer::new(limits.spans)))
    }

    fn allocated(lane: Lane, limits: Limits, output: Output) -> Self {
        Self {
            lane,
            stack: Buffer::new(limits.depth),
            pending: Buffer::new(limits.transition),
            output,
            loss_signal: None,
            positive_starts: 0,
            short: ZeroCalls::default(),
            checkpoint_us: 0,
            checkpoint_short: 0,
            clipped_start: 0,
            stack_peak: 0,
            transition_peak: 0,
            last_id: None,
            last_us: 0,
            transition_floor: None,
            start_us: None,
            end_us: None,
            timed_out: false,
            invalid: false,
        }
    }

    pub(super) fn active(&self) -> &[Span] {
        &self.stack.rows
    }

    pub fn spans(&self) -> impl ExactSizeIterator<Item = Span> + '_ {
        (0..self.output.len()).map(|index| self.span(index))
    }
    pub(super) fn span_id(&self, index: usize) -> u64 {
        match &self.output {
            Output::Full(out) => out.rows[index].id,
            Output::Main(out) => u64::from(out.rows[index].id),
        }
    }
    pub(super) fn span(&self, index: usize) -> Span {
        match &self.output {
            Output::Full(out) => out.rows[index].unpack(),
            Output::Main(out) => out.rows[index].unpack(),
        }
    }
    pub(super) fn reserved_bytes(&self) -> usize {
        self.stack.reserved_bytes() + self.pending.reserved_bytes() + self.output.reserved_bytes()
    }
    pub(super) fn output_capacity(&self) -> usize {
        self.output.capacity()
    }
    pub fn lost(&self) -> u64 {
        self.stack
            .lost
            .saturating_add(self.pending.lost)
            .saturating_add(self.output.lost())
    }
    pub fn complete(&self) -> bool {
        self.end_us.is_some() && self.lost() == 0 && !self.timed_out && !self.invalid
    }

    pub(super) fn invalidate(&mut self) {
        self.invalid = true;
    }

    fn event(&mut self, at_us: u64) -> Result<(), CaptureError> {
        if at_us < self.last_us {
            self.invalid = true;
            return Err(CaptureError::TimeReversed);
        }
        self.last_us = at_us;
        Ok(())
    }

    fn note_loss(&mut self, error: CaptureError) -> CaptureError {
        // Only the first failed push can win. The other lane, a failed probe
        // or a new generation may already have consumed the original value.
        if let Some((first, generation)) = self.loss_signal.take() {
            let _ = first.compare_exchange(
                generation,
                generation | 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
        }
        error
    }

    pub fn enter(&mut self, at_us: u64, meta: SpanMeta) -> Result<(), CaptureError> {
        if self.end_us.is_some() || self.timed_out || self.last_id.is_some_and(|id| id >= meta.id) {
            self.invalid = true;
            return Err(CaptureError::InvalidState);
        }
        self.event(at_us)?;
        self.last_id = Some(meta.id);
        self.stack
            .push(Span {
                meta,
                parent_id: self.stack.rows.last().map(|s| s.meta.id),
                start_us: at_us,
                end_us: at_us,
                clipped_start: false,
                clipped_end: false,
            })
            .map_err(|e| self.note_loss(e))?;
        self.stack_peak = self.stack_peak.max(self.stack.rows.len());
        Ok(())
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
        if self.end_us == Some(at_us) {
            self.output.clear_end(id, self.stack.rows.capacity());
        }
        if self.end_us.is_some() || self.timed_out {
            return Ok(());
        }
        span.end_us = at_us;
        if self.transition_floor.is_some() {
            self.pending.push(span).map_err(|e| self.note_loss(e))?;
            self.transition_peak = self.transition_peak.max(self.pending.rows.len());
            Ok(())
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
            Edge::Advance if self.start_us.is_some() => self.checkpoint(at_us),
            Edge::Close if self.start_us.is_some() => self.end_us = Some(at_us),
            Edge::Cancel => {}
            _ => return Err(CaptureError::InvalidState),
        }
        self.transition_floor = None;
        if !matches!(edge, Edge::Cancel) {
            self.last_us = self.last_us.max(at_us);
        }
        // Process the entire batch so every loss counts, even when output is full.
        let before = self.output.lost();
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
        if self.output.lost() != before {
            Err(CaptureError::Overflow)
        } else {
            Ok(())
        }
    }

    /// Freeze the zero-duration count before admitting events past this T.
    /// The server may see the publication after sampling an earlier event.
    /// Unlike publish(), this does not move its last event time forward.
    pub fn checkpoint(&mut self, at_us: u64) {
        if at_us > self.checkpoint_us {
            self.checkpoint_us = at_us;
            self.checkpoint_short = self.short.count(self.start_us, Some(at_us));
        }
    }

    fn record(&mut self, mut span: Span) -> Result<(), CaptureError> {
        // A positive span clipped to an empty intersection is not a short call.
        if span.start_us == span.end_us {
            self.short.record(span.start_us, self.start_us, self.end_us);
            // Pending and preempted calls were not in the checkpoint yet.
            if span.start_us < self.checkpoint_us
                && self.start_us.is_some_and(|s| s <= span.start_us)
            {
                self.checkpoint_short += 1;
            }
            return Ok(());
        }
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
            if span.clipped_start {
                self.clipped_start += 1;
            } else {
                self.positive_starts += 1;
            }
            self.output.push(span).map_err(|e| self.note_loss(e))?;
        }
        Ok(())
    }

    /// The owner has stopped. Retain the completed prefix, including parents
    /// which ended after the last accepted boundary or are still active.
    /// This is deliberately separate from publishing an in-order Close.
    pub(super) fn interrupt(&mut self, start: u64, end: u64) {
        if self.timed_out || self.end_us.is_some() {
            return;
        }
        self.start_us = Some(start);
        self.end_us = Some(end);
        self.invalid = true;
        self.transition_floor = None;
        self.output.trim(end);
        self.clipped_start = self.spans().filter(|s| s.clipped_start).count() as u64;
        self.positive_starts = self.output.len() as u64 - self.clipped_start;
        for i in 0..self.pending.rows.len() {
            let _ = self.record(self.pending.rows[i]);
        }
        self.pending.rows.clear();
        for i in 0..self.stack.rows.len() {
            let mut active = self.stack.rows[i];
            if active.start_us < end {
                active.end_us = end;
                active.clipped_end = true;
                let _ = self.record(active);
            }
        }
        self.stack.rows.clear();
        // Keep only calls in [start, end). No completed interval means
        // there was no intermediate checkpoint, even if the tail was busy.
        if start == end || end == self.checkpoint_us {
            self.short = ZeroCalls {
                prior: if start == end {
                    0
                } else {
                    self.checkpoint_short
                },
                ..ZeroCalls::default()
            };
        }
    }

    pub fn timeout(&mut self) {
        self.timed_out = true;
        self.transition_floor = None;
    }
}
