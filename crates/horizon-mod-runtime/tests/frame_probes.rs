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
fn loss_order_survives_foreign_faults_and_run_name_reuse() {
    use horizon_mod_runtime::frame_bench::{CaptureError, gpu::GpuLedger, spans::*, wire::Details};

    fn server(run: RunId) -> Track {
        let limits = Limits {
            spans: 0,
            depth: 0,
            transition: 0,
        };
        let mut d = Details {
            main: Track::new(Lane::Main, limits),
            server: Track::new(Lane::Server, limits),
            gpu: GpuLedger::new(run, 0),
        };
        watch_losses(run, &mut d).unwrap();
        d.server
    }
    fn overflow(mut t: Track) {
        std::thread::spawn(move || {
            assert_eq!(
                t.enter(1, SpanMeta::new(1, Phase::ServerTick)),
                Err(CaptureError::Overflow)
            );
        })
        .join()
        .unwrap();
    }
    isolated(|| {
        let run = start();
        let stale = server(run);
        abort(run);
        assert_eq!(start(), run);
        overflow(stale);
        enter(Hook::Frame).finish(true);
        assert_eq!(first_failure(run), Some(ProbeError::Missing));
        abort(run);
        for probe_first in [true, false] {
            let run = start();
            let t = server(run);
            let foreign_fault = || std::thread::spawn(reject_source).join().unwrap();
            if probe_first {
                foreign_fault();
            }
            overflow(t);
            if !probe_first {
                foreign_fault();
            }
            assert_eq!(ready(run), Err(ProbeError::Source));
            assert_eq!(
                first_failure(run),
                Some(if probe_first {
                    ProbeError::Source
                } else {
                    ProbeError::Overflow
                })
            );
            abort(run);
        }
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

#[test]
fn probe_pairs_are_nested() {
    use horizon_mod_runtime::frame_bench::{live, spans::*};
    use std::time::Instant;
    isolated(|| {
        for sequence in [&[1, 2, -1, -2][..], &[1, 1, -1], &[-1], &[1]] {
            let run = start();
            sample();
            let instant = Instant::now();
            live::arm(
                run,
                instant,
                Track::new(
                    Lane::Main,
                    Limits {
                        spans: 4,
                        depth: 4,
                        transition: 0,
                    },
                ),
            )
            .unwrap();
            live::register_components(&["one", "world_atlas"]).unwrap();
            live::edge(run, Edge::Open, 0).unwrap();
            let component =
                live::component_with("world_atlas", Some("render_gui_post"), || instant);
            let guard = enter(Hook::Hud);
            for &id in sequence {
                let id: i32 = id;
                let _ = observe_with(event(if id > 0 { 1 } else { 2 }, id.unsigned_abs()), || {
                    instant
                });
            }
            let _ = observe(event(7, 0));
            guard.finish(true);
            drop(component);
            live::edge(
                run,
                Edge::Close,
                live::at_us(instant, Instant::now()).unwrap() + 1,
            )
            .unwrap();
            assert!(live::take(run).unwrap().complete());
            assert!(
                matches!(close(run), Err(ProbeError::Sequence)),
                "{sequence:?}"
            );
        }
    });
}

#[test]
fn probe_counts_match_in_all_modes() {
    use horizon_mod_runtime::frame_bench::{Mode, live, spans::*};
    use std::time::{Duration, Instant};
    isolated(|| {
        let capture = |mode: Mode| {
            let detailed = mode != Mode::Performance;
            let run = RunId::new("probes").unwrap();
            let origin = Instant::now();
            arm(run, Variant::B, 0).unwrap();
            call(Hook::Tick);
            if detailed {
                live::arm(
                    run,
                    origin,
                    Track::new(
                        Lane::Main,
                        Limits {
                            spans: 8,
                            depth: 5,
                            transition: 0,
                        },
                    ),
                )
                .unwrap();
                live::register_components(&["one", "world_atlas"]).unwrap();
                live::edge(run, Edge::Open, 0).unwrap();
            }
            open(run).unwrap();
            let outer = live::component("world_atlas", Some("client_tick_post"));
            let tick_guard = enter(Hook::Tick);
            let hud = live::component("world_atlas", Some("render_gui_post"));
            let hud_guard = enter(Hook::Hud);
            let base = Instant::now();
            let now = |us| base + Duration::from_micros(us);
            for (tag, id, us) in [
                (1, 1, 0),
                (1, 2, 1),
                (2, 2, 2),
                (2, 1, 3),
                (1, 1, 4),
                (2, 1, 4),
            ] {
                observe_with(event(tag, id), || {
                    assert!(detailed);
                    now(us)
                })
                .unwrap();
            }
            for tag in [5, 8, 11, 12, 12, 7] {
                observe(event(tag, 0)).unwrap();
            }
            hud_guard.finish(true);
            hud.finish_with(|| now(5));
            tick(1, 0, 0, 0);
            tick_guard.finish(true);
            outer.finish_with(|| now(6));
            let frame = live::component_with("world_atlas", Some("render_frame_pre"), || now(7));
            call(Hook::Frame);
            frame.finish_with(|| now(8));
            let counts = close(run).unwrap();
            assert_eq!(
                counts.sampled[Hook::Hud as usize],
                Pair {
                    calls: 1,
                    replies: 1
                }
            );
            assert_eq!(
                counts.sampled[Hook::Tick as usize],
                Pair {
                    calls: 1,
                    replies: 0
                }
            );
            assert_eq!(
                counts.pairs[Hook::Hud as usize][0],
                Pair {
                    calls: 1,
                    replies: 2
                }
            );
            if detailed {
                live::edge(run, Edge::Close, live::at_us(origin, now(9)).unwrap()).unwrap();
                let summary = live::take_sources(run).unwrap();
                let scan = summary
                    .sources
                    .iter()
                    .find(|s| s.phase == Phase::Scan)
                    .unwrap();
                assert_eq!((scan.starts, scan.zero_us, scan.rows), (2, 1, 1));
                assert_eq!((scan.mod_id, scan.hook_id), (Some(2), Some(2)));
                assert_eq!(
                    summary.hook_names().collect::<Vec<_>>(),
                    [
                        (1, "client_tick_post"),
                        (2, "render_gui_post"),
                        (3, "render_frame_pre")
                    ]
                );
                let track = live::take(run).unwrap();
                assert!(track.complete());
                let child = track.spans().find(|s| s.meta.phase == Phase::Scan).unwrap();
                let component = track
                    .spans()
                    .find(|s| s.meta.phase == Phase::ModCall && s.meta.hook_id == Some(2))
                    .unwrap();
                assert_eq!(child.parent_id, Some(component.meta.id));
                assert_eq!(
                    track
                        .spans()
                        .find(|s| s.meta.phase == Phase::Save)
                        .unwrap()
                        .parent_id,
                    Some(child.meta.id)
                );
            } else {
                assert!(live::take(run).is_err());
            }
            counts
        };
        let performance_counts = capture(Mode::Performance);
        let frames_counts = capture(Mode::Frames);
        let diagnostics_counts = capture(Mode::Diagnostics);
        assert_eq!(performance_counts, frames_counts);
        assert_eq!(frames_counts, diagnostics_counts);
    });
}

#[test]
fn wrong_component_cannot_close_a_parent_pair() {
    use horizon_mod_runtime::frame_bench::{live, spans::*};
    use std::time::Instant;
    isolated(|| {
        let run = start();
        let origin = Instant::now();
        live::arm(
            run,
            origin,
            Track::new(
                Lane::Main,
                Limits {
                    spans: 8,
                    depth: 5,
                    transition: 0,
                },
            ),
        )
        .unwrap();
        live::register_components(&["one", "world_atlas"]).unwrap();
        live::edge(run, Edge::Open, 0).unwrap();
        let parent = live::component("world_atlas", Some("client_tick_post"));
        let outer = enter(Hook::Tick);
        observe(event(1, 1)).unwrap();
        {
            let _foreign = live::component("one", Some("client_tick_post"));
            assert_eq!(observe(event(2, 1)), Err(ProbeError::Source));
            let bad = enter(Hook::Tick);
            assert_eq!(observe(event(1, 1)), Err(ProbeError::Source));
            bad.finish(false);
        }
        observe(event(2, 1)).unwrap();
        tick(1, 0, 0, 0);
        outer.finish(true);
        drop(parent);
        live::edge(
            run,
            Edge::Close,
            live::at_us(origin, Instant::now()).unwrap() + 1,
        )
        .unwrap();
        assert!(!live::take(run).unwrap().complete());
        assert_eq!(close(run), Err(ProbeError::Source));
    });
}

#[test]
fn mandatory_replies_require_their_dispatch_even_without_pairs() {
    use horizon_mod_runtime::frame_bench::{live, spans::*};
    use std::time::Instant;
    isolated(|| {
        for target in [Hook::Hud, Hook::Frame, Hook::Tick] {
            for fault in [None, Some("component"), Some("hook"), Some("absent")] {
                let run = start();
                let origin = Instant::now();
                live::arm(
                    run,
                    origin,
                    Track::new(
                        Lane::Main,
                        Limits {
                            spans: 4,
                            depth: 2,
                            transition: 0,
                        },
                    ),
                )
                .unwrap();
                live::register_components(&["one", "world_atlas"]).unwrap();
                live::edge(run, Edge::Open, 0).unwrap();
                call(Hook::Other);
                for (kind, name) in [
                    (Hook::Tick, "client_tick_post"),
                    (Hook::Frame, "render_frame_pre"),
                    (Hook::Hud, "render_gui_post"),
                ] {
                    let _dispatch = match (kind == target, fault) {
                        (true, Some("component")) => Some(live::component("one", Some(name))),
                        (true, Some("hook")) => Some(live::component("world_atlas", Some("other"))),
                        (true, Some("absent")) => None,
                        _ => Some(live::component("world_atlas", Some(name))),
                    };
                    call(kind);
                }
                let result = close(run);
                live::edge(
                    run,
                    Edge::Close,
                    live::at_us(origin, Instant::now()).unwrap() + 1,
                )
                .unwrap();
                live::take(run).unwrap();
                if fault.is_some() {
                    assert_eq!(result, Err(ProbeError::Source), "{target:?} {fault:?}");
                } else {
                    result.unwrap();
                }
            }
        }
    });
}
