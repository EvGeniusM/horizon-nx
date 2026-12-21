// game-module-cfg: any(test, target_os = "horizon")
#![cfg(test)]
use super::frame_window::{Edge, FrameWindow};
use horizon_mod_runtime::frame_bench::{
    CaptureError, Draw, flags,
    gpu::RunId,
    wire::{
        Check, CheckSource,
        CheckSource::{Client, Server},
        Metadata, Reason, Variant,
    },
};

fn ready(at_us: u64, source: CheckSource) -> Check {
    Check::Ready {
        at_us,
        source,
        pose: [0.; 5],
        cramming: 0,
        summoned: 100,
        population: 100,
        flags: 0,
    }
}

fn prepared(smoke: bool) -> FrameWindow {
    let mut w = FrameWindow::new(
        Metadata {
            run_id: RunId::new("farm").unwrap(),
            variant: Variant::A,
            probes: 0,
            manifest_sha256: [0; 32],
        },
        smoke,
    );
    w.check(ready(890_000, Server)).unwrap();
    w.check(ready(900_000, Client)).unwrap();
    w.tick();
    assert_eq!(w.boundary(1_000_000), Ok(Edge::Waiting));
    w
}

fn warmed(smoke: bool) -> FrameWindow {
    let mut w = prepared(smoke);
    let end = if smoke { 6_000_000 } else { 16_000_000 };
    assert_eq!(w.boundary(end - 1), Ok(Edge::Waiting));
    assert_eq!(w.boundary(end), Ok(Edge::CheckBeforeOpen));
    w.check(ready(end + 10, Client)).unwrap();
    w
}

fn csv(w: &FrameWindow, reason: Reason) -> String {
    let mut out = Vec::new();
    w.write(&mut out, reason).unwrap();
    String::from_utf8(out).unwrap()
}

#[test]
fn late_tick_and_long_tail() {
    let mut w = warmed(true);
    assert_eq!(w.boundary(6_020_000), Ok(Edge::Opened));
    w.draw(Draw::Drawn);
    assert_eq!(w.boundary(6_040_000), Ok(Edge::Advanced));
    w.tick();
    w.tick();
    assert_eq!(w.boundary(12_019_999), Ok(Edge::Advanced));
    w.tick();
    w.draw(Draw::Drawn);
    assert_eq!(w.boundary(12_250_000), Ok(Edge::Closed));
    assert_eq!(w.boundary(12_260_000), Ok(Edge::Waiting));
    w.check(ready(12_270_000, Client)).unwrap();
    w.check(ready(12_280_000, Server)).unwrap();
    assert!(!w.overflowed());
    let trace = csv(&w, Reason::Complete);
    let frames: Vec<_> = trace.lines().filter(|l| l.starts_with("frame,")).collect();
    assert_eq!(
        frames,
        [
            "frame,0,6020000,6040000,drawn,0,0,,disabled,",
            "frame,1,6040000,12019999,skipped,2,0,,disabled,",
            "frame,2,12019999,12250000,drawn,1,0,,disabled,",
        ]
    );
    assert!(trace.ends_with(",complete\n"));
}

#[test]
fn normal_deadline() {
    let mut w = warmed(false);
    assert_eq!(w.boundary(17_000_000), Ok(Edge::Opened));
    assert_eq!(w.boundary(46_999_999), Ok(Edge::Advanced));
    assert_eq!(w.boundary(47_000_000), Ok(Edge::Closed));
    assert_eq!(w.boundary(47_000_001), Ok(Edge::Waiting));
    w.check(ready(47_000_002, Client)).unwrap();
    w.check(ready(47_000_003, Server)).unwrap();
    let trace = csv(&w, Reason::Complete);
    assert_eq!(trace.matches("frame,").count(), 2);
    assert!(trace.contains("frame,1,46999999,47000000,"));
}

#[test]
fn one_frame_with_exclusions() {
    let mut w = warmed(true);
    assert_eq!(w.boundary(7_000_000), Ok(Edge::Opened));
    w.exclude(flags::FOCUS_LOST);
    w.exclude(flags::INTERVENTION);
    assert_eq!(w.boundary(13_000_000), Ok(Edge::Closed));
    w.check(ready(13_000_001, Client)).unwrap();
    w.check(ready(13_000_002, Server)).unwrap();
    let trace = csv(&w, Reason::Complete);
    assert!(trace.contains("frame,0,7000000,13000000,skipped,0,36,,disabled,"));
    assert!(trace.contains("end,farm,13000000,1,0,0,5,"));
    assert!(trace.ends_with(",complete\n"));
}

#[test]
fn interrupt_overflow_and_retry() {
    let mut early = warmed(true);
    early.exclude(flags::INTERVENTION);
    assert_eq!(early.boundary(7_000_000), Err(CaptureError::InvalidState));
    let mut out = Vec::new();
    assert!(early.write(&mut out, Reason::Incomplete).is_err());
    assert!(out.is_empty());

    let mut w = warmed(true);
    assert_eq!(w.boundary(7_000_000), Ok(Edge::Opened));
    w.tick();
    assert_eq!(w.boundary(7_100_000), Ok(Edge::Advanced));
    assert_eq!(w.boundary(7_099_999), Err(CaptureError::TimeReversed));
    let partial = csv(&w, Reason::Incomplete);
    assert!(partial.contains("end,farm,7100000,1,0,0,3,"));
    assert!(partial.ends_with(",incomplete\n"));
    assert_eq!(w.boundary(13_000_000), Ok(Edge::Closed));
    w.check(ready(13_000_001, Client)).unwrap();
    assert_eq!(
        w.check(ready(13_000_002, Client)),
        Err(CaptureError::InvalidState)
    );
    assert!(csv(&w, Reason::Incomplete).ends_with(",incomplete\n"));
    assert!(csv(&w, Reason::Timeout).ends_with(",timeout\n"));
    assert!(w.write(&mut out, Reason::Complete).is_err());

    let mut full = warmed(true);
    assert_eq!(full.boundary(7_000_000), Ok(Edge::Opened));
    for i in 1..=4097 {
        assert_eq!(full.boundary(7_000_000 + i), Ok(Edge::Advanced));
    }
    assert_eq!(full.boundary(13_000_000), Ok(Edge::Closed));
    assert_eq!(full.boundary(14_000_000), Ok(Edge::Waiting));
    full.check(ready(14_000_001, Client)).unwrap();
    full.check(ready(14_000_002, Server)).unwrap();
    assert!(full.overflowed());
    let trace = csv(&full, Reason::Complete);
    assert!(trace.contains("end,farm,13000000,4096,0,0,5,2,"));
    assert!(trace.ends_with(",overflow\n"));
    assert_eq!(trace, csv(&full, Reason::Timeout));
}

#[test]
fn performance_session_fits_one_mib() {
    let w = prepared(false);
    let dynamic = w.component_budget();
    assert!(dynamic > 0);
    assert!(w.reserved_bytes() + 24 * dynamic <= 1024 * 1024);
    assert!(w.reserved_bytes() + 24 * (dynamic + 1) > 1024 * 1024);
}

#[test]
fn frame_phases_keep_idle_gaps() {
    use horizon_mod_runtime::frame_bench::{
        live,
        spans::{self, Lane, Limits, Phase, Track},
    };
    use std::time::{Duration, Instant};

    let origin = Instant::now();
    let run = RunId::new("idle").unwrap();
    let limits = Limits {
        spans: 16,
        depth: 4,
        transition: 0,
    };
    live::arm(run, origin, Track::new(Lane::Main, limits)).unwrap();
    live::edge(run, spans::Edge::Open, 0).unwrap();
    let at = |t| move || origin + Duration::from_micros(t);
    let frame = live::scope_with(Phase::Frame, at(0));
    let hud = live::scope_with(Phase::HudPrepare, at(1));
    live::scope_with(Phase::QueueWait, at(3)).finish_with(at(5));
    hud.finish_with(at(8));
    let control = live::scope_with(Phase::Control, at(12));
    live::scope_with(Phase::Events, at(14)).finish_with(at(19));
    control.finish_with(at(20));
    frame.finish_with(at(20));
    for (begin, end) in [(20, 60), (61, 64)] {
        let tick = live::scope_with(Phase::Tick, at(begin));
        live::scope_with(Phase::TickWork, at(begin)).finish_with(at(end));
        tick.finish_with(at(end));
    }
    live::edge(run, spans::Edge::Close, 65).unwrap();
    let track = live::take(run).unwrap();
    let [
        wait,
        hud,
        events,
        control,
        frame,
        work1,
        tick1,
        work2,
        tick2,
    ] = track.spans().collect::<Vec<_>>()[..]
    else {
        panic!()
    };
    assert_eq!(wait.parent_id, Some(hud.meta.id));
    assert_eq!(events.parent_id, Some(control.meta.id));
    let waiting = wait.end_us - wait.start_us;
    let drawing = hud.end_us - hud.start_us - waiting;
    let handling = events.end_us - events.start_us;
    let gaps = frame.end_us - frame.start_us - drawing - waiting - handling;
    assert_eq!((drawing, waiting, handling, gaps), (5, 2, 5, 8));
    assert!(tick1.start_us >= frame.end_us && tick2.start_us >= tick1.end_us);
    assert!(tick1.meta.tick_id.unwrap() < tick2.meta.tick_id.unwrap());
    assert_eq!(work1.meta.tick_id, tick1.meta.tick_id);
    assert_eq!(work2.meta.tick_id, tick2.meta.tick_id);
}

#[test]
fn frame_wait_links_only_a_recorded_request_in_this_run() {
    use horizon_mod_runtime::frame_bench::{
        live,
        spans::{self, Lane, Limits, Phase, Track},
    };
    use std::time::{Duration, Instant};

    let run = RunId::new("reused").unwrap();
    let limits = Limits {
        spans: 2,
        depth: 2,
        transition: 0,
    };
    let us = Duration::from_micros(1);
    let mut previous = None;
    for _ in 0..2 {
        let origin = Instant::now() - Duration::from_millis(1);
        live::arm(run, origin, Track::new(Lane::Main, limits)).unwrap();
        let submit = |t| live::scope_with(Phase::Submit, || origin + us * t);
        assert!(
            submit(0)
                .finish_recorded_with(|| origin + us)
                .unwrap()
                .request_id
                .is_none()
        );
        live::edge(run, spans::Edge::Open, 2).unwrap();
        assert!(
            submit(2)
                .finish_recorded_with(|| origin + us * 2)
                .unwrap()
                .request_id
                .is_none()
        );
        let current = submit(3)
            .finish_recorded_with(|| origin + us * 4)
            .unwrap()
            .request_id
            .unwrap();
        live::wait(Phase::QueueWait, Some(previous.unwrap_or(current)))
            .finish_with(|| Instant::now() + us);
        live::edge(run, spans::Edge::Close, 10_000_000).unwrap();
        let track = live::take(run).unwrap();
        let [submitted, waited] = track.spans().collect::<Vec<_>>()[..] else {
            panic!()
        };
        assert_eq!(submitted.meta.request_id, Some(current));
        assert_eq!(
            waited.meta.request_id,
            previous.is_none().then_some(current)
        );
        previous = Some(current);
    }
}
