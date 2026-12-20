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
