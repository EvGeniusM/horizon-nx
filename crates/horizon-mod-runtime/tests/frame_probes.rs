use horizon_mod_runtime::frame_probes::*;
use std::sync::Mutex;
// One benchmark owner per process, including tests that exercise foreign threads.
static SERIAL: Mutex<()> = Mutex::new(());
fn event(tag: u32, value: u32) -> [u32; 12] {
    let mut w = [0; 12];
    w[0] = tag;
    w[1] = value;
    w
}
fn tick(auto: u32, mask: u32, calls: u32, blips: u32) {
    let mut w = event(3, 0);
    w[6] = auto;
    w[7] = mask;
    w[10] = calls;
    w[11] = blips;
    for words in [event(10, 0), w, event(4, 0)] {
        let _ = observe(words);
    }
}
fn call(kind: Hook) {
    let guard = enter(kind);
    match kind {
        Hook::Tick => tick(1, 0, 0, 0),
        Hook::Frame => {
            let _ = observe(event(6, 0));
        }
        Hook::Hud => {
            let _ = observe(event(7, 0));
        }
        Hook::Other => {}
    }
    guard.finish(true);
}
fn start() -> RunId {
    let run = RunId::new("farm_test").unwrap();
    arm(run, Variant::B, 0).unwrap();
    call(Hook::Tick);
    open(run).unwrap();
    run
}
fn sample() {
    call(Hook::Tick);
    call(Hook::Frame);
    call(Hook::Hud);
}
fn isolated(f: impl FnOnce() + Send + 'static) {
    let _lock = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    std::thread::spawn(f).join().unwrap();
}
#[test]
fn warmup_is_not_evidence() {
    isolated(|| {
        let run = start();
        let warmup_only = close(run);
        call(Hook::Tick);
        assert!(warmup_only.is_err());
    });
}
#[test]
fn missing_plus_duplicate_is_not_a_pair() {
    isolated(|| {
        let run = start();
        sample();
        let g = enter(Hook::Hud);
        for _ in 0..2 {
            let _ = observe(event(7, 0));
        }
        g.finish(true);
        enter(Hook::Hud).finish(true);
        assert!(close(run).is_err());
    });
}
#[test]
fn window_counts_only_successful_calls() {
    isolated(|| {
        let run = start();
        assert!(ready(run).unwrap());
        sample();
        sample();
        call(Hook::Frame);
        call(Hook::Hud);
        let counts = close(run).unwrap();
        assert_eq!((counts.tick.calls, counts.tick.replies), (2, 2));
        assert_eq!((counts.frame.calls, counts.hud.calls), (3, 3));
        assert_eq!(
            (counts.radar_calls, counts.queries, counts.visible_peak),
            (0, 0, 0)
        );
        let late = enter(Hook::Hud);
        observe(event(7, 0)).unwrap();
        late.finish(true);
        let run = start();
        sample();
        let g = enter(Hook::Hud);
        observe(event(7, 0)).unwrap();
        g.finish(false);
        assert!(close(run).is_err());
    });
}
#[test]
fn settings_and_radar() {
    isolated(|| {
        let run = RunId::new("radar").unwrap();
        for (auto, mask) in [(0, 0), (1, 1), (1, 15)] {
            arm(run, Variant::B, 0).unwrap();
            let g = enter(Hook::Tick);
            tick(auto, mask, 0, 0);
            g.finish(true);
            assert_eq!(ready(run), Err(ProbeError::Settings));
            abort(run);
        }
        for (mask, n, blips, visible, ok) in [
            (15, 100, 1, 1, true),
            (15, 99, 1, 1, false),
            (14, 100, 1, 1, false),
            (15, 100, 2, 1, false),
            (15, 100, 1, 0, false),
        ] {
            arm(run, Variant::C, 1).unwrap();
            let g = enter(Hook::Tick);
            tick(1, 15, 0, 0);
            g.finish(true);
            open(run).unwrap();
            let g = enter(Hook::Tick);
            observe(event(1, 3)).unwrap();
            observe(event(9, 110)).unwrap();
            observe(event(2, 3)).unwrap();
            tick(1, mask, 4, blips);
            g.finish(true);
            call(Hook::Frame);
            let g = enter(Hook::Hud);
            assert_eq!(observe(event(9, n)).is_ok(), n >= 100);
            observe(event(12, 1)).unwrap();
            observe(event(7, visible)).unwrap();
            g.finish(true);
            let result = close(run);
            assert_eq!(result.is_ok(), ok);
            if let Ok(c) = result {
                assert_eq!(
                    (c.queries, c.min_entities, c.radar_calls, c.visible_peak),
                    (2, Some(100), 4, 1)
                );
            }
        }
        for words in [
            event(9, 0),
            event(7, 1),
            event(1, 3),
            event(2, 3),
            event(6, 0),
        ] {
            let run = start();
            sample();
            let g = enter(Hook::Hud);
            let _ = observe(words);
            if words[0] != 7 {
                let _ = observe(event(7, 0));
            }
            g.finish(true);
            assert!(close(run).is_err());
        }
    });
}
#[test]
fn radar_violation_precedes_interruption() {
    isolated(|| {
        for (variant, tag, value) in [
            (Variant::B, 9, 100),
            (Variant::B, 7, 1),
            (Variant::B, 3, 1),
            (Variant::C, 9, 99),
            (Variant::C, 7, 2),
        ] {
            let run = RunId::new("interrupted").unwrap();
            let c = matches!(variant, Variant::C);
            arm(run, variant, u32::from(c)).unwrap();
            let prep = enter(Hook::Tick);
            tick(1, if c { 15 } else { 0 }, 0, 0);
            prep.finish(true);
            open(run).unwrap();
            if tag == 3 {
                let g = enter(Hook::Tick);
                tick(1, 0, value, 0);
                g.finish(true);
            } else {
                let g = enter(Hook::Hud);
                let _ = observe(event(tag, value));
                if tag == 9 {
                    let _ = observe(event(7, 0));
                }
                g.finish(true);
            }
            // The client polls ready() before reporting focus loss or aborting.
            assert_eq!(ready(run), Err(ProbeError::Radar));
            abort(run);
        }
    });
}
#[test]
fn nested_failures_are_sticky() {
    isolated(|| {
        let run = start();
        sample();
        enter(Hook::Hud).finish(true);
        assert!(close(run).is_err());
        let run = start();
        sample();
        let parent = enter(Hook::Frame);
        enter(Hook::Other).finish(false);
        observe(event(6, 0)).unwrap();
        parent.finish(true);
        assert!(matches!(close(run), Err(ProbeError::Dispatch)));
        let run = start();
        sample();
        let g = enter(Hook::Other);
        horizon_mod_runtime::dispatch_failures::record_dispatch_failure();
        g.finish(true);
        assert!(matches!(close(run), Err(ProbeError::Dispatch)));
        let run = start();
        sample();
        let mut stack: Vec<_> = (0..65).map(|_| enter(Hook::Other)).collect();
        while let Some(g) = stack.pop() {
            g.finish(true)
        }
        assert!(matches!(close(run), Err(ProbeError::Overflow)));
        let run = start();
        sample();
        drop(enter(Hook::Other));
        assert!(close(run).is_err());
    });
}
#[test]
fn run_and_thread_isolation() {
    isolated(|| {
        let run = RunId::new("a").unwrap();
        arm(run, Variant::A, 0).unwrap();
        assert!(ready(run).unwrap());
        open(run).unwrap();
        assert_eq!(close(run).unwrap().tick.calls, 0);
        arm(run, Variant::A, 0).unwrap();
        assert!(observe(event(7, 0)).is_err());
        assert!(ready(run).is_err());
        abort(run);
        let other = start();
        assert!(close(run).is_err());
        sample();
        std::thread::spawn(|| assert!(observe(event(7, 0)).is_err()))
            .join()
            .unwrap();
        assert!(matches!(close(other), Err(ProbeError::Source)));
        let run = start();
        sample();
        assert!(close(run).is_ok());
    });
}
#[test]
fn preparation_waits_for_a_complete_tick() {
    isolated(|| {
        let run = RunId::new("waiting").unwrap();
        arm(run, Variant::B, 0).unwrap();
        for hook in [Hook::Tick, Hook::Frame, Hook::Hud] {
            enter(hook).finish(true);
        }
        assert!(!ready(run).unwrap());
        let g = enter(Hook::Tick);
        tick(1, 0, 0, 0);
        assert!(!ready(run).unwrap());
        g.finish(true);
        assert!(ready(run).unwrap());
        reject_source();
        assert_eq!(open(run), Err(ProbeError::Source));
        abort(run);
        let late = enter(Hook::Tick);
        tick(1, 0, 0, 0);
        late.finish(true);
        assert!(close(run).is_err());
    });
}
#[test]
fn nested_levels_keep_their_own_sequence() {
    isolated(|| {
        let run = start();
        let outer = enter(Hook::Tick);
        observe(event(1, 3)).unwrap();
        let inner = enter(Hook::Hud);
        for tag in [1, 2] {
            observe(event(tag, 3)).unwrap();
        }
        observe(event(7, 0)).unwrap();
        inner.finish(true);
        observe(event(2, 3)).unwrap();
        tick(1, 0, 0, 0);
        outer.finish(true);
        call(Hook::Frame);
        let counts = close(run).unwrap();
        assert_eq!((counts.tick.replies, counts.hud.replies), (1, 1));
        let run = start();
        sample();
        let g = enter(Hook::Tick);
        for tag in [10, 4, 3] {
            let _ = observe(event(tag, 0));
        }
        g.finish(true);
        assert!(matches!(close(run), Err(ProbeError::Sequence)));
    });
}
