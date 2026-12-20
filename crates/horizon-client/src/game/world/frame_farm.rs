// game-module-cfg: any(test, target_os = "horizon")
//! Preparation and end checks only. During recording the client reads just flags().
use super::{Dim, Game, Mob, Screen};
use horizon_client::{command::args::GameMode, gamerules::Value};
use horizon_mod_runtime::frame_bench::{
    flags as exclusion,
    wire::{Check, CheckSource},
};
use std::{
    collections::HashSet,
    sync::mpsc::{Receiver, TryRecvError, sync_channel},
};

pub(super) const RULE: &str = "minecraft:max_entity_cramming";
const FIRST_COW: usize = 6;
const COUNT: usize = 100;
const READY: usize = FIRST_COW + COUNT;
const END: usize = READY + 1;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum FarmError {
    Waiting,
    Channel,
    Command,
    World,
    Rule,
    Herd,
    Sequence,
}

type Pose = [f64; 5];
#[derive(Debug)]
pub(super) enum Ack {
    Applied,
    Summoned(u32),
    Checked(Pose),
}

type Reply = Result<Ack, FarmError>;

pub(super) struct Farm {
    commands: Vec<String>,
    pub(super) action: usize,
    pub(super) pending: Option<Receiver<Reply>>,
    ids: Vec<u32>,
}

impl Farm {
    pub(super) fn new(commands: Vec<String>) -> Self {
        Self {
            commands,
            action: 0,
            pending: None,
            ids: Vec::with_capacity(COUNT),
        }
    }

    pub(super) fn step(
        &mut self,
        game: &mut Game<'_>,
        at_us: u64,
    ) -> Result<Option<Check>, FarmError> {
        if self.action > READY {
            return Err(FarmError::Sequence);
        }
        if self.action == 0
            && self.pending.is_none()
            && (game.remote.is_none() || game.remote_loading() || game.integrated.is_none())
        {
            return Ok(None);
        }
        self.advance(game, at_us)
    }

    pub(super) fn finish(
        &mut self,
        game: &Game<'_>,
        at_us: u64,
    ) -> Result<Option<Check>, FarmError> {
        if self.action != END {
            return Err(FarmError::Sequence);
        }
        self.advance(game, at_us)
    }

    fn advance(&mut self, game: &Game<'_>, at_us: u64) -> Result<Option<Check>, FarmError> {
        let server = game.integrated.as_ref().ok_or(FarmError::World)?;
        if server.save_folder != "AtlasSpruce263" || game.is_published() || game.remote.is_none() {
            return Err(FarmError::World);
        }
        if self.pending.is_some() {
            return self.poll(at_us);
        }
        let action = self.action;
        let command = self.commands.get(action).cloned();
        let ids = (action >= READY).then(|| self.ids.clone());
        let (send, receive) = sync_channel(1);
        if !server.post(move |g| {
            let reply =
                g.in_owner_level(|g| execute(g, action, command.as_deref(), ids.as_deref()));
            // The one-shot sender is consumed by this task. A disconnected
            // receiver means the client has already abandoned the run.
            let _ = send.try_send(reply);
        }) {
            return Err(FarmError::Channel);
        }
        self.pending = Some(receive);
        Ok(None)
    }

    pub(super) fn poll(&mut self, at_us: u64) -> Result<Option<Check>, FarmError> {
        let rx = self.pending.as_ref().ok_or(FarmError::Sequence)?;
        let reply = match rx.try_recv() {
            Err(TryRecvError::Empty) => return Ok(None),
            Err(TryRecvError::Disconnected) => return Err(FarmError::Channel),
            Ok(reply) => reply,
        };
        self.pending = None;
        let check = match reply {
            Err(FarmError::Waiting) if self.action <= READY => return Ok(None),
            Err(error) => return Err(error),
            Ok(Ack::Applied) if self.action < FIRST_COW => None,
            Ok(Ack::Summoned(id))
                if (FIRST_COW..READY).contains(&self.action) && !self.ids.contains(&id) =>
            {
                self.ids.push(id);
                None
            }
            Ok(Ack::Checked(pose)) if self.action >= READY => {
                Some(self.check(at_us, pose, CheckSource::Server))
            }
            _ => return Err(FarmError::Sequence),
        };
        self.action += 1;
        Ok(check)
    }

    // Only produced after the server confirmed the integer zero and all summons.
    fn check(&self, at_us: u64, pose: Pose, source: CheckSource) -> Check {
        Check::Ready {
            at_us,
            pose,
            cramming: 0,
            summoned: self.ids.len() as u32,
            population: COUNT as u32,
            flags: 0,
            source,
        }
    }

    pub(super) fn client_check(&self, game: &Game<'_>, at_us: u64) -> Result<Check, FarmError> {
        if self.action != END {
            return Err(FarmError::Sequence);
        }
        let bits = flags(game);
        if bits & exclusion::WORLD_CHANGED != 0 {
            return Err(FarmError::World);
        }
        if bits != 0 {
            return Err(FarmError::Waiting);
        }
        let actual = population(game, false)?;
        if actual.len() < COUNT && actual.iter().all(|id| self.ids.contains(id)) {
            return Err(FarmError::Waiting);
        }
        if !herd_matches(&self.ids, &actual) {
            return Err(FarmError::Herd);
        }
        Ok(self.check(
            at_us,
            client_pose(game).ok_or(FarmError::World)?,
            CheckSource::Client,
        ))
    }
}

pub(super) fn execute(
    game: &mut Game<'_>,
    action: usize,
    command: Option<&str>,
    ids: Option<&[u32]>,
) -> Reply {
    let owner = game.serving.as_ref().ok_or(FarmError::World)?.owner;
    let host = game.lan.as_ref().ok_or(FarmError::World)?;
    let waiting = if action <= 2 {
        FarmError::Waiting
    } else {
        FarmError::World
    };
    let guest = host
        .hub
        .guests
        .iter()
        .find(|g| g.uuid == owner && g.placed && g.client_loaded())
        .ok_or(waiting)?;
    if game.dim != Dim::Overworld || !guest.placed_in(Dim::Overworld.id()) {
        return Err(FarmError::World);
    }
    let [x, y, z] = guest.position;
    let pose = [x, y, z, guest.yaw.into(), guest.pitch.into()];
    // A teleport to unlit chunks gets a second confirmation after the hold.
    if guest.awaiting_teleport.is_some() || game.on_server_trip(guest.conn) {
        return Err(if action <= 2 {
            FarmError::Waiting
        } else {
            FarmError::World
        });
    }
    if (action > 0 && !guest.spectator()) || (action >= 2 && !pose_ok(pose)) {
        return Err(FarmError::World);
    }
    if action > 2 && game.ui.rules.get(RULE) != Some(Value::Int(0)) {
        return Err(FarmError::Rule);
    }
    if let Some(expected) = ids {
        if !herd_matches(expected, &population(game, true)?) {
            return Err(FarmError::Herd);
        }
        return Ok(Ack::Checked(pose));
    }

    let conn = guest.conn;
    let line = command
        .and_then(|c| c.strip_prefix("chat "))
        .ok_or(FarmError::Sequence)?;
    let before =
        (action >= FIRST_COW).then(|| game.mobs.iter().map(|m| m.id).collect::<HashSet<_>>());
    let success = game.run_quiet_line(conn, line);
    if action == 2 && !rule_ok(success, game.ui.rules.get(RULE)) {
        return Err(FarmError::Rule);
    }
    if !success {
        return Err(FarmError::Command);
    }
    if let Some(before) = before {
        let mut added = game.mobs.iter().filter(|m| !before.contains(&m.id));
        let cow = added.next().ok_or(FarmError::Herd)?;
        if added.next().is_some() || !in_cell(cow) || !protected(cow) {
            return Err(FarmError::Herd);
        }
        return Ok(Ack::Summoned(cow.id));
    }
    Ok(Ack::Applied)
}

pub(super) fn rule_ok(success: bool, rule: Option<Value>) -> bool {
    success && rule == Some(Value::Int(0))
}

fn in_cell(m: &Mob) -> bool {
    let p = m.position;
    m.kind.id == "minecraft:cow"
        && m.alive()
        && [p.x.floor(), p.y.floor(), p.z.floor()] == [1456., 200., 1068.]
}

fn protected(m: &Mob) -> bool {
    m.no_ai && m.persistent && m.invulnerable_flag && m.silent
}

pub(super) fn population(game: &Game<'_>, server: bool) -> Result<Vec<u32>, FarmError> {
    // Persistence and invulnerability are server-only. AddEntity sends
    // m.id as i32 and Mob::new_remote restores it as u32.
    game.mobs
        .iter()
        .filter(|m| in_cell(m))
        .map(|m| {
            if server && !protected(m) {
                Err(FarmError::Herd)
            } else {
                Ok(m.id)
            }
        })
        .collect()
}

pub(super) fn herd_matches(expected: &[u32], actual: &[u32]) -> bool {
    if expected.len() != COUNT || actual.len() != COUNT {
        return false;
    }
    let mut remaining: HashSet<_> = expected.iter().copied().collect();
    remaining.len() == COUNT && actual.iter().all(|id| remaining.remove(id))
}

pub(super) fn pose_ok(pose: Pose) -> bool {
    let [x, y, z, yaw, pitch] = pose;
    let near =
        |angle: f64, target: f64| ((angle - target + 180.).rem_euclid(360.) - 180.).abs() <= 0.5;
    pose.into_iter().all(f64::is_finite)
        && (x - 1456.5).powi(2) + (y - 205.).powi(2) + (z - 1068.5).powi(2) <= 1.
        && near(yaw, 180.)
        && near(pitch, 45.)
}

fn client_pose(game: &Game<'_>) -> Option<Pose> {
    let p = game.player.as_ref()?.position;
    Some([p.x, p.y, p.z, game.yaw.into(), game.pitch.into()])
}

pub(super) fn flags(game: &Game<'_>) -> u32 {
    let mut bits = 0;
    if game.is_paused() {
        bits |= exclusion::PAUSED;
    }
    if !game.focused {
        bits |= exclusion::FOCUS_LOST;
    }
    if game
        .integrated
        .as_ref()
        .is_none_or(|s| s.save_folder != "AtlasSpruce263")
        || game.is_published()
        || game.remote.is_none()
        || game.dim != Dim::Overworld
    {
        bits |= exclusion::WORLD_CHANGED;
    }
    if game.world_load.loading()
        || game.remote_screen_up()
        || game.player.is_none()
        || game.screen != Screen::Playing
    {
        bits |= exclusion::LOADING;
    }
    #[cfg(target_os = "horizon")]
    if game.switch_world_entry.is_some() {
        bits |= exclusion::LOADING;
    }
    if client_pose(game).is_some_and(|pose| !pose_ok(pose)) {
        bits |= exclusion::INTERVENTION;
    }
    if !game.camera_type.is_first_person() || !game.controls_camera() || game.studio.flying() {
        bits |= exclusion::INTERVENTION;
    }
    if game.mode != GameMode::Spectator || !game.controls_camera() {
        bits |= exclusion::FAILED;
    }
    bits
}
