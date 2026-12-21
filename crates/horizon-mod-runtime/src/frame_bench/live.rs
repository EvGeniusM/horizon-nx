//! All main-thread sources share the same stack, including during warm-up.
use super::{
    CaptureError,
    gpu::RunId,
    spans::{Edge, Lane, Limits, Phase, SpanMeta, Track, ZeroCalls},
    wire::Details,
};
use std::{
    cell::RefCell,
    marker::PhantomData,
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};

// Queued work can outlive a session, even when its run label is reused.
static NEXT_REQUEST: AtomicU64 = AtomicU64::new(1);

enum Link {
    None,
    Request,
    Wait(Option<u64>),
}

struct Main {
    run: RunId,
    origin: Instant,
    track: Track,
    next_id: u64,
    first_request: u64,
    components: Box<[Box<str>]>,
    sources: Option<SourceSummary>,
}

struct State {
    // Capture names can be reused while a guard from a previous run still lives.
    generation: u64,
    main: Option<Main>,
}

thread_local! {
    static STATE: RefCell<State> = const {
        RefCell::new(State { generation: 0, main: None })
    };
}

/// Convert an event or boundary from the session epoch, truncating only once.
pub fn at_us(origin: Instant, now: Instant) -> Result<u64, CaptureError> {
    let elapsed = now
        .checked_duration_since(origin)
        .ok_or(CaptureError::TimeReversed)?;
    u64::try_from(elapsed.as_micros()).map_err(|_| CaptureError::Overflow)
}

fn install(run: RunId, origin: Instant, main: &mut Track) -> Result<(), CaptureError> {
    STATE.with_borrow_mut(|state| {
        if state.main.is_some()
            || main.lane != Lane::Main
            || main.start_us.is_some()
            || main.timed_out
        {
            return Err(CaptureError::InvalidState);
        }
        state.generation = state
            .generation
            .checked_add(1)
            .ok_or(CaptureError::Overflow)?;
        let empty = Track::new(
            Lane::Main,
            Limits {
                spans: 0,
                depth: 0,
                transition: 0,
            },
        );
        state.main = Some(Main {
            run,
            origin,
            track: std::mem::replace(main, empty),
            next_id: 1,
            first_request: NEXT_REQUEST.load(Ordering::Relaxed),
            components: Box::default(),
            sources: Some(SourceSummary {
                hooks: Vec::with_capacity(HOOKS),
                sources: Vec::with_capacity(SOURCES),
            }),
        });
        Ok(())
    })
}

pub fn arm(run: RunId, origin: Instant, mut main: Track) -> Result<(), CaptureError> {
    install(run, origin, &mut main)
}

impl Details {
    /// Move the preallocated buffers to their owner. Restore `main` with `take` before export.
    pub fn arm_main(&mut self, run: RunId, origin: Instant) -> Result<(), CaptureError> {
        install(run, origin, &mut self.main)
    }
}

pub fn edge(run: RunId, edge: Edge, at_us: u64) -> Result<(), CaptureError> {
    STATE.with_borrow_mut(|state| {
        let main = state
            .main
            .as_mut()
            .filter(|m| m.run == run)
            .ok_or(CaptureError::InvalidState)?;
        main.track.begin_transition()?;
        main.track.publish(edge, at_us)
    })
}

/// Hot-path loss count while the main track is outside Capture.
pub fn lost(run: RunId) -> Option<u64> {
    STATE.with_borrow(|state| {
        state
            .main
            .as_ref()
            .filter(|main| main.run == run)
            .map(|main| main.track.lost())
    })
}

pub fn take(run: RunId) -> Result<Track, CaptureError> {
    STATE.with_borrow_mut(|state| {
        state
            .main
            .take_if(|m| m.run == run)
            .map(|m| m.track)
            .ok_or(CaptureError::InvalidState)
    })
}

const HOOKS: usize = 256;
const SOURCES: usize = 1024;

/// Main-thread sources in the measured window. Component and hook IDs are one-based.
pub struct Source {
    pub phase: Phase,
    pub mod_id: Option<u32>,
    pub hook_id: Option<u32>,
    pub starts: u64,
    pub zero_us: u64,
    pub clipped_start: u64,
    pub rows: u64,
    short: ZeroCalls,
}

pub struct SourceSummary {
    hooks: Vec<&'static str>,
    pub sources: Vec<Source>,
}

impl SourceSummary {
    /// Warm-up may have assigned IDs that never occurred in the window.
    pub fn hook_names(&self) -> impl Iterator<Item = (u32, &'static str)> + '_ {
        self.hooks.iter().enumerate().filter_map(|(i, &name)| {
            let id = (i + 1) as u32;
            self.sources
                .iter()
                .any(|s| s.hook_id == Some(id))
                .then_some((id, name))
        })
    }

    pub fn reserved_bytes(&self) -> usize {
        self.hooks.capacity() * size_of::<&str>() + self.sources.capacity() * size_of::<Source>()
    }

    fn hook(&mut self, name: &'static str) -> Result<u32, CaptureError> {
        if let Some(i) = self.hooks.iter().position(|&n| n == name) {
            return Ok((i + 1) as u32);
        }
        if name.is_empty() {
            return Err(CaptureError::InvalidState);
        }
        if self.hooks.len() == HOOKS {
            return Err(CaptureError::Overflow);
        }
        self.hooks.push(name);
        Ok(self.hooks.len() as u32)
    }

    fn source(&mut self, meta: SpanMeta) -> Result<&mut Source, CaptureError> {
        let index = self.sources.iter().position(|s| {
            (s.phase, s.mod_id, s.hook_id) == (meta.phase, meta.mod_id, meta.hook_id)
        });
        if let Some(index) = index {
            return Ok(&mut self.sources[index]);
        }
        if self.sources.len() == SOURCES {
            return Err(CaptureError::Overflow);
        }
        self.sources.push(Source {
            phase: meta.phase,
            mod_id: meta.mod_id,
            hook_id: meta.hook_id,
            starts: 0,
            zero_us: 0,
            clipped_start: 0,
            rows: 0,
            short: ZeroCalls::default(),
        });
        Ok(self.sources.last_mut().unwrap())
    }
}

/// Maximum preallocated storage, before installing a main owner.
pub const fn storage_bytes(detailed: bool) -> usize {
    size_of::<RefCell<State>>()
        + size_of::<AtomicU64>()
        + if detailed {
            HOOKS * size_of::<&str>() + SOURCES * size_of::<Source>() + 3 * size_of::<Box<str>>()
        } else {
            0
        }
}

/// TLS and live source buffers, excluding the track's already budgeted storage.
pub fn reserved_bytes() -> usize {
    size_of::<RefCell<State>>()
        + STATE.with_borrow(|state| {
            state.main.as_ref().map_or(0, |m| {
                size_of_val(&*m.components)
                    + m.components.iter().map(|id| id.len()).sum::<usize>()
                    + m.sources.as_ref().map_or(0, SourceSummary::reserved_bytes)
            })
        })
}

pub fn register_components(ids: &[&str]) -> Result<(), CaptureError> {
    STATE.with_borrow_mut(|state| {
        let main = state.main.as_mut().ok_or(CaptureError::InvalidState)?;
        if main.track.start_us.is_some()
            || !main.components.is_empty()
            || ids.is_empty()
            || ids.len() > u32::MAX as usize
            || ids[0].is_empty()
            || ids.windows(2).any(|p| p[0] >= p[1])
        {
            main.track.invalidate();
            return Err(CaptureError::InvalidState);
        }
        main.components = ids.iter().map(|&id| Box::<str>::from(id)).collect();
        Ok(())
    })
}

/// Positive rows already carry their source and exact clipping flags. Count
/// them once after closing, alongside the short calls that have no CSV row.
pub fn take_sources(run: RunId) -> Result<SourceSummary, CaptureError> {
    STATE.with_borrow_mut(|state| {
        let main = state
            .main
            .as_mut()
            .filter(|m| m.run == run && m.track.complete())
            .ok_or(CaptureError::InvalidState)?;
        let mut summary = main.sources.take().ok_or(CaptureError::InvalidState)?;
        for span in main.track.spans() {
            let source = summary.source(span.meta)?;
            source.rows += 1;
            source.clipped_start += u64::from(span.clipped_start);
        }
        for source in &mut summary.sources {
            source.zero_us = source.short.count(main.track.start_us, main.track.end_us);
            if source.mod_id.is_none()
                && (source.phase == Phase::ModCall || probe_phase(source.phase))
                && (source.rows > 0 || source.zero_us > 0)
            {
                return Err(CaptureError::InvalidState);
            }
            source.starts = source.rows - source.clipped_start + source.zero_us;
        }
        summary.sources.retain(|s| s.rows + s.zero_us != 0);
        Ok(summary)
    })
}

impl Main {
    fn timestamp(&mut self, now: Instant) -> Option<u64> {
        match at_us(self.origin, now) {
            Ok(us) => Some(us),
            Err(_) => {
                self.track.invalidate();
                None
            }
        }
    }

    fn enter(
        &mut self,
        phase: Phase,
        owner: Option<(u32, Option<u32>)>,
        link: Link,
        now: impl FnOnce() -> Instant,
    ) -> Option<u64> {
        if self.track.end_us.is_some() {
            return None;
        }
        let id = self.next_id;
        if phase == Phase::ServerTick || id >= 1 << 63 {
            self.track.invalidate();
            return None;
        }
        let start = self.timestamp(now())?;
        self.next_id += 1;
        let mut meta = SpanMeta::new(id, phase);
        // Each iteration is its own tick, including multiple steps in one frame.
        meta.tick_id = if phase == Phase::Tick {
            Some(id)
        } else {
            self.track
                .active()
                .last()
                .and_then(|span| span.meta.tick_id)
        };
        meta.request_id = match link {
            Link::Request if self.track.start_us.is_some() => {
                Some(NEXT_REQUEST.fetch_add(1, Ordering::Relaxed))
            }
            Link::Wait(token) => token.filter(|&request| request >= self.first_request),
            _ => None,
        };
        if let Some((module, hook)) = owner {
            meta.mod_id = Some(module);
            meta.hook_id = hook;
        }
        self.track.enter(start, meta).ok()?;
        Some(id)
    }

    fn leave(&mut self, id: u64, end: u64) -> Result<(), CaptureError> {
        let short = self
            .track
            .active()
            .last()
            .filter(|s| s.start_us == end && self.track.end_us.is_none())
            .map(|s| s.meta);
        self.track.leave(id, end)?;
        if let Some(meta) = short {
            let sources = self.sources.as_mut().ok_or(CaptureError::InvalidState)?;
            let source = sources
                .source(meta)
                .inspect_err(|_| self.track.invalidate())?;
            source
                .short
                .record(end, self.track.start_us, self.track.end_us);
        }
        Ok(())
    }
}

pub fn component(id: &'static str, hook: Option<&'static str>) -> Guard {
    component_with(id, hook, Instant::now)
}

#[doc(hidden)]
pub fn component_with(
    id: &'static str,
    hook: Option<&'static str>,
    now: impl FnOnce() -> Instant,
) -> Guard {
    STATE.with_borrow_mut(|state| Guard {
        generation: state.generation,
        id: state
            .main
            .as_mut()
            .filter(|m| m.track.end_us.is_none())
            .and_then(|main| {
                let Ok(index) = main
                    .components
                    .binary_search_by(|name| name.as_ref().cmp(id))
                else {
                    main.track.invalidate();
                    return None;
                };
                let sources = main.sources.as_mut()?;
                let Ok(hook) = hook.map(|name| sources.hook(name)).transpose() else {
                    main.track.invalidate();
                    return None;
                };
                main.enter(
                    Phase::ModCall,
                    Some(((index + 1) as u32, hook)),
                    Link::None,
                    now,
                )
            }),
        owner: PhantomData,
    })
}

fn probe_phase(phase: Phase) -> bool {
    matches!(
        phase,
        Phase::Scan | Phase::Save | Phase::RadarTick | Phase::DrawBlips
    )
}

/// Capture the enclosing dispatch once per invocation. Other exports can
/// legitimately have no dispatch, but their pairs still need an owner.
pub(crate) fn component_id(
    run: RunId,
    id: &str,
    hook: Option<&str>,
) -> Result<Option<u64>, CaptureError> {
    STATE.with_borrow(|state| {
        let Some(main) = state.main.as_ref().filter(|m| m.track.end_us.is_none()) else {
            return Ok(None);
        };
        let dispatch = main.track.active().last().map(|s| s.meta).filter(|meta| {
            main.run == run
                && meta.phase == Phase::ModCall
                && meta
                    .mod_id
                    .is_some_and(|module| main.components[module as usize - 1].as_ref() == id)
        });
        if let Some(expected) = hook {
            let name = dispatch
                .and_then(|m| m.hook_id)
                .and_then(|index| main.sources.as_ref()?.hooks.get(index as usize - 1));
            if name.copied() != Some(expected) {
                return Err(CaptureError::InvalidState);
            }
        }
        Ok(dispatch.map(|meta| meta.id))
    })
}

pub fn probe_edge(begin: bool, phase: Phase) -> Result<(), CaptureError> {
    probe_at(None, begin, phase, Instant::now)
}

pub(crate) fn probe_at(
    owner: Option<(RunId, Option<u64>)>,
    begin: bool,
    phase: Phase,
    now: impl FnOnce() -> Instant,
) -> Result<(), CaptureError> {
    STATE.with_borrow_mut(|state| {
        let Some(main) = state.main.as_mut().filter(|m| m.track.end_us.is_none()) else {
            return Ok(());
        };
        let stack = main.track.active();
        let Some(index) = stack.iter().rposition(|s| !probe_phase(s.meta.phase)) else {
            main.track.invalidate();
            return Err(CaptureError::InvalidState);
        };
        let meta = stack[index].meta;
        let probes = &stack[index + 1..];
        let top = stack.last().unwrap().meta;
        if !probe_phase(phase)
            || meta.phase != Phase::ModCall
            || meta.mod_id.is_none()
            || owner.is_some_and(|o| o != (main.run, Some(meta.id)))
            || probes.iter().any(|s| {
                s.meta.mod_id != meta.mod_id
                    || s.meta.hook_id != meta.hook_id
                    || (begin && s.meta.phase == phase)
            })
            || (!begin && top.phase != phase)
        {
            main.track.invalidate();
            return Err(CaptureError::InvalidState);
        }
        if begin {
            main.enter(
                phase,
                meta.mod_id.map(|id| (id, meta.hook_id)),
                Link::None,
                now,
            )
            .map(|_| ())
            .ok_or(CaptureError::Overflow)
        } else {
            let end = main.timestamp(now()).ok_or(CaptureError::TimeReversed)?;
            main.leave(top.id, end)
        }
    })
}

/// A guard never carries a borrow across measured code and can only leave on its owner thread.
#[must_use]
pub struct Guard {
    generation: u64,
    id: Option<u64>,
    owner: PhantomData<*const ()>,
}

pub fn scope(phase: Phase) -> Guard {
    scope_with(phase, Instant::now)
}

/// Injectable clock for deterministic event sequences.
#[doc(hidden)]
pub fn scope_with(phase: Phase, now: impl FnOnce() -> Instant) -> Guard {
    let link = if phase == Phase::Submit {
        Link::Request
    } else {
        Link::None
    };
    linked_scope(phase, link, now)
}

/// Only a real request for a reply gets an ID, not ordinary packet processing.
pub fn server_request() -> Guard {
    linked_scope(Phase::Packets, Link::Request, Instant::now)
}

/// Pass only the token returned by the corresponding submission.
pub fn wait(phase: Phase, request: Option<u64>) -> Guard {
    linked_scope(phase, Link::Wait(request), Instant::now)
}

fn linked_scope(phase: Phase, link: Link, now: impl FnOnce() -> Instant) -> Guard {
    STATE.with_borrow_mut(|state| Guard {
        generation: state.generation,
        id: state
            .main
            .as_mut()
            .and_then(|main| main.enter(phase, None, link, now)),
        owner: PhantomData,
    })
}

/// Actual clock samples, including equal timestamps and a full output buffer.
/// Only a committed row can be referenced by a check or a subsequent wait.
pub struct Completion {
    pub start_us: u64,
    pub end_us: u64,
    pub span_id: Option<u64>,
    pub request_id: Option<u64>,
}

impl Guard {
    pub fn id(&self) -> Option<u64> {
        self.id
    }

    #[doc(hidden)]
    pub fn finish_with(mut self, now: impl FnOnce() -> Instant) {
        self.leave(now);
    }

    /// Reuse an entry timestamp (e.g. control polling) without another clock read.
    pub fn start_us(&self) -> Option<u64> {
        let id = self.id?;
        STATE.with_borrow(|state| {
            if self.generation != state.generation {
                return None;
            }
            state
                .main
                .as_ref()?
                .track
                .active()
                .iter()
                .rev()
                .find(|s| s.meta.id == id)
                .map(|s| s.start_us)
        })
    }

    pub fn finish_submission(self) -> Option<u64> {
        self.finish_recorded_with(Instant::now)?.request_id
    }

    pub fn finish_recorded_with(mut self, now: impl FnOnce() -> Instant) -> Option<Completion> {
        let id = self.id.take()?;
        STATE.with_borrow_mut(|state| {
            if state.generation != self.generation {
                return None;
            }
            let main = state.main.as_mut()?;
            let end_us = main.timestamp(now())?;
            let active = main.track.active().last().copied();
            let rows = main.track.spans().len();
            let recorded = main.leave(id, end_us).is_ok() && main.track.spans().len() > rows;
            let span = active.filter(|s| s.meta.id == id)?;
            Some(Completion {
                start_us: span.start_us,
                end_us,
                span_id: recorded.then_some(id),
                request_id: span.meta.request_id.filter(|_| recorded),
            })
        })
    }

    fn leave(&mut self, now: impl FnOnce() -> Instant) {
        let Some(id) = self.id.take() else { return };
        STATE.with_borrow_mut(|state| {
            if state.generation == self.generation
                && let Some(main) = state.main.as_mut()
                && let Some(end) = main.timestamp(now())
            {
                // Track records both loss and invalid nesting for finalization.
                let _ = main.leave(id, end);
            }
        });
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.leave(Instant::now);
    }
}
