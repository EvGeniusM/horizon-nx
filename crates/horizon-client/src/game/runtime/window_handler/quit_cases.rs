use crate::game::{native_entity_refs::tests::with_client_game, native_save::Choice};
use horizon_hooks::native::data::{DataStage, SaveAction, SaveState, SaveStatus};

fn failed_map_write() -> SaveStatus {
    SaveStatus {
        files: 2,
        snapshots: 3,
        error: Some(DataStage::Write),
        retryable: true,
        ..Default::default()
    }
}

fn with_title_quit(status: SaveStatus, test: impl FnOnce(&mut Game<'_>, &TestLoop)) {
    mod_platform::testing::with_mods(Vec::new().into(), || {
        with_client_game(|game| {
            game.title = Some(game.new_title(game.save.root.join("saves")));
            game.native_map.set_save_status(status);
            let event_loop = TestLoop::default();
            assert!(game.request_client_quit());
            game.idle(&event_loop);
            assert_eq!(event_loop.exit_calls.get(), 0);
            assert!(game.pending_save.is_some());
            assert_eq!(game.native_map.take_save_actions(), [SaveAction::Freeze]);
            test(game, &event_loop);
            assert!(game.error.is_none(), "{:?}", game.error);
            assert_eq!(event_loop.exit_calls.get(), 1);
            assert!(game.pending_save.is_none());
        });
    });
}

#[test]
#[ignore = "daily"]
fn client_mod_quit_zero_files_is_not_closed() {
    with_title_quit(
        SaveStatus {
            processing: true,
            ..Default::default()
        },
        |game, event_loop| {
            assert!(!game.request_client_quit());
            game.begin_closing_save(true).unwrap();
            game.native_map.set_save_status(SaveStatus {
                state: SaveState::Closing,
                ..Default::default()
            });
            game.idle(event_loop);
            assert_eq!(event_loop.exit_calls.get(), 0);
            assert!(game.native_map.take_save_actions().is_empty());
            game.native_map.set_save_status(SaveStatus {
                state: SaveState::Closed,
                ..Default::default()
            });
            game.idle(event_loop);
        },
    );
}

fn open_quit_world(game: &mut Game<'_>) -> std::path::PathBuf {
    use horizon_client::{save::WorldPreset, title::WorldOptions};

    let world = game.save.root.join("quit-retry");
    game.options.player_name = Some("QuitTester".into());
    game.settings.simulation_distance = 2;
    game.settings.render_distance = 2;
    let create = WorldOptions {
        world_type: WorldPreset::Flat,
        structures: false,
        ..WorldOptions::default()
    };
    game.open_integrated(
        world.to_str().unwrap(),
        Some("Before"),
        Some(42),
        false,
        Some(&create),
    )
    .unwrap();
    world
}

fn quit_integrated(game: &mut Game<'_>) -> TestLoop {
    game.native_map.set_save_status(failed_map_write());
    let event_loop = TestLoop::default();
    assert!(game.request_client_quit());
    let deadline = Instant::now() + Duration::from_secs(30);
    while game.integrated.is_some() {
        game.idle(&event_loop);
        assert!(game.error.is_none(), "{:?}", game.error);
        assert_eq!(event_loop.exit_calls.get(), 0);
        assert!(Instant::now() < deadline, "integrated server did not stop");
        std::thread::sleep(Duration::from_millis(4));
    }
    event_loop
}

#[test]
#[ignore = "daily"]
fn client_mod_quit_disk_full() {
    use horizon_client::save::{Level, SessionLock};
    use mod_api::{Hooks, ModEntry, ServerHost};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Saves(Arc<AtomicUsize>);
    #[mod_api::__subscriptions]
    impl Hooks for Saves {
        fn world_saved(&self, _: &mut dyn ServerHost, _: &mut mod_api::WorldSavedEvent) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    let saves = Arc::new(AtomicUsize::new(0));
    let mods = vec![ModEntry::new("quit", Box::new(Saves(saves.clone())))].into();
    mod_platform::testing::with_mods(mods, || {
        with_client_game(|game| {
            let world = open_quit_world(game);
            game.integrated
                .as_ref()
                .unwrap()
                .call(|server| server.level.name = "After".into())
                .unwrap();
            let before = saves.load(Ordering::Relaxed);
            let event_loop = quit_integrated(game);
            assert!(!SessionLock::is_locked(&world));
            assert_eq!(Level::read(&world).unwrap().name, "After");
            assert_eq!(game.native_map.take_save_actions(), [SaveAction::Freeze]);
            game.choose_native_save(Choice::Retry);
            game.idle(&event_loop);
            assert_eq!(game.native_map.take_save_actions(), [SaveAction::Retry]);
            assert_eq!(event_loop.exit_calls.get(), 0);

            game.native_map.set_save_status(SaveStatus {
                active: true,
                stalled_ms: 5_000,
                ..failed_map_write()
            });
            for choice in [Choice::Retry, Choice::Discard, Choice::Confirm] {
                game.choose_native_save(choice);
                game.idle(&event_loop);
                assert_eq!(event_loop.exit_calls.get(), 0);
            }
            let actions = game.native_map.take_save_actions();
            assert!(!actions.contains(&SaveAction::Retry));
            assert!(!actions.contains(&SaveAction::Discard));
            game.native_map.set_save_status(SaveStatus::default());
            game.idle(&event_loop);
            assert!(game.error.is_none(), "{:?}", game.error);
            assert!(
                game.native_map
                    .take_save_actions()
                    .contains(&SaveAction::Close)
            );
            assert_eq!(saves.load(Ordering::Relaxed) - before, 1);
            assert_eq!(event_loop.exit_calls.get(), 1);
        });
    });
}

#[test]
#[ignore = "daily"]
fn client_mod_quit_receipt_during_confirmation() {
    with_title_quit(failed_map_write(), |game, event_loop| {
        game.choose_native_save(Choice::Discard);
        game.idle(event_loop);
        assert_eq!(game.native_map.take_save_actions(), [SaveAction::Hold]);
        // A receipt can race the button press after the counts were drawn.
        game.choose_native_save(Choice::Confirm);
        game.native_map.set_save_status(SaveStatus {
            files: 1,
            snapshots: 1,
            ..failed_map_write()
        });
        game.idle(event_loop);
        assert_eq!(event_loop.exit_calls.get(), 0);
        assert!(
            !game
                .native_map
                .take_save_actions()
                .contains(&SaveAction::Discard)
        );

        game.choose_native_save(Choice::Confirm);
        game.native_map.set_save_status(SaveStatus::default());
        game.idle(event_loop);
        let actions = game.native_map.take_save_actions();
        assert!(!actions.contains(&SaveAction::Discard));
        assert!(actions.contains(&SaveAction::Close));
    });
}

#[test]
#[ignore = "daily"]
fn native_save_choice() {
    with_title_quit(failed_map_write(), |game, event_loop| {
        game.choose_native_save(Choice::Discard);
        game.idle(event_loop);
        assert_eq!(game.native_map.take_save_actions(), [SaveAction::Hold]);
        game.choose_native_save(Choice::Cancel);
        // A receipt invalidates the displayed counts, but cancellation is always safe.
        game.native_map.set_save_status(SaveStatus {
            files: 1,
            ..failed_map_write()
        });
        game.idle(event_loop);
        assert_eq!(game.native_map.take_save_actions(), [SaveAction::Resume]);
        game.choose_native_save(Choice::Retry);
        game.idle(event_loop);
        assert_eq!(game.native_map.take_save_actions(), [SaveAction::Retry]);
        game.choose_native_save(Choice::Menu);
        game.idle(event_loop);
        assert_eq!(event_loop.exit_calls.get(), 0);
        assert!(game.client_quit.get() == ClientQuit::Running);
        assert!(game.title.is_some() && game.pending_save.is_none());
        assert_eq!(game.native_map.take_save_actions(), [SaveAction::Resume]);

        assert!(game.request_client_quit());
        game.idle(event_loop);
        assert_eq!(game.native_map.take_save_actions(), [SaveAction::Freeze]);
        game.choose_native_save(Choice::Discard);
        game.idle(event_loop);
        assert_eq!(event_loop.exit_calls.get(), 0);
        assert_eq!(game.native_map.take_save_actions(), [SaveAction::Hold]);
        game.choose_native_save(Choice::Confirm);
        game.idle(event_loop);
        assert_eq!(game.native_map.take_save_actions(), [SaveAction::Discard]);
        assert_eq!(game.native_map.save_status().state, SaveState::Discarded);
    });
}

#[test]
#[ignore = "daily"]
fn client_mod_quit_world_error_returns_to_menu() {
    use horizon_client::{multiplayer::Screen, title::Mode};

    mod_platform::testing::with_mods(Vec::new().into(), || {
        with_client_game(|game| {
            let world = open_quit_world(game);
            // Block only the final metadata replacement, even with elevated permissions.
            let temporary = world.join("level.dat_new");
            std::fs::create_dir(&temporary).unwrap();
            let expected = std::fs::write(&temporary, []).unwrap_err().to_string();
            let event_loop = quit_integrated(game);
            assert_eq!(event_loop.exit_calls.get(), 0);
            assert!(!game.saved_for_exit && game.native_world_save_failed);
            assert!(game.client_quit.get() == ClientQuit::Running);
            assert!(game.remote.is_none() && game.pending_save.is_none());
            assert!(matches!(
                &game.title.as_ref().unwrap().mode,
                Mode::Multiplayer(Screen::Disconnected { reason, to_title: true, .. })
                    if reason.plain().contains(&expected)
            ));
            assert!(
                !game
                    .native_map
                    .take_save_actions()
                    .contains(&SaveAction::Discard)
            );
            assert_eq!(game.native_map.save_status(), failed_map_write());
        });
    });
}

#[test]
#[ignore = "daily"]
fn client_mod_quit_remote_menu_disconnects_once() {
    use horizon_client::{multiplayer::Screen, title::Mode};
    use mod_api::{ClientDisconnectingEvent, ClientHost, Hooks, ModEntry};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Disconnects(Arc<AtomicUsize>);
    #[mod_api::__subscriptions]
    impl Hooks for Disconnects {
        fn client_disconnecting(&self, _: &dyn ClientHost, _: &mut ClientDisconnectingEvent) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    let disconnects = Arc::new(AtomicUsize::new(0));
    let mods = vec![ModEntry::new(
        "quit",
        Box::new(Disconnects(disconnects.clone())),
    )]
    .into();
    mod_platform::testing::with_mods(mods, || {
        with_client_game(|game| {
            game.title = None;
            let (pipe, _server) = horizon_protocol::connection::Pipe::pair();
            game.connect_local(pipe, "QuitTester").unwrap();
            game.native_map.set_save_status(failed_map_write());
            let event_loop = TestLoop::default();
            assert!(game.request_client_quit());
            game.idle(&event_loop);
            assert!(game.remote.is_none() && game.pending_save.is_some());
            assert_eq!(disconnects.load(Ordering::Relaxed), 1);
            game.choose_native_save(Choice::Menu);
            game.idle(&event_loop);
            assert_eq!(event_loop.exit_calls.get(), 0);
            assert!(game.error.is_none() && !game.saved_for_exit);
            assert!(game.client_quit.get() == ClientQuit::Running);
            assert!(game.remote.is_none() && game.pending_save.is_none());
            assert_eq!(disconnects.load(Ordering::Relaxed), 1);
            assert!(matches!(
                &game.title.as_ref().unwrap().mode,
                Mode::Multiplayer(Screen::List { .. })
            ));
            assert_eq!(game.native_map.save_status(), failed_map_write());
        });
    });
}
