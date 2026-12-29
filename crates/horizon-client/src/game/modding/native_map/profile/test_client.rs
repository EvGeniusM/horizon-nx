//! Exercise the game bindings without installing a process-global registry.
use super::{Clients, DataStage, MapSource, SaveAction, SaveStatus, native};
use native::map::{HudPacket, MapRead, Tick, View};
use std::path::Path;

pub struct NativeTestClient {
    clients: Clients,
}

/// The caller provides a disposable profile with its marker and bindings.
pub fn start_native_test_client(
    root: &Path,
    registry: &native::Registry,
    session: native::Session,
    source: MapSource,
) -> Result<NativeTestClient, DataStage> {
    let mut clients = Clients::default();
    clients.enter(registry, root.to_owned(), session, Some(source))?;
    Ok(NativeTestClient { clients })
}

impl NativeTestClient {
    pub fn tick(&mut self, tick: Tick, world: &mut dyn MapRead) {
        if let Some(map) = self.clients.map() {
            map.tick(tick, world);
        }
    }

    pub fn frame(&mut self, view: View) -> Option<HudPacket> {
        self.clients.map()?.frame(view)
    }

    pub fn service(&mut self, now_ms: u64) -> SaveStatus {
        self.clients.service_at(Some(now_ms));
        self.clients.save_status()
    }

    pub fn act(&mut self, action: SaveAction) {
        self.clients.save_action(action);
    }

    /// Arm one failure in the next replacement submitted by the sole data owner.
    pub fn fail_next(&mut self, stage: DataStage) {
        assert!(
            matches!(
                stage,
                DataStage::Create
                    | DataStage::Write
                    | DataStage::Sync
                    | DataStage::Close
                    | DataStage::Replace
            ),
            "unsupported replacement stage"
        );
        let profile = self.clients.profile.as_mut().expect("active test profile");
        let [(_, host)] = profile.services.as_mut_slice() else {
            panic!("fault injection requires exactly one native data owner")
        };
        host.fail_next(stage);
    }
}

impl Drop for NativeTestClient {
    fn drop(&mut self) {
        self.clients.leave(self.clients.session_id);
    }
}
