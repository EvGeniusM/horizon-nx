// game-module-cfg: any(test, target_os = "horizon")
//! One recording. All times use the scenario's monotonic epoch.
use horizon_mod_runtime::frame_bench::{
    Boundary, CaptureError, Draw, Mode, Outcome,
    cpu::{CpuConfig, Source},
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
const EXPORT_TEXT_FACTOR: usize = 24;

/// Calculated storage reservations, separate from the process arena peak.
#[derive(serde::Serialize)]
pub(super) struct MemoryBudget {
    component_bytes: usize,
    component_limit_bytes: usize,
    recording_bytes: usize,
    recording_limit_bytes: usize,
    export_bytes: usize,
    export_limit_bytes: usize,
    storage_limit_bytes: usize,
    heap: super::frame_evidence::HeapEvidence,
}
// 24 measured offscreen frames plus a reserve for event-loop and probe work.
// The PC reader checks this capacity before accepting a detailed trace.
pub(super) const MAIN_SPANS: usize = 176_000;

pub(super) struct FrameWindow {
    pub(super) capture: Capture,
    pub(super) mode: Mode,
    pub(super) smoke: bool,
    capture_bytes: usize,
    index_bytes: usize,
    phase: Phase,
    warmup_us: u64,
    duration_us: u64,
    last_us: u64,
    outcome: Outcome,
}

impl FrameWindow {
    pub(super) fn new(meta: Metadata, smoke: bool, mode: Mode) -> Self {
        let detailed = mode != Mode::Performance;
        let capture = Capture::live(
            meta,
            mode,
            CpuConfig {
                thread_id: 0,
                source: Source::Unavailable,
                freq_hz: 0,
                epsilon_us: 0,
            },
            Capacities {
                frames: 4096,
                main: if detailed {
                    Limits {
                        spans: MAIN_SPANS,
                        depth: 64,
                        transition: 128,
                    }
                } else {
                    NONE
                },
                server: if detailed {
                    Limits {
                        spans: 2048,
                        depth: 16,
                        transition: 128,
                    }
                } else {
                    NONE
                },
                gpu: if detailed { 4096 } else { 0 },
                checks: if mode == Mode::Diagnostics && !smoke {
                    7
                } else {
                    5
                },
            },
        );
        // The two tracks leave Capture until their owners return them.
        let this = Self {
            capture_bytes: capture.reserved_bytes(),
            index_bytes: capture.export_index_bytes(),
            capture,
            mode,
            smoke,
            phase: Phase::ServerReady,
            warmup_us: if smoke { 5_000_000 } else { 15_000_000 },
            duration_us: if smoke { 6_000_000 } else { 30_000_000 },
            last_us: 0,
            outcome: EMPTY,
        };
        assert!(this.reserved_bytes() <= this.limit());
        this
    }

    fn limit(&self) -> usize {
        if self.mode == Mode::Performance {
            1 << 20
        } else {
            8 << 20
        }
    }

    pub(super) fn recording_bytes(&self) -> usize {
        use super::{
            Renderer,
            frame_cpu::Observation,
            frame_server::{ServerLink, ServerSlot},
        };
        use horizon_mod_runtime::frame_bench::live;
        let detailed = self.mode != Mode::Performance;
        // A v3 route contains 106 fixed commands, each under 256 bytes.
        // Allow two slots per command, all IDs, paths and three lists of
        // component descriptors. Dynamic text is accounted separately.
        const ROUTE: usize = 106 * (256 + 2 * size_of::<String>()) + 100 * size_of::<u32>();
        const DESCRIPTORS: usize = 3 * 3 * size_of::<super::frame_evidence::Component>();
        const PATHS: usize = 8 * 4096;
        let owners = if detailed {
            ServerLink::OWNER_BYTES + ServerLink::CHANNEL_RESERVE + 36 * size_of::<Observation>()
        } else {
            0
        };
        // One main TLS, request counters, one renderer and one integrated owner.
        // Component names share the dynamic text allowance below.
        self.capture_bytes + size_of::<super::frame_session::Session>() - size_of::<Capture>()
            + horizon_mod_runtime::frame_probes::RESERVED_BYTES
            + live::storage_bytes(detailed)
            + size_of::<ServerSlot>()
            + Renderer::frame_gpu_bytes()
            + 2 * size_of::<u64>()
            + owners
            + ROUTE
            + DESCRIPTORS
            + PATHS
    }

    pub(super) fn reserved_bytes(&self) -> usize {
        // CSV releases the sort index before JSON. Source and hook tables stream
        // directly to the file. Reserve space for fixed JSON nodes, calibration,
        // verification, allocator overhead and temporary copies.
        let json = if self.mode == Mode::Performance {
            64 << 10
        } else {
            192 << 10
        };
        self.recording_bytes() + WRITE_BUFFER_BYTES + self.index_bytes.max(json) + (16 << 10)
    }

    pub(super) fn memory_budget(
        &self,
        component_bytes: usize,
        heap: super::frame_evidence::HeapEvidence,
    ) -> MemoryBudget {
        // Four resident sets: manifest, registry, expected and observed.
        // Export also reserves temporary copies and escaped text.
        let component_limit_bytes = self.component_budget();
        let recording = self.recording_bytes();
        let export = self.reserved_bytes();
        MemoryBudget {
            component_bytes,
            component_limit_bytes,
            recording_bytes: recording + 4 * component_bytes,
            recording_limit_bytes: recording + 4 * component_limit_bytes,
            export_bytes: export + EXPORT_TEXT_FACTOR * component_bytes,
            export_limit_bytes: export + EXPORT_TEXT_FACTOR * component_limit_bytes,
            storage_limit_bytes: self.limit(),
            heap,
        }
    }

    pub(super) fn component_budget(&self) -> usize {
        // Manifest, expected, observed, registry and JSON values. Escaping
        // can cost six bytes per byte, Vec can double and readback adds
        // another copy. Round the total up to 24 bytes per input byte.
        (self.limit() - self.reserved_bytes()) / EXPORT_TEXT_FACTOR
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

    pub(super) fn needs_sample(&self) -> bool {
        self.mode != Mode::Performance && matches!(self.phase, Phase::Armed | Phase::Recording(_))
    }

    pub(super) fn boundary(&mut self, now: Boundary) -> Result<Edge, CaptureError> {
        let at_us = now.at_us;
        if at_us < self.last_us {
            return Err(CaptureError::TimeReversed);
        }
        // Failed boundaries must not extend an interrupted interval.
        match self.phase {
            Phase::StartWarmup => self.phase = Phase::Warming(at_us),
            Phase::Warming(start) if at_us - start >= self.warmup_us => {
                self.last_us = at_us;
                self.phase = Phase::BeforeOpen;
                return Ok(Edge::CheckBeforeOpen);
            }
            Phase::Armed => {
                if self.outcome.flags != 0 {
                    return Err(CaptureError::InvalidState);
                }
                self.capture.clock.open(now)?;
                self.last_us = at_us;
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
                self.last_us = at_us;
                self.outcome = EMPTY;
                if closing {
                    self.phase = Phase::FinalClient;
                    return Ok(Edge::Closed);
                }
                return Ok(Edge::Advanced);
            }
            _ => {}
        }
        self.last_us = at_us;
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
        self.capture.has_losses()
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

#[cfg(test)]
impl FrameWindow {
    pub(super) fn stop_after_current_test(&mut self) {
        self.duration_us = 0;
    }
}
