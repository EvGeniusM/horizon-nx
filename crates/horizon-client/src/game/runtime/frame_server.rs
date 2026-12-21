// game-module-cfg: any(test, target_os = "horizon")
//! The integrated server owns its stack from arming through finalization.

use super::Game;
use horizon_mod_runtime::frame_bench::{
    CaptureError,
    gpu::RunId,
    live::at_us,
    spans::{Edge, Lane, Limits, Phase, SpanMeta, Track},
};
use std::{
    io,
    sync::{
        Arc, OnceLock,
        atomic::{
            AtomicBool, AtomicU64,
            Ordering::{Acquire, Relaxed, Release},
        },
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    time::Instant,
};

const OWNER_TIMEOUT_US: u64 = 10_000_000;
const SERVER_BIT: u64 = 1 << 63;

// Only the frame thread publishes. The low bit announces a possible edge
// before its clock read. Each publication advances the sequence by two.
// Sticky bits make the immutable bounds visible together, even to a tick
// that missed all intervening announcements and cancellations.
const ANNOUNCED: u64 = 1;
const OPEN: u64 = 1 << 63;
const CLOSE: u64 = 1 << 62;
const ABORT: u64 = 1 << 61;

#[derive(Default)]
struct Shared {
    state: AtomicU64,
    open_us: AtomicU64,
    checkpoint_us: AtomicU64,
    close_us: AtomicU64,
    abort_us: AtomicU64,
    armed: AtomicBool,
    lost: AtomicU64,
    detached: AtomicBool,
    // The owner is the only writer. The frame thread only probes with get().
    delivery: OnceLock<Delivery>,
}

enum Delivery {
    Sent(u64),
    Lost,
}

struct Reply {
    run: RunId,
    track: Track,
}

pub(super) struct ServerLink {
    shared: Arc<Shared>,
    run: RunId,
    origin: Instant,
    reply: Option<Receiver<Reply>>,
    timed_out: bool,
}

impl ServerLink {
    // Session already counts its inline link. Capture owns the budget for
    // the stack and row allocations, which only move between threads.
    pub(super) const OWNER_BYTES: usize =
        size_of::<Owner>() + size_of::<Shared>() + size_of::<Reply>();

    // Estimate for Arc bookkeeping, the post closure and queue, and the
    // channel internals excluding the one preallocated Reply slot above.
    pub(super) const CHANNEL_RESERVE: usize = 4096;

    #[cfg(test)]
    pub(super) const SHARED_BYTES: usize = size_of::<Shared>();

    pub(super) fn empty_track() -> Track {
        Track::new(
            Lane::Server,
            Limits {
                spans: 0,
                depth: 0,
                transition: 0,
            },
        )
    }

    pub(super) fn arm(
        game: &Game<'_>,
        run: RunId,
        origin: Instant,
        track: Track,
    ) -> io::Result<Self> {
        let server = game
            .integrated
            .as_ref()
            .ok_or(io::ErrorKind::NotConnected)?;
        if track.lane != Lane::Server {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let (link, owner) = Self::pair(run, origin, track);
        let owner = Box::new(owner);
        if !server.post(move |game| {
            if let Some(serving) = &mut game.serving {
                serving.frame_server.install(owner);
            }
        }) {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        Ok(link)
    }

    fn pair(run: RunId, origin: Instant, track: Track) -> (Self, Owner) {
        let shared = Arc::new(Shared::default());
        let (send, receive) = sync_channel(1);
        let link = Self {
            shared: shared.clone(),
            run,
            origin,
            reply: Some(receive),
            timed_out: false,
        };
        let owner = Owner {
            shared,
            run,
            origin,
            reply: send,
            track,
            pending: None,
            opened: false,
            closed: false,
            tick: 0,
            span: SERVER_BIT,
        };
        (link, owner)
    }

    pub(super) fn armed(&self) -> bool {
        self.reply.is_some()
            && self.shared.armed.load(Acquire)
            && Arc::strong_count(&self.shared) > 1
    }

    pub(super) fn lost(&self) -> u64 {
        self.shared.lost.load(Acquire)
    }

    pub(super) fn timed_out(&self) -> bool {
        self.timed_out
    }

    pub(super) fn announce(&self) {
        self.shared.state.fetch_or(ANNOUNCED, Release);
    }

    pub(super) fn publish(&self, edge: Edge, at_us: u64) {
        let s = &self.shared;
        let seq = s.state.load(Relaxed);
        if seq & ANNOUNCED == 0 || seq & ABORT != 0 {
            return;
        }
        let mut next = seq + 1;
        match edge {
            Edge::Open if seq & OPEN == 0 => {
                s.open_us.store(at_us, Relaxed);
                next |= OPEN;
            }
            Edge::Advance if seq & OPEN != 0 && seq & CLOSE == 0 => {
                // Commit T before clearing ANNOUNCED. Only the latest
                // accepted T can cut the tail of an interrupted recording.
                s.checkpoint_us.store(at_us, Release);
            }
            Edge::Close if seq & OPEN != 0 && seq & CLOSE == 0 => {
                s.close_us.store(at_us, Relaxed);
                next |= CLOSE;
            }
            _ => {}
        }
        s.state.store(next, Release);
    }

    /// The caller trims the returned stack and rows to the last accepted T.
    /// A retroactive Close would precede already recorded server events.
    pub(super) fn abort_at(&self, last_us: u64) {
        let seq = self.shared.state.load(Relaxed);
        if seq & (ABORT | CLOSE) == 0 {
            self.shared.abort_us.store(last_us, Relaxed);
            self.shared.state.store((seq & !ANNOUNCED) | ABORT, Release);
        }
    }

    pub(super) fn abort(&self) {
        self.abort_at(at_us(self.origin, Instant::now()).unwrap_or_default());
    }

    pub(super) fn try_take(&mut self) -> io::Result<Option<Track>> {
        let now = at_us(self.origin, Instant::now()).map_err(|_| io::ErrorKind::InvalidData)?;
        self.try_take_at(now)
    }

    fn try_take_at(&mut self, now: u64) -> io::Result<Option<Track>> {
        let Some(rx) = &self.reply else {
            return Ok(None);
        };
        let s = &self.shared;
        let state = s.state.load(Acquire);
        let deadline = if state & CLOSE != 0 {
            Some(s.close_us.load(Relaxed))
        } else if state & ABORT != 0 {
            Some(s.abort_us.load(Relaxed))
        } else {
            None
        }
        .map(|at| at.saturating_add(OWNER_TIMEOUT_US));
        // A message may already be queued while the owner is still publishing
        // its timestamp. Keep the receiver until confirmation or the deadline.
        let reply = match s.delivery.get() {
            None if deadline.is_none_or(|t| now < t) => return Ok(None),
            Some(Delivery::Sent(at)) if deadline.is_none_or(|t| *at <= t) => rx.try_recv().ok(),
            _ => None,
        };
        self.reply = None;
        s.detached.store(true, Release);
        if let Some(reply) = reply {
            if reply.run != self.run || reply.track.lane != Lane::Server {
                return Err(io::ErrorKind::InvalidData.into());
            }
            return Ok(Some(reply.track));
        }
        self.timed_out = true;
        let mut replacement = Self::empty_track();
        replacement.timeout();
        Ok(Some(replacement))
    }
}

impl Drop for ServerLink {
    fn drop(&mut self) {
        self.shared.detached.store(true, Release);
    }
}

struct Owner {
    shared: Arc<Shared>,
    run: RunId,
    origin: Instant,
    reply: SyncSender<Reply>,
    track: Track,
    pending: Option<u64>,
    opened: bool,
    closed: bool,
    tick: u64,
    span: u64,
}

impl Owner {
    fn apply(&mut self, edge: Edge, at: u64) -> Result<(), CaptureError> {
        if self.pending.take().is_none() {
            self.track.begin_transition()?;
        }
        match self.track.publish(edge, at) {
            // Track has already applied the edge and counted all lost rows.
            Err(CaptureError::Overflow) => {
                self.shared.lost.store(self.track.lost(), Release);
                Ok(())
            }
            other => other,
        }
    }

    // Sample the event clock first, then acquire the publication. A boundary
    // newer than this event will be applied by the next observation.
    fn advance(&mut self, at: u64) -> Result<bool, CaptureError> {
        let seq = self.shared.state.load(Acquire);
        if !self.opened && seq & OPEN != 0 {
            let open = self.shared.open_us.load(Relaxed);
            if open <= at {
                self.apply(Edge::Open, open)?;
                self.opened = true;
            }
        }
        if self.opened && !self.closed {
            // Observe before flushing pending calls. This can include a
            // boundary newer than the event timestamp read by our caller.
            self.track
                .checkpoint(self.shared.checkpoint_us.load(Acquire));
        }
        if !self.closed && seq & CLOSE != 0 {
            let close = self.shared.close_us.load(Relaxed);
            if close <= at {
                self.apply(Edge::Close, close)?;
                self.closed = true;
            }
        }
        if self.pending.is_some_and(|id| id != seq) {
            self.apply(Edge::Cancel, at)?;
        }
        if !self.closed && seq & (ANNOUNCED | ABORT) == ANNOUNCED && self.pending.is_none() {
            self.track.begin_transition()?;
            self.pending = Some(seq);
        }
        Ok(seq & ABORT != 0)
    }

    fn enter(&mut self, at: u64, phase: Phase) -> Option<u64> {
        if self.advance(at).ok()? || self.closed {
            return None;
        }
        if phase == Phase::ServerTick {
            self.tick += 1;
        }
        self.span += 1;
        let mut meta = SpanMeta::new(self.span, phase);
        meta.tick_id = Some(self.tick);
        if self.track.enter(at, meta).is_err() {
            self.shared.lost.store(self.track.lost(), Release);
            return None;
        }
        Some(self.span)
    }

    fn leave(&mut self, id: u64, at: u64) {
        if self.advance(at).is_err() || self.track.leave(id, at).is_err() {
            self.shared.lost.store(self.track.lost(), Release);
        }
    }

    fn poll(&mut self, at: u64) -> bool {
        let Ok(aborted) = self.advance(at) else {
            self.track.timeout();
            return true;
        };
        // A leave in this same microsecond can still clear clipped_end.
        aborted || self.closed && at > self.shared.close_us.load(Relaxed)
    }

    fn finish(mut self, now: impl FnOnce() -> Instant) {
        let reply = Reply {
            run: self.run,
            track: std::mem::replace(&mut self.track, ServerLink::empty_track()),
        };
        // Include time preempted before the send, even if the client first
        // polls the channel long after the deadline.
        if self.reply.try_send(reply).is_ok()
            && let Ok(sent) = at_us(self.origin, now())
        {
            let _ = self.shared.delivery.set(Delivery::Sent(sent));
        }
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        if self.shared.delivery.get().is_none() {
            let _ = self.shared.delivery.set(Delivery::Lost);
        }
    }
}

/// Only a pointer lives in an ordinary (unarmed) integrated server.
#[derive(Default)]
pub(super) struct ServerSlot(Option<Box<Owner>>);

impl ServerSlot {
    fn install(&mut self, owner: Box<Owner>) {
        self.poll();
        if self.0.is_none() && !owner.shared.detached.load(Acquire) {
            self.0.insert(owner).shared.armed.store(true, Release);
        }
    }

    pub(super) fn poll(&mut self) {
        let Some(owner) = &mut self.0 else { return };
        let Ok(at) = at_us(owner.origin, Instant::now()) else {
            self.0 = None;
            return;
        };
        if owner.shared.detached.load(Acquire) {
            self.0 = None;
        } else if owner.poll(at) {
            self.0.take().unwrap().finish(Instant::now);
        }
    }

    pub(super) fn begin_tick(&mut self) -> Option<u64> {
        let owner = self.0.as_mut()?;
        let tick = owner.enter(at_us(owner.origin, Instant::now()).ok()?, Phase::ServerTick);
        if tick.is_none() {
            self.poll();
        }
        tick
    }

    pub(super) fn end_tick(&mut self, id: u64) {
        if let Some(owner) = &mut self.0
            && let Ok(at) = at_us(owner.origin, Instant::now())
        {
            owner.leave(id, at);
        }
        self.poll();
    }
}

#[cfg(test)]
impl ServerSlot {
    pub(super) fn armed(run: RunId, origin: Instant, track: Track) -> (ServerLink, Self) {
        let (link, owner) = ServerLink::pair(run, origin, track);
        let mut slot = Self::default();
        slot.install(Box::new(owner));
        assert!(link.armed());
        (link, slot)
    }

    pub(super) fn tick_at(&mut self, start: u64, end: u64) {
        let owner = self.0.as_mut().unwrap();
        let id = owner.enter(start, Phase::ServerTick).unwrap();
        owner.leave(id, end);
    }

    pub(super) fn return_at(&mut self, at: u64) {
        let mut owner = self.0.take().unwrap();
        assert!(owner.poll(at));
        let sent = owner.origin + std::time::Duration::from_micros(at);
        owner.finish(|| sent);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMITS: Limits = Limits {
        spans: 4,
        depth: 3,
        transition: 2,
    };

    fn pair(limits: Limits) -> (ServerLink, Owner) {
        ServerLink::pair(
            RunId::new("server").unwrap(),
            Instant::now(),
            Track::new(Lane::Server, limits),
        )
    }

    fn edge(link: &ServerLink, edge: Edge, at: u64) {
        link.announce();
        link.publish(edge, at);
    }

    #[test]
    fn delayed_edges() {
        let (link, mut owner) = pair(LIMITS);
        let parent = owner.enter(2_000, Phase::ServerTick).unwrap();
        let nested = owner.enter(7_000, Phase::Events).unwrap();
        link.announce();
        owner.leave(nested, 15_000);
        owner.leave(parent, 22_000);
        assert_eq!(owner.track.spans().len(), 0);
        link.publish(Edge::Open, 10_000);
        owner.poll(23_000);
        assert_eq!(owner.track.spans().len(), 2);
        let find = |id| owner.track.spans().find(|s| s.meta.id == id).unwrap();
        let tick = find(parent);
        let child = find(nested);
        assert_eq!((tick.start_us, tick.end_us), (10_000, 22_000));
        assert!(tick.clipped_start && !tick.clipped_end);
        assert_eq!(tick.meta.start_frame_id, None);
        assert_eq!(tick.meta.tick_id, Some(1));
        assert_ne!(tick.meta.id & (1 << 63), 0);
        assert_eq!(child.parent_id, Some(tick.meta.id));
        assert_eq!((child.start_us, child.end_us), (10_000, 15_000));
        assert!(child.clipped_start && !child.clipped_end);
        let counts = owner.track.counts();
        assert_eq!(
            (counts.starts, counts.clipped_start, counts.transition_peak),
            (0, 2, 2)
        );

        let id = owner.enter(24_000, Phase::ServerTick).unwrap();
        link.announce();
        owner.leave(id, 50_000);
        link.publish(Edge::Close, 40_000);
        owner.poll(51_000);
        let last = owner.track.spans().last().unwrap();
        assert_eq!(last.meta.tick_id, Some(2));
        assert_eq!((last.start_us, last.end_us), (24_000, 40_000));
        assert!(!last.clipped_start && last.clipped_end);
        assert!(owner.track.complete());

        for (start, end, expected) in [
            (2, 10, None),
            (40, 50, None),
            (10, 40, Some((10, 40, false, false))),
            (22, 50, Some((22, 40, false, true))),
            (2, 50, Some((10, 40, true, true))),
            (2, 40, Some((10, 40, true, false))),
        ] {
            // The thread can be delayed after either clock read, even across both edges.
            for delayed_entry in [true, false] {
                let (link, mut owner) = pair(LIMITS);
                let publish = || {
                    edge(&link, Edge::Open, 10_000);
                    edge(&link, Edge::Close, 40_000);
                    edge(&link, Edge::Cancel, 41_000);
                };
                if delayed_entry {
                    publish();
                } else if start >= 10 {
                    edge(&link, Edge::Open, 10_000);
                }
                let id = owner.enter(start * 1000, Phase::ServerTick);
                if !delayed_entry && start < 10 {
                    publish();
                } else if !delayed_entry {
                    edge(&link, Edge::Close, 40_000);
                }
                if let Some(id) = id {
                    owner.leave(id, end * 1000);
                }
                owner.poll(51_000);
                assert!(owner.enter(52_000, Phase::ServerTick).is_none());
                assert!(owner.track.complete());
                let mut spans = owner.track.spans();
                assert_eq!(
                    spans
                        .next()
                        .map(|s| (s.start_us, s.end_us, s.clipped_start, s.clipped_end)),
                    expected.map(|(a, b, l, r)| (a * 1000, b * 1000, l, r))
                );
                assert!(spans.next().is_none());
                assert_eq!(owner.track.counts().zero_us, 0);
            }
        }
    }

    #[test]
    fn owner_timeout() {
        let (link, mut owner) = pair(Limits { spans: 0, ..LIMITS });
        link.announce();
        let id = owner.enter(7_000, Phase::ServerTick).unwrap();
        owner.leave(id, 15_000);
        link.publish(Edge::Open, 10_000);
        edge(&link, Edge::Close, 40_000);
        edge(&link, Edge::Close, 42_000);
        assert!(owner.poll(40_001));
        assert_eq!(owner.track.lost(), 1);
        assert!(!owner.track.complete());
        assert_eq!(link.lost(), 1);
        let (mut link, owner) = pair(LIMITS);
        drop(owner);
        let replacement = link.try_take().unwrap().unwrap();
        assert!(!link.armed() && link.timed_out());
        assert_eq!(replacement.spans().len(), 0);
        assert!(!replacement.complete());
        assert!(link.try_take().unwrap().is_none());

        // Reusing a capture name cannot take over an active stack.
        let mut slot = ServerSlot::default();
        let (active, owner) = pair(LIMITS);
        slot.install(Box::new(owner));
        let (mut rejected, owner) = pair(LIMITS);
        slot.install(Box::new(owner));
        assert!(rejected.try_take().unwrap().is_some() && rejected.timed_out());
        assert!(active.armed());
        drop(active);
        let (next, owner) = pair(LIMITS);
        slot.install(Box::new(owner));
        assert!(next.armed());

        let deadline = 40_000 + OWNER_TIMEOUT_US;
        // The server can be preempted after preparing the track but before
        // posting it. A late poll must check delivery independently.
        let ready = deadline - 1_000;
        for delivered in [None, Some(deadline), Some(deadline + 100_000)] {
            let (mut link, mut owner) = pair(LIMITS);
            edge(&link, Edge::Open, 10_000);
            edge(&link, Edge::Close, 40_000);
            if let Some(at) = delivered {
                assert!(owner.poll(ready));
                let sent = owner.origin + std::time::Duration::from_micros(at);
                owner.finish(|| {
                    // A poll between the send and its confirmation must
                    // leave the channel intact and return immediately.
                    if at == deadline {
                        assert!(link.try_take_at(deadline - 1).unwrap().is_none());
                    }
                    sent
                });
            } else {
                assert!(link.try_take_at(deadline - 1).unwrap().is_none());
            }
            let track = link.try_take_at(deadline + 200_000).unwrap().unwrap();
            assert_eq!(track.complete(), delivered == Some(deadline));
            assert_eq!(link.timed_out(), !track.complete());
            assert!(link.try_take().unwrap().is_none());
        }

        let (mut link, mut owner) = pair(LIMITS);
        edge(&link, Edge::Open, 10_000);
        edge(&link, Edge::Close, 40_000);
        assert!(owner.poll(ready));
        assert!(
            !link
                .try_take_at(deadline + 50_000)
                .unwrap()
                .unwrap()
                .complete()
        );
        assert!(link.timed_out());
        owner.finish(|| panic!("a failed send cannot confirm delivery"));
        assert!(link.try_take().unwrap().is_none());

        let (mut link, mut owner) = pair(LIMITS);
        owner.run = RunId::new("other").unwrap();
        owner.finish(Instant::now);
        assert!(link.try_take().is_err());
        assert!(link.try_take().unwrap().is_none());
    }

    #[test]
    fn crossing_on_server_thread() {
        assert_eq!(size_of::<ServerSlot>(), size_of::<usize>());
        eprintln!(
            "server slot_bytes={} link={} owner+shared+reply={} channel reserve={}",
            size_of::<ServerSlot>(),
            size_of::<ServerLink>(),
            ServerLink::OWNER_BYTES,
            ServerLink::CHANNEL_RESERVE
        );
        let (mut link, owner) = pair(LIMITS);
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let barrier = &barrier;
            scope.spawn(move || {
                let mut slot = ServerSlot::default();
                slot.install(Box::new(owner));
                let mut owner = slot.0.take().unwrap();
                let tick = owner.enter(2_000, Phase::ServerTick).unwrap();
                let child = owner.enter(7_000, Phase::Events).unwrap();
                barrier.wait();
                barrier.wait();
                assert!(!owner.poll(40_000));
                owner.leave(child, 40_000);
                owner.leave(tick, 40_001);
                assert!(owner.poll(40_001));
                let sent = owner.origin + std::time::Duration::from_micros(40_001);
                owner.finish(|| sent);
            });
            barrier.wait();
            let armed = link.armed();
            edge(&link, Edge::Open, 10_000);
            edge(&link, Edge::Close, 40_000);
            edge(&link, Edge::Cancel, 41_000);
            let early = link.try_take_at(41_000);
            barrier.wait();
            assert!(armed && early.unwrap().is_none());
        });
        let track = link.try_take().unwrap().unwrap();
        assert!(track.complete());
        assert!(link.try_take().unwrap().is_none());
        assert_eq!(track.counts().starts, 0);
        let mut spans = track.spans();
        let parent = spans.next().unwrap();
        let child = spans.next().unwrap();
        assert!(spans.next().is_none());
        assert_eq!(child.parent_id, Some(parent.meta.id));
        assert!(parent.clipped_end && !child.clipped_end);
        for span in [parent, child] {
            assert_eq!((span.start_us, span.end_us), (10_000, 40_000));
            assert!(span.clipped_start);
        }
    }

    #[test]
    fn cancellation_and_interrupt() {
        let (mut link, mut owner) = pair(LIMITS);
        for start in 1..=4 {
            link.announce();
            let id = owner.enter(start * 1000, Phase::ServerTick).unwrap();
            owner.leave(id, start * 1000 + 1);
            link.publish(Edge::Cancel, start * 1000);
        }
        edge(&link, Edge::Open, 10_000);
        let id = owner.enter(12_000, Phase::ServerTick).unwrap();
        link.announce();
        owner.leave(id, 50_000);
        link.abort_at(40_000);
        assert!(owner.poll(51_000));
        let sent = owner.origin + std::time::Duration::from_micros(51_000);
        owner.finish(|| sent);
        let track = link.try_take().unwrap().unwrap();
        assert!(!track.complete() && !link.timed_out());
        assert_eq!(track.lost(), 0);
        assert_eq!(track.counts().transition_peak, 1);
        assert_eq!(track.spans().len(), 1);
        assert_eq!(track.spans().next().unwrap().end_us, 50_000);
    }
}
