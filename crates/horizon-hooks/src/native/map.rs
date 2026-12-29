//! Loaded client data only. Coordinates are absolute, tops are one above the
//! surface, and positions in a batch must belong to the stamped chunk.
use super::Session;
use std::sync::Arc;

/// A live connection identity. Display labels and invitation tokens are not origins.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    Local(String),
    Server(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MapSource {
    pub origin: Origin,
    pub dimension: String,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Tick {
    /// Monotonic within a client map session.
    pub sequence: u64,
    pub session: Session,
    pub level: u64,
    pub generation: u64,
    pub resources: u64,
    pub position: [f64; 3],
    pub yaw: f32,
    pub min_y: i32,
    /// Exclusive upper bound.
    pub max_y: i32,
    pub bytes: usize,
    pub micros: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stamp {
    pub session: Session,
    pub level: u64,
    pub generation: u64,
    pub resources: u64,
    pub chunk: [i32; 2],
    pub load: u64,
    pub revision: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReadStatus {
    Complete,
    /// Only this prefix was filled. Retry the remaining positions.
    More(usize),
    Absent,
    Stale,
    #[default]
    Error,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ReadResult {
    pub count: usize,
    pub stamp: Stamp,
    pub status: ReadStatus,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sample {
    pub state: u32,
    pub color: u8,
}

pub trait MapRead {
    fn stamp(&mut self, chunk: [i32; 2]) -> ReadResult;
    /// Whole chunk or More(0). Indexed by z * 16 + x.
    fn heights(&mut self, chunk: [i32; 2], out: &mut [i32; 256]) -> ReadResult;
    fn states(&mut self, stamp: Stamp, positions: &[[i32; 3]], out: &mut [Sample]) -> ReadResult;
    fn tints(
        &mut self,
        stamp: Stamp,
        positions: &[[i32; 3]],
        out: &mut [Option<u32>],
    ) -> ReadResult;

    /// Stable biome names for positions in this chunk. A missing neighbor can
    /// invalidate the batch. Older hosts have no such projection.
    fn biomes(
        &mut self,
        stamp: Stamp,
        _positions: &[[i32; 3]],
        _out: &mut [Option<String>],
    ) -> ReadResult {
        ReadResult {
            stamp,
            ..ReadResult::default()
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct View {
    /// Same interpolation fraction as the camera.
    pub partial: f64,
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    pub visible: bool,
    pub device: u64,
    pub yaw: f32,
    pub elevation: f64,
    pub screen: bool,
    /// Occluded by the debug display, in row-major order from the top left.
    pub obscured: [bool; 4],
    /// Interpolated client position on the horizontal plane (world X and Z).
    pub position: [f64; 2],
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct FrameKey {
    pub session: Session,
    pub device: u64,
    pub revision: u64,
}

#[derive(Clone, Debug)]
pub struct SpritePart {
    pub name: String,
    /// Left, top, width, height in GUI pixels.
    pub rect: [f32; 4],
    pub optional: bool,
}

#[derive(Clone, Debug)]
pub enum Icon {
    Sprites {
        parts: Vec<SpritePart>,
        /// One-pixel backdrop around each required part.
        outline: Option<u32>,
    },
    Item {
        id: String,
        rect: [f32; 3],
    },
}

/// Geometry and centered text in GUI pixels, independent of texture uploads.
/// Overlay colours, including sprite outlines, use 0xAARRGGBB.
#[derive(Clone, Debug)]
pub enum Overlay {
    Icon {
        image: Icon,
        fallback: Vec<Overlay>,
    },
    Quad {
        points: [[f32; 2]; 4],
        color: u32,
    },
    Text {
        at: [f32; 2],
        text: String,
        color: u32,
    },
}

#[derive(Clone, Debug)]
pub struct HudPacket {
    /// Clockwise radians about the source centre.
    pub rotation: f32,
    pub round: bool,
    /// Permit transparent margins while a neighbouring strip loads.
    pub clip_source: bool,
    pub overlay: Vec<Overlay>,
    pub key: FrameKey,
    /// Left, top, width and height in physical pixels.
    pub rect: [f32; 4],
    /// Left, top, width and height in texels. Moving the view keeps the image key.
    pub source: [f32; 4],
    pub width: u32,
    pub height: u32,
    pub pitch: u32,
    /// None reuses this key's previously submitted texture.
    pub rgba: Option<Arc<[u8]>>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Ack {
    pub key: FrameKey,
    /// Accepted by the queue. GPU completion is the renderer's responsibility.
    pub submitted: bool,
}

/// Commands a map provider may expose to the native controller UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MapAction {
    Toggle,
    ZoomIn,
    ZoomOut,
    Enlarge,
}

impl MapAction {
    pub fn label(self) -> &'static str {
        super::installed()
            .and_then(|registry| registry.map_provider())
            .and_then(|factory| factory.map_label(self))
            .unwrap_or("")
    }
}

#[derive(Clone, Debug, Default)]
pub struct EntitySample {
    /// Changes on respawn even when the network id is reused.
    pub instance: u64,
    pub item: Option<String>,
    pub id: u32,
    pub kind: String,
    pub position: [f64; 3],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EntityStatus {
    Complete,
    Stopped,
    Unavailable,
    Exhausted,
}

/// Read only during this callback. Batches contain at most 32 entries.
pub trait EntityRead {
    /// Recheck a prior batch against the current visit bounds and lifetime.
    fn resolve(&self, _id: u32, _instance: u64) -> Option<EntitySample> {
        None
    }
    /// A false callback stops the scan. Exhausted resumes on the next sample.
    fn visit(
        &mut self,
        min: [f64; 3],
        max: [f64; 3],
        accept: &mut dyn FnMut(&[EntitySample]) -> bool,
    ) -> EntityStatus;
}

pub trait MapClient {
    /// None disables sampling. Change the key when the query changes.
    fn entity_key(&self) -> Option<u64> {
        None
    }
    fn sample_entities(&mut self, _tick: Tick, _world: &mut dyn EntityRead) {}
    fn clear_entities(&mut self) {}

    /// Return the provider's registered settings file only if this edge changed it.
    fn action(&mut self, _action: MapAction, _down: bool) -> Option<&'static str> {
        None
    }
    /// Called only on a lost load between ticks. Return true if the displayed
    /// image is still safe after clearing any samples whose stamp is no longer live.
    fn revalidate(&mut self, _live: &dyn Fn(Stamp) -> bool) -> bool {
        false
    }
    fn visible(&self, view: View) -> bool {
        view.visible && self.enabled()
    }
    fn enabled(&self) -> bool {
        true
    }
    fn tick(&mut self, tick: Tick, world: &mut dyn MapRead);
    fn frame(&self, view: View) -> Option<HudPacket>;
    fn feedback(&mut self, ack: Ack);
}
