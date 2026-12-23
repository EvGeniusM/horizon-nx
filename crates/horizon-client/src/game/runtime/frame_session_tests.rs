// game-module-cfg: any(test, target_os = "horizon")
#![cfg(test)]
use super::*;
use horizon_mod_runtime::frame_bench::{Mode, flags};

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
    let mut s = Session::new(
        Metadata { ..e.meta },
        false,
        Mode::Performance,
        None,
        result.into(),
        [0; 32],
    );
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
fn frame_window_budget_at_density_host_record() {
    let dir = tempdir().unwrap();
    let mut s = synthetic(dir.path());
    s.finish(Reason::Incomplete).unwrap();
    let record: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.path().join("logs/frame-host-v1.jsonl")).unwrap())
            .unwrap();
    let budget = &record["memory_budget"];
    // Runtime hash and three components with 3, 3 and 5 byte IDs.
    assert_eq!(budget["component_bytes"], 282);
    assert_eq!(budget["component_limit_bytes"], s.window.component_budget());
    assert_eq!(
        budget["recording_bytes"],
        s.window.recording_bytes() + 4 * 282
    );
    assert_eq!(budget["export_bytes"], s.window.reserved_bytes() + 24 * 282);
    assert_eq!(budget["storage_limit_bytes"], 1 << 20);
    assert_eq!(budget["heap"]["unavailable"], "before_unavailable");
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
        for (mode, smoke, available, fault) in [
            (Mode::Frames, false, true, "none"),
            (Mode::Frames, true, false, "none"),
            (Mode::Diagnostics, false, true, "none"),
            (Mode::Diagnostics, false, false, "none"),
            (Mode::Diagnostics, true, false, "none"),
            (Mode::Diagnostics, false, true, "missed"),
            (Mode::Diagnostics, false, true, "failed"),
            (Mode::Frames, false, true, "focus"),
        ] {
            let dir = tempdir().unwrap();
            let path = dir.path();
            let (mut s, mut owner, start) = detailed(path, mode, smoke, available);
            let mut reads = 0;
            boundary(&mut s, start, &mut reads);
            let first = s.take_key().unwrap();
            synthetic_b(&mut s, start, true);
            let origin = s.origin.unwrap();
            let t = |dt| move || origin + Duration::from_micros(start + dt);
            let parent = live::scope_with(Phase::Events, t(998));
            let child = live::scope_with(Phase::Input, t(999));
            boundary(&mut s, start + 1000, &mut reads);
            child.finish_with(t(1002));
            parent.finish_with(t(1003));
            let second = s.take_key().unwrap();
            synthetic_b(&mut s, start + 1010, false);
            owner.tick_at(start - 200, start + 1500);
            s.receive_gpu(first, Ok(300), start + 1100);
            let end = start + if smoke { 6_400_000 } else { 30_400_000 };
            if !smoke {
                if fault != "missed" {
                    snapshot(&mut s, start + 10_000_001, fault == "failed");
                }
                snapshot(&mut s, start + 21_000_001, false);
            }
            boundary(&mut s, end, &mut reads);
            s.receive_gpu(second, Ok(900), end + 100);
            owner.return_at(end + 110);
            s.confirm_final(Ok(()));
            if fault == "focus" {
                s.exclude(flags::FOCUS_LOST);
            }
            assert!(
                s.final_reply(Some(Session::ready(end + 200, Server)))
                    .unwrap()
            );
            assert_eq!(path.join("route.done").exists(), fault == "none");
            let script = r#"
from pathlib import Path
import sys
sys.path.insert(0,str(Path(sys.argv[2]).parent))
import nx_frames, nx_frame_evidence as reader
from nx_frame_timing import breakdown
path=Path(sys.argv[1])
smoke,available,fault=sys.argv[3]=='true',sys.argv[4]=='true',sys.argv[5]
record=reader.read_evidence(path)
trace=nx_frames.read_trace(path/'frames-v1.csv',run_id='farm',manifest_sha256='2a'*32)
assert trace.complete, trace.issues
mode=trace.run.mode
assert record['mode']==mode and mode in ('frames','diagnostics')
result=breakdown(trace)
assert [f.wall_us for f in result.frames]==[1000,(6400000 if smoke else 30400000)-1000]
assert [f.server_us for f in result.frames]==[1000,500]
assert [f.server_starts for f in result.frames]==[0,0]
assert [f.phase_us[10] for f in result.frames]==[1,1]
assert [f.phase_us[18] for f in result.frames]==[1,2]
for f in result.frames:
    assert sum(f.phase_us.values())+sum(g.duration_us for g in f.gaps)==f.wall_us
    assert f.frame.cpu_status==('ok' if available else 'unavailable')
assert [trace.gpus[i].received_in for i in range(2)]==[1,None]
assert [trace.gpus[i].duration_us for i in range(2)]==[300,900]
ticks=[s for s in trace.spans.values() if s.lane=='server']
assert len(ticks)==1 and ticks[0].tick_id==1 and ticks[0].clipped_start
assert [f.ticks for f in trace.frames]==[1,0]
assert [c.source for c in trace.checks if c.stage=='ready']==['server','client','client','client','server']
assert record['sampled'][3]==dict(calls=2,replies=2)
assert record['lanes']['main']['zero_us']>=2
memory=mode=='diagnostics' and not smoke
assert len(record['snapshots'])==(2 if memory else 0)
assert len(trace.checks)==5+(2-(fault=='missed') if memory else 0)
if memory:
    assert record['snapshots'][0]['status']==('ok' if fault=='none' else fault)
    assert record['wait_sources']['server']==dict(status='measured',pairs=2-(fault=='missed'))
for c in trace.checks:
    if c.stage=='snapshot':
        s=trace.spans[c.span_id]
        assert record['snapshots'][c.ordinal-1]==dict(ordinal=c.ordinal,status=c.status,
            at_us=s.start_us,end_us=s.end_us,span_id=c.span_id)
req=dict(components=[dict(id=name,version='1',sha256='a'*64,execution='wasm',probes=name=='world_atlas')
    for name in ('appleskin_hzn','world_atlas','zoom')],runtime_sha256='b'*64,
    render_path='wgpu',backend='deko3d',auto=True,radar_mask=0,expected_blips=0)
meta=dict(capture='farm',variant='B',mode=mode,frame_requirements=req,smoke=smoke,
          frame_detail=dict(cpu_epsilon_us=0 if available else None))
errors=reader.validate_evidence(record,meta,trace,'2a'*32)
assert bool(errors)==(fault!='none'),errors
if fault=='focus':
    assert record['failure']==dict(stage='final',code='focus')
elif fault!='none':
    assert any('snapshot' in problem for problem in errors),errors
print('frame evidence',mode,smoke,available,fault,'verified',len(trace.frames),'intervals')
"#;
            assert!(
                std::process::Command::new("python3")
                    .args(["-B", "-c", script])
                    .arg(path)
                    .arg(manifest.join("../../tools/nx_frame_timing.py"))
                    .args([&smoke.to_string(), &available.to_string(), fault])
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
        frame_session::record_startup_failure(
            &owner,
            &result,
            meta,
            Mode::Frames,
            FailureCode::Loading,
        )
        .unwrap();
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
    assert_eq!(record["mode"], "frames");
    assert!(record["components"].is_null() && record["start_us"].is_null());
    assert!(!result.join("frames-v1.csv").exists() && !result.join("route.done").exists());
    frame_session::record_startup_failure(
        &owner,
        &result,
        profile(Variant::B).meta,
        Mode::Performance,
        FailureCode::Failed,
    )
    .unwrap();
    assert_eq!(fs::read(log).unwrap(), bytes);
}

#[test]
fn frame_launch_loading_error_after_claim_keeps_first_record() {
    let dir = tempdir().unwrap();
    let result = dir.path().join("farm");
    fs::create_dir(&result).unwrap();
    let owner = std::sync::OnceLock::new();
    let e = profile(Variant::B);
    let meta = Metadata { ..e.meta };
    let mut s = Session::new(
        Metadata { ..meta },
        false,
        Mode::Diagnostics,
        None,
        result.clone(),
        [0; 32],
    );
    s.evidence = Some(e);
    fs::write(dir.path().join("horizon-resources.json"), b"{").unwrap();
    let create = || -> std::io::Result<_> {
        let pending = frame_session::Launch::new(&owner, s)?;
        assert!(owner.get().is_some());
        if missing_resources(dir.path(), None).is_some() {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        Ok(pending.attach())
    };
    assert!(matches!(create(), Err(e) if e.kind() == std::io::ErrorKind::InvalidData));
    frame_session::record_startup_failure(
        &owner,
        &result,
        meta,
        Mode::Diagnostics,
        FailureCode::Failed,
    )
    .unwrap();
    let log = result.join("logs/frame-host-v1.jsonl");
    let bytes = fs::read(&log).unwrap();
    let record: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(record["mode"], "diagnostics");
    assert_eq!(
        record["failure"],
        serde_json::json!({"stage":"setup","code":"loading"})
    );
    assert!(!result.join("frames-v1.csv").exists() && !result.join("route.done").exists());

    let attached = tempdir().unwrap();
    let mut s = Session::preparing_test(attached.path().into());
    s.evidence = Some(profile(Variant::B));
    let mut game_session = frame_session::Launch::new(&std::sync::OnceLock::new(), s)
        .unwrap()
        .attach();
    assert_eq!(fs::read_dir(attached.path()).unwrap().count(), 0);
    game_session.finish(Reason::Incomplete).unwrap();
    assert!(attached.path().join("logs/frame-host-v1.jsonl").exists());
}

#[test]
fn frame_probe_failure_before_overflow_preserves_both() {
    isolated_owner(|| {
        let dir = tempdir().unwrap();
        let mut s = synthetic(dir.path());
        warmup_source(&mut s);
        let start = 15_000_005;
        s.advance_window(start, |_| unreachable!()).unwrap();
        probes::enter(probes::Hook::Frame).finish(true);
        for i in 1..=4_097 {
            s.advance_window(start + i, |_| unreachable!()).unwrap();
        }
        s.finish(Reason::Incomplete).unwrap();
        let record: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.path().join("logs/frame-host-v1.jsonl")).unwrap())
                .unwrap();
        assert_eq!(
            record["failure"],
            serde_json::json!({"stage":"window","code":"source"})
        );
        let csv = fs::read_to_string(dir.path().join("frames-v1.csv")).unwrap();
        assert!(csv.ends_with(",overflow\n"));
        assert!(!dir.path().join("route.done").exists());
    });
}

#[test]
fn frame_first_fault_within_one_interval() {
    isolated_owner(|| {
        let mut observed = vec![];
        for server in [false, true] {
            for probe_first in [true, false] {
                let dir = tempdir().unwrap();
                let (mut s, mut owner, start) = detailed(dir.path(), Mode::Frames, false, false);
                let mut reads = 0;
                boundary(&mut s, start, &mut reads);
                let bad_probe = || probes::enter(probes::Hook::Frame).finish(true);
                if probe_first {
                    bad_probe();
                }
                // Do not poll the session between either fault and the other.
                let origin = s.origin.unwrap();
                if server {
                    for i in 0..=2_048 {
                        owner.tick_at(start + 2 * i, start + 2 * i + 1);
                    }
                } else {
                    for i in 0..=frame_window::MAIN_SPANS as u64 {
                        let at = origin + Duration::from_micros(start + 2 * i);
                        live::scope_with(Phase::Events, || at)
                            .finish_with(|| at + Duration::from_micros(1));
                    }
                }
                if !probe_first {
                    bad_probe();
                }
                let end = start + 30_000_000;
                boundary(&mut s, end, &mut reads);
                owner.return_at(end + 1);
                s.confirm_final(Ok(()));
                assert!(
                    s.final_reply(Some(Session::ready(end + 2, Server)))
                        .unwrap()
                );
                let record: serde_json::Value = serde_json::from_slice(
                    &fs::read(dir.path().join("logs/frame-host-v1.jsonl")).unwrap(),
                )
                .unwrap();
                observed.push(record["failure"]["code"].clone());
                assert_eq!(record["failure"]["stage"], "window");
                let f = s.window.capture.view().unwrap().footer;
                assert_eq!(f.reason, Reason::Overflow);
                assert_eq!(
                    (f.lost_main, f.lost_server),
                    if server { (0, 1) } else { (1, 0) }
                );
                assert!(!dir.path().join("route.done").exists());
            }
        }
        assert_eq!(observed, ["source", "overflow", "source", "overflow"]);
    });
}

#[test]
fn frame_failed_snapshot_precedes_focus() {
    isolated_owner(|| {
        let dir = tempdir().unwrap();
        let (mut s, mut owner, start) = detailed(dir.path(), Mode::Diagnostics, false, false);
        let mut reads = 0;
        boundary(&mut s, start, &mut reads);
        synthetic_b(&mut s, start, true);
        let key = s.take_key().unwrap();
        s.receive_gpu(key, Ok(100), start + 101);
        snapshot(&mut s, start + 10_000_000, true);
        s.exclude(flags::FOCUS_LOST);
        snapshot(&mut s, start + 20_000_000, false);
        let end = start + 30_000_000;
        boundary(&mut s, end, &mut reads);
        owner.return_at(end + 1);
        s.confirm_final(Ok(()));
        assert!(
            s.final_reply(Some(Session::ready(end + 2, Server)))
                .unwrap()
        );
        let record: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.path().join("logs/frame-host-v1.jsonl")).unwrap())
                .unwrap();
        assert_eq!(
            record["failure"],
            serde_json::json!({"stage":"window","code":"incomplete"})
        );
        assert_eq!(record["snapshots"][0]["status"], "failed");
        assert_eq!(record["snapshots"][1]["status"], "ok");
        assert!(!dir.path().join("route.done").exists());
    });
}

#[test]
fn frame_interrupt_restores_zero_us_on_both_lanes() {
    isolated_owner(|| {
        for accepted in [5, 20, 0] {
            let dir = tempdir().unwrap();
            let (mut s, mut owner, start) = detailed(dir.path(), Mode::Frames, false, false);
            let mut reads = 0;
            let origin = s.origin.unwrap();
            let short = |t| {
                let at = origin + Duration::from_micros(start + t);
                live::scope_with(Phase::Events, || at).finish_with(|| at);
            };
            boundary(&mut s, start, &mut reads);
            for t in [0, 1, 2] {
                short(t);
                owner.tick_at(start + t, start + t);
            }
            if accepted > 0 {
                // Both pending calls before T and calls at/after T can be
                // observed before the owner sees which T the client accepted.
                s.announce();
                for t in [3, 4, 5, 6, 7] {
                    owner.tick_at(start + t, start + t);
                }
                for t in [3, 4] {
                    short(t);
                }
                boundary(&mut s, start + 5, &mut reads);
                for t in [5, 6, 7] {
                    short(t);
                }
                owner.tick_at(start + 8, start + 8);
                short(8);
            }
            if accepted == 20 {
                boundary(&mut s, start + 20, &mut reads);
                // Old timestamp, processed by the owner after publication.
                owner.tick_at(start + 19, start + 19);
            }
            for t in [20, 21, 21, 22] {
                if t == 22 {
                    // A cancelled announcement must not commit this tail.
                    s.announce();
                }
                short(t);
                owner.tick_at(start + t, start + t);
            }
            s.interrupt_owner(&mut owner);
            s.finish(Reason::Incomplete).unwrap();
            let record: serde_json::Value = serde_json::from_slice(
                &fs::read(dir.path().join("logs/frame-host-v1.jsonl")).unwrap(),
            )
            .unwrap();
            for (lane, confirmed) in [("main", 9), ("server", 10)] {
                let counts = &record["lanes"][lane];
                let expected = if accepted == 20 { confirmed } else { accepted };
                assert_eq!(counts["zero_us"], expected, "{lane} end={accepted}");
                assert_eq!(counts["starts"], expected);
                assert_eq!(counts["rows"], 0);
                assert_eq!(counts["lost"], 0);
            }
        }
    });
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
    let limit = frame_window::FrameWindow::new(Metadata { ..e.meta }, false, Mode::Performance)
        .component_budget();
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

use horizon_mod_runtime::frame_bench::{
    Boundary,
    cpu::{Sample, Source},
    gpu::{GpuKey, GpuStatus},
    live,
    spans::Phase,
    wire::CheckSource::Client,
};

fn detailed(
    path: &std::path::Path,
    mode: Mode,
    smoke: bool,
    available: bool,
) -> (Session, frame_server::ServerSlot, u64) {
    let mut e = profile(Variant::B);
    e.expected = vec![
        component("appleskin_hzn"),
        Component {
            probes: true,
            ..component("world_atlas")
        },
        component("zoom"),
    ];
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
    let mut s = Session::new(
        Metadata { ..e.meta },
        smoke,
        mode,
        available.then_some(0),
        path.into(),
        [0; 32],
    );
    s.evidence = Some(e);
    s.start(vec![], "atlas-farm-dense-v3".into());
    s.server_ready(Session::ready(1, Server)).unwrap();
    assert!(!s.activate(2, |_| true).unwrap());
    response(false);
    assert!(s.activate(3, |_| unreachable!()).unwrap());
    let owner = s.test_arm(available);
    s.client_ready(Ok(Session::ready(4, Client))).unwrap();
    s.advance_window(4, |_| unreachable!()).unwrap();
    let start = if smoke { 5_000_005 } else { 15_000_005 };
    s.advance_window(start - 1, |_| Ok(Session::ready(start - 1, Client)))
        .unwrap();
    s.observe_input(PadObservation::Neutral);
    (s, owner, start)
}

fn boundary(s: &mut Session, at_us: u64, reads: &mut u64) {
    s.announce();
    let cpu = s.sample_with(|cpu| {
        *reads += 1;
        let config = cpu.config();
        if config.source == Source::Unavailable {
            cpu.sample()
        } else {
            Sample::Reading {
                thread_id: config.thread_id,
                source: config.source,
                ticks: at_us * 10,
            }
        }
    });
    s.advance(Boundary { at_us, cpu }, |_| {
        Ok(Session::ready(at_us, Client))
    })
    .unwrap();
}

#[test]
fn frame_idle_children_leave_unmeasured_gaps() {
    use horizon_mod_runtime::frame_bench::spans::{Edge, Lane, Limits, Track};
    let run = RunId::new("idle").unwrap();
    let origin = Instant::now();
    let track = Track::new(
        Lane::Main,
        Limits {
            spans: 12,
            depth: 3,
            transition: 2,
        },
    );
    live::arm(run, origin, track).unwrap();
    live::edge(run, Edge::Open, 0).unwrap();
    let us = std::cell::Cell::new(0);
    let now = || origin + Duration::from_micros(us.get());
    let calls = std::cell::RefCell::new(Vec::new());
    let call = |name| calls.borrow_mut().push(name);
    assert!(window_handler::idle_before_control(
        &mut (),
        now,
        Some((
            || {
                call("messages");
                false
            },
            || {
                call("flush");
                live::edge(run, Edge::Advance, 110_000).unwrap();
                us.set(220_000);
            }
        )),
        |_, exit| {
            assert!(!exit);
            call("closing");
            true
        },
        |_| call("entry"),
        |_, ()| {
            call("title");
            us.set(225_000);
            true
        },
        |_| call("packs"),
    ));
    assert_eq!(
        calls.into_inner(),
        ["messages", "flush", "closing", "entry", "title", "packs"]
    );

    // A HOME exit still flushes before the save. No world or pack work follows.
    assert!(!window_handler::idle_before_control(
        &mut (),
        now,
        Some((|| true, || us.set(225_001))),
        |_, exit| !exit,
        |_| unreachable!(),
        |_, ()| unreachable!(),
        |_| unreachable!(),
    ));
    let next = live::scope_with(Phase::Events, now);
    us.set(225_002);
    next.finish_with(now);
    live::edge(run, Edge::Close, 225_003).unwrap();
    let main = live::take(run).unwrap();
    assert!(main.complete());
    assert_eq!(main.counts().zero_us, 4);
    let mut spans = main.spans().collect::<Vec<_>>();
    spans.sort_by_key(|s| s.meta.id);
    let rows = spans
        .iter()
        .map(|s| (s.meta.phase, s.start_us, s.end_us, s.parent_id))
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        [
            (Phase::Idle, 0, 225_000, None),
            (Phase::FlushLogs, 0, 220_000, Some(spans[0].meta.id)),
            (Phase::Idle, 225_000, 225_001, None),
            (Phase::FlushLogs, 225_000, 225_001, Some(spans[2].meta.id)),
            (Phase::Events, 225_001, 225_002, None),
        ]
    );
}

#[test]
fn frame_idle_disabled_skips_clock_and_keeps_operations() {
    let mut calls = Vec::new();
    assert!(window_handler::idle_before_control(
        &mut calls,
        || panic!("idle sampled a disabled clock"),
        None::<(fn() -> bool, fn())>,
        |calls, exit| {
            assert!(!exit);
            calls.push("closing");
            true
        },
        |calls| calls.push("entry"),
        |calls, ()| {
            calls.push("title");
            true
        },
        |calls| calls.push("packs"),
    ));
    assert_eq!(calls, ["closing", "entry", "title", "packs"]);
}

fn synthetic_b(s: &mut Session, start: u64, tick: bool) {
    let origin = s.origin.unwrap();
    let at = |dt| move || origin + Duration::from_micros(start + dt);
    if tick {
        let ticking = live::scope_with(Phase::Tick, at(1));
        let call = live::component_with("world_atlas", Some("client_tick_post"), at(2));
        response(false);
        call.finish_with(at(7));
        ticking.finish_with(at(8));
        s.tick();
    }
    let hud = live::scope_with(Phase::HudPrepare, at(10));
    for (i, (hook, name, tag)) in [
        (probes::Hook::Frame, "render_frame_pre", 6),
        (probes::Hook::Hud, "render_gui_post", 7),
        (probes::Hook::Other, "render_level_stage", 12),
    ]
    .into_iter()
    .enumerate()
    {
        let offset = 11 + 10 * i as u64;
        let scope = live::component_with("world_atlas", Some(name), at(offset));
        let call = probes::enter(hook);
        let mut words = [0; 12];
        words[0] = tag;
        probes::observe(words).unwrap();
        for edge in [1, 2] {
            words[0] = edge;
            words[1] = 1;
            probes::observe_with(words, at(offset + edge as u64)).unwrap();
        }
        call.finish(true);
        scope.finish_with(at(offset + 3));
    }
    live::component_with("zoom", None, at(35)).finish_with(at(35));
    live::component_with("appleskin_hzn", Some("render_gui_post"), at(36)).finish_with(at(37));
    hud.finish_with(at(40));
    s.drawn();
}

fn snapshot(s: &mut Session, at: u64, failed: bool) {
    let origin = s.origin.unwrap();
    let instant = |t| origin + Duration::from_micros(t);
    let control = live::scope_with(Phase::Control, || instant(at));
    let mut times = [instant(at + 1), instant(at + 50)].into_iter();
    if let Some(snapshots) = &mut s.snapshots {
        let check = snapshots.poll_test(
            control.start_us().unwrap(),
            origin,
            || {
                let wait = live::scope_with(Phase::ServerWait, || instant(at + 2));
                wait.finish_with(|| instant(at + 9));
                if failed {
                    serde_json::Value::Null
                } else {
                    serde_json::json!({"server_columns":{"columns":0}})
                }
            },
            || times.next().unwrap(),
        );
        s.record_snapshot(check);
    }
    control.finish_with(|| instant(at + 51));
}

#[test]
fn detailed_session_waits_for_each_owner() {
    isolated_owner(|| {
        for (server_first, focus) in [(true, false), (false, false), (false, true)] {
            let dir = tempdir().unwrap();
            let (mut s, mut owner, start) = detailed(dir.path(), Mode::Frames, true, true);
            let mut reads = 0;
            let mut keys = vec![];
            for i in 0..4 {
                let t = start + i * 1000;
                boundary(&mut s, t, &mut reads);
                synthetic_b(&mut s, t, true);
                let key = s.take_key().unwrap();
                assert_eq!(key.frame_id, u32::try_from(i).unwrap());
                assert!(s.take_key().is_none());
                keys.push(key);
            }
            s.receive_gpu(
                GpuKey {
                    run_id: RunId::new("other").unwrap(),
                    ..keys[0]
                },
                Ok(99),
                start + 3050,
            );
            s.receive_gpu(keys[1], Ok(13), start + 3100);
            s.receive_gpu(keys[0], Ok(7), start + 3200);
            let end = start + 6_000_000;
            owner.tick_at(start - 5, start + 2500);
            boundary(&mut s, end, &mut reads);
            assert!(!s.window.needs_sample());
            assert!(s.take_key().is_none());
            let mut requests = 0;
            assert!(
                !s.drain(end + 1, |_| {
                    requests += 1;
                    Ok(Some(Session::ready(end + 1, Server)))
                })
                .unwrap()
            );
            if focus {
                s.exclude(flags::FOCUS_LOST);
            }
            if server_first {
                owner.return_at(end + 10);
                assert!(!s.drain(end + 10, |_| unreachable!()).unwrap());
            }
            s.receive_gpu(keys[2], Ok(20), end + 1_000_000);
            s.receive_gpu(keys[3], Ok(22), end + 1_000_001);
            if !server_first {
                assert!(!s.drain(end + 1_100_000, |_| unreachable!()).unwrap());
                owner.return_at(end + 2_000_000);
            }
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
            assert!(s.drain(end + 2_000_001, |_| unreachable!()).unwrap());
            s.confirm_final(Ok(()));
            s.finish(Reason::Complete).unwrap();
            s.finish(Reason::Incomplete).unwrap();
            let trace = fs::read_to_string(dir.path().join("frames-v1.csv")).unwrap();
            assert!(trace.ends_with(",complete\n"));
            let intervals = trace.matches("frame,").count();
            assert_eq!(reads as usize, intervals + 1);
            assert_eq!(keys.len(), intervals);
            assert_eq!(requests, 1);
            let d = s.window.capture.details.as_ref().unwrap();
            let [first, second, late, expired] = d.gpu.records() else {
                panic!()
            };
            assert_eq!((first.duration_us, second.duration_us), (Some(7), Some(13)));
            assert_eq!((first.received_in, second.received_in), (Some(3), Some(3)));
            assert_eq!(late.status, GpuStatus::Ok);
            assert_eq!(late.received_in, None);
            assert_eq!(expired.status, GpuStatus::PendingAtClose);
            assert_eq!(dir.path().join("route.done").exists(), !focus);
            if focus {
                assert_eq!(s.failure.unwrap().stage, FailureStage::Final);
            }
        }
    });
}

#[test]
fn detailed_overflow_and_owner_timeout() {
    isolated_owner(|| {
        let before = tempdir().unwrap();
        let (mut s, mut owner, _) = detailed(before.path(), Mode::Frames, true, false);
        s.exclude(flags::FOCUS_LOST);
        s.fail_step();
        owner.poll();
        assert!(owner.begin_tick().is_none());
        assert!(live::lost(RunId::new("farm").unwrap()).is_none());
        assert!(!before.path().join("frames-v1.csv").exists());
        let record: serde_json::Value = serde_json::from_slice(
            &fs::read(before.path().join("logs/frame-host-v1.jsonl")).unwrap(),
        )
        .unwrap();
        assert_eq!(record["mode"], "frames");
        assert_eq!(record["failure"]["code"], "focus");

        for overflow in [false, true] {
            let dir = tempdir().unwrap();
            let (mut s, mut owner, start) = detailed(dir.path(), Mode::Frames, true, false);
            let mut reads = 0;
            boundary(&mut s, start, &mut reads);
            synthetic_b(&mut s, start, true);
            if overflow {
                for i in 1..=4100 {
                    boundary(&mut s, start + 100 + i, &mut reads);
                    assert_eq!(
                        s.take_key().map(|k| k.frame_id),
                        (i < 4096).then_some(i as u32)
                    );
                }
            }
            owner.tick_at(start, start + 100);
            let end = start + 6_000_000;
            boundary(&mut s, end, &mut reads);
            if overflow {
                owner.return_at(end + 1);
            } else {
                drop(owner);
            }
            assert!(
                s.drain(end + 1_000_000, |_| Ok(Some(Session::ready(
                    end + 1,
                    Server
                ))))
                .unwrap()
            );
            s.confirm_final(Ok(()));
            s.finish(Reason::Complete).unwrap();
            let view = s.window.capture.view().unwrap();
            if overflow {
                assert_eq!((view.footer.lost_frames, view.footer.lost_gpu), (5, 5));
                assert_eq!(view.footer.reason, Reason::Overflow);
            } else {
                assert_eq!(view.footer.reason, Reason::Timeout);
                assert_eq!(s.failure.unwrap().code, FailureCode::Timeout);
            }
            assert!(!dir.path().join("route.done").exists());
        }
    });
}

#[test]
#[ignore = "daily"]
fn frame_detail_density() {
    use horizon_mod_runtime::frame_bench::{
        gpu::GpuRecord,
        spans::{Span, Track},
        wire::Check,
    };
    isolated_owner(|| {
        let dir = tempdir().unwrap();
        println!(
            "session={} shared={} owner_reserve={}",
            size_of::<Session>(),
            frame_server::ServerLink::SHARED_BYTES,
            frame_server::ServerLink::OWNER_BYTES
        );
        for mode in [Mode::Performance, Mode::Frames, Mode::Diagnostics] {
            let w = frame_window::FrameWindow::new(profile(Variant::A).meta, false, mode);
            println!(
                "{mode:?} recording={} peak={} component_budget={}",
                w.recording_bytes(),
                w.reserved_bytes(),
                w.component_budget()
            );
        }
        let (mut s, mut owner, start) = detailed(dir.path(), Mode::Diagnostics, false, false);
        let mut reads = 0;
        for i in 0..1800 {
            let at = start + i * 30_000_000 / 1800;
            boundary(&mut s, at, &mut reads);
            synthetic_b(&mut s, at, i % 3 == 0);
            let us = std::cell::Cell::new(at + 41);
            let now = || s.origin.unwrap() + Duration::from_micros(us.get());
            assert!(window_handler::idle_before_control(
                &mut (),
                now,
                Some((
                    || {
                        us.set(at + 42);
                        false
                    },
                    || us.set(at + 43)
                )),
                |_, _| true,
                |_| us.set(at + 44),
                |_, ()| true,
                |_| us.set(at + 45),
            ));
            let key = s.take_key().unwrap();
            s.receive_gpu(key, Ok(42), at + 100);
            if i % 3 == 0 {
                owner.tick_at(at, at + 500);
            }
            if i == 600 || i == 1200 {
                snapshot(&mut s, at + 200, false);
            }
        }
        let end = start + 30_000_000;
        boundary(&mut s, end, &mut reads);
        owner.return_at(end + 1);
        s.confirm_final(Ok(()));
        assert!(
            s.final_reply(Some(Session::ready(end + 2, Server)))
                .unwrap()
        );
        assert_eq!(s.failure, None);
        let f = s.window.capture.view().unwrap().footer;
        let d = s.window.capture.details.as_ref().unwrap();
        let m = d.main.counts();
        let server = d.server.counts();
        assert_eq!(
            (reads, f.frames, f.gpus, f.checks, server.rows),
            (1801, 1800, 1800, 7, 600)
        );
        assert_eq!(
            (m.starts, m.rows, m.zero_us, m.stack_peak),
            (26406, 24606, 1800, 3)
        );
        assert_eq!((m.lost, server.lost), (0, 0));
        for phase in [
            Phase::Idle,
            Phase::AppletMessages,
            Phase::FlushLogs,
            Phase::WorldEntry,
            Phase::ServerPacks,
        ] {
            assert_eq!(
                d.main.spans().filter(|s| s.meta.phase == phase).count(),
                1800
            );
        }
        assert_eq!(s.evidence.as_ref().unwrap().counts.unwrap().tick.calls, 600);
        assert!(dir.path().join("route.done").exists());
        println!(
            "synthetic B {f:?} main={m:?} server={server:?} recording={} peak={} row_bytes frame={} main={} server={} open={} gpu={} check={} index={}",
            s.window.recording_bytes(),
            s.window.reserved_bytes(),
            size_of::<horizon_mod_runtime::frame_bench::Frame>(),
            Track::LIVE_MAIN_BYTES,
            Track::ROW_BYTES,
            size_of::<Span>(),
            size_of::<GpuRecord>(),
            size_of::<Check>(),
            size_of::<u32>()
        );
        for (used, capacity) in [
            (f.frames, 4096),
            (f.gpus, 4096),
            (m.output_peak, frame_window::MAIN_SPANS),
            (server.output_peak, 2048),
            (m.stack_peak, 64),
            (server.stack_peak, 16),
            (m.transition_peak, 128),
            (server.transition_peak, 128),
        ] {
            assert!(used * 5 <= capacity * 4);
        }
    });
    let loaded = density_components();
    mod_platform::testing::with_mods(loaded.into(), || {
        native_entity_refs::tests::with_client_game(|game| {
            let report = game.memory_value();
            let flattened = memory::flatten_report(&report);
            let rows = flattened.capacity() * size_of::<(String, f64)>()
                + flattened
                    .iter()
                    .map(|(key, _)| key.capacity())
                    .sum::<usize>();
            let json = serde_json::to_vec(&report).unwrap().len();
            println!(
                "memory snapshot {} flattened fields, {} B flat, {} B serialized",
                flattened.len(),
                rows,
                json
            );
            // The daily resource shard needs neither a display nor a Wasm package.
            // A local opt-in additionally captures the actual offscreen renderer.
            if let Some(result) = std::env::var_os("HORIZON_DETAIL_TRACE") {
                let _event_loop = native_hooks::particle_count_tests::frame_scene(game);
                density_render(game, result.into());
            }
        });
    });
}

fn density_components() -> Vec<mod_api::ModEntry> {
    use sha2::{Digest, Sha256};
    let Some(dir) = std::env::var_os("HORIZON_DETAIL_PACKAGES") else {
        return vec![];
    };
    let dir = std::path::PathBuf::from(dir);
    let read = |name: &str, digest: &str| {
        let bytes = fs::read(dir.join(name)).unwrap();
        assert_eq!(format!("{:x}", Sha256::digest(&bytes)), digest);
        bytes
    };
    let std = read(
        "horizon-wasm-std.wasm",
        "c1d04e08fb402134fb849ae6cb5d5af518c1e5612d715a75b3757c2a5bd3ec5f",
    );
    let packages = [
        (
            "horizon-mods/appleskin_hzn-0.2.3.hmod",
            "afcdd7a6ff98f3e1118775299e9391512ffe28bfcbbe322ea458fe2ea36d099e",
        ),
        (
            "horizon-mods/world_atlas-0.4.1.hmod",
            "a45f432babc8350c6b3dbdf3b824bf7a67278344021b94f6b2f5cb80e4387d76",
        ),
        (
            "horizon-mods/zoom-3.0.3.hmod",
            "53935d0af3307bbe8fa5057103a62b13a8cb6a69431b3058f3981b9c1313d348",
        ),
    ]
    .into_iter()
    .map(|(name, digest)| {
        drop(read(name, digest));
        let path = dir.join(name);
        let pkg = horizon_mod_package::Package::read(&path).unwrap();
        let module = pkg.wasm(&path).unwrap();
        horizon_mod_wasm::WasmPackage {
            manifest: pkg.manifest,
            module,
        }
    })
    .collect();
    let loaded = horizon_mod_wasm::load(&std, packages);
    assert!(loaded.refused.is_empty(), "{:?}", loaded.refused);
    loaded.initialize(&[]).unwrap();
    assert_eq!(loaded.mods.len(), 3);
    loaded.mods
}

fn density_render(game: &mut Game<'_>, result: std::path::PathBuf) {
    let packages = std::env::var_os("HORIZON_DETAIL_PACKAGES").is_some();
    let mut s = Session::new(
        profile(Variant::B).meta,
        false,
        Mode::Frames,
        None,
        result.clone(),
        [0; 32],
    );
    let elapsed = Duration::from_secs_f64(1.0 / 60.0);
    game.extras_frame(elapsed);
    game.render_and_flip(elapsed).unwrap();
    s.start(vec![], "fixture".into());
    let origin = Instant::now() - Duration::from_secs(16);
    s.origin = Some(origin);
    s.server_ready(Session::ready(1, Server)).unwrap();
    let mut owner = s.test_arm(false);
    live::register_components(&["appleskin_hzn", "world_atlas", "zoom"]).unwrap();
    s.client_ready(Ok(Session::ready(2, Client))).unwrap();
    s.advance_window(3, |_| unreachable!()).unwrap();
    s.advance_window(15_000_003, |_| Ok(Session::ready(15_000_003, Client)))
        .unwrap();
    let mut reads = 0;
    let mut drawn = 0;
    for i in 0..24 {
        let at = live::at_us(origin, Instant::now()).unwrap();
        boundary(&mut s, at, &mut reads);
        if i % 3 == 0 {
            game.client_tick_steps(1, None).unwrap();
            s.tick();
            // The offscreen client has no integrated thread. Synthetic owner
            // work never contributes to the measured main lane.
            owner.tick_at(at, at + 1);
        }
        game.frame_session = Some(Box::new(s));
        game.extras_frame(elapsed);
        let shown = game.render_and_flip(elapsed).unwrap();
        s = *game.frame_session.take().unwrap();
        if shown {
            s.drawn();
            drawn += 1;
        }
    }
    let end = live::at_us(origin, Instant::now()).unwrap();
    s.window.stop_after_current_test();
    boundary(&mut s, end, &mut reads);
    owner.return_at(end + 1);
    assert!(
        s.drain(end + 1_000_000, |_| Ok(Some(Session::ready(
            end + 2,
            Server
        ))))
        .unwrap()
    );
    s.finish(Reason::Complete).unwrap();
    let f = s.window.capture.view().unwrap().footer;
    let d = s.window.capture.details.as_ref().unwrap();
    let m = d.main.counts();
    let server = d.server.counts();
    let calls = d
        .main
        .spans()
        .filter(|s| s.meta.phase == Phase::ModCall)
        .count();
    println!(
        "offscreen packages={packages} drawn={drawn} ticks=8 {f:?} main={m:?} server={server:?} ModCall_rows={calls} projected_main_1800={}",
        m.rows * 1800 / 24
    );
    let atlas = s.log_test_sources();
    assert_eq!(drawn, 24);
    assert_eq!(reads, 25);
    assert_eq!(f.reason, Reason::Complete);
    if packages {
        assert_eq!(&atlas[..3], &[8, 24, 24]);
        assert!(atlas[3] > 0);
        // Re-evaluate the forecast with this sample and a separate allowance
        // for markers not driven by the offscreen fixture.
        let projected = (m.rows + 24 * (24 + 3 + 5)) * 1800 / 24;
        println!(
            "external B projected main={projected} including 24 events, 3 probes and 5 idle rows/frame"
        );
        assert!(projected * 5 <= frame_window::MAIN_SPANS as u64 * 4);
    }
}
