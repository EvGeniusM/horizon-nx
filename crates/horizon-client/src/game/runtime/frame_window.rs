// game-module-cfg: any(test, target_os = "horizon")
//! One performance recording. All times use the scenario's monotonic epoch.
use horizon_mod_runtime::frame_bench::{
    Boundary, CaptureError, Draw, Mode, Outcome,
    cpu::{CpuConfig, Sample, Source},
    spans::Limits,
    wire::{self, Capacities, Capture, Check, CheckSource, Metadata, Reason},
};
use std::io::{self, Write};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Edge {
    Waiting,
    CheckBeforeOpen,
    Opened,
    Advanced,
    Closed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    ServerReady,
    ClientReady,
    StartWarmup,
    Warming(u64),
    BeforeOpen,
    Armed,
    Recording(u64),
    FinalClient,
    FinalServer,
    Done,
}

const EMPTY: Outcome = Outcome {
    draw: Draw::Skipped,
    ticks: 0,
    flags: 0,
};
const NONE: Limits = Limits {
    spans: 0,
    depth: 0,
    transition: 0,
};
pub(super) const WRITE_BUFFER_BYTES: usize = 8192;

pub(super) struct FrameWindow {
    capture: Capture,
    phase: Phase,
    warmup_us: u64,
    duration_us: u64,
    last_us: u64,
    outcome: Outcome,
}

impl FrameWindow {
    pub(super) fn new(meta: Metadata, smoke: bool) -> Self {
        let capture = Capture::new(
            meta,
            Mode::Performance,
            CpuConfig {
                thread_id: 0,
                source: Source::ThreadTicks,
                freq_hz: 0,
                epsilon_us: 0,
            },
            Capacities {
                frames: 4096,
                main: NONE,
                server: NONE,
                gpu: 0,
                checks: 5,
            },
        );
        let this = Self {
            capture,
            phase: Phase::ServerReady,
            warmup_us: if smoke { 5_000_000 } else { 15_000_000 },
            duration_us: if smoke { 6_000_000 } else { 30_000_000 },
            last_us: 0,
            outcome: EMPTY,
        };
        assert!(this.reserved_bytes() <= 1024 * 1024);
        this
    }

    pub(super) fn reserved_bytes(&self) -> usize {
        // A v3 route contains 106 fixed commands, each under 256 bytes.
        // Allow two slots per command, all IDs, paths and three lists of
        // component descriptors. Dynamic text is accounted separately.
        const ROUTE: usize = 106 * (256 + 2 * size_of::<String>()) + 100 * size_of::<u32>();
        const DESCRIPTORS: usize = 3 * 3 * size_of::<super::frame_evidence::Component>();
        const PATHS: usize = 8 * 4096;
        // Fixed JSON fields, map nodes and verification buffers, excluding
        // the component strings themselves.
        const EXPORT: usize = 64 * 1024;
        self.capture.reserved_bytes()
            + self.capture.export_index_bytes()
            + size_of::<super::frame_session::Session>()
            - size_of::<Capture>()
            + horizon_mod_runtime::frame_probes::RESERVED_BYTES
            + WRITE_BUFFER_BYTES
            + ROUTE
            + DESCRIPTORS
            + PATHS
            + EXPORT
    }

    pub(super) fn component_budget(&self) -> usize {
        // Manifest, expected, observed, registry and JSON values. Escaping
        // can cost six bytes per byte, Vec can double and readback adds
        // another copy. Round the total up to 24 bytes per input byte.
        (1024 * 1024 - self.reserved_bytes()) / 24
    }

    pub(super) fn interrupted_at(&self) -> Option<u64> {
        // Recording only accepts boundaries. No later ready check can
        // replace the last accepted timestamp until after Closed.
        matches!(self.phase, Phase::Recording(_)).then_some(self.last_us)
    }

    pub(super) fn check(&mut self, check: Check) -> Result<(), CaptureError> {
        let Check::Ready {
            source,
            at_us,
            flags: 0,
            ..
        } = check
        else {
            return Err(CaptureError::InvalidState);
        };
        if at_us < self.last_us {
            return Err(CaptureError::TimeReversed);
        }
        let next = match (self.phase, source) {
            (Phase::ServerReady, CheckSource::Server) => Phase::ClientReady,
            (Phase::ClientReady, CheckSource::Client) => Phase::StartWarmup,
            (Phase::BeforeOpen, CheckSource::Client) => Phase::Armed,
            (Phase::FinalClient, CheckSource::Client) => Phase::FinalServer,
            (Phase::FinalServer, CheckSource::Server) => Phase::Done,
            _ => return Err(CaptureError::InvalidState),
        };
        self.capture.check(check)?;
        self.phase = next;
        self.last_us = at_us;
        Ok(())
    }

    pub(super) fn boundary(&mut self, at_us: u64) -> Result<Edge, CaptureError> {
        if at_us < self.last_us {
            return Err(CaptureError::TimeReversed);
        }
        self.last_us = at_us;
        let now = Boundary {
            at_us,
            cpu: Sample::Disabled,
        };
        match self.phase {
            Phase::StartWarmup => self.phase = Phase::Warming(at_us),
            Phase::Warming(start) if at_us - start >= self.warmup_us => {
                self.phase = Phase::BeforeOpen;
                return Ok(Edge::CheckBeforeOpen);
            }
            Phase::Armed => {
                if self.outcome.flags != 0 {
                    return Err(CaptureError::InvalidState);
                }
                self.capture.clock.open(now)?;
                self.phase = Phase::Recording(at_us);
                self.outcome = EMPTY;
                return Ok(Edge::Opened);
            }
            Phase::Recording(start) => {
                let closing = at_us - start >= self.duration_us;
                let result = if closing {
                    self.capture.clock.close(now, self.outcome)
                } else {
                    self.capture.clock.advance(now, self.outcome)
                };
                // A dropped row consumes its boundary too. The footer tracks every loss.
                if let Err(error) = result
                    && error != CaptureError::Overflow
                {
                    return Err(error);
                }
                self.outcome = EMPTY;
                if closing {
                    self.phase = Phase::FinalClient;
                    return Ok(Edge::Closed);
                }
                return Ok(Edge::Advanced);
            }
            _ => {}
        }
        Ok(Edge::Waiting)
    }

    pub(super) fn tick(&mut self) {
        if matches!(self.phase, Phase::Recording(_)) {
            self.outcome.ticks += 1;
        }
    }

    pub(super) fn draw(&mut self, draw: Draw) {
        self.outcome.draw = draw;
    }

    pub(super) fn exclude(&mut self, flags: u32) {
        if matches!(
            self.phase,
            Phase::StartWarmup
                | Phase::Warming(_)
                | Phase::BeforeOpen
                | Phase::Armed
                | Phase::Recording(_)
        ) {
            self.outcome.flags |= flags;
        }
    }

    /// The session may still export a failed run, but must not mark it successful.
    pub(super) fn overflowed(&self) -> bool {
        self.capture
            .view()
            .is_ok_and(|view| view.footer.reason == Reason::Overflow)
    }

    pub(super) fn write(&self, out: &mut impl Write, reason: Reason) -> io::Result<()> {
        if reason == Reason::Complete && self.phase != Phase::Done {
            return Err(io::Error::other("missing final farm checks"));
        }
        let mut view = self
            .capture
            .view()
            .map_err(|_| io::Error::other("frame window never opened"))?;
        if view.footer.reason != Reason::Overflow
            && matches!(reason, Reason::Timeout | Reason::Incomplete)
        {
            view.footer.reason = reason;
        }
        wire::write_v1(out, view)
    }
}
