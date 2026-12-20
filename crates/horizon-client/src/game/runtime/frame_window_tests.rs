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
