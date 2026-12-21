// game-module-cfg: any(test, target_os = "horizon")
#![cfg(test)]
use super::*;
use horizon_mod_runtime::frame_bench::flags;

#[test]
fn v3_suppresses_capture_before_world_entry() {
    let named = Some(std::ffi::OsStr::new("/perf"));
    assert!(!profile_capture::env_profile(true, named));
    assert!(profile_capture::env_profile(false, named));
}

use frame_session::{FailureCode, FailureStage, Session};
use horizon_mod_runtime::frame_bench::wire::{CheckSource::Server, Reason};
use pad::{PadObservation, PadPoll};
use std::fs;
use tempfile::tempdir;

#[test]
fn focus_during_script_is_latched() {
    let dir = tempdir().unwrap();
    let mut s = Session::opened(dir.path().into());
    for focused in [false, true] {
        s.exclude(window_handler::frame_input(&WindowEvent::Focused(focused)));
    }
    s.close_test();
    s.final_reply(Some(Session::ready(11200007, Server)))
        .unwrap();
    let csv = fs::read_to_string(dir.path().join("frames-v1.csv")).unwrap();
    let frames: Vec<_> = csv
        .lines()
        .filter(|l| l.starts_with("frame,"))
        .map(|l| l.split(',').collect::<Vec<_>>())
        .collect();
    assert_eq!(
        frames[0][6].parse::<u32>().unwrap() & flags::FOCUS_LOST,
        flags::FOCUS_LOST
    );
    assert_eq!(
        frames.iter().map(|f| f[5]).collect::<Vec<_>>(),
        ["0", "2", "1"]
    );
    assert!(!dir.path().join("route.done").exists());
}

#[test]
fn focus_lost_during_preparation_prevents_success() {
    let dir = tempdir().unwrap();
    let mut s = Session::preparing_test(dir.path().into());
    for focused in [false, true] {
        s.exclude(window_handler::frame_input(&WindowEvent::Focused(focused)));
    }
    s.open_test();
    s.close_test();
    s.final_reply(Some(Session::ready(11200007, Server)))
        .unwrap();
    assert!(!dir.path().join("route.done").exists());
}

#[test]
fn quit_waits_for_final_checks() {
    let dir = tempdir().unwrap();
    let mut s = Session::opened(dir.path().into());
    s.close_test();
    assert!(!s.final_reply(None).unwrap());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    assert!(
        s.final_reply(Some(Session::ready(11200007, Server)))
            .unwrap()
    );
    s.finish(Reason::Incomplete).unwrap();
    assert_eq!(
        fs::read_to_string(dir.path().join("route.done")).unwrap(),
        "atlas-farm-dense-v3-smoke"
    );
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
}

#[test]
fn finish_once_on_shutdown() {
    let dir = tempdir().unwrap();
    let mut s = Session::opened(dir.path().into());
    let path = dir.path().join("frames-v1.csv");
    s.finish(Reason::Incomplete).unwrap();
    let original = fs::read(&path).unwrap();
    s.finish(Reason::Complete).unwrap();
    let mut other = Session::opened(dir.path().into());
    other.close_test();
    assert!(
        other
            .final_reply(Some(Session::ready(11200007, Server)))
            .is_err()
    );
    other.finish(Reason::Complete).unwrap();
    assert_eq!(fs::read(&path).unwrap(), original);
    assert!(!dir.path().join("route.done").exists());
}

#[test]
fn deadlines_do_not_need_a_tick() {
    let dir = tempdir().unwrap();
    let mut s = Session::preparing_test(dir.path().into());
    let limit = s.origin.unwrap() + Duration::from_secs(120);
    assert!(s.time(limit).is_ok());
    assert!(s.time(limit + Duration::from_micros(1)).is_err());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    let dir = tempdir().unwrap();
    let mut s = Session::opened(dir.path().into());
    s.close_test();
    let end = s.origin.unwrap() + Duration::from_micros(21200005);
    assert!(s.time(end).is_ok());
    assert!(s.time(end + Duration::from_micros(1)).is_err());
    assert!(
        fs::read_to_string(dir.path().join("frames-v1.csv"))
            .unwrap()
            .contains("timeout")
    );
}

#[test]
fn client_input_and_shutdown() {
    if std::env::var_os("HORIZON_TEST_RESOURCES").is_none() {
        return;
    }
    native_entity_refs::tests::with_client_game(|game| {
        let dir = tempdir().unwrap();
        game.settings.extras.splitscreen = true;
        assert!(game.split_enabled(false));
        game.frame_session = Some(Box::new(Session::opened(dir.path().into())));
        assert!(!game.split_enabled(false));
        game.settings.extras.splitscreen = false;
        assert!(!game.split_enabled(true));
        assert!(!profile_capture::env_profile(
            game.frame_session.is_some(),
            Some(std::ffi::OsStr::new("/perf"))
        ));
        struct TestLoop;
        impl event_loop::EventLoopCtl for TestLoop {
            fn exit(&self) {
                panic!("early exit")
            }
            fn set_control_flow(&self, _: winit::event_loop::ControlFlow) {}
        }
        game.options.headless = true;
        game.tick_script.test_playing();
        game.focused = true;
        for focused in [false, true] {
            game.handle_window_event_as(
                &TestLoop,
                WindowId::dummy(),
                WindowEvent::Focused(focused),
                input_trace::InputOrigin::User,
            );
            assert!(game.focused);
        }
        use horizon_client::gamepad::PadState;
        game.settings.controller.enabled = false;
        // No routed controller. This must not mask focus loss or imply neutrality.
        game.pad.feed_from(None, PadState::default(), [[0.; 2]; 2]);
        game.poll_pads(&TestLoop);
        let s = game.frame_session.as_mut().unwrap();
        assert_eq!(s.input, PadObservation::Unavailable);
        s.close_test();
        s.final_reply(Some(Session::ready(11200007, Server)))
            .unwrap();
        let mask = |path: &std::path::Path| {
            fs::read_to_string(path.join("frames-v1.csv"))
                .unwrap()
                .lines()
                .find(|line| line.starts_with("frame,"))
                .unwrap()
                .split(',')
                .nth(6)
                .unwrap()
                .parse::<u32>()
                .unwrap()
        };
        assert_eq!(mask(dir.path()), flags::FOCUS_LOST);
        let dir = tempdir().unwrap();
        game.frame_session = Some(Box::new(Session::opened(dir.path().into())));
        for buttons in [0, 1, 0] {
            game.pad.feed_from(
                None,
                PadState {
                    buttons,
                    ..Default::default()
                },
                [[0.; 2]; 2],
            );
            game.poll_pads(&TestLoop);
        }
        let s = game.frame_session.as_mut().unwrap();
        s.close_test();
        s.final_reply(Some(Session::ready(11200007, Server)))
            .unwrap();
        assert_eq!(mask(dir.path()), flags::INTERVENTION);
        for preparing in [true, false] {
            let dir = tempdir().unwrap();
            let session = if preparing {
                Session::preparing_test(dir.path().into())
            } else {
                Session::opened(dir.path().into())
            };
            game.frame_session = Some(Box::new(session));
            for value in [0.3, 0.] {
                game.pad.feed_from(
                    None,
                    PadState {
                        right: [value, 0.],
                        ..Default::default()
                    },
                    [[0.; 2]; 2],
                );
                game.poll_pads(&TestLoop);
            }
            let s = game.frame_session.as_mut().unwrap();
            if preparing {
                s.open_test();
            }
            s.close_test();
            s.final_reply(Some(Session::ready(11200007, Server)))
                .unwrap();
            assert!(!dir.path().join("route.done").exists());
            if !preparing {
                assert_eq!(mask(dir.path()), flags::INTERVENTION);
            }
        }
        let dir = tempdir().unwrap();
        game.frame_session = Some(Box::new(Session::opened(dir.path().into())));
        use horizon_client::camera::CameraType;
        game.apply_camera_type(CameraType::ThirdPersonBack);
        assert_ne!(frame_farm::flags(game) & flags::INTERVENTION, 0);
        game.apply_camera_type(CameraType::FirstPerson);
        assert_eq!(
            game.frame_session.as_ref().unwrap().failure.unwrap().code,
            FailureCode::Perspective
        );
        game.frame_session = Some(Box::new(Session::opened(dir.path().into())));
        game.player =
            Some(PlayerMotion::new(game.motion, Vec3::new(1456.5, 205., 1068.5)).unwrap());
        game.pitch = 45.;
        for yaw in [170., 180.] {
            game.yaw = yaw;
            game.observe_frame();
        }
        assert_eq!(frame_farm::flags(game) & flags::INTERVENTION, 0);
        game.frame_session.as_mut().unwrap().close_test();
        game.stop_frame(false);
        game.stop_frame(false);
        assert_ne!(mask(dir.path()) & flags::INTERVENTION, 0);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    });
}

#[test]
fn input_requires_observation() {
    let dir = tempdir().unwrap();
    let mut s = Session::opened(dir.path().into());
    assert_eq!(
        PadPoll::default().finish(true, false),
        PadObservation::Neutral
    );
    assert_eq!(
        PadPoll::default().finish(false, false),
        PadObservation::Unavailable
    );
    assert_eq!(
        PadPoll::default().finish(true, true),
        PadObservation::Unavailable
    );
    assert_eq!(s.input, PadObservation::Unavailable);
    s.observe_input(PadObservation::Neutral);
    assert_eq!(s.input, PadObservation::Neutral);
    let mut poll = PadPoll::default();
    poll.connection_changed();
    poll.connection_changed();
    s.observe_input(poll.finish(true, false));
    s.observe_input(PadObservation::Neutral);
    assert_eq!(s.input, PadObservation::Unavailable);
    assert!(s.failure.is_none());
}

#[test]
fn transient_pad_activity_wins_over_disconnect() {
    use horizon_client::gamepad::{PadSettings, PadState};
    let settings = PadSettings::default();
    let idle = PadState::default();
    assert_eq!(
        PadPoll::feed(true, idle, [[0.; 2]; 2], &settings),
        PadObservation::Neutral
    );
    assert_eq!(
        PadPoll::feed(false, idle, [[0.; 2], [0.9, 0.]], &settings),
        PadObservation::Active
    );
    for state in [
        PadState {
            buttons: 1,
            ..Default::default()
        },
        PadState {
            right: [0.9, 0.],
            ..Default::default()
        },
    ] {
        let mut poll = PadPoll::default();
        poll.activity(state.active(&settings));
        poll.activity(PadState::default().active(&settings));
        poll.connection_changed();
        let mut s = Session::opened(std::path::PathBuf::new());
        s.observe_input(poll.finish(false, true));
        s.observe_input(PadObservation::Neutral);
        assert_eq!(s.input, PadObservation::Active);
        assert_eq!(s.failure.unwrap().code, FailureCode::Input);
    }
}

#[test]
fn camera_change_is_latched() {
    let mut s = Session::opened(std::path::PathBuf::new());
    s.observe_camera(true);
    s.observe_camera(false);
    assert_eq!(s.failure.unwrap().code, FailureCode::Perspective);
}

#[test]
fn first_failure_survives_shutdown() {
    for stage in [
        FailureStage::Setup,
        FailureStage::Warmup,
        FailureStage::Window,
        FailureStage::Final,
    ] {
        let dir = tempdir().unwrap();
        let mut s = Session::preparing_test(dir.path().into());
        if stage == FailureStage::Warmup {
            s.warmup_test();
        } else if stage != FailureStage::Setup {
            s.open_test();
        }
        if stage == FailureStage::Final {
            s.close_test();
        }
        s.exclude(flags::FOCUS_LOST);
        s.intervention();
        s.finish(Reason::Incomplete).unwrap();
        s.finish(Reason::Complete).unwrap();
        let failure = s.failure.unwrap();
        assert_eq!(failure.stage, stage);
        assert_eq!(failure.code, FailureCode::Focus);
    }
}

#[test]
fn overflow_precedes_late_focus() {
    use horizon_mod_runtime::frame_bench::wire::CheckSource::Client;
    // Lose the first row either while advancing or on the closing edge itself.
    for advanced in [4097, 4096] {
        let dir = tempdir().unwrap();
        let mut s = Session::opened(dir.path().into());
        for i in 1..=advanced {
            s.advance_window(5_000_005 + i, |_| panic!("unexpected check"))
                .unwrap();
        }
        if advanced == 4097 {
            s.exclude(flags::FOCUS_LOST);
        } else {
            assert!(s.failure.is_none());
        }
        s.advance_window(11_000_005, |_| Ok(Session::ready(11_000_005, Client)))
            .unwrap();
        s.exclude(flags::FOCUS_LOST);
        s.final_reply(Some(Session::ready(11_000_006, Server)))
            .unwrap();
        let csv = fs::read_to_string(dir.path().join("frames-v1.csv")).unwrap();
        assert!(csv.ends_with(",overflow\n"));
        assert!(!dir.path().join("route.done").exists());
        let failure = s.failure.unwrap();
        assert_eq!(failure.code, FailureCode::Overflow);
        assert_eq!(failure.stage, FailureStage::Window);
    }
}

#[test]
fn closing_check_failure_belongs_to_final() {
    let dir = tempdir().unwrap();
    let mut s = Session::opened(dir.path().into());
    let result = s.advance_window(11_000_005, |_| Err(frame_farm::FarmError::Herd));
    assert!(result.is_err());
    s.finish(Reason::Incomplete).unwrap();
    assert_eq!(s.failure.unwrap().stage, FailureStage::Final);
}

use frame_evidence::{Component, Evidence};
use horizon_mod_runtime::{
    frame_bench::{
        gpu::RunId,
        wire::{Metadata, Variant},
    },
    frame_probes as probes,
};

fn component(id: &str) -> Component {
    Component {
        id: id.into(),
        version: "1".into(),
        execution: "wasm".into(),
        sha256: "a".repeat(64),
        probes: false,
    }
}
fn profile(variant: Variant) -> Evidence {
    let mut components = vec![component("one"), component("two")];
    let enabled = !matches!(variant, Variant::A);
    if enabled {
        components.push(Component {
            probes: true,
            ..component("three")
        });
    }
    Evidence::new(
        Metadata {
            run_id: RunId::new("farm").unwrap(),
            variant,
            probes: enabled as u32,
            manifest_sha256: [42; 32],
        },
        components,
        "b".repeat(64),
        matches!(variant, Variant::C) as u32,
        4096,
    )
}
#[test]
fn composition_precedes_warmup() {
    let mut e = profile(Variant::A);
    for observed in [
        Ok(vec![]),
        Ok(vec![component("one")]),
        Ok(vec![component("one"), component("two"), component("three")]),
        Ok(vec![component("one"), component("one")]),
        Ok(vec![
            component("one"),
            Component {
                version: "2".into(),
                ..component("two")
            },
        ]),
    ] {
        assert!(e.verify(observed).is_err());
    }
    for (installed, enabled, refused, code) in [
        (false, true, false, FailureCode::Composition),
        (true, false, false, FailureCode::Disabled),
        (true, true, true, FailureCode::Refused),
    ] {
        let valid = vec![component("two"), component("one")];
        let observed = frame_evidence::check_owner(installed, enabled, refused).map(|_| valid);
        assert_eq!(e.verify(observed), Err(code));
    }
    let mut missing = Session::preparing_test(Default::default());
    let mut incomplete = profile(Variant::B);
    assert!(incomplete.verify(Ok(vec![component("one")])).is_err());
    missing.evidence = Some(incomplete);
    assert!(
        missing
            .activate(1, |_| panic!("command before composition"))
            .is_err()
    );
    assert!(missing.preparing());
    assert_eq!(missing.failure.unwrap().code, FailureCode::Composition);
    e.verify(Ok(vec![component("two"), component("one")]))
        .unwrap();
}

// The probe owner is thread-local and remains live after close to serve
// late calls. Wait for thread teardown before letting another test arm.
fn isolated_owner(test: impl FnOnce() + Send + 'static) {
    static OWNER: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = OWNER.lock().unwrap_or_else(|e| e.into_inner());
    std::thread::spawn(test).join().unwrap();
}

fn response(radar: bool) {
    use probes::{Hook, enter, observe};
    let tick = enter(Hook::Tick);
    for tag in [10, 3, 4] {
        let mut words = [0; 12];
        words[0] = tag;
        words[6] = 1;
        words[7] = if radar { 15 } else { 0 };
        observe(words).unwrap();
    }
    tick.finish(true);
}
#[test]
fn one_activation_per_run() {
    isolated_owner(|| {
        let mut commands = [0; 3];
        for (i, variant) in [Variant::A, Variant::B, Variant::C].into_iter().enumerate() {
            let mut s = Session::preparing_test(Default::default());
            let mut e = profile(variant);
            e.verify(Ok(e.expected.clone())).unwrap();
            s.evidence = Some(e);
            let mut command = |line: &str| {
                assert_eq!(line, "atlasbench start");
                commands[i] += 1;
                true
            };
            assert_eq!(s.activate(1, &mut command).unwrap(), i == 0);
            if i != 0 {
                assert!(!s.activate(2, &mut command).unwrap());
                response(i == 2);
                assert!(s.activate(3, &mut command).unwrap());
            }
            probes::abort(RunId::new("farm").unwrap());
        }
        assert_eq!(commands, [0, 1, 1]);
    });
}
fn synthetic(result: &std::path::Path) -> Session {
    let mut e = profile(Variant::B);
    e.verify(Ok(e.expected.clone())).unwrap();
    e.verify_environment(
        e.runtime.clone(),
        true,
        crate::frame_offline::OfflineStatus {
            single_player: true,
            updates_blocked: true,
            services_blocked: true,
        },
    )
    .unwrap();
    let mut s = Session::new(Metadata { ..e.meta }, false, result.into(), [0; 32]);
    s.evidence = Some(e);
    s.start(vec![], "atlas-farm-dense-v3".into());
    s
}
fn warmup_source(s: &mut Session) {
    use horizon_mod_runtime::frame_bench::wire::CheckSource::Client;
    s.server_ready(Session::ready(1, Server)).unwrap();
    assert!(!s.activate(2, |_| true).unwrap());
    assert!(s.preparing());
    response(false);
    assert!(s.activate(3, |_| panic!()).unwrap());
    s.client_ready(Err(frame_farm::FarmError::Waiting)).unwrap();
    assert!(s.preparing());
    assert!(s.activate(4, |_| panic!()).unwrap());
    s.client_ready(Ok(Session::ready(4, Client))).unwrap();
    assert!(!s.preparing());
    let mut advance = |at| {
        s.advance_window(at, |_| Ok(Session::ready(at, Client)))
            .unwrap()
    };
    advance(4);
    advance(15_000_004);
}
fn complete_window(s: &mut Session) {
    use horizon_mod_runtime::frame_bench::wire::CheckSource::Client;
    warmup_source(s);
    s.advance_window(15_000_005, |_| panic!()).unwrap();
    s.observe_input(PadObservation::Neutral);
    response(false);
    for (hook, tag) in [(probes::Hook::Frame, 6), (probes::Hook::Hud, 7)] {
        let call = probes::enter(hook);
        let mut words = [0; 12];
        words[0] = tag;
        probes::observe(words).unwrap();
        call.finish(true);
    }
    s.tick();
    s.drawn();
    s.advance_window(44_999_999, |_| panic!()).unwrap();
    s.drawn();
    s.tick();
    s.advance_window(45_200_000, |_| Ok(Session::ready(45_200_000, Client)))
        .unwrap();
    response(false);
}
#[test]
fn frame_evidence_round_trip() {
    isolated_owner(|| {
        let host = "logs/frame-host-v1.jsonl";
        let early = tempdir().unwrap();
        let mut s = synthetic(early.path());
        assert!(s.activate(2, |_| false).is_err());
        s.fail_step();
        s.finish(Reason::Complete).unwrap();
        let record: serde_json::Value =
            serde_json::from_slice(&fs::read(early.path().join(host)).unwrap()).unwrap();
        assert_eq!(
            record["failure"],
            serde_json::json!({"stage":"activation","code":"command"})
        );
        assert!(record["start_us"].is_null());
        assert!(!early.path().join("frames-v1.csv").exists());
        assert!(!early.path().join("route.done").exists());
        let timeout = tempdir().unwrap();
        let mut s = synthetic(timeout.path());
        assert!(!s.activate(1, |_| true).unwrap());
        assert!(
            s.time(s.origin.unwrap() + Duration::from_secs(121))
                .is_err()
        );
        let failure = s.failure.unwrap();
        assert_eq!(
            (failure.stage, failure.code),
            (FailureStage::Activation, FailureCode::Timeout)
        );
        assert!(timeout.path().join(host).is_file());
        assert!(!timeout.path().join("frames-v1.csv").exists());

        for fault in ["refused", "focus", "host", "csv", "done", "none"] {
            let dir = tempdir().unwrap();
            let path = dir.path();
            check_window_export(path, fault);
        }
    });
}

fn check_window_export(path: &std::path::Path, fault: &str) {
    let mut s = synthetic(path);
    complete_window(&mut s);
    let record = path.join("logs/frame-host-v1.jsonl");
    let done = path.join("route.done");
    let evidence = s.evidence.as_mut().unwrap();
    let observed = if fault == "refused" {
        evidence.verify(Err(FailureCode::Refused))
    } else {
        evidence.verify(Ok(evidence.expected.clone()))
    };
    s.confirm_final(observed);
    match fault {
        "focus" => s.exclude(flags::FOCUS_LOST),
        "host" => {
            fs::create_dir(path.join("logs")).unwrap();
            fs::write(&record, b"prior").unwrap();
        }
        "csv" => fs::write(path.join("frames-v1.csv"), b"prior").unwrap(),
        "done" => fs::create_dir(&done).unwrap(),
        _ => {}
    }
    let outcome = s.final_reply(Some(Session::ready(45_200_001, Server)));
    assert_eq!(outcome.is_err(), matches!(fault, "host" | "csv" | "done"));
    s.finish(Reason::Incomplete).unwrap();
    assert_eq!(done.is_file(), fault == "none");
    let bytes = fs::read(record).unwrap();
    if fault == "host" {
        assert_eq!(bytes, b"prior");
        return;
    }
    let data: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    if matches!(fault, "focus" | "refused" | "csv") {
        assert_eq!(
            data["failure"]["stage"],
            if fault == "csv" { "export" } else { "final" }
        );
        assert_eq!(
            data["failure"]["code"],
            if fault == "csv" { "write" } else { fault }
        );
        return;
    }
    assert_eq!(bytes.last(), Some(&b'\n'));
    assert!(!bytes[..bytes.len() - 1].contains(&b'\n'));
    assert!(!bytes.contains(&b'\r'));
    assert_eq!(data.get("failure"), Some(&serde_json::Value::Null));
    assert_eq!(data["capture"], "farm");
    assert_eq!(data["variant"], "B");
    assert_eq!(data["manifest_sha256"], "2a".repeat(32));
    assert_eq!(data["activation_us"], 2);
    assert_eq!(data["ready_us"], 3);
    assert_eq!(data["start_us"], 15_000_005);
    assert_eq!(data["end_us"], 45_200_000);
    for hook in ["tick", "frame", "hud"] {
        assert_eq!(
            data["hooks"][hook],
            serde_json::json!({"calls": 1, "replies": 1})
        );
    }
    let csv = fs::read_to_string(path.join("frames-v1.csv")).unwrap();
    assert!(csv.contains("end,farm,45200000,2,0,0,5,"));
    assert!(csv.ends_with(",complete\n"));
}

#[test]
#[ignore = "daily"]
fn frame_evidence_python_reader() {
    isolated_owner(|| {
        let manifest = std::path::PathBuf::from(
            std::env::var_os("CARGO_MANIFEST_DIR")
                .unwrap_or_else(|| env!("CARGO_MANIFEST_DIR").into()),
        );
        for fault in ["done", "none"] {
            let dir = tempdir().unwrap();
            let path = dir.path();
            check_window_export(path, fault);
            let script = r#"
from pathlib import Path
import sys
sys.path.insert(0, str(Path(sys.argv[2]).parent))
import nx_frame_evidence as reader, nx_frames
p=Path(sys.argv[1])
r=reader.read_evidence(p)
digest='2a'*32
trace=nx_frames.read_trace(p/'frames-v1.csv',run_id='farm',manifest_sha256=digest)
assert trace.comparable, trace.issues
assert trace.run.variant=='B' and trace.run.probes==1
assert trace.run.cpu_source==trace.run.gpu_scheme=='disabled'
assert not trace.spans and not trace.gpus
assert [f.ticks for f in trace.frames]==[1,1]
assert trace.frames[-1].start_us==44999999
assert [c.source for c in trace.checks]==['server','client','client','client','server']
assert all(c.stage=='ready' for c in trace.checks)
assert (r['start_us'],r['end_us'])==(15000005,45200000)
assert (r['activation_us'],r['ready_us'])==(2,3)
assert all(pair==dict(calls=1,replies=1) for pair in r['hooks'].values())
req=dict(components=[dict(id=name,version='1',sha256='a'*64,execution='wasm',probes=name=='three') for name in ('one','two','three')],runtime_sha256='b'*64,render_path='wgpu',backend='deko3d',auto=True,radar_mask=0,expected_blips=0)
meta=dict(capture='farm',variant='B',mode='performance',frame_requirements=req)
errors=reader.validate_evidence(r,meta,trace,digest)
assert not errors,errors
"#;
            assert!(
                std::process::Command::new("python3")
                    .args(["-B", "-c", script])
                    .arg(path)
                    .arg(manifest.join("../../tools/nx_frame_evidence.py"))
                    .status()
                    .unwrap()
                    .success()
            );
        }
    });
}

#[test]
fn warmup_probe_failure_precedes_open() {
    isolated_owner(|| {
        let dir = tempdir().unwrap();
        let mut s = synthetic(dir.path());
        warmup_source(&mut s);
        let tick = probes::enter(probes::Hook::Tick);
        let mut words = [0; 12];
        words[0] = 10;
        probes::observe(words).unwrap();
        words[0] = 3;
        assert!(probes::observe(words).is_err());
        tick.finish(true);
        assert!(s.advance_window(15_000_005, |_| panic!()).is_err());
        s.fail_step();
        let failure = s.failure.unwrap();
        assert_eq!(
            (failure.stage, failure.code),
            (FailureStage::Warmup, FailureCode::Settings)
        );
        assert!(!dir.path().join("frames-v1.csv").exists());
    });
}

#[test]
fn probe_failure_precedes_focus_or_abort() {
    isolated_owner(|| {
        for (focus, expected) in [
            (true, FailureCode::Source),
            (false, FailureCode::Source),
            (true, FailureCode::Settings),
            (false, FailureCode::Settings),
        ] {
            let dir = tempdir().unwrap();
            let mut s = synthetic(dir.path());
            warmup_source(&mut s);
            s.advance_window(15_000_005, |_| panic!()).unwrap();
            if expected == FailureCode::Settings {
                let hud = probes::enter(probes::Hook::Hud);
                let mut query = [0; 12];
                query[0] = 9;
                let _ = probes::observe(query);
                let mut reply = [0; 12];
                reply[0] = 7;
                let _ = probes::observe(reply);
                hud.finish(true);
            } else {
                probes::enter(probes::Hook::Frame).finish(true);
            }
            if focus {
                s.exclude(flags::FOCUS_LOST)
            }
            s.finish(Reason::Incomplete).unwrap();
            let failure = s.failure.unwrap();
            assert_eq!(
                (failure.stage, failure.code),
                (FailureStage::Window, expected)
            );
        }
    });
}

#[test]
fn interruption_retains_last_accepted_boundary() {
    isolated_owner(|| {
        for advanced in [true, false] {
            let dir = tempdir().unwrap();
            let mut s = synthetic(dir.path());
            warmup_source(&mut s);
            s.advance_window(15_000_005, |_| panic!()).unwrap();
            if advanced {
                s.advance_window(15_101_234, |_| panic!()).unwrap();
            }
            s.finish(Reason::Incomplete).unwrap();
            let record: serde_json::Value = serde_json::from_slice(
                &fs::read(dir.path().join("logs/frame-host-v1.jsonl")).unwrap(),
            )
            .unwrap();
            let csv = fs::read_to_string(dir.path().join("frames-v1.csv")).unwrap();
            let end = if advanced { 15_101_234 } else { 15_000_005 };
            assert!(csv.contains(&format!("end,farm,{end},")));
            assert_eq!(record["end_us"], end);
            assert!(!dir.path().join("route.done").exists());
        }
    });
}

#[test]
fn startup_error_after_reservation_records_failure_without_a_game() {
    let dir = tempdir().unwrap();
    let result = dir.path().join("farm");
    fs::create_dir(&result).unwrap();
    let meta = profile(Variant::B).meta;
    fs::write(dir.path().join("horizon-resources.json"), b"{").unwrap();
    let owner = std::sync::OnceLock::new();
    if missing_resources(dir.path(), None).is_some() {
        frame_session::record_startup_failure(&owner, &result, meta, FailureCode::Loading).unwrap();
    }
    let log = result.join("logs/frame-host-v1.jsonl");
    let bytes = fs::read(&log).unwrap();
    let record: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(record["capture"], "farm");
    assert_eq!(record["manifest_sha256"], "2a".repeat(32));
    assert_eq!(
        record["failure"],
        serde_json::json!({"stage":"setup","code":"loading"})
    );
    assert!(record["components"].is_null() && record["start_us"].is_null());
    assert!(!result.join("frames-v1.csv").exists() && !result.join("route.done").exists());
    frame_session::record_startup_failure(
        &owner,
        &result,
        profile(Variant::B).meta,
        FailureCode::Failed,
    )
    .unwrap();
    assert_eq!(fs::read(log).unwrap(), bytes);
}

#[test]
fn oversized_requirements_are_rejected_before_clone() {
    let dir = tempdir().unwrap();
    let mut s = Session::preparing_test(dir.path().into());
    let mut e = profile(Variant::A);
    e.expected[0].version = "v".repeat(800 * 1024);
    let mut cloned = false;
    let result = s.bind_evidence(e.meta, 0, e.expected[0].version.len(), || {
        cloned = true;
        (e.expected.clone(), e.runtime.clone())
    });
    assert!(!cloned && result.is_err());
    let record: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.path().join("logs/frame-host-v1.jsonl")).unwrap())
            .unwrap();
    assert_eq!(record["failure"]["stage"], "setup");
    assert!(record["components"].is_null());
    assert!(!dir.path().join("frames-v1.csv").exists());
}

#[test]
fn component_text_budget_accounts_for_export() {
    let mut s = Session::preparing_test(Default::default());
    let e = profile(Variant::A);
    let mut components = e.expected;
    let limit = frame_window::FrameWindow::new(Metadata { ..e.meta }, false).component_budget();
    let fixed = components
        .iter()
        .map(|c| c.id.len() + c.execution.len() + c.sha256.len() + c.version.len())
        .sum::<usize>()
        + e.runtime.len();
    components[0].version.push_str(&"x".repeat(limit - fixed));
    s.bind_evidence(e.meta, 0, limit, || (components.clone(), e.runtime))
        .unwrap();
    let evidence = s.evidence.as_mut().unwrap();
    evidence.verify(Ok(components.clone())).unwrap();
    components[0].version.push('x');
    assert_eq!(evidence.verify(Ok(components)), Err(FailureCode::Overflow));
    assert!(evidence.observed.is_none());
}
