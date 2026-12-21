use horizon_mod_runtime::frame_bench::{cpu::*, gpu::*, spans::*, wire::*, *};
use std::io::{self, Write};

const CPU: CpuConfig = CpuConfig {
    thread_id: 1,
    source: Source::ThreadTicks,
    freq_hz: 19_200_000,
    epsilon_us: 2,
};
const DRAW: Outcome = Outcome {
    draw: Draw::Drawn,
    ticks: 0,
    flags: 0,
};
const MAIN: Limits = Limits {
    spans: 5,
    depth: 2,
    transition: 2,
};
const CAPS: Capacities = Capacities {
    frames: 2,
    main: MAIN,
    server: Limits { spans: 1, ..MAIN },
    gpu: 2,
    checks: 1,
};
const READY: Check = Check::Ready {
    at_us: 990,
    pose: [0., 1., 2., 180., 45.],
    cramming: 0,
    summoned: 100,
    population: 100,
    flags: 0,
    source: CheckSource::Client,
};

fn capture(mode: Mode, caps: Capacities) -> Capture {
    with_cpu(mode, caps, CPU)
}
fn with_cpu(mode: Mode, caps: Capacities, cpu: CpuConfig) -> Capture {
    Capture::new(
        Metadata {
            run_id: RunId::new("sample_1").unwrap(),
            variant: Variant::B,
            probes: 3,
            manifest_sha256: [0xab; 32],
        },
        mode,
        cpu,
        caps,
    )
}
fn at(at_us: u64, ticks: u64) -> Boundary {
    Boundary {
        at_us,
        cpu: Sample::Reading {
            thread_id: 1,
            source: CPU.source,
            ticks,
        },
    }
}
fn edge(t: &mut Track, e: Edge, at: u64) {
    t.begin_transition().unwrap();
    t.publish(e, at).unwrap();
}
fn main_op(id: u64, phase: Phase) -> SpanMeta {
    SpanMeta {
        start_frame_id: Some(if id == 5 { 1 } else { 0 }),
        ..SpanMeta::new(id, phase)
    }
}
fn sample() -> Capture {
    let mut c = capture(Mode::Frames, CAPS);
    c.check(READY).unwrap();
    let d = c.details.as_mut().unwrap();
    d.server
        .enter(
            992,
            SpanMeta {
                tick_id: Some(42),
                ..SpanMeta::new(6, Phase::ServerTick)
            },
        )
        .unwrap();
    c.clock.open(at(1000, 0)).unwrap();
    edge(&mut d.server, Edge::Open, 1000);
    edge(&mut d.main, Edge::Open, 1000);
    let a = d.gpu.issue(0, Some(21)).unwrap();
    d.main.enter(1000, main_op(1, Phase::Control)).unwrap();
    d.main.enter(1001, main_op(2, Phase::Events)).unwrap();
    d.main.leave(2, 1004).unwrap();
    d.main.leave(1, 1008).unwrap();
    d.main.enter(1008, main_op(3, Phase::HudPrepare)).unwrap();
    d.main
        .enter(
            1009,
            SpanMeta {
                mod_id: Some(8),
                hook_id: Some(9),
                ..main_op(4, Phase::ModCall)
            },
        )
        .unwrap();
    c.clock.advance(at(1010, 154), DRAW).unwrap();
    let b = d.gpu.issue(1, Some(22)).unwrap();
    d.server.leave(6, 1012).unwrap();
    d.main.leave(4, 1012).unwrap();
    d.main.leave(3, 1013).unwrap();
    d.main.enter(1015, main_op(5, Phase::Present)).unwrap();
    d.main.leave(5, 1019).unwrap();
    c.clock.close(at(1020, 385), DRAW).unwrap();
    edge(&mut d.main, Edge::Close, 1020);
    edge(&mut d.server, Edge::Close, 1020);
    d.gpu.resolve(b, None, Ok(4)).unwrap();
    d.gpu.resolve(a, None, Ok(7)).unwrap();
    d.gpu.seal();
    c
}

#[test]
fn wire_matches_shared_sample() {
    let c = sample();
    let mut out = Vec::new();
    write_v1(&mut out, c.view().unwrap()).unwrap();
    assert_eq!(
        out.as_slice(),
        include_bytes!("data/nx-frame-v1.csv").as_slice()
    );
}

struct Failing {
    remaining: usize,
}
impl Write for Failing {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.remaining = self
            .remaining
            .checked_sub(buf.len())
            .ok_or(io::Error::other("write"))?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Err(io::Error::other("flush"))
    }
}

#[test]
fn overflow_and_write_failure() {
    let mut c = capture(Mode::Performance, CAPS);
    assert!(c.details.is_none());
    c.clock.open(at(1000, 0)).unwrap();
    c.clock.advance(at(1010, 1), DRAW).unwrap();
    c.clock.advance(at(1015, 2), DRAW).unwrap();
    assert_eq!(
        c.clock.close(at(1020, 3), DRAW),
        Err(CaptureError::Overflow)
    );
    assert!(c.has_losses());
    let trace = c.view().unwrap();
    let footer = trace.footer;
    assert_eq!((footer.frames, footer.lost_frames), (2, 1));
    assert_eq!(footer.reason, Reason::Overflow);
    let mut out = Vec::new();
    write_v1(&mut out, trace).unwrap();
    let text = std::str::from_utf8(&out).unwrap();
    assert!(text.contains(",disabled,,,disabled,2,0,0,0,1,"));
    assert!(text.contains("frame,1,1010,1015,drawn,0,0,,disabled,\n"));
    assert!(text.ends_with("end,sample_1,1020,2,0,0,0,1,0,0,0,0,2,0,0,0,0,overflow\n"));
    for (remaining, cause) in [(out.len() - 1, "write"), (out.len(), "flush")] {
        assert_eq!(
            write_v1(&mut Failing { remaining }, trace)
                .unwrap_err()
                .to_string(),
            cause
        );
    }
}

#[test]
fn losses_preserve_prefix_and_capacity() {
    let mut c = capture(
        Mode::Frames,
        Capacities {
            main: Limits { spans: 1, ..MAIN },
            gpu: 1,
            ..CAPS
        },
    );
    let bytes = c.reserved_bytes();
    c.check(READY).unwrap();
    assert!(!c.has_losses());
    assert!(c.check(READY).is_err());
    assert!(c.has_losses());
    c.clock.open(at(1000, 0)).unwrap();
    c.clock.advance(at(1010, 154), DRAW).unwrap();
    c.clock.close(at(1020, 385), DRAW).unwrap();
    let d = c.details.as_mut().unwrap();
    d.gpu.issue(0, Some(10)).unwrap();
    assert!(d.gpu.issue(1, None).is_err());
    d.gpu.seal();
    for (t, id, phase) in [
        (&mut d.main, 1, Phase::Events),
        (&mut d.server, 6, Phase::ServerTick),
    ] {
        edge(t, Edge::Open, 1000);
        t.enter(1001, SpanMeta::new(id, phase)).unwrap();
        t.leave(id, 1002).unwrap();
        t.enter(1002, SpanMeta::new(id + 1, phase)).unwrap();
        assert_eq!(t.leave(id + 1, 1003), Err(CaptureError::Overflow));
        edge(t, Edge::Close, 1020);
        assert_eq!(t.spans().len(), 1);
        assert_eq!(t.spans().next().unwrap().meta.id, id);
    }
    assert_eq!(c.reserved_bytes(), bytes);
    let f = c.view().unwrap().footer;
    assert_eq!(
        (f.lost_main, f.lost_server, f.lost_gpu, f.lost_checks),
        (1, 1, 1, 1)
    );
    assert_eq!(f.reason, Reason::Overflow);
    let mut out = Vec::new();
    write_v1(&mut out, c.view().unwrap()).unwrap();
    let text = std::str::from_utf8(&out).unwrap();
    assert!(text.contains("gpu,0,frame_total,10,,pending_at_close,\n"));
    assert!(text.contains("check,ready,990,"));
}

#[test]
fn byte_budget_and_auxiliary_losses() {
    let caps = Capacities {
        frames: 4096,
        gpu: 4096,
        main: Limits {
            spans: 96_000,
            depth: 64,
            transition: 128,
        },
        server: Limits {
            spans: 2048,
            depth: 16,
            transition: 128,
        },
        checks: 32,
    };
    let p = capture(Mode::Performance, caps);
    let d = capture(Mode::Diagnostics, caps);
    eprintln!(
        "performance={} detailed={} index={} Span={} old row + index={}",
        p.reserved_bytes(),
        d.reserved_bytes(),
        d.export_index_bytes(),
        size_of::<Span>(),
        size_of::<Span>() + size_of::<(Lane, &Span)>()
    );
    assert!(p.reserved_bytes() <= 1024 * 1024);
    assert!(d.reserved_bytes() + d.export_index_bytes() <= 8 * 1024 * 1024);
    assert!(d.export_index_bytes() <= (96_000 + 2048) * 8);
    assert_eq!(
        d.reserved_bytes() - p.reserved_bytes(),
        4096 * size_of::<GpuRecord>()
            + (64 + 128 + 16 + 128) * size_of::<Span>()
            + (96_000 + 2048) * 64
    );
    let mut c = capture(
        Mode::Frames,
        Capacities {
            main: Limits {
                depth: 1,
                transition: 0,
                ..MAIN
            },
            ..CAPS
        },
    );
    c.clock.open(at(1000, 0)).unwrap();
    c.clock.close(at(1020, 1), DRAW).unwrap();
    let d = c.details.as_mut().unwrap();
    edge(&mut d.main, Edge::Open, 1000);
    d.main.enter(1001, main_op(1, Phase::Control)).unwrap();
    assert!(d.main.enter(1002, main_op(2, Phase::Events)).is_err());
    d.main.begin_transition().unwrap();
    assert!(d.main.leave(1, 1010).is_err());
    d.main.publish(Edge::Close, 1020).unwrap();
    d.server.timeout();
    assert!(c.has_losses());
    c.details.as_mut().unwrap().gpu.seal();
    let f = c.view().unwrap().footer;
    assert_eq!((f.lost_main, f.reason), (2, Reason::Overflow));
}

#[test]
fn diagnostics_snapshot_and_timeout() {
    let mut c = capture(Mode::Diagnostics, CAPS);
    let snap = Check::Snapshot {
        at_us: 1001,
        span_id: 1,
        ordinal: 1,
        ok: false,
    };
    assert!(capture(Mode::Frames, CAPS).check(snap).is_err());
    c.clock.open(at(1000, 0)).unwrap();
    c.clock.close(at(1020, 10), DRAW).unwrap();
    let d = c.details.as_mut().unwrap();
    edge(&mut d.main, Edge::Open, 1000);
    d.main
        .enter(1001, main_op(1, Phase::MemorySnapshot))
        .unwrap();
    d.main.leave(1, 1003).unwrap();
    edge(&mut d.main, Edge::Close, 1020);
    d.server.timeout();
    d.gpu.issue(0, None).unwrap();
    d.gpu.seal();
    c.check(snap).unwrap();
    let v = c.view().unwrap();
    assert_eq!(v.footer.reason, Reason::Timeout);
    let mut out = Vec::new();
    write_v1(&mut out, v).unwrap();
    let check = std::str::from_utf8(&out)
        .unwrap()
        .lines()
        .find(|line| line.starts_with("check,"))
        .unwrap();
    assert_eq!(
        check.split(',').collect::<Vec<_>>(),
        [
            "check", "snapshot", "1001", "", "", "", "", "", "", "", "", "0", "memory", "1", "1",
            "failed"
        ]
    );
}

#[test]
fn unavailable_round_trip() {
    for mode in [Mode::Frames, Mode::Diagnostics] {
        let mut c = with_cpu(
            mode,
            CAPS,
            CpuConfig {
                source: Source::Unavailable,
                freq_hz: 0,
                epsilon_us: 0,
                ..CPU
            },
        );
        let boundary = |at_us| Boundary {
            at_us,
            cpu: Sample::Unavailable,
        };
        c.clock.open(boundary(1000)).unwrap();
        c.clock.close(boundary(1010), DRAW).unwrap();
        let d = c.details.as_mut().unwrap();
        for t in [&mut d.main, &mut d.server] {
            edge(t, Edge::Open, 1000);
            edge(t, Edge::Close, 1010);
        }
        d.gpu.issue(0, None).unwrap();
        d.gpu.seal();
        let trace = c.view().unwrap();
        assert_eq!(trace.footer.reason, Reason::Complete);
        let mut out = Vec::new();
        write_v1(&mut out, trace).unwrap();
        let text = std::str::from_utf8(&out).unwrap();
        assert!(text.contains(",unavailable,,,frame_total,"));
        assert!(text.contains("frame,0,1000,1010,drawn,0,0,,unavailable,\n"));
    }
}
