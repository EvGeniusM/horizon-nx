use super::*;
use horizon_client::chunk::Chunk;
use horizon_protocol::packets::play::{BlockUpdate, Clientbound, SpawnInfo};
use std::sync::Arc;

struct Probe(u64, bool, Option<u64>);
impl native::Factory for Probe {
    fn id(&self) -> &'static str {
        "probe"
    }
    fn provides_map(&self) -> bool {
        true
    }
    fn map_actions(&self) -> &'static [MapAction] {
        &[MapAction::Toggle, MapAction::Enlarge]
    }
    fn start(&self, session: u64) -> Box<dyn native::Owner> {
        Box::new(Self(session, true, self.2))
    }
}
impl native::Owner for Probe {
    fn map(&mut self) -> Option<&mut dyn MapClient> {
        Some(self)
    }
}
impl MapClient for Probe {
    fn entity_key(&self) -> Option<u64> {
        self.2
    }
    fn enabled(&self) -> bool {
        self.1
    }
    fn action(&mut self, action: MapAction, down: bool) -> Option<&'static str> {
        if action == MapAction::ZoomIn {
            self.2 = down.then_some(14);
        } else if action == MapAction::Toggle && down {
            self.1 = !self.1;
        } else if action == MapAction::Enlarge {
            // A momentary change for the duration of a physical hold.
            self.1 = !down;
        }
        None
    }
    fn tick(&mut self, _: Tick, _: &mut dyn MapRead) {}
    fn frame(&self, view: View) -> Option<HudPacket> {
        (view.visible && view.width > 0 && view.height > 0).then(|| HudPacket {
            rotation: 0.,
            round: false,
            clip_source: false,
            overlay: Vec::new(),
            key: FrameKey {
                session: self.0,
                device: view.device,
                revision: 1,
            },
            rect: [0., 0., 1., 1.],
            source: [0., 0., 1., 1.],
            width: 1,
            height: 1,
            pitch: 4,
            rgba: Some(Arc::from([255; 4])),
        })
    }
    fn feedback(&mut self, _: Ack) {}
}

fn nether_spawn() -> SpawnInfo {
    SpawnInfo {
        dimension_type: 0,
        dimension: "minecraft:the_nether".into(),
        seed: 1,
        game_type: 0,
        previous_game_type: None,
        debug: false,
        flat: false,
        last_death: None,
        portal_cooldown: 0,
        sea_level: 32,
    }
}

#[test]
#[ignore = "daily"]
fn profile_owner_survives_reset() {
    use crate::game::{execution_role::ExecutionRole, native_config_files::bound::Service};
    use horizon_core::geometry::Vec3;
    use native::data::{DataHost, DataStage};
    use std::sync::Mutex;

    static EVENTS: Mutex<Vec<&str>> = Mutex::new(Vec::new());
    fn note(event: &'static str) {
        EVENTS.lock().unwrap().push(event);
    }
    fn count(event: &str) -> usize {
        EVENTS
            .lock()
            .unwrap()
            .iter()
            .filter(|&&e| e == event)
            .count()
    }

    struct Writer(u64);
    impl native::Factory for Writer {
        fn id(&self) -> &'static str {
            "writer"
        }
        fn capabilities(&self) -> &'static [&'static str] {
            &["native-data-v1", "map-host-v2"]
        }
        fn provides_map(&self) -> bool {
            true
        }
        fn map_actions(&self) -> &'static [MapAction] {
            &[MapAction::Enlarge]
        }
        fn start(&self, _: u64) -> Box<dyn native::Owner> {
            note("start");
            Box::new(Self(0))
        }
    }
    impl native::Owner for Writer {
        fn attach(&mut self, session: u64, source: MapSource) {
            assert_eq!(self.0, 0);
            assert!(matches!(source.origin, Origin::Server(_)));
            self.0 = session;
            note("attach");
        }
        fn detach(&mut self, session: u64) {
            assert_eq!(self.0, session);
            self.0 = 0;
            note("detach");
        }
        fn service(&mut self, _: u64, host: &mut dyn DataHost) {
            assert!(host.ready());
            note("service");
        }
        fn map(&mut self) -> Option<&mut dyn MapClient> {
            Some(self)
        }
        fn shutdown(&mut self) {
            note("shutdown");
        }
    }
    impl MapClient for Writer {
        fn tick(&mut self, tick: Tick, _: &mut dyn MapRead) {
            assert_eq!(tick.session, self.0);
        }
        fn action(&mut self, _: MapAction, down: bool) -> Option<&'static str> {
            note(if down { "down" } else { "up" });
            None
        }
        fn frame(&self, view: View) -> Option<HudPacket> {
            Probe(self.0, true, None).frame(view)
        }
        fn feedback(&mut self, ack: Ack) {
            assert_eq!(ack.key.session, self.0);
            note("ack");
        }
    }

    crate::game::native_entity_refs::tests::with_client_game(|game| {
        let _server = crate::game::native_client_session::tests::logged_client(game);
        let remote = game.remote.as_mut().unwrap();
        remote.session.address = "one.example".into();
        remote.level = "minecraft:overworld".into();
        game.player =
            Some(horizon_client::motion::PlayerMotion::new(game.motion, Vec3::ZERO).unwrap());
        game.title = None;
        game.pause = false;
        let dir = tempfile::tempdir().unwrap();
        let root = || dir.path().to_owned();
        let mut registry = native::Registry::default();
        game.tick_native_map_with(&registry, || panic!("empty registry opened a profile"));
        assert!(game.native_map.clients.session.is_none());
        registry.register(&Probe(0, true, None)).unwrap();
        game.tick_native_map_with(&registry, root);
        assert!(game.native_map.supports(MapAction::Toggle));
        game.native_map = State::default();

        let mut registry = native::Registry::default();
        registry.register(&Writer(0)).unwrap();
        let tick = |game: &mut Game<'_>| game.tick_native_map_with(&registry, root);
        for role in [
            ExecutionRole::DedicatedServer,
            ExecutionRole::IntegratedServer,
        ] {
            game.options.execution_role = role;
            tick(game);
        }
        game.options.execution_role = ExecutionRole::Client;
        game.options.split_guest = true;
        tick(game);
        game.options.split_guest = false;
        assert_eq!(count("start"), 0);

        tick(game);
        assert_eq!((count("start"), count("attach")), (1, 1));
        let view = View {
            width: 640,
            height: 360,
            visible: true,
            device: 1,
            ..Default::default()
        };
        let old = game.native_map.frame(view).unwrap().key;
        game.native_map.action(MapAction::Enlarge, true);
        game.pause = true;
        tick(game);
        game.pause = false;
        let player = game.player.take();
        tick(game);
        game.title = Some(game.new_title(game.save.root.clone()));
        tick(game);
        assert_eq!((count("service"), count("detach")), (3, 0));
        game.remote.as_mut().unwrap().logged_in = false;
        tick(game);
        assert_eq!((count("service"), count("detach")), (4, 1));
        assert_eq!((count("down"), count("up")), (1, 1));
        assert!(game.native_map.frame(view).is_none());
        assert!(!game.native_map.supports(MapAction::Enlarge));

        game.player = player;
        game.title = None;
        game.remote.as_mut().unwrap().logged_in = true;
        tick(game);
        game.native_map.action(MapAction::Enlarge, false);
        assert_eq!(count("up"), 1);
        game.enter_remote_dimension(
            &nether_spawn(),
            false,
            horizon_client::level_loading::Reason::Other,
        );
        // The level packet drops the old player before the replacement spawns.
        game.player =
            Some(horizon_client::motion::PlayerMotion::new(game.motion, Vec3::ZERO).unwrap());
        tick(game);
        game.native_map.reload();
        tick(game);
        let current = game.native_map.frame(view).unwrap().key;
        assert_ne!(old.session, current.session);
        assert_eq!((count("attach"), count("detach")), (4, 3));
        for (key, device) in [(old, 1), (current, 2), (current, 1)] {
            game.native_map.feedback(
                Ack {
                    key,
                    submitted: true,
                },
                device,
            );
        }
        assert_eq!(count("ack"), 1);

        game.remote.as_mut().unwrap().session.address = "unknown".into();
        assert!(game.native_map_packet([640, 360], 1.).is_none());
        tick(game);
        assert!(game.native_map.frame(view).is_none());
        assert!(!game.native_map.supports(MapAction::Enlarge));
        for address in ["two.example", "three.example"] {
            game.remote.as_mut().unwrap().session.address = address.into();
            tick(game);
            assert!(game.native_map.frame(view).is_some());
        }
        assert_eq!((count("attach"), count("detach")), (6, 5));
        assert_eq!((count("start"), count("shutdown")), (1, 0));
        let claim = || Service::start(dir.path(), &registry, &["writer"], "writer");
        assert!(matches!(claim(), Err(DataStage::Busy)));
        game.native_map = State::default();
        assert_eq!(count("shutdown"), 1);
        assert!(claim().is_ok());
    });
}

fn check_biome_batch(game: &mut Game<'_>, tick: Tick) {
    use horizon_core::position::BlockPos;

    let level = game.native_client_level().unwrap();
    let center = [-8, 64, 8];
    let edge = (0..64)
        .map(|y| [-1, y, 8])
        .find(|&[x, y, z]| {
            game.streaming
                .biome_zoom
                .quart_at_block(BlockPos::new(x, y, z))[0]
                == 0
        })
        .unwrap();
    let mut history = History::default();
    let mut view = Window::new(game, &mut history, tick);
    let stamp = view.stamp([-1, 0]).stamp;
    let mut out = [None, None];
    let positions = [center, edge];
    let result = view.biomes(stamp, &positions, &mut out);
    assert_eq!((result.status, result.count), (ReadStatus::Absent, 0));
    assert_eq!(out, [None, None]);
    assert_eq!(view.left, tick.bytes);
    assert!(game.world.chunks.get_chunk(0, 0).is_none());

    let mut neighbor = Chunk::empty(0, 0);
    let desert = world_biomes!(game).id("minecraft:desert");
    for y in 0..neighbor.sections.len() as i32 * 4 {
        for z in 0..4 {
            neighbor.set_biome_cell(0, y, z, desert);
        }
    }
    game.world.chunks.insert((0, 0), Arc::new(neighbor));
    history.biomes_changed(0, 0);
    let expected = positions.map(|pos| game.level_client_biome(level, pos));
    assert_eq!(expected[1].as_deref(), Some("minecraft:desert"));
    let mut view = Window::new(game, &mut history, tick);
    assert_eq!(
        view.biomes(stamp, &positions, &mut out).status,
        ReadStatus::Stale
    );
    let current = view.stamp([-1, 0]).stamp;
    let result = view.biomes(current, &positions, &mut out);
    assert_eq!((result.status, result.count), (ReadStatus::Complete, 2));
    assert_eq!(out, expected);
    let costs = expected
        .each_ref()
        .map(|name| size_of_val(name) + name.as_ref().unwrap().len());
    assert_eq!(view.left, tick.bytes - costs[0] - costs[1]);
    for invalid in [[0, 64, 8], [-8, tick.max_y, 8]] {
        assert_eq!(
            view.biomes(current, &[invalid], &mut out).status,
            ReadStatus::Error
        );
    }
    let short = Tick {
        bytes: costs[0],
        ..tick
    };
    let mut view = Window::new(game, &mut history, short);
    let result = view.biomes(current, &[center; 2], &mut out);
    assert_eq!((result.status, result.count), (ReadStatus::More(1), 1));
    let tiny = Tick {
        bytes: costs[0] - 1,
        ..tick
    };
    let mut view = Window::new(game, &mut history, tiny);
    assert_eq!(
        view.biomes(current, &[center], &mut out).status,
        ReadStatus::Error
    );
    game.world.chunks.remove(&(0, 0));
}

#[test]
#[ignore = "daily"]
fn loaded_window_follows_client_generation() {
    crate::game::native_entity_refs::tests::with_client_game(|game| {
        let coords = [-1, 0];
        let mut history = History::default();
        let mut tops = [0; 256];
        let mut samples = [Sample::default(); 2];
        let tick = Tick {
            session: 7,
            min_y: -64,
            max_y: 320,
            bytes: 8192,
            micros: 1_000_000,
            ..Tick::default()
        };
        let missing = Window::new(game, &mut history, tick)
            .heights(coords, &mut tops)
            .status;
        assert_eq!(missing, ReadStatus::Absent);
        let _server = crate::game::native_client_session::tests::logged_client(game);
        let stone = game
            .pack
            .assets
            .registry
            .default_state("minecraft:stone")
            .unwrap();
        let dirt = game
            .pack
            .assets
            .registry
            .default_state("minecraft:dirt")
            .unwrap();
        let mut column = Chunk::empty(-1, 0);
        let pos = [-13, 69, 4];
        column.set(pos[0], pos[1], pos[2], stone.0);
        game.world.chunks.insert((-1, 0), Arc::new(column.clone()));
        check_biome_batch(game, tick);
        let mut view = Window::new(game, &mut history, tick);
        let result = view.heights(coords, &mut tops);
        assert_eq!(result.status, ReadStatus::Complete);
        assert_eq!(tops[4 * 16 + 3], 70);
        assert_eq!(tops[0], -64);
        let old = result.stamp;
        assert_eq!(view.states(old, &[pos], &mut samples).count, 1);
        assert_eq!(samples[0].state, stone.0);
        assert_eq!(Some(samples[0].color), game.block_state_map_color(stone));
        let short = Tick {
            bytes: size_of::<Sample>(),
            ..tick
        };
        let mut view = Window::new(game, &mut history, short);
        assert_eq!(
            view.states(old, &[pos, pos], &mut samples).status,
            ReadStatus::More(1)
        );
        assert_eq!(view.heights(coords, &mut tops).status, ReadStatus::More(0));
        game.apply_packet(Clientbound::BlockUpdate(BlockUpdate {
            pos,
            state: dirt.0 as i32,
        }))
        .unwrap();
        let mut view = Window::new(game, &mut history, tick);
        let resume_old = view.states(old, &[pos], &mut samples).status;
        assert_eq!(resume_old, ReadStatus::Stale);
        let edit = view.heights(coords, &mut tops).stamp;
        let mut expired = Window::new(game, &mut history, Tick { micros: 0, ..tick });
        assert_eq!(
            expired.states(edit, &[pos], &mut samples).status,
            ReadStatus::More(0)
        );
        let mut view = Window::new(game, &mut history, tick);
        assert_eq!(tops[4 * 16 + 3], 70);
        assert_eq!(view.states(edit, &[pos], &mut samples).count, 1);
        assert_eq!(samples[0].state, dirt.0);
        assert_eq!(view.tints(edit, &[pos], &mut [None]).count, 1);
        game.forget_all_remote_columns();
        assert_eq!(
            Window::new(game, &mut history, tick).stamp(coords).status,
            ReadStatus::Absent
        );
        game.world.chunks.insert((-1, 0), Arc::new(column));
        let new = Window::new(game, &mut history, tick).stamp(coords).stamp;
        assert_ne!(old.load, new.load);
        let spawn = nether_spawn();
        let before = game.native_map.generation;
        let mut registry = native::Registry::default();
        registry.register(&Probe(0, true, Some(15))).unwrap();
        game.native_map.session = tick.session;
        game.native_map.clients.session =
            Some(registry.start_client(&["probe"], tick.session).unwrap());
        let view = View {
            width: 1280,
            height: 720,
            scale: 2.,
            visible: true,
            device: 1,
            position: [-0.5, 0.5],
            ..Default::default()
        };
        assert!(game.native_map.frame(view).is_some());
        game.enter_remote_dimension(&spawn, false, horizon_client::level_loading::Reason::Other);
        assert_ne!(before, game.native_map.generation);
        let frame_after_switch = game.native_map.frame(view);
        assert!(frame_after_switch.is_none());
    });
}

#[test]
fn only_biome_and_load_changes_invalidate_neighbor_tints() {
    let mut history = History::default();
    history.watched.insert([0, 0], (Stamp::default(), false));
    history.watched.insert([5, 1], (Stamp::default(), true));
    history.finish_tick();
    history.changed(0, 0, true);
    assert!(!history.load_lost);
    history.changed(4, 2, false);
    assert_eq!(history.watched[&[5, 1]].0.revision, 0);
    history.biomes_changed(4, 2);
    assert!(!history.load_lost);
    assert_eq!(history.watched[&[5, 1]].0.revision, 1);
    history.changed(5, 1, true);
    assert!(history.watched.is_empty());
    assert!(history.load_lost);
}

#[test]
fn edits_keep_the_published_frame_but_a_new_load_invalidates_it() {
    let mut registry = native::Registry::default();
    registry.register(&Probe(0, true, Some(15))).unwrap();
    let mut state = State {
        session: 1,
        ..Default::default()
    };
    state.clients.session = Some(registry.start_client(&["probe"], 1).unwrap());
    let view = View {
        width: 1280,
        height: 720,
        scale: 2.,
        visible: true,
        device: 1,
        position: [-0.5, 0.5],
        ..Default::default()
    };
    state
        .history
        .watched
        .insert([-1, 0], (Stamp::default(), true));
    state.history.finish_tick();
    let key = state.frame(view).unwrap().key;
    state.changed(-1, 0, false);
    assert_eq!(state.history.watched[&[-1, 0]].0.revision, 1);
    assert_eq!(state.frame(view).map(|p| p.key), Some(key));
    state.changed(0, 0, true);
    assert_eq!(state.frame(view).map(|p| p.key), Some(key));
    state.changed(-1, 0, true);
    assert!(state.frame(view).is_none());
    state.reset();
    assert!(state.frame(view).is_none());
}

impl State {
    fn frame(&mut self, view: View) -> Option<HudPacket> {
        self.frame_with(view, |_, _, _| {})
    }
    pub(in crate::game) fn install_probe(&mut self) -> &'static [MapAction] {
        let mut registry = native::Registry::default();
        registry.register(&Probe(0, true, Some(15))).unwrap();
        self.clients.session = Some(registry.start_client(&["probe"], 1).unwrap());
        self.session = 1;
        registry.map_actions()
    }

    pub(in crate::game) fn probe_visible(&mut self) -> bool {
        self.clients.map().unwrap().enabled()
    }
}

#[test]
fn hidden_map_is_not_a_gap() {
    let mut state = State::default();
    state.install_probe();
    let view = View {
        width: 640,
        height: 360,
        visible: true,
        ..Default::default()
    };
    assert!(state.frame(view).is_some());
    state.action(MapAction::Toggle, true);
    assert!(state.frame(view).is_none());
    state.action(MapAction::Toggle, false);
    state.action(MapAction::Toggle, true);
    assert!(
        state
            .frame(View {
                visible: false,
                ..view
            })
            .is_none()
    );
    assert!(state.frame(view).is_some());
    assert_eq!((state.stats.frames, state.stats.gaps), (2, 0));
    state.history.load_lost = true;
    assert!(state.frame(view).is_none());
    assert_eq!((state.stats.gaps, state.stats.lost), (1, 1));
}

#[test]
#[ignore = "daily"]
fn loaded_history_covers_both_sample_windows() {
    crate::game::native_entity_refs::tests::with_client_game(|game| {
        let _server = crate::game::native_client_session::tests::logged_client(game);
        let mut history = History::default();
        let column = Arc::new(Chunk::empty(0, 0));
        for z in 0..65 {
            for x in 0..128 {
                game.world.chunks.insert((x, z), column.clone());
            }
        }
        let mut view = Window::new(game, &mut history, Tick::default());
        let start = Instant::now();
        for z in 0..65 {
            for x in 0..128 {
                assert_eq!(view.stamp([x, z]).status, ReadStatus::Complete, "{x},{z}");
            }
        }
        let count = view.history.watched.len();
        println!(
            "{count} stamps, capacity={}, stamp payload={} bytes, elapsed={:?}",
            view.history.watched.capacity(),
            count * size_of::<([i32; 2], (Stamp, bool))>(),
            start.elapsed()
        );
        view.history.finish_tick();
        view.stamp([1, 1]);
        view.history.finish_tick();
        assert_eq!(view.history.watched.len(), 1);
    });
}

#[test]
#[ignore = "daily"]
fn map_entities_client_only() {
    use crate::game::native_entity_refs::tests::{with_client_game, with_game};
    use horizon_core::geometry::Vec3;
    let read = |game: &Game<'_>, level| {
        let mut found = Vec::new();
        let status = Entities {
            game,
            bounds: None,
            cursor: &mut None,
            budget: Tick {
                level,
                bytes: 4096,
                micros: 10_000,
                ..Default::default()
            },
        }
        .visit([-1.; 3], [0.8, 2., 1.], &mut |batch| {
            found.extend_from_slice(batch);
            true
        });
        (status, found)
    };
    with_client_game(|game| {
        assert_eq!(read(game, 0).0, EntityStatus::Unavailable);
        let _server = crate::game::native_client_session::tests::logged_client(game);
        game.player =
            Some(horizon_client::motion::PlayerMotion::new(game.motion, Vec3::ZERO).unwrap());
        game.spawn_entity(15, "minecraft:pig", [1., 0., 0.], [0.; 3]);
        game.spawn_entity(16, "minecraft:pig", [2., 0., 0.], [0.; 3]);
        let level = game.map_level();
        let (status, found) = read(game, level);
        assert_eq!(status, EntityStatus::Complete);
        assert_eq!(found.len(), 1);
        assert_eq!(
            (found[0].id, found[0].kind.as_str(), found[0].position),
            (15, "minecraft:pig", [1., 0., 0.])
        );
        assert_eq!(read(game, level ^ 1).0, EntityStatus::Unavailable);
        game.remove_entity(15);
        let (status, found) = read(game, level);
        assert_eq!(status, EntityStatus::Complete);
        assert!(found.is_empty());
        game.spawn_entity(17, "minecraft:item", [0.; 3], [0.; 3]);
        game.dropped.push(horizon_client::entities::ItemEntity::new(
            17,
            horizon_items::items::ItemStack::new("minecraft:stone", 1),
            Vec3::ZERO,
            Vec3::ZERO,
            0.,
        ));
        assert_eq!(
            read(game, level).1[0].item.as_deref(),
            Some("minecraft:stone")
        );
        game.native_map.install_probe();
        game.native_map.sampled = Some((1, 15));
        game.screen = crate::game::Screen::Options;
        let _ = game.hud_layers([640, 480]);
        assert!(game.native_map.sampled.is_none());
    });
    with_game(|game| assert_eq!(read(game, game.map_level()).0, EntityStatus::Unavailable));
}

#[test]
fn map_entities_hidden() {
    let mut state = State::default();
    state.install_probe();
    state.latest = Some(Tick::default());
    let view = View {
        width: 640,
        height: 360,
        visible: true,
        ..Default::default()
    };
    let queries = std::cell::Cell::new(0);
    let sample = |_: &mut dyn MapClient, _: Tick, _: &mut Cursor| queries.set(queries.get() + 1);
    for _ in 0..2 {
        assert!(state.frame_with(view, sample).is_some());
    }
    assert_eq!(queries.get(), 1);
    assert!(
        state
            .frame_with(
                View {
                    visible: false,
                    ..view
                },
                sample
            )
            .is_none()
    );
    assert_eq!(queries.get(), 1);
    state.frame_with(view, sample);
    assert_eq!(queries.get(), 2);
    state.hide();
    state.frame_with(view, sample);
    assert_eq!(queries.get(), 3);
    state.action(MapAction::Toggle, true);
    state.frame_with(view, sample);
    assert_eq!(queries.get(), 3);
    state.action(MapAction::Toggle, true);
    state.frame_with(view, sample);
    assert_eq!(queries.get(), 4);
    let change = |state: &mut State, down| {
        let map = state.clients.map().unwrap();
        map.action(MapAction::ZoomIn, down);
        assert!(state.frame_with(view, sample).is_some());
        assert!(state.frame_with(view, sample).is_some());
    };
    change(&mut state, true);
    assert_eq!(queries.get(), 5);
    change(&mut state, false);
    assert_eq!(queries.get(), 5);
    change(&mut state, true);
    assert_eq!(queries.get(), 6);
}

#[test]
#[ignore = "daily"]
fn map_entities_bounded() {
    crate::game::native_entity_refs::tests::with_client_game(|game| {
        let _server = crate::game::native_client_session::tests::logged_client(game);
        for id in 10..412 {
            game.spawn_entity(id, "minecraft:pig", [1., 0., 0.], [0.; 3]);
        }
        let mut cursor = None;
        let mut seen = Vec::new();
        let mut found = None;
        let mut history = History::default();
        game.world
            .chunks
            .insert((1, 0), Arc::new(Chunk::empty(1, 0)));
        let mut heights = [0; 256];
        for n in 1..=51 {
            if n == 2 {
                // A shrink before the resume point must not eat the ninth body.
                game.remove_entity(10);
            }
            let mut terrain = Window::new(
                game,
                &mut history,
                Tick {
                    bytes: 1024,
                    micros: 1_000_000,
                    ..Tick::default()
                },
            );
            assert_eq!(terrain.heights([1, 0], &mut heights).count, 256);
            assert_eq!(terrain.left, 0);
            let mut reader = Entities {
                game,
                bounds: None,
                cursor: &mut cursor,
                budget: Tick {
                    level: game.map_level(),
                    ..Default::default()
                },
            };
            let start = seen.len();
            let shift = f64::from(n) * 0.01;
            let status = reader.visit(
                [-1. + shift, -1., -1.],
                [2. + shift, 2., 2.],
                &mut |batch| {
                    seen.extend_from_slice(batch);
                    true
                },
            );
            assert!(seen.len() - start <= 8);
            if status == EntityStatus::Complete {
                found = Some(n);
                break;
            }
            assert_eq!(status, EntityStatus::Exhausted);
        }
        assert_eq!(found, Some(51));
        assert_eq!(
            seen.iter().map(|s| s.id).collect::<Vec<_>>(),
            (10..412).collect::<Vec<_>>()
        );
        let target = &seen[401];
        let live = |game: &Game<'_>| {
            Entities {
                game,
                bounds: None,
                cursor: &mut None,
                budget: Tick {
                    level: game.map_level(),
                    ..Default::default()
                },
            }
            .resolve(target.id, target.instance)
        };
        assert!(live(game).is_some());
        game.remove_entity(411);
        assert!(live(game).is_none());
        game.spawn_entity(411, "minecraft:pig", [1., 0., 0.], [0.; 3]);
        assert!(live(game).is_none());
    });
}

#[test]
fn native_save_profile_switch_waits_for_edits_and_close() {
    use native::data::{DataHost, DataStage, SaveAction, SaveState, SaveStatus};

    struct Factory;
    struct Writer(SaveStatus);
    impl native::Factory for Factory {
        fn id(&self) -> &'static str {
            "writer"
        }
        fn capabilities(&self) -> &'static [&'static str] {
            &["native-data-v1"]
        }
        fn start(&self, _: u64) -> Box<dyn native::Owner> {
            Box::new(Writer(SaveStatus::default()))
        }
    }
    impl native::Owner for Writer {
        fn world_saved(&mut self, session: u64, serial: u64, wait: bool) {
            assert_eq!((session, serial, wait), (7, 45, true));
            self.0.files = 1;
        }
        fn save_status(&self) -> SaveStatus {
            self.0
        }
        fn save_action(&mut self, action: SaveAction) {
            match action {
                SaveAction::Retry => self.0.files = 0,
                SaveAction::Close => {
                    assert_eq!(self.0.files, 0);
                    self.0.state = SaveState::Closing;
                }
                SaveAction::Discard => self.0.state = SaveState::Discarded,
                _ => panic!("unexpected action {action:?}"),
            }
        }
        fn service(&mut self, _: u64, _: &mut dyn DataHost) {
            assert_eq!(self.0.state, SaveState::Closing);
            self.0.state = SaveState::Closed;
        }
    }

    let mut registry = native::Registry::default();
    registry.register(&Factory).unwrap();
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let mut clients = Clients::default();
    assert_eq!(clients.save_status().state, SaveState::Closed);
    clients
        .enter(&registry, first.path().into(), 7, None)
        .unwrap();
    clients.world_saved(6, 44, false);
    clients.world_saved(7, 45, true);
    clients.leave(7);
    clients.world_saved(7, 46, false);
    let switch = |c: &mut Clients| c.enter(&registry, second.path().into(), 8, None);
    assert_eq!(switch(&mut clients), Err(DataStage::Busy));
    clients.finish_profile();
    assert_eq!(clients.save_status().files, 1);
    clients.save_action(SaveAction::Retry);
    assert_eq!(switch(&mut clients), Err(DataStage::Busy));
    assert_eq!(clients.save_status().state, SaveState::Closing);
    let reopen = |c: &mut Clients| c.enter(&registry, first.path().into(), 9, None);
    assert_eq!(reopen(&mut clients), Err(DataStage::Busy));
    clients.service();
    assert_eq!(clients.save_status().state, SaveState::Closed);
    reopen(&mut clients).unwrap();
    assert_eq!(clients.save_status().state, SaveState::Open);
    clients.leave(9);
    assert_eq!(switch(&mut clients), Err(DataStage::Busy));
    clients.service();
    switch(&mut clients).unwrap();
    assert_eq!(clients.save_status().state, SaveState::Open);
    clients.save_action(SaveAction::Discard);
    clients.finish_profile();
    assert!(clients.session.is_none());
    // Both workers have released their exclusive claims.
    for dir in [first, second] {
        clients
            .enter(&registry, dir.path().into(), 9, None)
            .unwrap();
        clients.save_action(SaveAction::Discard);
        clients.finish_profile();
    }
}

#[cfg(all(feature = "test-native-data", not(target_os = "horizon")))]
#[test]
fn native_test_client_uses_bound_worker() {
    use native::data::{DataHost, DataOp, DataReply, DataStage, SaveAction};
    use std::{fs, sync::Mutex};

    static REPLY: Mutex<Option<DataReply>> = Mutex::new(None);
    struct Writer(Option<DataOp>);
    fn write() -> DataOp {
        DataOp::Replace {
            path: "sample.bin".into(),
            bytes: vec![7, 9],
        }
    }
    impl native::Factory for Writer {
        fn id(&self) -> &'static str {
            "writer"
        }
        fn capabilities(&self) -> &'static [&'static str] {
            &["native-data-v1"]
        }
        fn start(&self, session: u64) -> Box<dyn native::Owner> {
            Box::new(Self(Some(if session == 1 {
                write()
            } else {
                DataOp::Read {
                    path: "sample.bin".into(),
                    limit: 2,
                }
            })))
        }
    }
    impl native::Owner for Writer {
        fn service(&mut self, now_ms: u64, host: &mut dyn DataHost) {
            assert_eq!(now_ms, 42);
            if let Some(op) = self.0.take() {
                host.submit(op).unwrap();
            } else if let Some((_, reply)) = host.receive() {
                *REPLY.lock().unwrap() = Some(reply);
            }
        }
        fn save_action(&mut self, action: SaveAction) {
            assert_eq!(action, SaveAction::Retry);
            self.0 = Some(write());
        }
    }
    fn receipt(client: &mut NativeTestClient) -> DataReply {
        // This legacy owner reports no work. The host still has a pending receipt.
        assert!(client.service(42).active);
        let start = Instant::now();
        while client.service(42).active {
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::yield_now();
        }
        REPLY.lock().unwrap().take().unwrap()
    }

    static FACTORY: Writer = Writer(None);
    let mut registry = native::Registry::default();
    registry.register(&FACTORY).unwrap();
    let root = tempfile::tempdir().unwrap();
    fs::write(
        root.path().join(".native-profile"),
        b"horizon-nx-native-v1\n",
    )
    .unwrap();
    let start = |session| {
        crate::game::start_native_test_client(
            root.path(),
            &registry,
            session,
            MapSource {
                origin: Origin::Local("demo".into()),
                dimension: "demo:one".into(),
            },
        )
    };
    let mut writer = start(1).unwrap();
    assert!(matches!(start(2), Err(DataStage::Busy)));
    writer.fail_next(DataStage::Replace);
    assert_eq!(receipt(&mut writer), DataReply::Failed(DataStage::Replace));
    assert!(
        !root
            .path()
            .join("horizon-mod-data/writer/sample.bin")
            .exists()
    );
    writer.act(SaveAction::Retry);
    assert_eq!(receipt(&mut writer), DataReply::Replaced);
    drop(writer);
    let DataReply::Read(restored) = receipt(&mut start(2).unwrap()) else {
        panic!("no file after restarting the client")
    };
    assert_eq!(restored, [7, 9]);
}
