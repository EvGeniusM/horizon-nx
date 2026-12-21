//! ASCII nx-frame-v1. Host times and durations are integer microseconds.
use super::{gpu::*, spans::*, *};
use std::io::{self, Write};
#[derive(Clone, Copy, Debug)]
pub enum Variant {
    A,
    B,
    C,
}
pub struct Metadata {
    pub run_id: RunId,
    pub variant: Variant,
    pub probes: u32,
    pub manifest_sha256: [u8; 32],
}
#[derive(Clone, Copy, Debug)]
pub struct Capacities {
    pub frames: usize,
    pub main: Limits,
    pub server: Limits,
    pub gpu: usize,
    pub checks: usize,
}
#[derive(Clone, Copy, Debug)]
pub enum CheckSource {
    Client,
    Server,
}
#[derive(Clone, Copy, Debug)]
pub enum Check {
    Ready {
        at_us: u64,
        pose: [f64; 5],
        cramming: u32,
        summoned: u32,
        population: u32,
        flags: u32,
        source: CheckSource,
    },
    Snapshot {
        at_us: u64,
        span_id: u64,
        ordinal: u32,
        ok: bool,
    },
}
pub struct Details {
    pub main: Track,
    pub server: Track,
    pub gpu: GpuLedger,
}
pub struct Capture {
    pub clock: FrameClock,
    pub details: Option<Details>,
    meta: Metadata,
    caps: Capacities,
    checks: Buffer<Check>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    Complete,
    Overflow,
    Incomplete,
    Timeout,
}
#[derive(Debug, Clone, Copy)]
pub struct Footer {
    pub frames: usize,
    pub spans: usize,
    pub gpus: usize,
    pub checks: usize,
    pub lost_frames: u64,
    pub lost_main: u64,
    pub lost_server: u64,
    pub lost_gpu: u64,
    pub lost_checks: u64,
    pub reason: Reason,
}
#[derive(Clone, Copy)]
pub struct TraceView<'a> {
    capture: &'a Capture,
    pub footer: Footer,
    start: u64,
    end: u64,
}
impl Capture {
    pub fn new(meta: Metadata, mode: Mode, cpu: CpuConfig, caps: Capacities) -> Self {
        Self::allocate(meta, mode, cpu, caps, false)
    }

    /// Compact only the live main track. General captures retain full-width fields.
    pub fn live(meta: Metadata, mode: Mode, cpu: CpuConfig, caps: Capacities) -> Self {
        Self::allocate(meta, mode, cpu, caps, true)
    }

    fn allocate(
        meta: Metadata,
        mode: Mode,
        cpu: CpuConfig,
        mut caps: Capacities,
        live: bool,
    ) -> Self {
        if mode == Mode::Performance {
            caps.main = Limits {
                spans: 0,
                depth: 0,
                transition: 0,
            };
            caps.server = caps.main;
            caps.gpu = 0;
        }
        Self {
            clock: FrameClock::new(mode, cpu, caps.frames),
            details: (mode != Mode::Performance).then(|| Details {
                main: if live {
                    Track::live_main(caps.main)
                } else {
                    Track::new(Lane::Main, caps.main)
                },
                server: Track::new(Lane::Server, caps.server),
                gpu: GpuLedger::new(meta.run_id, caps.gpu),
            }),
            meta,
            caps,
            checks: Buffer::new(caps.checks),
        }
    }
    pub fn check(&mut self, check: Check) -> Result<(), CaptureError> {
        match check {
            Check::Ready { pose, .. } if !pose.into_iter().all(f64::is_finite) => {
                Err(CaptureError::InvalidState)
            }
            Check::Snapshot { .. } if self.clock.mode != Mode::Diagnostics => {
                Err(CaptureError::InvalidState)
            }
            _ => self.checks.push(check),
        }
    }

    /// Includes inline storage, the final view, and all preallocated record slots.
    pub fn reserved_bytes(&self) -> usize {
        size_of::<Self>()
            + size_of::<TraceView>()
            + self.clock.frames.reserved_bytes()
            + self.checks.reserved_bytes()
            + self.details.as_ref().map_or(0, |d| {
                d.main.reserved_bytes() + d.server.reserved_bytes() + d.gpu.entries.reserved_bytes()
            })
    }

    /// Only finalization uses a temporary index, bounded by the two output capacities.
    pub fn export_index_bytes(&self) -> usize {
        self.details.as_ref().map_or(0, |d| {
            (d.main.output_capacity() + d.server.output_capacity()) * size_of::<u32>()
        })
    }

    /// Call after retrieving both owners, before sealing GPU results.
    pub fn interrupt(&mut self) {
        let (Some(start), Some(last), Some(d)) =
            (self.clock.start_us, self.clock.current, &mut self.details)
        else {
            return;
        };
        let end = last.at_us;
        d.main.interrupt(start, end);
        d.server.interrupt(start, end);
        d.gpu.truncate(self.clock.frames().len());
        self.checks.rows.retain(|check| match *check {
            Check::Ready { .. } => true,
            Check::Snapshot { at_us, span_id, .. } => {
                at_us < end && d.main.spans().any(|s| s.meta.id == span_id)
            }
        });
    }

    /// Losses are observable before the GPU ledger is sealed.
    pub fn has_losses(&self) -> bool {
        self.clock.frames.lost > 0
            || self.checks.lost > 0
            || self
                .details
                .as_ref()
                .is_some_and(|d| d.main.lost() > 0 || d.server.lost() > 0 || d.gpu.entries.lost > 0)
    }

    pub fn view(&self) -> Result<TraceView<'_>, CaptureError> {
        let clock = &self.clock;
        let start = clock.start_us.ok_or(CaptureError::InvalidState)?;
        // On interruption the last observed boundary is all that can be exported.
        let end = clock
            .end_us
            .or(clock.current.map(|b| b.at_us))
            .ok_or(CaptureError::InvalidState)?;
        let mut footer = Footer {
            frames: clock.frames().len(),
            spans: 0,
            gpus: 0,
            checks: self.checks.rows.len(),
            lost_frames: clock.frames.lost,
            lost_main: 0,
            lost_server: 0,
            lost_gpu: 0,
            lost_checks: self.checks.lost,
            reason: Reason::Complete,
        };
        if clock.end_us.is_none() || footer.frames == 0 {
            footer.reason = Reason::Incomplete;
        }
        if let Some(d) = &self.details {
            if !d.gpu.sealed || d.gpu.run_id != self.meta.run_id {
                return Err(CaptureError::InvalidState);
            }
            footer.spans = d.main.spans().len() + d.server.spans().len();
            footer.gpus = d.gpu.records().len();
            footer.lost_main = d.main.lost();
            footer.lost_server = d.server.lost();
            footer.lost_gpu = d.gpu.entries.lost;
            if d.main.timed_out || d.server.timed_out {
                footer.reason = Reason::Timeout;
            } else if footer.gpus != footer.frames
                || [&d.main, &d.server]
                    .iter()
                    .any(|t| !t.complete() || t.start_us != Some(start) || t.end_us != Some(end))
            {
                footer.reason = Reason::Incomplete;
            }
        }
        if self.has_losses() {
            footer.reason = Reason::Overflow;
        }
        Ok(TraceView {
            capture: self,
            start,
            end,
            footer,
        })
    }
}

use std::fmt;
struct Field<T>(Option<T>);
impl<T: fmt::Display> fmt::Display for Field<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(v) = &self.0 {
            v.fmt(f)
        } else {
            Ok(())
        }
    }
}

fn cpu_status(s: cpu::CpuStatus) -> &'static str {
    use cpu::CpuStatus::*;
    match s {
        Unavailable => "unavailable",
        Disabled => "disabled",
        ReadError => "read_error",
        ThreadChanged => "thread_changed",
        SourceChanged => "source_changed",
        Rollback => "rollback",
        ZeroFrequency => "zero_frequency",
        Overflow => "overflow",
        Ok => "ok",
        ClampedJitter => "clamped_jitter",
        OutOfRange => "out_of_range",
    }
}

fn write_details(out: &mut impl Write, d: &Details) -> io::Result<()> {
    // One flat offset addresses the main prefix or the server suffix.
    let main_len = d.main.spans().len();
    let locate = |index: u32| {
        let i = index as usize;
        if i < main_len {
            (&d.main, i)
        } else {
            (&d.server, i - main_len)
        }
    };
    let count = main_len
        .checked_add(d.server.spans().len())
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| io::Error::other("span index overflow"))?;
    let mut spans: Vec<u32> = (0..count).collect();
    spans.sort_unstable_by_key(|&i| {
        let (track, index) = locate(i);
        track.span_id(index)
    });
    for i in spans {
        let (track, index) = locate(i);
        let s = track.span(index);
        let lane = match track.lane {
            Lane::Main => "main",
            Lane::Server => "server",
        };
        let m = s.meta;
        writeln!(
            out,
            "span,{lane},{},{},{},{},{},{},{},{},{},{},{},{}",
            m.id,
            Field(s.parent_id),
            m.phase as u8,
            s.start_us,
            s.end_us,
            u8::from(s.clipped_start),
            u8::from(s.clipped_end),
            Field(m.start_frame_id),
            Field(m.tick_id),
            Field(m.mod_id),
            Field(m.hook_id),
            Field(m.request_id)
        )?;
    }
    for r in d.gpu.records() {
        let status = match r.status {
            GpuStatus::Pending => return Err(io::Error::other("unsealed GPU ledger")),
            GpuStatus::Ok => "ok",
            GpuStatus::Unsupported => "unsupported",
            GpuStatus::Busy => "busy",
            GpuStatus::Cancelled => "cancelled",
            GpuStatus::ReadError => "read_error",
            GpuStatus::InvalidTicks => "invalid_ticks",
            GpuStatus::PendingAtClose => "pending_at_close",
        };
        writeln!(
            out,
            "gpu,{},frame_total,{},{},{status},{}",
            r.frame_id,
            Field(r.submit_id),
            Field(r.duration_us),
            Field(r.received_in)
        )?;
    }
    Ok(())
}

fn write_check(out: &mut impl Write, check: Check) -> io::Result<()> {
    match check {
        Check::Ready {
            at_us,
            pose: [x, y, z, yaw, pitch],
            cramming,
            summoned,
            population,
            flags,
            source,
        } => {
            let source = match source {
                CheckSource::Client => "client",
                CheckSource::Server => "server",
            };
            let status = if flags == 0 { "ok" } else { "failed" };
            writeln!(
                out,
                "check,ready,{at_us},{x},{y},{z},{yaw},{pitch},{cramming},{summoned},{population},{flags},{source},,,{status}"
            )
        }
        Check::Snapshot {
            at_us,
            span_id,
            ordinal,
            ok,
        } => {
            let status = if ok { "ok" } else { "failed" };
            writeln!(
                out,
                "check,snapshot,{at_us},,,,,,,,,0,memory,{span_id},{ordinal},{status}"
            )
        }
    }
}

/// Write one finalized window. The caller owns the file and must also check close.
pub fn write_v1<W: Write>(out: &mut W, trace: TraceView<'_>) -> io::Result<()> {
    let TraceView {
        capture: c,
        start,
        end,
        footer: f,
    } = trace;
    let run = c.meta.run_id.as_str();
    let mode = match c.clock.mode {
        Mode::Performance => "performance",
        Mode::Frames => "frames",
        Mode::Diagnostics => "diagnostics",
    };
    let variant = match c.meta.variant {
        Variant::A => "A",
        Variant::B => "B",
        Variant::C => "C",
    };
    let cap = c.caps;
    write!(
        out,
        "run,nx-frame-v1,{run},{mode},farm-idle-v1,{variant},{start},{},{},",
        end - start,
        c.meta.probes
    )?;
    if c.details.is_some() {
        let cpu = c.clock.cpu;
        let source = match cpu.source {
            cpu::Source::ThreadTicks => "thread_ticks",
            cpu::Source::Deprecated => "deprecated",
            cpu::Source::Unavailable => "unavailable",
        };
        let available = cpu.source != cpu::Source::Unavailable;
        write!(
            out,
            "{source},{},{},frame_total,",
            Field(available.then_some(cpu.freq_hz)),
            Field(available.then_some(cpu.epsilon_us))
        )?;
    } else {
        write!(out, "disabled,,,disabled,")?;
    }
    write!(
        out,
        "{},{},{},{},{},",
        cap.frames, cap.main.spans, cap.server.spans, cap.gpu, cap.checks
    )?;
    for byte in c.meta.manifest_sha256 {
        write!(out, "{byte:02x}")?;
    }
    writeln!(out)?;
    for frame in c.clock.frames() {
        let draw = match frame.draw {
            Draw::Drawn => "drawn",
            Draw::Skipped => "skipped",
        };
        let cpu = frame.cpu;
        writeln!(
            out,
            "frame,{},{},{},{draw},{},{},{},{},{}",
            frame.id,
            frame.start_us,
            frame.end_us,
            frame.ticks,
            frame.flags,
            Field(cpu.thread_cpu_us),
            cpu_status(cpu.status),
            Field(cpu.delta_ticks)
        )?;
    }
    let mut peak_main = 0;
    let mut peak_server = 0;
    if let Some(d) = &c.details {
        write_details(out, d)?;
        peak_main = d.main.spans().len();
        peak_server = d.server.spans().len();
    }
    for &check in &c.checks.rows {
        write_check(out, check)?;
    }
    // All five output buffers are append-only, so counts are also high-water marks.
    let reason = match f.reason {
        Reason::Complete => "complete",
        Reason::Overflow => "overflow",
        Reason::Timeout => "timeout",
        Reason::Incomplete => "incomplete",
    };
    writeln!(
        out,
        "end,{run},{end},{},{},{},{},{},{},{},{},{},{},{peak_main},{peak_server},{},{},{reason}",
        f.frames,
        f.spans,
        f.gpus,
        f.checks,
        f.lost_frames,
        f.lost_main,
        f.lost_server,
        f.lost_gpu,
        f.lost_checks,
        f.frames,
        f.gpus,
        f.checks
    )?;
    out.flush()
}
