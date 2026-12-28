//! Loaded client data only. Coordinates are absolute, tops are one above the
//! surface, and positions in a batch must belong to the stamped chunk.
use super::Session;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Default)]
pub struct Tick {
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
}

#[derive(Clone, Copy, Debug, Default)]
pub struct View {
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    pub visible: bool,
    pub device: u64,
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
pub struct HudPacket {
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

pub trait MapClient {
    fn tick(&mut self, tick: Tick, world: &mut dyn MapRead);
    fn frame(&self, view: View) -> Option<HudPacket>;
    fn feedback(&mut self, ack: Ack);
}
