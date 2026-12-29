//! A remote window never writes the world. The owner window observes its
//! integrated server's saves and must still wait for its final disk result.
use super::*;
use horizon_client::{
    save::{Level, SessionLock, WorldPreset},
    title::WorldOptions,
};
use std::{
    path::Path,
    sync::mpsc,
    time::{Duration, Instant},
};

#[test]
#[ignore = "daily"]
fn remote_save_with_a_held_lease_is_still_a_silent_noop() {
    native_entity_refs::tests::with_client_game(|game| {
        let (pipe, _server) = horizon_protocol::connection::Pipe::pair();
        game.connect_local(pipe, "RemoteSave").unwrap();
        assert!(game.remote.is_some());
        let saves = game.native_map.install_save_probe();
        let _lease = horizon_client::join_seq::visibility::PassLease::enter();
        let message = game.message.clone();
        assert!(game.save_game().is_ok());
        assert!(game.save_game_with(false).is_ok());
        game.poll_native_server_save();
        assert_eq!(saves.try_recv(), Err(mpsc::TryRecvError::Empty));
        assert_eq!(
            game.message, message,
            "a no-op save must not display a refusal"
        );
    });
}

const TIMEOUT: Duration = Duration::from_secs(30);

fn until<T>(mut poll: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Some(result) = poll() {
            return result;
        }
        assert!(Instant::now() < deadline, "save did not finish");
        std::thread::sleep(Duration::from_millis(4));
    }
}

fn finish_quit(game: &mut Game<'_>) -> horizon_client::Result<()> {
    until(|| match game.poll_closing_save() {
        Ok(false) => None,
        Ok(true) => Some(Ok(())),
        Err(error) => Some(Err(error)),
    })
}

fn flat() -> WorldOptions {
    WorldOptions {
        world_type: WorldPreset::Flat,
        structures: false,
        ..WorldOptions::default()
    }
}

fn with_integrated_world(test: impl FnOnce(&mut Game<'_>, &Path)) {
    mod_platform::testing::with_mods(Vec::new().into(), || {
        native_entity_refs::tests::with_client_game(|game| {
            let world = game.save.root.join("native-save");
            game.options.player_name = Some("SaveTester".into());
            game.settings.simulation_distance = 2;
            game.settings.render_distance = 2;
            game.open_integrated(
                world.to_str().unwrap(),
                Some("Before saving"),
                Some(42),
                false,
                Some(&flat()),
            )
            .unwrap();
            assert!(game.remote.is_some() && SessionLock::is_locked(&world));
            test(game, &world);
        });
    });
}

#[test]
#[ignore = "daily"]
fn native_save_pause_and_autosave() {
    with_integrated_world(|game, world| {
        let saves = game.native_map.install_save_probe();
        game.poll_native_server_save();
        let server = game.integrated.as_ref().unwrap();
        assert_eq!(server.latest_save(), None);
        server.set_paused(true);
        assert_eq!(until(|| server.latest_save()), (1, false));
        // Let the real countdown expire on the first unpaused tick. No client
        // poll between these two saves, even if both server passes have ended.
        server.call(|g| g.ticks_until_autosave = 1).unwrap();
        server.set_paused(false);
        let latest = until(|| server.latest_save().filter(|(n, _)| *n >= 2));
        assert_eq!(latest, (2, false));
        assert_eq!(saves.try_recv(), Err(mpsc::TryRecvError::Empty));
        game.poll_native_server_save();
        game.poll_native_server_save();
        assert_eq!(saves.try_recv(), Ok((1, false)));
        assert_eq!(saves.try_recv(), Err(mpsc::TryRecvError::Empty));

        // A synchronous control save on the server is also visible if the
        // next client action is to quit before its next regular poll.
        game.integrated
            .as_ref()
            .unwrap()
            .call(|g| {
                g.level.name = "Saved on server".into();
                g.save_game().map_err(|e| e.to_string())
            })
            .unwrap()
            .unwrap();
        game.begin_closing_save(true).unwrap();
        assert_eq!(saves.try_recv(), Ok((2, true)));
        finish_quit(game).unwrap();
        assert_eq!(Level::read(world).unwrap().name, "Saved on server");
        assert!(!SessionLock::is_locked(world));
    });
}

#[test]
#[ignore = "daily"]
fn native_save_control_then_quit() {
    // Without a server thread the window owns both the control request
    // and its asynchronous snapshot stages.
    native_entity_refs::tests::with_client_game(|game| {
        let world = game.save.root.join("control-save");
        let create = flat();
        let mut request = world_loading::WorldRequest::new(
            "control-save",
            Some("Before control"),
            Some(42),
            false,
            Some(&create),
            create.rules.registry().clone(),
        )
        .unwrap();
        request.save_root = world.clone();
        game.load_world(request).unwrap();
        game.title = None;
        let saves = game.native_map.install_save_probe();
        let (reply, result) = mpsc::channel();
        game.level.name = "Control".into();
        game.begin_control_save(false, reply).unwrap();
        game.begin_closing_save(true).unwrap();
        assert_eq!(saves.try_recv(), Err(mpsc::TryRecvError::Empty));
        let answer = until(|| {
            assert!(!game.poll_closing_save().unwrap());
            result.try_recv().ok()
        });
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&answer).unwrap(),
            serde_json::json!({"ok":true})
        );
        assert_eq!(saves.try_recv(), Ok((1, true)));
        assert_eq!(Level::read(&world).unwrap().name, "Control");
        assert!(!game.saved_for_exit);
        game.level.name = "Final".into();
        finish_quit(game).unwrap();
        assert_eq!(Level::read(&world).unwrap().name, "Final");
    });
}

#[test]
#[ignore = "daily"]
fn native_save_late_world_error() {
    with_integrated_world(|game, world| {
        let saves = game.native_map.install_save_probe();
        let server = game.integrated.as_ref().unwrap();
        let (ready, waiting) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        assert!(server.post(move |g| {
            g.save_game_with(false).unwrap();
            g.level.name = "Must fail".into();
            ready.send(()).unwrap();
            gate.recv_timeout(TIMEOUT).unwrap();
        }));
        waiting.recv_timeout(TIMEOUT).unwrap();
        game.begin_closing_save(true).unwrap();
        // The probe acknowledges immediately. The world still owns its lock.
        assert_eq!(saves.try_recv(), Ok((1, false)));
        assert!(!game.poll_closing_save().unwrap());
        assert!(SessionLock::is_locked(world));
        // Block only the final metadata replacement, even on a privileged CI
        // account that could still write to a read-only file.
        let temporary = world.join("level.dat_new");
        std::fs::create_dir(&temporary).unwrap();
        let expected = std::fs::write(&temporary, []).unwrap_err().to_string();
        release.send(()).unwrap();
        let error = finish_quit(game).unwrap_err();
        assert!(error.to_string().contains(&expected), "{error}");
        assert!(!game.saved_for_exit);
        assert_eq!(Level::read(world).unwrap().name, "Before saving");
        assert!(!SessionLock::is_locked(world));
    });
}
