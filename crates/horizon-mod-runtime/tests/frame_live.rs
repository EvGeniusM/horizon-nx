use horizon_mod_runtime::frame_bench::{cpu::*, gpu::RunId, spans::*, *};
use std::time::{Duration, Instant};

const LIMITS: Limits = Limits {
    spans: 4,
    depth: 2,
    transition: 0,
};
const CPU: CpuConfig = CpuConfig {
    thread_id: 0,
    source: Source::Unavailable,
    freq_hz: 0,
    epsilon_us: 0,
};

#[test]
fn one_stack_with_or_without_adapter() {
    for enabled in [false, true] {
        let run = RunId::new("one_stack").unwrap();
        let origin = Instant::now();
        let now = |us| {
            assert!(enabled, "clock read without a track");
            origin + Duration::from_micros(us)
        };
        let mut clock = FrameClock::new(Mode::Frames, CPU, 2);
        let boundary = |at_us| Boundary {
            at_us,
            cpu: Sample::Unavailable,
        };
        let outcome = Outcome {
            draw: Draw::Drawn,
            ticks: 0,
            flags: 0,
        };
        let mut details = wire::Details {
            main: Track::new(Lane::Main, LIMITS),
            server: Track::new(Lane::Server, LIMITS),
            gpu: gpu::GpuLedger::new(run, 0),
        };
        if enabled {
            details.arm_main(run, origin).unwrap();
        }
        clock.open(boundary(0)).unwrap();
        if enabled {
            live::edge(run, Edge::Open, 0).unwrap();
        }
        let parent = live::scope_with(Phase::HudPrepare, || now(8));
        let child = live::scope_with(Phase::ModCall, || now(9));
        clock.advance(boundary(10), outcome).unwrap();
        child.finish_with(|| now(12));
        parent.finish_with(|| now(13));
        clock.close(boundary(20), outcome).unwrap();
        assert_eq!(
            clock.frames().iter().map(|f| f.id).collect::<Vec<_>>(),
            [0, 1]
        );
        if enabled {
            live::edge(run, Edge::Close, 20).unwrap();
            details.main = live::take(run).unwrap();
            assert!(details.main.complete());
            let rows: Vec<_> = details
                .main
                .spans()
                .map(|s| (s.meta.id, s.parent_id, s.meta.phase, s.start_us, s.end_us))
                .collect();
            assert_eq!(
                rows,
                [
                    (2, Some(1), Phase::ModCall, 9, 12),
                    (1, None, Phase::HudPrepare, 8, 13)
                ]
            );
        } else {
            assert_eq!(details.main.spans().len(), 0);
        }
    }
}

#[test]
fn stale_guard_and_overflow() {
    let run = RunId::new("reused").unwrap();
    let other = RunId::new("other").unwrap();
    let origin = Instant::now();
    let now = |us| origin + Duration::from_micros(us);
    let arm = || live::arm(run, origin, Track::new(Lane::Main, LIMITS));
    arm().unwrap();
    assert_eq!(arm(), Err(CaptureError::InvalidState));
    let stale = live::scope_with(Phase::HudPrepare, || now(2));
    live::edge(run, Edge::Open, 3).unwrap();
    let nested = live::scope_with(Phase::HudPrepare, || now(4));
    let excess = live::scope_with(Phase::HudPrepare, || now(5));
    excess.finish_with(|| panic!("no leave for a dropped entry"));
    nested.finish_with(|| now(6));
    live::edge(run, Edge::Close, 7).unwrap();
    drop(live::scope_with(Phase::ModCall, || panic!("closed")));
    let track = live::take(run).unwrap();
    assert!(!track.complete());
    assert_eq!(track.lost(), 1);
    let mut spans = track.spans();
    assert_eq!(spans.next().unwrap().parent_id, Some(1));
    let parent = spans.next().unwrap();
    assert!(parent.clipped_start && parent.clipped_end);
    assert_eq!((parent.start_us, parent.end_us), (3, 7));

    arm().unwrap();
    live::edge(run, Edge::Open, 0).unwrap();
    let fresh = live::scope_with(Phase::HudPrepare, || now(1));
    assert_eq!(fresh.id(), stale.id());
    stale.finish_with(|| panic!("prior generation"));
    assert!(live::take(other).is_err());
    assert!(live::edge(other, Edge::Close, 2).is_err());
    std::thread::spawn(move || {
        drop(live::scope_with(Phase::ModCall, || {
            panic!("foreign thread")
        }));
        assert!(live::take(run).is_err());
    })
    .join()
    .unwrap();
    fresh.finish_with(|| now(3));
    live::edge(run, Edge::Close, 4).unwrap();
    let track = live::take(run).unwrap();
    assert!(track.complete());
    assert_eq!(track.spans().len(), 1);
    assert_eq!(track.spans().next().unwrap().end_us, 3);
    assert!(live::take(run).is_err());
}

#[test]
fn early_return_closes_the_scope() {
    fn fail() -> Option<()> {
        let _guard = live::scope(Phase::Scan);
        None
    }
    let run = RunId::new("early").unwrap();
    let origin = Instant::now() - Duration::from_millis(1);
    assert_eq!(
        live::at_us(origin, origin + Duration::from_nanos(1999)),
        Ok(1)
    );
    assert_eq!(
        live::at_us(Instant::now(), origin),
        Err(CaptureError::TimeReversed)
    );
    live::arm(run, origin, Track::new(Lane::Main, LIMITS)).unwrap();
    live::edge(run, Edge::Open, 0).unwrap();
    assert!(fail().is_none());
    let after = live::at_us(origin, Instant::now()).unwrap() + 1;
    let sibling = live::scope_with(Phase::DrawBlips, || origin + Duration::from_micros(after));
    live::edge(run, Edge::Close, after + 1).unwrap();
    sibling.finish_with(|| origin + Duration::from_micros(after + 1));
    let track = live::take(run).unwrap();
    assert!(track.complete());
    assert_eq!(track.counts().starts, 2);
    assert_eq!(track.counts().stack_peak, 1);
    let row = track.spans().last().unwrap();
    assert_eq!(row.parent_id, None);
    assert!(!row.clipped_end);
}

#[test]
fn source_boundaries_and_registration() {
    let run = RunId::new("source").unwrap();
    let origin = Instant::now();
    let now = |us| origin + Duration::from_micros(us);
    let arm = || live::arm(run, origin, Track::new(Lane::Main, LIMITS)).unwrap();
    for invalid in [&["b", "a"], &["a", "a"], &["", "a"]] {
        arm();
        assert!(live::register_components(invalid).is_err());
        live::take(run).unwrap();
    }
    arm();
    live::register_components(&["one"]).unwrap();
    let bytes = live::reserved_bytes();
    for us in [1, 2] {
        live::scope_with(Phase::Tick, || now(us)).finish_with(|| now(us));
    }
    let warmup = live::scope_with(Phase::Control, || now(2));
    live::edge(run, Edge::Open, 3).unwrap();
    warmup.finish_with(|| now(4));
    for us in [4, 5] {
        live::scope_with(Phase::Tick, || now(us)).finish_with(|| now(us));
    }
    assert!(live::take_sources(run).is_err());
    live::edge(run, Edge::Close, 5).unwrap();
    let summary = live::take_sources(run).unwrap();
    assert_eq!(live::reserved_bytes() + summary.reserved_bytes(), bytes);
    assert_eq!(summary.sources.len(), 2);
    let tick = summary
        .sources
        .iter()
        .find(|s| s.phase == Phase::Tick)
        .unwrap();
    assert_eq!((tick.starts, tick.zero_us, tick.rows), (1, 1, 0));
    let control = summary
        .sources
        .iter()
        .find(|s| s.phase == Phase::Control)
        .unwrap();
    assert_eq!(
        (control.starts, control.clipped_start, control.rows),
        (0, 1, 1)
    );
    assert!(live::take_sources(run).is_err());
    assert!(live::take(run).unwrap().complete());

    arm();
    live::register_components(&["one"]).unwrap();
    live::edge(run, Edge::Open, 0).unwrap();
    drop(live::component("one", None));
    drop(live::component("unknown", None));
    live::edge(
        run,
        Edge::Close,
        live::at_us(origin, Instant::now()).unwrap() + 1,
    )
    .unwrap();
    assert!(live::take_sources(run).is_err());
    assert!(!live::take(run).unwrap().complete());
}

#[test]
fn hook_table_is_bounded_and_optional() {
    let run = RunId::new("hooks").unwrap();
    let origin = Instant::now();
    let names: Vec<&'static str> = (0..257).map(|id| &*format!("hook_{id}").leak()).collect();
    for count in [256, 257] {
        live::arm(run, origin, Track::new(Lane::Main, LIMITS)).unwrap();
        live::register_components(&["one"]).unwrap();
        let bytes = live::reserved_bytes();
        live::edge(run, Edge::Open, 0).unwrap();
        for name in names
            .iter()
            .take(count)
            .copied()
            .map(Some)
            .chain([Some(names[0]), None])
        {
            live::component_with("one", name, || origin).finish_with(|| origin);
        }
        live::edge(run, Edge::Close, 1).unwrap();
        assert_eq!(live::reserved_bytes(), bytes);
        let summary = live::take_sources(run);
        if count == 256 {
            let summary = summary.unwrap();
            assert_eq!(summary.hook_names().count(), 256);
            assert!(
                summary
                    .sources
                    .iter()
                    .any(|s| s.hook_id == Some(1) && s.starts == 2)
            );
            assert!(
                summary
                    .sources
                    .iter()
                    .any(|s| s.hook_id.is_none() && s.starts == 1)
            );
        } else {
            assert!(summary.is_err());
        }
        assert_eq!(live::take(run).unwrap().complete(), count == 256);
    }
}
