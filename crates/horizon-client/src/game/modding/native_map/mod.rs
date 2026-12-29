//! Short-lived reads of the local client's resident chunks. A history holds
//! only version numbers, never chunks or references into the world.
use super::Game;
use horizon_hooks::native::{self, ClientSet, map::*};
use horizon_world::registry::BlockStateId;
use std::{
    collections::HashMap,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

mod biomes;
mod entities;
mod profile;
use entities::{Cursor, Entities};
use native::data::{SaveAction, SaveState, SaveStatus};
use profile::Clients;
#[cfg(all(feature = "test-native-data", not(target_os = "horizon")))]
pub use profile::{NativeTestClient, start_native_test_client};

#[cfg(test)]
mod tests;

static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

// Two live sample windows, each with a shading row and a possible
// off-lattice centre. Keep the table sparse for smaller views.
const MAX_WATCHED: usize = 2 * (64 * 65 + 1);

#[derive(Default)]
struct History {
    cursor: (u64, u64),
    next: u64,
    watched: HashMap<[i32; 2], (Stamp, bool)>,
    load_lost: bool,
}

impl History {
    fn changed(&mut self, x: i32, z: i32, replaced: bool) {
        if self.watched.is_empty() {
            return;
        }
        if replaced {
            self.load_lost |= self.watched.remove(&[x, z]).is_some();
            self.biomes_changed(x, z);
        } else if let Some((stamp, _)) = self.watched.get_mut(&[x, z]) {
            // An edit invalidates in-progress samples, not the last complete image.
            stamp.revision += 1;
        }
    }

    fn biomes_changed(&mut self, x: i32, z: i32) {
        // Only a biome change or a new column affects neighbouring tint samples.
        for cz in z.saturating_sub(1)..=z.saturating_add(1) {
            for cx in x.saturating_sub(1)..=x.saturating_add(1) {
                if let Some((stamp, _)) = self.watched.get_mut(&[cx, cz]) {
                    stamp.revision += 1;
                }
            }
        }
    }

    // Retire chunks a producer no longer references. Unrelated network
    // writes between ticks must not hide a still-current image.
    fn finish_tick(&mut self) {
        self.watched.retain(|_, (_, used)| std::mem::take(used));
        self.load_lost = false;
    }

    fn synchronize(&mut self, game: &Game<'_>) {
        let chunks = &game.world.chunks;
        if let Some(touched) = chunks.touched_since(self.cursor) {
            for &(x, z) in touched {
                if self.watched.contains_key(&[x, z]) {
                    self.changed(x, z, chunks.get_chunk(x, z).is_none());
                }
            }
        } else {
            self.load_lost |= !self.watched.is_empty();
            self.watched.clear();
        }
        self.cursor = chunks.touch_cursor();
    }
}

struct Window<'a, 'g> {
    game: &'a Game<'g>,
    history: &'a mut History,
    tick: Tick,
    started: Instant,
    left: usize,
}

impl<'a, 'g> Window<'a, 'g> {
    fn new(game: &'a Game<'g>, history: &'a mut History, tick: Tick) -> Self {
        let started = Instant::now();
        history.synchronize(game);
        Self {
            game,
            history,
            tick,
            started,
            left: tick.bytes,
        }
    }

    fn capacity<T>(&self) -> usize {
        if self.started.elapsed() >= Duration::from_micros(self.tick.micros) {
            0
        } else {
            self.left / size_of::<T>()
        }
    }

    fn read<T>(
        &mut self,
        stamp: Stamp,
        positions: &[[i32; 3]],
        out: &mut [T],
        sample: impl Fn(&Game<'_>, BlockStateId, [i32; 3]) -> T,
    ) -> ReadResult {
        let mut r = self.stamp(stamp.chunk);
        if r.status != ReadStatus::Complete || r.stamp != stamp {
            r.status = ReadStatus::Stale;
            return r;
        }
        let count = self.capacity::<T>().min(positions.len()).min(64);
        if out.len() < positions.len()
            || positions[..count].iter().any(|&[x, y, z]| {
                [x >> 4, z >> 4] != stamp.chunk || !(self.tick.min_y..self.tick.max_y).contains(&y)
            })
        {
            r.status = ReadStatus::Error;
            return r;
        }
        let [cx, cz] = stamp.chunk;
        let chunk = self
            .game
            .world
            .chunks
            .get_chunk(cx, cz)
            .expect("checked resident stamp");
        for (&pos, dst) in positions.iter().zip(out).take(count) {
            // A tint batch can outlast the remaining part of a tick.
            if r.count != 0 && r.count.is_multiple_of(8) && self.capacity::<T>() == 0 {
                break;
            }
            let [x, y, z] = pos;
            *dst = sample(self.game, chunk.block(x, y, z), pos);
            r.count += 1;
        }
        self.left -= r.count * size_of::<T>();
        if r.count < positions.len() {
            r.status = ReadStatus::More(r.count);
        }
        r
    }
}

impl MapRead for Window<'_, '_> {
    fn stamp(&mut self, chunk: [i32; 2]) -> ReadResult {
        let [cx, cz] = chunk;
        if self.game.world.chunks.get_chunk(cx, cz).is_none() {
            self.history.watched.remove(&chunk);
            return ReadResult {
                status: ReadStatus::Absent,
                ..ReadResult::default()
            };
        }
        let tracked = &mut self.history;
        // Keep both the published and pending windows while the player moves.
        // On a jump, evict only stamps not used by either window this tick.
        if tracked.watched.len() >= MAX_WATCHED && !tracked.watched.contains_key(&chunk) {
            tracked.watched.retain(|_, (_, used)| *used);
            if tracked.watched.len() >= MAX_WATCHED {
                return ReadResult {
                    status: ReadStatus::Error,
                    ..Default::default()
                };
            }
        }
        let (stamp, used) = tracked.watched.entry(chunk).or_insert_with(|| {
            tracked.next += 1;
            (
                Stamp {
                    session: self.tick.session,
                    level: self.tick.level,
                    generation: self.tick.generation,
                    resources: self.tick.resources,
                    chunk,
                    load: tracked.next,
                    revision: 0,
                },
                false,
            )
        });
        *used = true;
        ReadResult {
            stamp: *stamp,
            status: ReadStatus::Complete,
            count: 0,
        }
    }

    fn heights(&mut self, chunk: [i32; 2], out: &mut [i32; 256]) -> ReadResult {
        let mut r = self.stamp(chunk);
        if r.status != ReadStatus::Complete {
            return r;
        }
        if self.capacity::<i32>() < out.len() {
            r.status = ReadStatus::More(0);
            return r;
        }
        let [cx, cz] = chunk;
        let column = self
            .game
            .world
            .chunks
            .get_chunk(cx, cz)
            .expect("checked resident stamp");
        let facts = self.game.res.facts();
        for (i, dst) in out.iter_mut().enumerate() {
            *dst = column.world_surface(i as i32 & 15, i as i32 >> 4, |s| {
                facts.is_air(BlockStateId(s))
            });
        }
        self.left -= size_of_val(out);
        r.count = out.len();
        r
    }

    fn states(&mut self, stamp: Stamp, positions: &[[i32; 3]], out: &mut [Sample]) -> ReadResult {
        self.read(stamp, positions, out, |game, state, _| Sample {
            state: state.0,
            color: game.block_state_map_color(state).unwrap_or_default(),
        })
    }

    fn tints(
        &mut self,
        stamp: Stamp,
        positions: &[[i32; 3]],
        out: &mut [Option<u32>],
    ) -> ReadResult {
        self.read(stamp, positions, out, |game, state, pos| {
            game.block_tint_color(state, 0, pos)
        })
    }

    fn biomes(
        &mut self,
        stamp: Stamp,
        positions: &[[i32; 3]],
        out: &mut [Option<String>],
    ) -> ReadResult {
        self.read_biomes(stamp, positions, out)
    }
}

#[derive(Default)]
pub(super) struct State {
    generation: u64,
    resources: u64,
    session: u64,
    clients: Clients,
    server_saves: crate::game::integrated::SaveCursor,
    client_serial: u64,
    #[cfg(test)]
    save_probe: Option<std::sync::mpsc::Sender<(u64, bool)>>,
    #[cfg(test)]
    test_status: Option<SaveStatus>,
    #[cfg(test)]
    test_actions: Vec<SaveAction>,
    start_error: Option<native::data::DataStage>,
    held: Vec<MapAction>,
    history: History,
    latest: Option<Tick>,
    sampled: Option<(u64, u64)>,
    cursor: Cursor,
    stats: Stats,
    pending_save: Option<&'static str>,
}

impl State {
    #[cfg(test)]
    pub(in crate::game) fn install_save_probe(&mut self) -> std::sync::mpsc::Receiver<(u64, bool)> {
        let (sender, receiver) = std::sync::mpsc::channel();
        self.save_probe = Some(sender);
        receiver
    }

    #[cfg(test)]
    pub(in crate::game) fn set_save_status(&mut self, status: SaveStatus) {
        self.test_status = Some(status);
    }

    #[cfg(test)]
    pub(in crate::game) fn take_save_actions(&mut self) -> Vec<SaveAction> {
        std::mem::take(&mut self.test_actions)
    }

    pub(in crate::game) fn checkpoint(&mut self, wait: bool) {
        self.client_serial = self.client_serial.saturating_add(1);
        #[cfg(test)]
        if let Some(probe) = &self.save_probe {
            let _ = probe.send((self.client_serial, wait));
        }
        self.clients
            .world_saved(self.session, self.client_serial, wait);
    }

    pub(in crate::game) fn service_saves(&mut self) {
        self.clients.service();
    }

    pub(in crate::game) fn save_status(&self) -> SaveStatus {
        #[cfg(test)]
        if let Some(status) = self.test_status {
            return status;
        }
        self.clients.save_status()
    }

    pub(in crate::game) fn save_action(&mut self, action: SaveAction) {
        #[cfg(test)]
        if let Some(status) = &mut self.test_status {
            self.test_actions.push(action);
            match action {
                SaveAction::Close if !status.pending() => status.state = SaveState::Closed,
                SaveAction::Discard if !status.active => {
                    *status = SaveStatus {
                        state: SaveState::Discarded,
                        ..Default::default()
                    };
                }
                _ => {}
            }
            return;
        }
        self.clients.save_action(action);
    }

    pub(in crate::game) fn finish_profile(&mut self) {
        let status = self.save_status();
        if matches!(status.state, SaveState::Closed | SaveState::Discarded) && !status.pending() {
            self.clients.finish_profile();
        }
    }

    pub(super) fn reset(&mut self) {
        while let Some(action) = self.held.pop() {
            self.send_action(action, false);
        }
        self.flush_preferences();
        self.hide();
        self.latest = None;
        self.clients.leave(self.session);
        self.start_error = None;
        self.generation += 1;
        self.history = History::default();
        self.stats = Stats::default();
    }

    pub(super) fn reload(&mut self) {
        self.resources += 1;
        self.reset();
    }

    pub(super) fn changed(&mut self, x: i32, z: i32, replaced: bool) {
        if self.clients.session.is_some() {
            self.history.changed(x, z, replaced);
        }
    }

    pub(super) fn biomes_changed(&mut self, x: i32, z: i32) {
        self.history.biomes_changed(x, z);
    }

    pub(in crate::game) fn supports(&self, action: MapAction) -> bool {
        self.clients.supports(action)
    }

    pub(in crate::game) fn action(&mut self, action: MapAction, down: bool) {
        if !self.supports(action) {
            return;
        }
        if down {
            if !self.held.contains(&action) {
                self.held.push(action);
            }
        } else if let Some(index) = self.held.iter().position(|&held| held == action) {
            self.held.swap_remove(index);
        } else {
            // A release from a previous session must not affect its successor.
            return;
        }
        self.send_action(action, down);
    }

    fn send_action(&mut self, action: MapAction, down: bool) {
        if let Some(map) = self.clients.map() {
            if let Some(file) = map.action(action, down) {
                self.pending_save = Some(file);
            }
            if !map.enabled() {
                self.hide();
            }
        }
    }

    fn flush_preferences(&mut self) {
        if let Some(file) = self.pending_save.take()
            && let Some(dir) = Game::options_path().parent()
        {
            horizon_hooks::settings::engine::save_named(dir, file);
        }
    }

    pub(in crate::game) fn hide(&mut self) {
        if self.sampled.take().is_some()
            && let Some(map) = self.clients.map()
        {
            map.clear_entities();
        }
        self.cursor = None;
    }

    fn feedback(&mut self, ack: Ack, device: u64) {
        if ack.key.session == self.session
            && ack.key.device == device
            && let Some(map) = self.clients.map()
        {
            map.feedback(ack);
        }
    }

    fn frame_with(
        &mut self,
        view: View,
        sample: impl FnOnce(&mut dyn MapClient, Tick, &mut Cursor),
    ) -> Option<HudPacket> {
        let map = self.clients.map()?;
        if !map.visible(view) || view.width == 0 || view.height == 0 {
            self.hide();
            return None;
        }
        if self.history.load_lost
            && map.revalidate(&|old| {
                self.history
                    .watched
                    .get(&old.chunk)
                    .is_some_and(|(stamp, _)| stamp.load == old.load)
            })
        {
            self.history.load_lost = false;
        }
        let packet = if self.history.load_lost {
            None
        } else {
            let key = map.entity_key();
            if self.sampled.is_some_and(|(_, old)| Some(old) != key) {
                map.clear_entities();
                self.sampled = None;
                self.cursor = None;
            }
            if let (Some(tick), Some(key)) = (self.latest, key)
                && self.sampled != Some((tick.sequence, key))
            {
                sample(map, tick, &mut self.cursor);
                self.sampled = Some((tick.sequence, key));
            }
            map.frame(view)
                .filter(|p| p.key.session == self.session && p.key.device == view.device)
        };
        if packet.is_none() {
            self.hide();
        }
        self.stats.frame(packet.as_ref(), self.history.load_lost);
        packet
    }
}

impl Game<'_> {
    fn map_level(&self) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut key = DefaultHasher::new();
        self.remote
            .as_ref()
            .map(|r| r.level.as_str())
            .hash(&mut key);
        key.finish()
    }

    pub(in crate::game) fn poll_native_server_save(&mut self) {
        if let Some(server) = self.integrated.as_ref()
            && let Some((_, wait)) = self.native_map.server_saves.poll(server)
        {
            // Control saves and integrated-server saves share the client
            // sequence, never the server's connection-local serial.
            self.native_map.checkpoint(wait);
        }
    }

    pub(super) fn tick_native_map(&mut self) {
        self.poll_native_server_save();
        if let Some(registry) = native::installed() {
            self.tick_native_map_with(registry, Self::game_dir);
        }
    }

    fn tick_native_map_with(
        &mut self,
        registry: &native::Registry,
        profile_root: impl FnOnce() -> std::path::PathBuf,
    ) {
        if !self.options.is_client_start() || registry.is_empty() {
            return;
        }
        self.native_map.flush_preferences();
        let live = self.remote.as_ref().is_some_and(|r| r.has_level());
        if self.native_map.clients.session.is_some()
            && (!live || self.native_map.clients.source_changed(self))
        {
            self.native_map.reset();
        }
        // ClientTickEvent.Post runs in menus and while paused. Keep delivering
        // receipts without borrowing the player or reopening a world.
        self.native_map.clients.service();
        if !live || self.pause || self.title.is_some() {
            return;
        }
        let Some(player) = &self.player else {
            return;
        };
        if self.native_map.clients.session.is_none() {
            let session = NEXT_SESSION.fetch_add(1, Ordering::Relaxed);
            let source = self.native_map_source();
            let state = &mut self.native_map;
            if let Err(stage) = state
                .clients
                .enter(registry, profile_root(), session, source)
            {
                if state.start_error.replace(stage) != Some(stage) {
                    log::warn!("native client profile unavailable at {stage:?}");
                }
                return;
            }
            state.start_error = None;
            state.session = session;
            state.client_serial = 0;
            log::info!(
                "native client session={session} owners={:?}",
                registry.ids()
            );
        }
        if !registry.has_map() {
            return;
        }
        let level = self.map_level();
        let state = &mut self.native_map;
        let layout = self.world.layout();
        let tick = Tick {
            sequence: state.latest.map_or(1, |t| t.sequence.wrapping_add(1)),
            session: state.session,
            level,
            generation: state.generation,
            resources: state.resources,
            position: [player.position.x, player.position.y, player.position.z],
            yaw: self.yaw,
            min_y: layout.min_y(),
            max_y: layout.max_y(),
            bytes: 32 * 1024,
            micros: 1500,
        };
        // Temporarily detach just the owner and its stamps. Reading from Game
        // cannot re-enter the owner or mutate a borrowed world.
        let mut state = std::mem::take(&mut self.native_map);
        if let Some(map) = state.clients.map() {
            let mut view = Window::new(self, &mut state.history, tick);
            map.tick(tick, &mut view);
            let bytes = tick.bytes - view.left;
            let elapsed = view.started.elapsed();
            state.latest = Some(Tick {
                bytes: view.left,
                micros: tick.micros.saturating_sub(elapsed.as_micros() as u64),
                ..tick
            });
            state.stats.scan(tick, bytes, elapsed);
            state.history.finish_tick();
        }
        self.native_map = state;
    }

    pub(super) fn native_map_packet(
        &mut self,
        [width, height]: [u32; 2],
        scale: f32,
    ) -> Option<HudPacket> {
        // A privacy setting or a reconnect can change between the tick and draw.
        if self.native_map.clients.source_changed(self) {
            self.native_map.reset();
            return None;
        }
        if self.native_map.clients.session.is_none()
            || !self.remote.as_ref().is_some_and(|r| r.has_level())
            || self.player.is_none()
        {
            self.native_map.hide();
            return None;
        }
        let partial = self.clock.camera_fraction();
        let position = self
            .previous_position
            .lerp(self.player.as_ref()?.position, partial);
        let [x, y, z] = self
            .remote_minecart_rider_position(partial as f32)
            .unwrap_or([position.x, position.y, position.z]);
        // The eye angle already includes the interpolated passenger turn,
        // before a mirrored third-person view rotates the camera.
        let yaw = if self.riding.is_some() && !self.studio.flying() {
            self.view.eye_rotation[0]
        } else {
            self.yaw
        };
        let renderer = self.renderer.as_mut()?;
        let device = renderer.hud.native_device();
        while let Some(ack) = renderer.hud.native_ack() {
            self.native_map.feedback(ack, device);
        }
        // A column may have been replaced between the last tick and this draw.
        let mut state = std::mem::take(&mut self.native_map);
        state.history.synchronize(self);
        use horizon_client::extras::Corner::*;
        let obscured = [TopLeft, TopRight, BottomLeft, BottomRight]
            .map(|corner| !self.native_corner_shown(corner));
        let packet = state.frame_with(
            View {
                partial,
                width,
                height,
                scale,
                visible: true,
                device,
                position: [x, z],
                elevation: y,
                yaw,
                screen: self.screen != super::Screen::Playing
                    || self.screen_over_playing()
                    || self.pause,
                obscured,
            },
            |map, tick, cursor| {
                map.sample_entities(
                    tick,
                    &mut Entities {
                        game: self,
                        bounds: None,
                        cursor,
                        budget: tick,
                    },
                )
            },
        );
        self.native_map = state;
        packet
    }
}

/// Aggregate only the map's own work. The queue logs deferred packets separately.
#[derive(Default)]
struct Stats {
    ticks: u32,
    active: u32,
    micros: u64,
    peak: u64,
    over_budget: u32,
    frames: u32,
    gaps: u32,
    lost: u32,
    uploads: u32,
    seen: bool,
}

impl Stats {
    fn frame(&mut self, packet: Option<&HudPacket>, load_lost: bool) {
        if let Some(packet) = packet {
            self.seen = true;
            self.uploads += u32::from(packet.rgba.is_some());
        } else if self.seen {
            self.gaps += 1;
            self.lost += u32::from(load_lost);
        }
        self.frames += u32::from(self.seen);
    }

    fn scan(&mut self, tick: Tick, bytes: usize, elapsed: Duration) {
        let us = elapsed.as_micros() as u64;
        self.ticks += 1;
        self.active += u32::from(bytes != 0);
        self.micros += us;
        self.peak = self.peak.max(us);
        self.over_budget += u32::from(us > tick.micros);
        if self.ticks == 200 {
            log::info!(
                "native map session={} ticks={} sampled={} mean_us={} max_us={} over_budget={} frames={} gaps={} lost_load={} upload_requests={}",
                tick.session,
                self.ticks,
                self.active,
                self.micros / u64::from(self.ticks),
                self.peak,
                self.over_budget,
                self.frames,
                self.gaps,
                self.lost,
                self.uploads
            );
            *self = Self {
                seen: self.seen,
                ..Default::default()
            };
        }
    }
}
