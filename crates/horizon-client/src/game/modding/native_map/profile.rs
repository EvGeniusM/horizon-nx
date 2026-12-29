//! A client keeps one service per data owner across world and resource changes.
//! Only the session is visible to the HUD and controller.
use super::{ClientSet, Game, MapAction, MapClient, MapSource, native};
use crate::game::native_config_files::bound::Service;
use native::data::{DataHost, DataStage, SaveAction, SaveState, SaveStatus};
use std::path::PathBuf;

#[cfg(all(feature = "test-native-data", not(target_os = "horizon")))]
mod test_client;
#[cfg(all(feature = "test-native-data", not(target_os = "horizon")))]
pub use test_client::{NativeTestClient, start_native_test_client};

struct Profile {
    root: PathBuf,
    close_requested: bool,
    plan: native::ClientPlan,
    owners: ClientSet,
    services: Vec<(&'static str, Service)>,
}

impl Profile {
    fn open(root: PathBuf, registry: &native::Registry, session: u64) -> Result<Self, DataStage> {
        let active = registry.ids();
        let plan = registry
            .client_plan(&active)
            .map_err(|_| DataStage::Binding)?;
        // Claim every binding before starting any owner. Dependencies can span
        // both lifetimes, so each claim uses the full selection.
        let services = plan
            .profile_ids()
            .map(|id| Service::start(&root, registry, &active, id).map(|service| (id, service)))
            .collect::<Result<_, _>>()?;
        Ok(Self {
            root,
            close_requested: false,
            owners: plan.start_profile(session),
            plan,
            services,
        })
    }
}

#[derive(Default)]
pub(super) struct Clients {
    pub(super) session: Option<ClientSet>,
    session_id: u64,
    profile: Option<Profile>,
    needs_source: bool,
    source: Option<MapSource>,
}

impl Clients {
    pub(super) fn world_saved(&mut self, session: u64, serial: u64, wait: bool) {
        if self.session.is_none() || self.session_id != session {
            return;
        }
        if let Some(profile) = &mut self.profile {
            profile.owners.world_saved(session, serial, wait);
        }
        if let Some(owners) = &mut self.session {
            owners.world_saved(session, serial, wait);
        }
    }

    pub(super) fn save_status(&self) -> SaveStatus {
        let mut status = SaveStatus {
            state: SaveState::Closed,
            ..Default::default()
        };
        if let Some(profile) = &self.profile {
            status = profile.owners.save_status();
        }
        if let Some(owners) = &self.session {
            status.merge(owners.save_status());
        }
        // An issued request stays active until its receipt reaches the owner,
        // even if the owner has already reported zero remaining files.
        if let Some(profile) = &self.profile {
            status.active |= profile.services.iter().any(|(_, host)| host.has_pending());
        }
        status
    }

    pub(super) fn save_action(&mut self, action: SaveAction) {
        if let Some(profile) = &mut self.profile {
            profile.owners.save_action(action);
        }
        if let Some(owners) = &mut self.session {
            owners.save_action(action);
        }
    }

    pub(super) fn finish_profile(&mut self) {
        let status = self.save_status();
        if matches!(status.state, SaveState::Closed | SaveState::Discarded) && !status.pending() {
            self.leave(self.session_id);
            // Dropping idle services joins the workers and releases their bindings.
            self.profile = None;
        }
    }

    pub(super) fn service(&mut self) {
        self.service_at(None);
    }

    fn service_at(&mut self, now_ms: Option<u64>) {
        if let Some(profile) = &mut self.profile {
            for (id, host) in &mut profile.services {
                let now = now_ms.unwrap_or_else(|| host.monotonic_us() / 1000);
                profile.owners.service(id, now, host);
            }
        }
    }

    pub(super) fn enter(
        &mut self,
        registry: &native::Registry,
        root: PathBuf,
        session: u64,
        source: Option<MapSource>,
    ) -> Result<(), DataStage> {
        if let Some(profile) = &self.profile
            && (profile.root != root || profile.close_requested)
        {
            // A quiet queue can still hide edits, snapshots or an unfinished
            // codec. Keep servicing the old owners until they can close.
            let status = self.save_status();
            if !profile.close_requested
                && status.state == SaveState::Open
                && !status.pending()
                && status.error.is_none()
            {
                // A later enter can request the original root again, but the
                // old owners must still finish closing before we reopen it.
                self.profile.as_mut().unwrap().close_requested = true;
                self.save_action(SaveAction::Close);
            }
            self.finish_profile();
            if self.profile.is_some() {
                return Err(DataStage::Busy);
            }
        }
        if self.profile.is_none() {
            self.profile = Some(Profile::open(root, registry, session)?);
        }
        let profile = self.profile.as_mut().unwrap();
        let mut owners = profile.plan.start_session(session);
        self.needs_source = profile.owners.requires_map_source() || owners.requires_map_source();
        if self.needs_source
            && let Some(source) = source
        {
            for (_, host) in &mut profile.services {
                host.attach(session, source.clone());
            }
            profile.owners.attach(session, source.clone());
            owners.attach(session, source.clone());
            self.source = Some(source);
        }
        self.session_id = session;
        self.session = Some(owners);
        Ok(())
    }

    pub(super) fn leave(&mut self, session: u64) {
        if self.source.take().is_some() {
            self.session.as_mut().unwrap().detach(session);
            let profile = self.profile.as_mut().unwrap();
            profile.owners.detach(session);
            for (_, host) in &mut profile.services {
                host.detach(session);
            }
        }
        self.needs_source = false;
        self.session = None;
    }

    pub(super) fn source_changed(&self, game: &Game<'_>) -> bool {
        self.needs_source && !game.native_map_source_matches(self.source.as_ref())
    }

    fn available(&self) -> bool {
        self.session.is_some() && (!self.needs_source || self.source.is_some())
    }

    pub(super) fn supports(&self, action: MapAction) -> bool {
        self.available()
            && (self.session.as_ref().is_some_and(|s| s.supports(action))
                || self
                    .profile
                    .as_ref()
                    .is_some_and(|p| p.owners.supports(action)))
    }

    pub(super) fn map(&mut self) -> Option<&mut dyn MapClient> {
        self.available().then_some(())?;
        if let Some(map) = self.session.as_mut()?.map() {
            return Some(map);
        }
        self.profile.as_mut()?.owners.map()
    }
}
