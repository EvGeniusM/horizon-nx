//! Thread-owned proof of per-call Atlas responses for the stationary farm.
pub use crate::frame_bench::{gpu::RunId, wire::Variant};
use crate::frame_bench::{live, spans::Phase, wire::Details};
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hook {
    Tick,
    Frame,
    Hud,
    Other,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeError {
    State,
    Source,
    Dispatch,
    Sequence,
    Settings,
    Overflow,
    Missing,
    Radar,
}
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pair {
    pub calls: u64,
    pub replies: u64,
}
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    /// Indexed by Hook as usize. Eligible calls and calls with tag 12.
    pub sampled: [Pair; 4],
    /// Indexed by Hook and then phase ID minus one. Calls containing a pair
    /// and total completed operations (possibly several in the same call).
    pub pairs: [[Pair; 4]; 4],
    pub tick: Pair,
    pub frame: Pair,
    pub hud: Pair,
    pub auto: bool,
    pub radar_mask: u32,
    pub radar_calls: u64,
    pub queries: u64,
    pub min_entities: Option<u32>,
    pub min_blips: u32,
    pub max_blips: u32,
    pub visible_peak: u32,
}
use crate::{atlas_bench, dispatch_failures::dispatch_failure_counter};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::atomic::{AtomicU64, Ordering},
};

// One process-wide owner. Only a foreign reserved import needs to signal
// across threads. Its CAS cannot invalidate a later owner's generation.
static NEXT: AtomicU64 = AtomicU64::new(2);
static OWNER: AtomicU64 = AtomicU64::new(0);
// One total order for the two detached lanes and the probe owner. Either
// first loss replaces the even generation with its odd successor, or the
// first probe fault replaces it with zero. No payload is synchronized here.
static FIRST_FAULT: AtomicU64 = AtomicU64::new(0);

fn note_probe_fault(generation: u64) {
    let _ = FIRST_FAULT.compare_exchange(generation, 0, Ordering::Relaxed, Ordering::Relaxed);
}

thread_local! {
    static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Preparing,
    Window,
    Closed,
}
/// Resident probe state including all nested calls, TLS slot, owner and generation.
pub const RESERVED_BYTES: usize =
    size_of::<RefCell<Option<Session>>>() + 3 * size_of::<AtomicU64>() + 3 * size_of::<usize>();
struct Session {
    run: RunId,
    generation: u64,
    variant: Variant,
    expected: u32,
    stage: Stage,
    ready: bool,
    error: Option<ProbeError>,
    counts: Counts,
    depth: usize,
    stack: [Call; 64],
    failures: Rc<Cell<u64>>,
}
impl Drop for Session {
    fn drop(&mut self) {
        if OWNER.load(Ordering::Acquire) & !1 == self.generation {
            OWNER.store(0, Ordering::Release);
        }
    }
}
#[derive(Clone, Copy)]
struct Call {
    kind: Hook,
    step: u8,
    phases: [u8; 4],
    depth: usize,
    seen: u8,
    sampled: bool,
    component: Option<u64>,
    failures: u64,
}
const PHASES: [Phase; 4] = [Phase::Scan, Phase::Save, Phase::RadarTick, Phase::DrawBlips];

impl Call {
    const fn new(kind: Hook, failures: u64) -> Self {
        Self {
            kind,
            step: 0,
            phases: [0; 4],
            depth: 0,
            seen: 0,
            sampled: false,
            component: None,
            failures,
        }
    }
    fn complete(self) -> bool {
        self.step
            == match self.kind {
                Hook::Tick => 3,
                Hook::Frame | Hook::Hud => 1,
                Hook::Other => 0,
            }
    }
}
impl Session {
    fn fail(&mut self, error: ProbeError) -> ProbeError {
        if self.error.is_none() {
            note_probe_fault(self.generation);
        }
        *self.error.get_or_insert(error)
    }
    fn check(&mut self) -> Result<(), ProbeError> {
        if OWNER.load(Ordering::Acquire) != self.generation || atlas_bench::active() {
            self.fail(ProbeError::Source);
        }
        self.error.map_or(Ok(()), Err)
    }
    fn record(&mut self, w: [u32; 12], now: impl FnOnce() -> Instant) -> Result<(), ProbeError> {
        if matches!(self.variant, Variant::A) || self.depth == 0 {
            return Err(ProbeError::Source);
        }
        let call = &mut self.stack[self.depth - 1];
        let window = self.stage == Stage::Window;
        let c = &mut self.counts;
        let complete = call.complete();
        match (w[0], call.kind, call.step) {
            (tag @ (1 | 2), _, _) if (1..=4).contains(&w[1]) => {
                let phase = (w[1] - 1) as u8;
                let active = &call.phases[..call.depth];
                let begin = tag == 1;
                if (begin && active.contains(&phase)) || (!begin && active.last() != Some(&phase)) {
                    return Err(ProbeError::Sequence);
                }
                if self.stage != Stage::Closed {
                    live::probe_at(
                        Some((self.run, call.component)),
                        begin,
                        PHASES[phase as usize],
                        now,
                    )
                    .map_err(|_| ProbeError::Source)?;
                }
                if begin {
                    call.phases[call.depth] = phase;
                    call.depth += 1;
                } else {
                    call.depth -= 1;
                    if window {
                        let pair = &mut c.pairs[call.kind as usize][phase as usize];
                        if call.seen & (1 << phase) == 0 {
                            increment(&mut pair.calls)?;
                            call.seen |= 1 << phase;
                        }
                        increment(&mut pair.replies)?;
                    }
                }
            }
            (10, Hook::Tick, 0) => call.step = 1,
            (3, Hook::Tick, 1) => {
                let mask = if matches!(self.variant, Variant::C) {
                    15
                } else {
                    0
                };
                if w[6] != 1 || w[7] != mask {
                    return Err(ProbeError::Settings);
                }
                if window {
                    c.auto = true;
                    c.radar_mask = w[7];
                    c.radar_calls = c
                        .radar_calls
                        .checked_add(u64::from(w[10]))
                        .ok_or(ProbeError::Overflow)?;
                    c.min_blips = if c.tick.replies == 0 {
                        w[11]
                    } else {
                        c.min_blips.min(w[11])
                    };
                    c.max_blips = c.max_blips.max(w[11]);
                    // Fail immediately on observations no later call can repair.
                    // An interrupted window never reaches validate().
                    if w[11] != self.expected || (matches!(self.variant, Variant::B) && w[10] != 0)
                    {
                        return Err(ProbeError::Radar);
                    }
                }
                call.step = 2;
            }
            (4, Hook::Tick, 2) => call.step = 3,
            (6, Hook::Frame, 0) if !window || w[1] == 0 => call.step = 1,
            (7, Hook::Hud, 0) => {
                if window {
                    if w[1] > self.expected {
                        return Err(ProbeError::Radar);
                    }
                    c.visible_peak = c.visible_peak.max(w[1]);
                }
                call.step = 1;
            }
            (9, Hook::Tick | Hook::Hud, _) => {
                if window {
                    if matches!(self.variant, Variant::B) || w[1] < 100 {
                        return Err(ProbeError::Radar);
                    }
                    increment(&mut c.queries)?;
                    c.min_entities = Some(c.min_entities.map_or(w[1], |n| n.min(w[1])));
                }
            }
            (12, _, _) => call.sampled = true,
            (5 | 8 | 11, _, _) => {}
            _ => return Err(ProbeError::Sequence),
        }
        if window
            && !complete
            && call.complete()
            && let Some(pair) = c.pair(call.kind)
        {
            increment(&mut pair.replies)?;
        }
        Ok(())
    }
    fn finish(&mut self, depth: usize, success: bool) -> Result<(), ProbeError> {
        if depth != self.depth {
            return Err(ProbeError::State);
        }
        self.depth -= 1;
        let call = self.stack[self.depth];
        if self.stage == Stage::Closed {
            return Ok(());
        }
        let dispatch_failed = !success || self.failures.get() != call.failures;
        if call.depth != 0 {
            // Unwind only this invocation's verified suffix. Never pop a
            // nested component or another caller's pair on a failed dispatch.
            for &phase in call.phases[..call.depth].iter().rev() {
                if live::probe_at(
                    Some((self.run, call.component)),
                    false,
                    PHASES[phase as usize],
                    Instant::now,
                )
                .is_err()
                {
                    break;
                }
            }
        }
        if dispatch_failed {
            return Err(ProbeError::Dispatch);
        }
        if call.depth != 0 {
            return Err(ProbeError::Sequence);
        }
        // Early returns while loading a world may produce no mandatory messages.
        if self.stage == Stage::Preparing && call.step == 0 {
            return Ok(());
        }
        if !call.complete() {
            return Err(ProbeError::Missing);
        }
        if call.kind == Hook::Tick {
            self.ready = true;
        }
        if self.stage == Stage::Window {
            if let Some(pair) = self.counts.pair(call.kind) {
                increment(&mut pair.calls)?;
            }
            let sampled = &mut self.counts.sampled[call.kind as usize];
            increment(&mut sampled.calls)?;
            if call.sampled {
                increment(&mut sampled.replies)?;
            }
        }
        Ok(())
    }
    fn validate(&self) -> Result<Counts, ProbeError> {
        let c = self.counts;
        if matches!(self.variant, Variant::A) {
            return Ok(c);
        }
        if [c.tick, c.frame, c.hud]
            .iter()
            .any(|p| p.calls == 0 || p.calls != p.replies)
        {
            return Err(ProbeError::Missing);
        }
        let radar = match self.variant {
            Variant::C => {
                c.queries > 0 && c.radar_calls > 0 && c.min_entities.is_some_and(|n| n >= 100)
            }
            _ => c.queries == 0 && c.radar_calls == 0,
        };
        if !radar || c.visible_peak != self.expected {
            return Err(ProbeError::Radar);
        }
        Ok(c)
    }
}
impl Counts {
    fn pair(&mut self, kind: Hook) -> Option<&mut Pair> {
        match kind {
            Hook::Tick => Some(&mut self.tick),
            Hook::Frame => Some(&mut self.frame),
            Hook::Hud => Some(&mut self.hud),
            Hook::Other => None,
        }
    }
}
fn increment(n: &mut u64) -> Result<(), ProbeError> {
    *n = n.checked_add(1).ok_or(ProbeError::Overflow)?;
    Ok(())
}

pub fn arm(run: RunId, variant: Variant, expected_blips: u32) -> Result<(), ProbeError> {
    if atlas_bench::active() || matches!(variant, Variant::C) != (expected_blips > 0) {
        return Err(ProbeError::Settings);
    }
    SESSION.with_borrow_mut(|slot| {
        if slot.as_ref().is_some_and(|s| s.stage != Stage::Closed) {
            return Err(ProbeError::State);
        }
        let failures = dispatch_failure_counter();
        let generation = NEXT.fetch_add(2, Ordering::Relaxed);
        let old = OWNER.load(Ordering::Acquire);
        if old != 0 && slot.as_ref().is_none_or(|s| s.generation != old & !1) {
            return Err(ProbeError::State);
        }
        OWNER
            .compare_exchange(old, generation, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| ProbeError::Source)?;
        FIRST_FAULT.store(generation, Ordering::Relaxed);
        *slot = Some(Session {
            run,
            generation,
            variant,
            expected: expected_blips,
            stage: Stage::Preparing,
            ready: matches!(variant, Variant::A),
            error: None,
            counts: Counts::default(),
            depth: 0,
            stack: [Call::new(Hook::Other, 0); 64],
            failures,
        });
        Ok(())
    })
}
fn with_run<T>(
    run: RunId,
    f: impl FnOnce(&mut Session) -> Result<T, ProbeError>,
) -> Result<T, ProbeError> {
    SESSION.with_borrow_mut(|slot| {
        f(slot
            .as_mut()
            .filter(|s| s.run == run && s.stage != Stage::Closed)
            .ok_or(ProbeError::State)?)
    })
}
/// Attach before handing the preallocated buffers to the two owners.
pub fn watch_losses(run: RunId, tracks: &mut Details) -> Result<(), ProbeError> {
    with_run(run, |s| {
        s.check()?;
        let signal = Some((&FIRST_FAULT, s.generation));
        tracks.main.loss_signal = signal;
        tracks.server.loss_signal = signal;
        Ok(())
    })
}

/// Keep the original probe error for protocol checks. The host also needs
/// to know whether a track had already lost a row at its first occurrence.
pub fn first_failure(run: RunId) -> Option<ProbeError> {
    with_run(run, |s| {
        s.check().map_err(|error| {
            if FIRST_FAULT.load(Ordering::Relaxed) == (s.generation | 1) {
                ProbeError::Overflow
            } else {
                error
            }
        })
    })
    .err()
}

pub fn ready(run: RunId) -> Result<bool, ProbeError> {
    with_run(run, |s| {
        s.check()?;
        Ok(s.ready)
    })
}
pub fn open(run: RunId) -> Result<(), ProbeError> {
    with_run(run, |s| {
        s.check()?;
        if !s.ready || s.stage != Stage::Preparing || s.depth != 0 {
            return Err(ProbeError::State);
        }
        s.stage = Stage::Window;
        s.counts = Counts::default();
        Ok(())
    })
}
pub fn close(run: RunId) -> Result<Counts, ProbeError> {
    with_run(run, |s| {
        let valid = s.stage == Stage::Window && s.depth == 0;
        s.stage = Stage::Closed;
        s.check()?;
        if !valid {
            return Err(ProbeError::State);
        }
        s.validate()
    })
}
pub fn abort(run: RunId) {
    let _ = with_run(run, |s| {
        s.stage = Stage::Closed;
        Ok(())
    });
}

#[doc(hidden)]
pub fn active() -> bool {
    OWNER.load(Ordering::Acquire) != 0
}
#[doc(hidden)]
pub fn owner() -> Option<(u64, Variant)> {
    SESSION.with_borrow(|slot| slot.as_ref().map(|s| (s.generation, s.variant)))
}
#[doc(hidden)]
pub fn reject_source() {
    if SESSION.with_borrow_mut(|slot| {
        if let Some(s) = slot {
            s.fail(ProbeError::Source);
            true
        } else {
            false
        }
    }) {
        return;
    }
    reject_foreign();
}
fn reject_foreign() {
    let generation = OWNER.load(Ordering::Acquire);
    if generation == 0 {
        return;
    }
    note_probe_fault(generation & !1);
    let _ = OWNER.compare_exchange(
        generation & !1,
        generation | 1,
        Ordering::AcqRel,
        Ordering::Acquire,
    );
}
pub fn observe(words: [u32; 12]) -> Result<(), ProbeError> {
    observe_with(words, Instant::now)
}

#[doc(hidden)]
pub fn observe_with(words: [u32; 12], now: impl FnOnce() -> Instant) -> Result<(), ProbeError> {
    SESSION.with_borrow_mut(|slot| {
        let Some(s) = slot else {
            reject_foreign();
            return Err(ProbeError::Source);
        };
        s.record(words, now).map_err(|e| s.fail(e))
    })
}

#[must_use]
pub struct CallGuard {
    level: Option<(u64, usize)>,
    thread: std::marker::PhantomData<Rc<()>>,
}
pub fn enter(kind: Hook) -> CallGuard {
    let level = SESSION.with_borrow_mut(|slot| {
        let Some(s) = slot else {
            reject_foreign();
            return None;
        };
        if matches!(s.variant, Variant::A) {
            s.fail(ProbeError::Source);
            return None;
        }
        if s.depth == s.stack.len() {
            s.fail(ProbeError::Overflow);
            return None;
        }
        let mut call = Call::new(kind, s.failures.get());
        if s.stage != Stage::Closed {
            let hook = match kind {
                Hook::Tick => Some("client_tick_post"),
                Hook::Frame => Some("render_frame_pre"),
                Hook::Hud => Some("render_gui_post"),
                Hook::Other => None,
            };
            match live::component_id(s.run, "world_atlas", hook) {
                Ok(component) => call.component = component,
                Err(_) => {
                    // Keep the failed call on the stack so its messages never
                    // advance a parent, even if it has no internal pairs.
                    s.fail(ProbeError::Source);
                }
            }
        }
        s.stack[s.depth] = call;
        s.depth += 1;
        Some((s.generation, s.depth))
    });
    CallGuard {
        level,
        thread: std::marker::PhantomData,
    }
}
impl CallGuard {
    pub fn finish(mut self, success: bool) {
        self.end(success)
    }
    fn end(&mut self, success: bool) {
        if let Some((generation, depth)) = self.level.take() {
            SESSION.with_borrow_mut(|slot| {
                if let Some(s) = slot
                    && s.generation == generation
                    && let Err(e) = s.finish(depth, success)
                {
                    s.fail(e);
                }
            })
        }
    }
}
impl Drop for CallGuard {
    fn drop(&mut self) {
        self.end(false)
    }
}
