//! Statically linked client extensions. An external entry point seals the
//! selection once, before game startup. Only a client world starts owners.
pub mod data;
pub mod map;

use std::sync::OnceLock;

pub type Session = u64;

pub trait Factory: Sync {
    fn id(&self) -> &'static str;
    fn provides_map(&self) -> bool {
        false
    }
    fn map_actions(&self) -> &'static [map::MapAction] {
        &[]
    }
    fn map_label(&self, _action: map::MapAction) -> Option<&'static str> {
        None
    }
    /// Host interfaces, separate from dependencies on other factory IDs.
    fn capabilities(&self) -> &'static [&'static str] {
        &[]
    }
    fn requires(&self) -> &'static [&'static str] {
        &[]
    }
    /// Selected providers register their settings, translations and pages once,
    /// before the first profile is read. Constructing a test client does not install them.
    fn activate(&self) {}
    fn resources(&self) -> Option<&'static str> {
        None
    }
    /// Atlas ids and embedded JSON definitions, resolved against each client resource pack stack.
    fn gui_atlases(&self) -> &'static [(&'static str, &'static str)] {
        &[]
    }
    fn start(&self, session: Session) -> Box<dyn Owner>;
}

pub trait Owner: Send {
    fn attach(&mut self, _session: Session, _source: map::MapSource) {}
    fn detach(&mut self, _session: Session) {}
    fn service(&mut self, _now_ms: u64, _host: &mut dyn data::DataHost) {}
    fn map(&mut self) -> Option<&mut dyn map::MapClient> {
        None
    }
    fn shutdown(&mut self) {}
}

#[derive(Debug, PartialEq, Eq)]
pub enum RegisterError {
    InvalidId,
    Duplicate,
}

#[derive(Debug, PartialEq, Eq)]
pub enum StartError {
    Unknown,
    Duplicate,
    MissingRequirement,
    MapConflict,
    InvalidCapabilities,
    CapabilityMismatch,
    Installed,
}

const DATA: &str = "native-data-v1";
const MAP_V1: &str = "map-host-v1";
const MAP_V2: &str = "map-host-v2";

#[derive(Default, PartialEq, Eq)]
struct Capabilities {
    data: bool,
    map: Option<&'static str>,
}

impl Capabilities {
    fn parse(names: &[&str]) -> Result<Self, StartError> {
        let mut result = Self::default();
        for &name in names {
            match name {
                DATA if !result.data => result.data = true,
                MAP_V1 if result.map.is_none() => result.map = Some(MAP_V1),
                MAP_V2 if result.map.is_none() => result.map = Some(MAP_V2),
                _ => return Err(StartError::InvalidCapabilities),
            }
        }
        Ok(result)
    }

    fn registered(factory: &dyn Factory) -> Result<Self, StartError> {
        let mut caps = Self::parse(factory.capabilities())?;
        if factory.provides_map() {
            // Map factories compiled against the original interface have no
            // explicit declaration. Their manifests already require v1.
            caps.map.get_or_insert(MAP_V1);
            // A v1 map gets its session only at construction. Keeping it across
            // reloads would leave every subsequent frame on the first session.
            if caps.data && caps.map == Some(MAP_V1) {
                return Err(StartError::InvalidCapabilities);
            }
        } else if caps.map.is_some() {
            return Err(StartError::InvalidCapabilities);
        }
        Ok(caps)
    }
}

#[derive(Default)]
pub struct Registry(Vec<&'static dyn Factory>);

static INSTALLED: OnceLock<Registry> = OnceLock::new();

/// None for the ordinary entry point, Some even for an empty native profile.
pub fn installed() -> Option<&'static Registry> {
    INSTALLED.get()
}

impl Registry {
    pub fn register(&mut self, factory: &'static dyn Factory) -> Result<(), RegisterError> {
        let id = factory.id();
        if id.is_empty()
            || !id
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
        {
            return Err(RegisterError::InvalidId);
        }
        if self.0.iter().any(|f| f.id() == id) {
            return Err(RegisterError::Duplicate);
        }
        self.0.push(factory);
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn ids(&self) -> Vec<&'static str> {
        self.0.iter().map(|f| f.id()).collect()
    }

    pub fn resources(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.0.iter().filter_map(|f| f.resources())
    }

    pub fn gui_atlases(&self) -> impl Iterator<Item = (&'static str, &'static str)> + '_ {
        self.0.iter().flat_map(|f| f.gui_atlases().iter().copied())
    }

    pub fn has_map(&self) -> bool {
        self.map_provider().is_some()
    }

    fn map_provider(&self) -> Option<&'static dyn Factory> {
        self.0.iter().copied().find(|f| f.provides_map())
    }

    pub fn map_actions(&self) -> &'static [map::MapAction] {
        self.map_provider().map_or(&[], |f| f.map_actions())
    }

    pub fn requires_map_source(&self, id: &str) -> bool {
        self.0
            .iter()
            .any(|f| f.id() == id && f.capabilities().contains(&MAP_V2))
    }

    /// Compare the external manifest with registration before activation.
    pub fn validate_capabilities(&self, id: &str, declared: &[&str]) -> Result<(), StartError> {
        let factory = *self
            .0
            .iter()
            .find(|f| f.id() == id)
            .ok_or(StartError::Unknown)?;
        if Capabilities::registered(factory)? != Capabilities::parse(declared)? {
            return Err(StartError::CapabilityMismatch);
        }
        Ok(())
    }

    fn select(&self, active: &[&str]) -> Result<Self, StartError> {
        let mut selected = Self::default();
        for (i, id) in active.iter().enumerate() {
            if active[..i].contains(id) {
                return Err(StartError::Duplicate);
            }
            let factory = *self
                .0
                .iter()
                .find(|f| f.id() == *id)
                .ok_or(StartError::Unknown)?;
            Capabilities::registered(factory)?;
            if factory.requires().iter().any(|need| !active.contains(need)) {
                return Err(StartError::MissingRequirement);
            }
            if factory.provides_map() && selected.has_map() {
                return Err(StartError::MapConflict);
            }
            selected.0.push(factory);
        }
        Ok(selected)
    }

    /// Validate the complete selection before granting any profile access.
    /// Use the factory's static identifier, without starting an owner.
    pub fn selected_ids(&self, active: &[&str]) -> Result<Vec<&'static str>, StartError> {
        Ok(self.select(active)?.ids())
    }

    pub fn install(self, active: &[&str]) -> Result<(), StartError> {
        INSTALLED
            .set(self.select(active)?)
            .map_err(|_| StartError::Installed)?;
        for factory in &INSTALLED.get().expect("just installed").0 {
            factory.activate();
        }
        Ok(())
    }

    pub fn start_client(&self, active: &[&str], session: Session) -> Result<ClientSet, StartError> {
        Ok(self.select(active)?.start(session))
    }

    fn start(&self, session: Session) -> ClientSet {
        ClientSet(self.0.iter().map(|&f| (f, f.start(session))).collect())
    }

    /// Check dependencies and map exclusivity across both lifetimes before
    /// constructing either group. Preserve registration order within each.
    pub fn client_plan(&self, active: &[&str]) -> Result<ClientPlan, StartError> {
        let selected = self.select(active)?;
        let (profile, session) = selected
            .0
            .into_iter()
            .partition(|f| f.capabilities().contains(&DATA));
        Ok(ClientPlan {
            profile: Registry(profile),
            session: Registry(session),
        })
    }
}

pub struct ClientPlan {
    profile: Registry,
    session: Registry,
}

impl ClientPlan {
    pub fn profile_ids(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.profile.0.iter().map(|f| f.id())
    }

    pub fn start_profile(&self, session: Session) -> ClientSet {
        self.profile.start(session)
    }

    pub fn start_session(&self, session: Session) -> ClientSet {
        self.session.start(session)
    }
}

pub struct ClientSet(Vec<(&'static dyn Factory, Box<dyn Owner>)>);
impl ClientSet {
    pub fn ids(&self) -> Vec<&'static str> {
        self.0.iter().map(|(f, _)| f.id()).collect()
    }
    pub fn requires_map_source(&self) -> bool {
        self.0
            .iter()
            .any(|(f, _)| f.capabilities().contains(&MAP_V2))
    }

    pub fn attach(&mut self, session: Session, source: map::MapSource) {
        if let Some((_, owner)) = self
            .0
            .iter_mut()
            .find(|(f, _)| f.capabilities().contains(&MAP_V2))
        {
            owner.attach(session, source);
        }
    }

    pub fn detach(&mut self, session: Session) {
        if let Some((_, owner)) = self
            .0
            .iter_mut()
            .find(|(f, _)| f.capabilities().contains(&MAP_V2))
        {
            owner.detach(session);
        }
    }

    pub fn service(&mut self, id: &str, now_ms: u64, host: &mut dyn data::DataHost) {
        if let Some((_, owner)) = self
            .0
            .iter_mut()
            .find(|(f, _)| f.id() == id && f.capabilities().contains(&DATA))
        {
            owner.service(now_ms, host);
        }
    }

    pub fn supports(&self, action: map::MapAction) -> bool {
        self.0
            .iter()
            .any(|(f, _)| f.provides_map() && f.map_actions().contains(&action))
    }

    pub fn map(&mut self) -> Option<&mut dyn map::MapClient> {
        self.0.iter_mut().find(|(f, _)| f.provides_map())?.1.map()
    }
}

impl Drop for ClientSet {
    fn drop(&mut self) {
        for (_, owner) in self.0.iter_mut().rev() {
            owner.shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    struct Service(bool);
    static STARTS: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];
    static STOPS: AtomicUsize = AtomicUsize::new(0);
    impl Factory for Service {
        fn id(&self) -> &'static str {
            if self.0 { "terrain" } else { "service" }
        }
        fn provides_map(&self) -> bool {
            self.0
        }
        fn start(&self, _: Session) -> Box<dyn Owner> {
            STARTS[self.0 as usize].fetch_add(1, Relaxed);
            Box::new(Self(self.0))
        }
    }
    impl Owner for Service {
        fn shutdown(&mut self) {
            STOPS.fetch_add(1, Relaxed);
        }
    }

    #[test]
    fn capabilities_checked_before_start() {
        static STARTS: AtomicUsize = AtomicUsize::new(0);
        struct Port(&'static [&'static str]);
        impl Factory for Port {
            fn id(&self) -> &'static str {
                "profile"
            }
            fn provides_map(&self) -> bool {
                true
            }
            fn requires(&self) -> &'static [&'static str] {
                &["service"]
            }
            fn capabilities(&self) -> &'static [&'static str] {
                self.0
            }
            fn start(&self, _: Session) -> Box<dyn Owner> {
                STARTS.fetch_add(1, Relaxed);
                Box::new(Port(self.0))
            }
        }
        impl Owner for Port {}
        let selection = ["profile", "service"];
        for invalid in [
            &Port(&[MAP_V1, MAP_V2]),
            &Port(&[DATA, DATA]),
            &Port(&[DATA, MAP_V1]),
            &Port(&[DATA]),
            &Port(&["unknown"]),
        ] {
            let mut registry = Registry::default();
            registry.register(invalid).unwrap();
            registry.register(&Service(false)).unwrap();
            assert!(matches!(
                registry.start_client(&selection, 1),
                Err(StartError::InvalidCapabilities)
            ));
        }
        let mut registry = Registry::default();
        registry.register(&Port(&[MAP_V2, DATA])).unwrap();
        registry.register(&Service(false)).unwrap();
        registry.register(&Service(true)).unwrap();
        assert_eq!(registry.validate_capabilities("terrain", &[MAP_V1]), Ok(()));
        assert_eq!(registry.validate_capabilities("service", &[]), Ok(()));
        assert_eq!(
            registry.validate_capabilities("profile", &[DATA, MAP_V2]),
            Ok(())
        );
        assert_eq!(
            registry.validate_capabilities("profile", &[MAP_V2]),
            Err(StartError::CapabilityMismatch)
        );
        assert_eq!(
            registry.validate_capabilities("profile", &[DATA, MAP_V2, DATA]),
            Err(StartError::InvalidCapabilities)
        );
        assert!(matches!(
            registry.client_plan(&["profile"]),
            Err(StartError::MissingRequirement)
        ));
        assert!(matches!(
            registry.client_plan(&["service", "terrain", "profile"]),
            Err(StartError::MapConflict)
        ));
        let plan = registry.client_plan(&selection).unwrap();
        assert_eq!(plan.profile_ids().collect::<Vec<_>>(), ["profile"]);
        assert_eq!(STARTS.load(Relaxed), 0);
        let profile = plan.start_profile(1);
        assert!(profile.requires_map_source());
        assert_eq!(profile.ids(), ["profile"]);
        assert_eq!(STARTS.load(Relaxed), 1);
    }

    #[test]
    fn registry_validates_before_start() {
        let mut registry = Registry::default();
        assert!(registry.start_client(&[], 1).unwrap().ids().is_empty());
        registry.register(&Service(false)).unwrap();
        registry.register(&Service(true)).unwrap();
        assert!(registry.register(&Service(true)).is_err());
        assert!(registry.start_client(&["service", "service"], 1).is_err());
        assert!(registry.start_client(&["service", "unknown"], 1).is_err());
        assert_eq!(
            registry.selected_ids(&["service", "terrain"]).unwrap(),
            ["service", "terrain"]
        );
        assert_eq!(
            registry.selected_ids(&["unknown"]),
            Err(StartError::Unknown)
        );
        assert_eq!(
            registry.selected_ids(&["service", "service"]),
            Err(StartError::Duplicate)
        );
        let starts_after_duplicate = STARTS[0].load(Relaxed);
        assert_eq!(starts_after_duplicate, 0);
        {
            let client = registry.start_client(&["service", "terrain"], 2).unwrap();
            assert_eq!(client.ids(), ["service", "terrain"]);
            let calls_per_event = STARTS.each_ref().map(|n| n.load(Relaxed));
            assert_eq!(calls_per_event, [1, 1]);
        }
        assert_eq!(STOPS.load(Relaxed), 2);
        let mut client = registry.start_client(&["service"], 3).unwrap();
        assert!(client.map().is_none());
        assert_eq!(client.ids(), ["service"]);
        let disabled_map_events = STARTS[1].load(Relaxed) - 1;
        assert_eq!(disabled_map_events, 0);
        drop(client);
        assert_eq!(STOPS.load(Relaxed), 3);
    }
}
