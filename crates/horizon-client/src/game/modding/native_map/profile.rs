//! A client keeps one service per data owner across world and resource changes.
//! Only the session is visible to the HUD and controller.
use super::{ClientSet, Game, MapAction, MapClient, MapSource, native};
use crate::game::native_config_files::bound::Service;
use native::data::{DataHost, DataStage};
use std::path::PathBuf;

struct Profile {
    root: PathBuf,
    plan: native::ClientPlan,
    owners: ClientSet,
    services: Vec<(&'static str, Service)>,
}

impl Profile {
    fn open(root: PathBuf, registry: &native::Registry, session: u64) -> Result<Self, DataStage> {
        let active = registry.ids();
        let plan = registry
            .client_plan(&active)
            .expect("validated native selection");
        // Claim every binding before starting any owner. Dependencies can span
        // both lifetimes, so each claim uses the full selection.
        let services = plan
            .profile_ids()
            .map(|id| Service::start(&root, registry, &active, id).map(|service| (id, service)))
            .collect::<Result<_, _>>()?;
        Ok(Self {
            root,
            owners: plan.start_profile(session),
            plan,
            services,
        })
    }
}

#[derive(Default)]
pub(super) struct Clients {
    pub(super) session: Option<ClientSet>,
    profile: Option<Profile>,
    needs_source: bool,
    source: Option<MapSource>,
}

impl Clients {
    pub(super) fn service(&mut self) {
        if let Some(profile) = &mut self.profile {
            for (id, host) in &mut profile.services {
                profile.owners.service(id, host.monotonic_us() / 1000, host);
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
            && profile.root != root
        {
            // Keep polling the old bindings until their final receipts have
            // reached the old owners. Never route a reply to the new profile.
            if profile.services.iter().any(|(_, host)| host.has_pending()) {
                return Err(DataStage::Busy);
            }
            self.profile = None;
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
