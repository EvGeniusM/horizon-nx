// game-module-cfg: any(test, target_os = "horizon")
#![cfg(test)]
use super::frame_farm::*;
use horizon_client::gamerules::Value;

#[test]
fn rule_ack_precedes_first_summon() {
    assert!(!rule_ok(false, Some(Value::Int(0))));
    for wrong in [None, Some(Value::Bool(false)), Some(Value::Int(24))] {
        assert!(!rule_ok(true, wrong));
    }
    assert!(rule_ok(true, Some(Value::Int(0))));
}

#[test]
fn only_own_live_cows_count() {
    let ids: Vec<_> = (1..=100).collect();
    let mut actual = ids.clone();
    actual.reverse();
    assert!(herd_matches(&ids, &actual));
    assert!(!herd_matches(&ids[..99], &actual));
    actual[0] = 101;
    assert!(!herd_matches(&ids, &actual));
    actual[0] = 1;
    assert!(!herd_matches(&actual, &actual));
    actual.push(100);
    assert!(!herd_matches(&ids, &actual));
}

#[test]
fn camera_and_world_gate() {
    assert!(pose_ok([1457.5, 205.0, 1068.5, -179.5, 45.5]));
    assert!(!pose_ok([1457.5, 205.01, 1068.5, 180.0, 45.0]));
    assert!(!pose_ok([1456.5, 205.0, 1068.5, 179.49, 45.0]));
    assert!(!pose_ok([1456.5, 205.0, 1068.5, 180.0, f64::NAN]));
}

#[test]
#[ignore = "daily"]
fn integrated_owner_commands_and_population() {
    super::native_guest_turn_tests::with_guests(|game| {
        let _serving = super::integrated::tests::install_serving(game, false);
        game.serving.as_mut().unwrap().owner = 13;
        game.build_registries();
        use super::frame_server::ServerLink;
        use horizon_mod_runtime::frame_bench::{
            flags as bits,
            gpu::RunId,
            spans::{Lane, Limits, Track},
        };
        let mut link = super::integrated::tests::post_to_serving(game, |window| {
            let track = Track::new(
                Lane::Server,
                Limits {
                    spans: 4,
                    depth: 2,
                    transition: 2,
                },
            );
            let link = ServerLink::arm(
                window,
                RunId::new("farm").unwrap(),
                std::time::Instant::now(),
                track,
            )
            .unwrap();
            assert!(!link.armed());
            link
        });
        assert!(link.armed());
        assert!(link.try_take().unwrap().is_none());
        link.abort();
        game.serving.as_mut().unwrap().frame_server.poll();
        assert_eq!(link.try_take().unwrap().unwrap().lane, Lane::Server);
        assert!(!link.timed_out());
        assert!(link.try_take().unwrap().is_none());
        game.focused = false;
        game.pause = true;
        let missing =
            bits::FOCUS_LOST | bits::PAUSED | bits::WORLD_CHANGED | bits::LOADING | bits::FAILED;
        assert_eq!(flags(game) & missing, missing);
        game.focused = true;
        game.pause = false;
        let host = game.lan.as_mut().unwrap();
        host.hub.guests.update(1, |guest| {
            guest.permission = 2;
            guest.position = [1456.5, 205., 1068.5];
            guest.yaw = 180.;
            guest.pitch = 45.;
            guest.game_mode = 3;
            guest.load_timeout = 0;
            guest.awaiting_teleport = Some((1, guest.position));
        });
        let rule = Some("chat /gamerule minecraft:max_entity_cramming 0");
        assert!(matches!(
            execute(game, 2, rule, None),
            Err(FarmError::Waiting)
        ));
        game.lan.as_mut().unwrap().hub.guests.update(1, |g| {
            g.awaiting_teleport = None;
            g.load_timeout = 1;
        });
        assert!(matches!(
            execute(game, 2, rule, None),
            Err(FarmError::Waiting)
        ));
        game.lan
            .as_mut()
            .unwrap()
            .hub
            .guests
            .update(1, |g| g.load_timeout = 0);
        assert!(!game.run_quiet_line(12, "/gamerule minecraft:max_entity_cramming 0"));
        assert_ne!(game.ui.rules.get(RULE), Some(Value::Int(0)));
        // First ACK received, but the server is still loading the destination.
        let before = game.ui.rules.get(RULE);
        let target = horizon_core::geometry::Vec3::new(1456.5, 205., 1068.5);
        game.hold_for_chunks(13, target);
        game.tick_server_travel();
        assert!(game.on_server_trip(13));
        assert!(
            game.lan.as_ref().unwrap().hub.guests[1]
                .awaiting_teleport
                .is_none()
        );
        assert!(matches!(
            execute(game, 2, rule, None),
            Err(FarmError::Waiting)
        ));
        assert_eq!(game.ui.rules.get(RULE), before);
        assert!(matches!(
            execute(game, 3, None, None),
            Err(FarmError::World)
        ));

        let (cx, cz) = (1456 >> 4, 1068 >> 4);
        for x in cx - 2..=cx + 2 {
            for z in cz - 2..=cz + 2 {
                game.streaming
                    .insert_remote(&mut game.world, horizon_client::chunk::Chunk::empty(x, z));
            }
        }
        game.tick_server_travel();
        assert!(!game.on_server_trip(13));
        assert!(
            game.lan.as_ref().unwrap().hub.guests[1]
                .awaiting_teleport
                .is_some()
        );
        assert!(matches!(
            execute(game, 2, rule, None),
            Err(FarmError::Waiting)
        ));
        assert_eq!(game.ui.rules.get(RULE), before);
        game.lan
            .as_mut()
            .unwrap()
            .hub
            .guests
            .update(1, |g| g.awaiting_teleport = None);
        assert!(matches!(execute(game, 2, rule, None), Ok(Ack::Applied)));
        assert_eq!(game.ui.rules.get(RULE), Some(Value::Int(0)));
        // An already-correct value cannot substitute for an accepted command.
        game.lan
            .as_mut()
            .unwrap()
            .hub
            .guests
            .update(1, |g| g.permission = 0);
        let count = game.mobs.len();
        assert!(matches!(execute(game, 2, rule, None), Err(FarmError::Rule)));
        assert_eq!(game.mobs.len(), count);
        game.lan
            .as_mut()
            .unwrap()
            .hub
            .guests
            .update(1, |g| g.permission = 2);
        let summon = "chat /summon minecraft:cow 1456.5 200 1068.5 {NoAI:1b,PersistenceRequired:1b,Invulnerable:1b,Silent:1b}";
        let Ok(Ack::Summoned(id)) = execute(game, 6, Some(summon), None) else {
            panic!("summon failed")
        };
        assert_eq!(population(game, true).unwrap(), [id]);
        let index = game.mobs.iter().position(|m| m.id == id).unwrap();
        game.mobs[index].silent = false;
        assert_eq!(population(game, true), Err(FarmError::Herd));
        game.mobs[index].silent = true;
        game.mobs[index].position.x += 1.;
        assert!(population(game, true).unwrap().is_empty());
        game.mobs[index].position.x -= 1.;
        game.mobs[index].health = 0.;
        assert!(population(game, true).unwrap().is_empty());
    });
}

#[test]
fn one_outstanding_action_until_ack() {
    let mut farm = Farm::new(vec![String::new(); 106]);
    farm.action = 2;
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    farm.pending = Some(rx);
    for t in 0..5 {
        assert!(farm.poll(t).unwrap().is_none());
        assert_eq!(farm.action, 2);
    }
    tx.send(Err(FarmError::Rule)).unwrap();
    assert!(matches!(farm.poll(6), Err(FarmError::Rule)));
    assert_eq!(farm.action, 2);
    assert!(matches!(farm.poll(7), Err(FarmError::Sequence)));
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    farm.pending = Some(rx);
    drop(tx);
    assert!(matches!(farm.poll(8), Err(FarmError::Channel)));
}

#[test]
fn ready_requires_distinct_summons_and_uses_receipt_time() {
    use horizon_mod_runtime::frame_bench::wire::{Check, CheckSource};
    let mut farm = Farm::new(vec![String::new(); 106]);
    let reply = |farm: &mut Farm, ack| {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        farm.pending = Some(rx);
        tx.send(Ok(ack)).unwrap();
        farm.poll(42)
    };
    for _ in 0..6 {
        assert!(reply(&mut farm, Ack::Applied).unwrap().is_none());
    }
    for id in 1..100 {
        assert!(reply(&mut farm, Ack::Summoned(id)).unwrap().is_none());
    }
    let pose = [1456.5, 205., 1068.5, 180., 45.];
    assert!(matches!(
        reply(&mut farm, Ack::Checked(pose)),
        Err(FarmError::Sequence)
    ));
    assert!(matches!(
        reply(&mut farm, Ack::Summoned(99)),
        Err(FarmError::Sequence)
    ));
    assert!(reply(&mut farm, Ack::Summoned(100)).unwrap().is_none());
    assert!(matches!(
        reply(&mut farm, Ack::Checked(pose)),
        Ok(Some(Check::Ready {
            at_us: 42,
            summoned: 100,
            source: CheckSource::Server,
            ..
        }))
    ));
}
