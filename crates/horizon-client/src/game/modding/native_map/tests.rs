use super::*;
use horizon_client::chunk::Chunk;
use horizon_protocol::packets::play::{BlockUpdate, Clientbound, SpawnInfo};
use std::sync::Arc;

struct Probe(u64, bool);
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
        Box::new(Self(session, true))
    }
}
impl native::Owner for Probe {
    fn map(&mut self) -> Option<&mut dyn MapClient> {
        Some(self)
    }
}
impl MapClient for Probe {
    fn enabled(&self) -> bool {
        self.1
    }
    fn action(&mut self, action: MapAction, down: bool) -> Option<&'static str> {
        if action == MapAction::Toggle && down {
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
        let spawn = SpawnInfo {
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
        };
        let before = game.native_map.generation;
        let mut registry = native::Registry::default();
        registry.register(&Probe(0, true)).unwrap();
        game.native_map.session = tick.session;
        game.native_map.owners = Some(registry.start_client(&["probe"], tick.session).unwrap());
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
    registry.register(&Probe(0, true)).unwrap();
    let mut state = State {
        owners: Some(registry.start_client(&["probe"], 1).unwrap()),
        session: 1,
        ..Default::default()
    };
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
    pub(in crate::game) fn install_probe(&mut self) -> &'static [MapAction] {
        let mut registry = native::Registry::default();
        registry.register(&Probe(0, true)).unwrap();
        self.owners = Some(registry.start_client(&["probe"], 1).unwrap());
        self.session = 1;
        registry.map_actions()
    }

    pub(in crate::game) fn probe_visible(&mut self) -> bool {
        self.owners.as_mut().unwrap().map().unwrap().enabled()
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
