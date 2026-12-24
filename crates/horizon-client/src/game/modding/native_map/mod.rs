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

#[cfg(test)]
mod tests;

static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

#[derive(Default)]
struct History {
    cursor: (u64, u64),
    next: u64,
    watched: HashMap<[i32; 2], (Stamp, bool)>,
    dirty: bool,
}

impl History {
    fn changed(&mut self, x: i32, z: i32, replaced: bool) {
        if self.watched.is_empty() {
            return;
        }
        if replaced && self.watched.remove(&[x, z]).is_some() {
            self.dirty = true;
        }
        // A tint can sample the surrounding biomes.
        for (&[cx, cz], (stamp, _)) in &mut self.watched {
            if cx.abs_diff(x) <= 1 && cz.abs_diff(z) <= 1 {
                self.dirty = true;
                stamp.revision += 1;
            }
        }
    }

    // Retire chunks a producer no longer references. Unrelated network
    // writes between ticks must not hide a still-current image.
    fn finish_tick(&mut self) {
        self.watched.retain(|_, (_, used)| std::mem::take(used));
        self.dirty = false;
    }

    fn synchronize(&mut self, game: &Game<'_>) {
        let chunks = &game.world.chunks;
        if let Some(touched) = chunks.touched_since(self.cursor) {
            for &(x, z) in touched {
                self.changed(x, z, false);
            }
        } else {
            self.dirty |= !self.watched.is_empty();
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
        history.synchronize(game);
        Self {
            game,
            history,
            tick,
            started: Instant::now(),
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
            let [x, y, z] = pos;
            *dst = sample(self.game, chunk.block(x, y, z), pos);
        }
        self.left -= count * size_of::<T>();
        r.count = count;
        if count < positions.len() {
            r.status = ReadStatus::More(count);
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
        // Bound bookkeeping when moving across the world. A forgotten stamp
        // is always reissued with a new load number.
        if tracked.watched.len() >= 16 && !tracked.watched.contains_key(&chunk) {
            tracked.watched.clear();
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
}

#[derive(Default)]
pub(super) struct State {
    generation: u64,
    resources: u64,
    session: u64,
    owners: Option<ClientSet>,
    history: History,
    reported: bool,
}

impl State {
    pub(super) fn reset(&mut self) {
        self.owners = None;
        self.generation += 1;
        self.history = History::default();
        self.reported = false;
    }

    pub(super) fn reload(&mut self) {
        self.resources += 1;
        self.reset();
    }

    pub(super) fn changed(&mut self, x: i32, z: i32, replaced: bool) {
        if self.owners.is_some() {
            self.history.changed(x, z, replaced);
        }
    }

    fn frame(&mut self, view: View) -> Option<HudPacket> {
        if self.history.dirty {
            return None;
        }
        self.owners
            .as_mut()?
            .map()?
            .frame(view)
            .filter(|p| p.key.session == self.session && p.key.device == view.device)
    }
}

impl Game<'_> {
    pub(super) fn tick_native_map(&mut self) {
        let Some(registry) = native::installed() else {
            return;
        };
        if !self.options.execution_role.is_client()
            || !self.remote.as_ref().is_some_and(|r| r.logged_in)
        {
            if self.native_map.owners.is_some() {
                self.native_map.reset();
            }
            return;
        }
        let Some(player) = &self.player else {
            return;
        };
        let state = &mut self.native_map;
        if state.owners.is_none() {
            state.session = NEXT_SESSION.fetch_add(1, Ordering::Relaxed);
            let owners = registry
                .start_client(&registry.ids(), state.session)
                .expect("validated native selection");
            log::info!(
                "native client session={} owners={:?}",
                state.session,
                owners.ids()
            );
            state.owners = Some(owners);
        }
        if !registry.has_map() {
            return;
        }
        let layout = self.world.layout();
        let tick = Tick {
            session: state.session,
            level: {
                use std::hash::{DefaultHasher, Hash, Hasher};
                let mut key = DefaultHasher::new();
                self.remote
                    .as_ref()
                    .map(|r| r.level.as_str())
                    .hash(&mut key);
                key.finish()
            },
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
        if let Some(map) = state.owners.as_mut().and_then(ClientSet::map) {
            let mut view = Window::new(self, &mut state.history, tick);
            map.tick(tick, &mut view);
            let bytes = tick.bytes - view.left;
            if bytes > 0 && !state.reported {
                log::info!(
                    "native client session={} loaded bytes={} us={}",
                    tick.session,
                    bytes,
                    view.started.elapsed().as_micros()
                );
                state.reported = true;
            }
            state.history.finish_tick();
        }
        self.native_map = state;
    }

    pub(super) fn native_map_packet(
        &mut self,
        [width, height]: [u32; 2],
        scale: f32,
    ) -> Option<HudPacket> {
        if self.native_map.owners.is_none()
            || self.player.is_none()
            || !self.remote.as_ref().is_some_and(|r| r.logged_in)
        {
            return None;
        }
        let renderer = self.renderer.as_mut()?;
        let device = renderer.hud.native_device();
        while let Some(ack) = renderer.hud.native_ack() {
            if let Some(map) = self.native_map.owners.as_mut().and_then(ClientSet::map) {
                map.feedback(ack);
            }
        }
        // A network packet may have landed between ticks. Never flash the
        // previous tile while waiting for the producer to catch up.
        let mut history = std::mem::take(&mut self.native_map.history);
        history.synchronize(self);
        self.native_map.history = history;
        self.native_map.frame(View {
            width,
            height,
            scale,
            visible: true,
            device,
        })
    }
}
