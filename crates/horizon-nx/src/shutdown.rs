//! Native thread admission and lifetime accounting. A reservation starts before threadCreate and
//! ends only after a failed create or a successful threadClose, not when a Rust closure returns:
//! pthread/TLS destructors and libnx's thread-exit machinery can still use services afterward.
//! Pending reservations are published as kernel handles only after native creation succeeds;
//! an unknown close can never release another thread's reservation.
use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

const SEALED: usize = 1 << (usize::BITS - 1);
const UNCERTAIN: usize = 1 << (usize::BITS - 2);
const COUNT: usize = UNCERTAIN - 1;
const SLOTS: usize = 256;
const PENDING: u32 = u32::MAX;

pub(crate) struct Threads {
    state: AtomicUsize,
    handles: [AtomicU32; SLOTS],
}

impl Threads {
    pub(crate) const fn new() -> Self {
        Self {
            state: AtomicUsize::new(0),
            handles: [const { AtomicU32::new(0) }; SLOTS],
        }
    }

    /// Reserves a lifetime before entering native creation. Sealing and admission share one
    /// atomic, so a creator cannot pass an open check and publish a thread after a zero census.
    pub(crate) fn admit(&self) -> Option<usize> {
        self.state
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                (state & SEALED == 0 && state & COUNT < COUNT).then(|| state + 1)
            })
            .ok()?;
        let reservation = self.handles.iter().position(|slot| {
            slot.compare_exchange(0, PENDING, Ordering::AcqRel, Ordering::Acquire).is_ok()
        });
        if reservation.is_none() {
            // Refuse the create and retain uncertainty: exhausted bookkeeping must force AM,
            // even if every identity that did fit is subsequently closed.
            self.uncertain();
            self.release();
        }
        reservation
    }

    /// Publishes the real identity while the creator's reservation still prevents teardown.
    pub(crate) fn created(&self, reservation: usize, handle: u32) {
        if handle == 0 || handle == PENDING || self.handles[reservation]
            .compare_exchange(PENDING, handle, Ordering::AcqRel, Ordering::Acquire).is_err()
        {
            self.uncertain();
        }
    }

    pub(crate) fn creation_failed(&self, reservation: usize) {
        if self.handles[reservation]
            .compare_exchange(PENDING, 0, Ordering::AcqRel, Ordering::Acquire).is_ok()
        {
            self.release();
        } else {
            self.uncertain();
        }
    }

    /// Only after the kernel signalled this handle's termination AND threadClose succeeded.
    pub(crate) fn closed(&self, handle: u32) {
        if handle != 0 && handle != PENDING && self.handles.iter().any(|slot| {
            slot.compare_exchange(handle, 0, Ordering::AcqRel, Ordering::Acquire).is_ok()
        }) {
            self.release();
        } else {
            // In particular, never consume a known worker or a still-pending creator merely
            // because some unrelated native thread was successfully closed.
            self.uncertain();
        }
    }

    pub(crate) fn close_failed(&self) {
        self.uncertain();
    }

    fn uncertain(&self) {
        self.state.fetch_or(UNCERTAIN, Ordering::AcqRel);
    }

    fn release(&self) {
        if self.state
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |state| {
                (state & COUNT != 0).then(|| state - 1)
            })
            .is_err()
        {
            self.uncertain();
        }
    }

    pub(crate) fn seal(&self) {
        self.state.fetch_or(SEALED, Ordering::AcqRel);
    }

    pub(crate) fn quiescent(&self) -> bool {
        self.state.load(Ordering::Acquire) == SEALED
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn admitted_creator_forces_am_before_services_and_late_children_are_refused() {
        let threads = Threads::new();
        let (created, wait_created) = mpsc::channel();
        let (resume, wait_resume) = mpsc::channel();
        let (exited, wait_exited) = mpsc::channel();
        std::thread::scope(|scope| {
            let threads = &threads;
            let worker = scope.spawn(move || {
                let reservation = threads.admit().unwrap();
                // The creating thread has not even entered threadCreate yet.
                created.send(()).unwrap();
                wait_resume.recv().unwrap();
                assert!(threads.admit().is_none(), "a late loader child must not start");
                threads.created(reservation, 0x1000);
                exited.send(()).unwrap();
            });
            wait_created.recv().unwrap();
            threads.seal();
            assert!(
                !threads.quiescent(),
                "service teardown must wait for the admitted creator"
            );
            resume.send(()).unwrap();
            wait_exited.recv().unwrap();
            worker.join().unwrap();
            assert!(!threads.quiescent(), "returning from user code is not threadClose");
            threads.closed(0x1000);
            assert!(threads.quiescent());
            assert!(threads.admit().is_none(), "closing the last thread cannot reopen admission");
        });
    }

    #[test]
    fn failed_creation_releases_its_reservation_and_unknown_close_is_not_safe() {
        let threads = Threads::new();
        let reservation = threads.admit().unwrap();
        threads.seal();
        assert!(!threads.quiescent());
        threads.creation_failed(reservation);
        assert!(threads.quiescent());
        threads.closed(0x2000);
        assert!(!threads.quiescent());
    }

    #[test]
    fn unknown_close_cannot_consume_a_known_workers_lifetime() {
        let threads = Threads::new();
        let reservation = threads.admit().unwrap();
        threads.created(reservation, 0x1000);
        threads.seal();
        threads.closed(0x2000);
        assert!(!threads.quiescent(), "the known worker is still outstanding");
        threads.closed(0x1000);
        assert!(!threads.quiescent(), "an unknown close must permanently force AM");
    }

    #[test]
    fn unknown_close_cannot_consume_a_pending_native_creator() {
        let threads = Threads::new();
        let reservation = threads.admit().unwrap();
        threads.seal();
        threads.closed(0x1000);
        assert!(!threads.quiescent());
        threads.created(reservation, 0x1000);
        threads.closed(0x1000);
        assert!(!threads.quiescent());
    }

    #[test]
    fn failed_close_forces_am_even_after_the_known_worker_is_closed() {
        let threads = Threads::new();
        let reservation = threads.admit().unwrap();
        threads.created(reservation, 0x1000);
        threads.seal();
        threads.close_failed();
        threads.closed(0x1000);
        assert!(!threads.quiescent());
    }

    #[test]
    fn ledger_overflow_forces_am_after_all_known_workers_close() {
        let threads = Threads::new();
        for handle in 1..=SLOTS as u32 {
            let reservation = threads.admit().unwrap();
            threads.created(reservation, handle);
        }
        assert!(threads.admit().is_none());
        threads.seal();
        for handle in 1..=SLOTS as u32 {
            threads.closed(handle);
        }
        assert!(!threads.quiescent());
    }
}
