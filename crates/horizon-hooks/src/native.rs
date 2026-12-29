//! Statically linked client extensions. An external entry point seals the
//! selection once, before game startup. Only a client world starts owners.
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
    Installed,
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
        let selected = self.select(active)?;
        Ok(ClientSet(
            selected
                .0
                .into_iter()
                .map(|f| (f, f.start(session)))
                .collect(),
        ))
    }
}

pub struct ClientSet(Vec<(&'static dyn Factory, Box<dyn Owner>)>);
impl ClientSet {
    pub fn ids(&self) -> Vec<&'static str> {
        self.0.iter().map(|(f, _)| f.id()).collect()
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
    fn registry_validates_before_start() {
        let mut registry = Registry::default();
        assert!(registry.start_client(&[], 1).unwrap().ids().is_empty());
        registry.register(&Service(false)).unwrap();
        registry.register(&Service(true)).unwrap();
        assert!(registry.register(&Service(true)).is_err());
        assert!(registry.start_client(&["service", "service"], 1).is_err());
        assert!(registry.start_client(&["service", "unknown"], 1).is_err());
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
