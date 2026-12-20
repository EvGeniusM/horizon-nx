//! A validated v3 launch is immutable for the lifetime of the process.
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Default, serde::Serialize)]
pub struct OfflineStatus {
    pub single_player: bool,
    pub updates_blocked: bool,
    pub services_blocked: bool,
}

pub fn active() -> bool {
    #[cfg(target_os = "horizon")]
    return crate::atlas_session::frame_launch().is_some();
    #[cfg(not(target_os = "horizon"))]
    false
}

#[derive(Default)]
pub struct Policy {
    single_player: AtomicBool,
    services_blocked: AtomicBool,
}

impl Policy {
    pub fn record_single_player(&self) {
        self.single_player.store(true, Ordering::Relaxed);
    }

    pub fn record_services_blocked(&self) {
        self.services_blocked.store(true, Ordering::Relaxed);
    }

    pub fn snapshot(&self) -> OfflineStatus {
        OfflineStatus {
            single_player: self.single_player.load(Ordering::Relaxed),
            // The title can be skipped. The update guard applies as soon as the policy exists.
            updates_blocked: true,
            services_blocked: self.services_blocked.load(Ordering::Relaxed),
        }
    }
}

pub fn policy() -> Option<&'static Policy> {
    static POLICY: Policy = Policy {
        single_player: AtomicBool::new(false),
        services_blocked: AtomicBool::new(false),
    };
    active().then_some(&POLICY)
}

pub fn snapshot() -> OfflineStatus {
    policy().map(Policy::snapshot).unwrap_or_default()
}
