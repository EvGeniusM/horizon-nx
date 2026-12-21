//! All main-thread sources share the same stack, including during warm-up.
use super::{
    CaptureError,
    gpu::RunId,
    spans::{Edge, Lane, Limits, Phase, SpanMeta, Track},
    wire::Details,
};
use std::{cell::RefCell, marker::PhantomData, time::Instant};

struct Main {
    run: RunId,
    origin: Instant,
    track: Track,
    next_id: u64,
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

pub fn take(run: RunId) -> Result<Track, CaptureError> {
    STATE.with_borrow_mut(|state| {
        state
            .main
            .take_if(|m| m.run == run)
            .map(|m| m.track)
            .ok_or(CaptureError::InvalidState)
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

    fn enter(&mut self, phase: Phase, now: impl FnOnce() -> Instant) -> Option<u64> {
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
        self.track.enter(start, SpanMeta::new(id, phase)).ok()?;
        Some(id)
    }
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
    STATE.with_borrow_mut(|state| Guard {
        generation: state.generation,
        id: state.main.as_mut().and_then(|main| main.enter(phase, now)),
        owner: PhantomData,
    })
}

impl Guard {
    pub fn id(&self) -> Option<u64> {
        self.id
    }

    #[doc(hidden)]
    pub fn finish_with(mut self, now: impl FnOnce() -> Instant) {
        self.leave(now);
    }

    fn leave(&mut self, now: impl FnOnce() -> Instant) {
        let Some(id) = self.id.take() else { return };
        STATE.with_borrow_mut(|state| {
            if state.generation == self.generation
                && let Some(main) = state.main.as_mut()
                && let Some(end) = main.timestamp(now())
            {
                // Track records both loss and invalid nesting for finalization.
                let _ = main.track.leave(id, end);
            }
        });
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.leave(Instant::now);
    }
}
