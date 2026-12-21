use horizon_mod_runtime::frame_bench::{cpu::*, *};

const CPU: CpuConfig = CpuConfig {
    thread_id: 1,
    source: Source::ThreadTicks,
    freq_hz: 1_000_000,
    epsilon_us: 10,
};
const DRAW: Outcome = Outcome {
    draw: Draw::Drawn,
    ticks: 0,
    flags: 0,
};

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

#[test]
fn boundary_keeps_opening_id() {
    let mut clock = FrameClock::new(Mode::Frames, CPU, 3);
    clock.open(at(100, 100)).unwrap();
    clock.advance(at(110, 105), DRAW).unwrap();
    clock
        .advance(
            at(150, 140),
            Outcome {
                draw: Draw::Skipped,
                ticks: 2,
                flags: 4,
            },
        )
        .unwrap();
    clock
        .close(at(165, 147), Outcome { ticks: 1, ..DRAW })
        .unwrap();
    let frames = clock.frames();
    let rows: Vec<_> = frames
        .iter()
        .map(|f| (f.id, f.start_us, f.end_us, f.ticks))
        .collect();
    assert_eq!(rows, [(0, 100, 110, 0), (1, 110, 150, 2), (2, 150, 165, 1)]);
    assert_eq!((frames[1].draw, frames[1].flags), (Draw::Skipped, 4));
    assert_eq!(frames[1].cpu.thread_cpu_us, Some(35));
}

#[test]
fn cpu_pairs() {
    let bounds = [at(100, 100), at(110, 105), at(150, 140), at(165, 147)];
    let values: Vec<_> = bounds
        .windows(2)
        .map(|w| pair(CPU, w[0], w[1]).thread_cpu_us)
        .collect();
    assert_eq!(values, [Some(5), Some(35), Some(7)]);
    for (raw, status, value) in [
        (0, CpuStatus::Ok, Some(0)),
        (45000, CpuStatus::Ok, Some(45000)),
        (45002, CpuStatus::ClampedJitter, Some(45000)),
        (45010, CpuStatus::ClampedJitter, Some(45000)),
        (45011, CpuStatus::OutOfRange, None),
    ] {
        let p = pair(CPU, at(0, 0), at(45000, raw));
        assert_eq!((p.status, p.thread_cpu_us), (status, value));
        if raw > 45000 {
            assert_eq!(p.delta_ticks, Some(raw));
        }
    }
    let config = CpuConfig {
        freq_hz: 19_200_000,
        ..CPU
    };
    assert_eq!(
        pair(config, at(0, u64::MAX - 19200), at(1000, u64::MAX)).thread_cpu_us,
        Some(1000)
    );
}

#[test]
fn bad_sample_affects_only_adjacent_pairs() {
    let mut clock = FrameClock::new(Mode::Diagnostics, CPU, 5);
    clock.open(at(0, 0)).unwrap();
    clock
        .advance(
            Boundary {
                at_us: 10,
                cpu: Sample::ReadError,
            },
            DRAW,
        )
        .unwrap();
    clock.advance(at(20, 12), DRAW).unwrap();
    clock.advance(at(30, 18), DRAW).unwrap();
    clock.advance(at(40, 39), DRAW).unwrap();
    clock.close(at(50, 40), DRAW).unwrap();
    let rows: Vec<_> = clock
        .frames()
        .iter()
        .map(|f| (f.cpu.status, f.cpu.thread_cpu_us))
        .collect();
    use CpuStatus::*;
    assert_eq!(
        rows,
        [
            (ReadError, None),
            (ReadError, None),
            (Ok, Some(6)),
            (OutOfRange, None),
            (Ok, Some(1))
        ]
    );
}

#[test]
fn invalid_counters_have_distinct_reasons() {
    let a = at(0, 1);
    for (cpu, status) in [
        (Sample::Disabled, CpuStatus::Disabled),
        (Sample::ReadError, CpuStatus::ReadError),
        (
            Sample::Reading {
                thread_id: 2,
                source: CPU.source,
                ticks: 2,
            },
            CpuStatus::ThreadChanged,
        ),
        (
            Sample::Reading {
                thread_id: 1,
                source: Source::Deprecated,
                ticks: 2,
            },
            CpuStatus::SourceChanged,
        ),
        (at(1, 0).cpu, CpuStatus::Rollback),
    ] {
        let p = pair(CPU, a, Boundary { at_us: 1, cpu });
        assert_eq!(
            (p.status, p.thread_cpu_us, p.delta_ticks),
            (status, None, None)
        );
    }
    for (freq_hz, status) in [(0, CpuStatus::ZeroFrequency), (1, CpuStatus::Overflow)] {
        let p = pair(CpuConfig { freq_hz, ..CPU }, at(0, 0), at(1, u64::MAX));
        assert_eq!((p.status, p.thread_cpu_us), (status, None));
    }
}

#[test]
fn rejects_invalid_transitions_and_disables_cpu_in_performance() {
    let mut clock = FrameClock::new(Mode::Performance, CPU, 2);
    assert!(clock.advance(at(1, 1), DRAW).is_err());
    assert!(clock.close(at(1, 1), DRAW).is_err());
    clock.open(at(5, 5)).unwrap();
    assert!(clock.open(at(6, 6)).is_err());
    assert!(clock.advance(at(4, 4), DRAW).is_err());
    assert!(clock.frames().is_empty());
    clock.close(at(10, 9), DRAW).unwrap();
    assert!(clock.close(at(11, 10), DRAW).is_err());
    assert!(clock.open(at(11, 10)).is_err());
    let p = clock.frames()[0].cpu;
    assert_eq!(
        (p.status, p.thread_cpu_us, p.delta_ticks),
        (CpuStatus::Disabled, None, None)
    );
}

#[test]
fn unavailable_source_precedes_sample_errors() {
    let cpu = CpuConfig {
        source: Source::Unavailable,
        freq_hz: 0,
        epsilon_us: 0,
        ..CPU
    };
    let p = pair(
        cpu,
        Boundary {
            at_us: 0,
            cpu: Sample::ReadError,
        },
        at(1, 0),
    );
    assert_eq!(
        (p.status, p.thread_cpu_us, p.delta_ticks),
        (CpuStatus::Unavailable, None, None)
    );
}
