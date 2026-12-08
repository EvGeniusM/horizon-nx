//! The explored map: one 512 x 512 block region per file, three numbers a column (vanilla map
//! colour id, the height of the block that gave it, water depth), kept in memory while near the
//! player or on the open map and written back in the background.
use std::collections::{HashMap, HashSet};

use mod_api::{ConfigFiles, ConfigPath};

#[cfg(any(feature = "switch-minimap", test))]
mod codec;

/// A region's side in blocks.
pub const REGION: i32 = 512;
const CELLS: usize = (REGION * REGION) as usize;
/// A column nobody has seen yet.
pub const UNSEEN: u8 = 0;
/// A column that was seen and has no coloured block (the void, an all-glass column).
pub const VOID: u8 = 63;
/// `MapColor.WATER`.
pub const WATER: u8 = 12;
/// The first file format (0.1, 0.2): colour, depth and height planes.
const MAGIC_V1: &[u8; 4] = b"MMR1";
/// 0.3: the same, then a flag byte (bit 0: a tint plane follows) and the biome cells.
const MAGIC: &[u8; 4] = b"MMR2";
/// A biome cell's side in blocks, as the game keeps biomes.
pub const BIOME_CELL: i32 = 4;
const BIOME_SIDE: usize = (REGION / BIOME_CELL) as usize;
const BIOME_CELLS: usize = BIOME_SIDE * BIOME_SIDE;
/// The most bytes a region file can hold: six planes packed at their worst (a control byte for
/// every 128 literal ones) and their headers. A longer file is no region and is never read
/// (it could take long to read, inside a hook's budget).
const FILE_MAX: usize = 6 * (CELLS + CELLS / 128 + 8) + 16;

pub struct Region {
    pub color: Vec<u8>,
    pub height: Vec<i16>,
    pub depth: Vec<u8>,
    /// An index into the legend's tints for each column the game tints by biome, else 0.
    /// Not there until a column has one.
    pub tint: Option<Vec<u8>>,
    /// An index into the legend's biomes for each 4 x 4 cell, 0 where it wasn't read.
    pub biome: Vec<u8>,
    pub dirty: bool,
    change: u64,
    used: u64,
    #[cfg(feature = "switch-minimap")]
    reservation: Option<Reservation>,
}

impl Region {
    fn empty() -> Self {
        Self {
            color: vec![UNSEEN; CELLS],
            height: vec![0; CELLS],
            depth: vec![0; CELLS],
            tint: None,
            biome: vec![0; BIOME_CELLS],
            dirty: false,
            change: 0,
            used: 0,
            #[cfg(feature = "switch-minimap")]
            reservation: None,
        }
    }

    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(64 * 1024);
        out.extend_from_slice(MAGIC);
        pack(&self.color, &mut out);
        pack(&self.depth, &mut out);
        // Heights: the high byte barely changes; the low byte as a difference from the column
        // to the west is mostly 0 or +-1.
        let high: Vec<u8> = self.height.iter().map(|h| (*h >> 8) as u8).collect();
        pack(&high, &mut out);
        let mut prev = 0u8;
        let low: Vec<u8> = self
            .height
            .iter()
            .map(|h| {
                let b = *h as u8;
                let d = b.wrapping_sub(prev);
                prev = b;
                d
            })
            .collect();
        pack(&low, &mut out);
        out.push(u8::from(self.tint.is_some()));
        if let Some(tint) = &self.tint {
            pack(tint, &mut out);
        }
        pack(&self.biome, &mut out);
        out
    }

    /// Reads either format; a 0.2 file comes back with no tints and no biomes, and is written
    /// in the new format the next time it changes.
    fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > FILE_MAX {
            return None;
        }
        let (mut at, v2) = match (bytes.strip_prefix(MAGIC), bytes.strip_prefix(MAGIC_V1)) {
            (Some(at), _) => (at, true),
            (_, Some(at)) => (at, false),
            _ => return None,
        };
        let color = unpack(&mut at, CELLS)?;
        let depth = unpack(&mut at, CELLS)?;
        let high = unpack(&mut at, CELLS)?;
        let low = unpack(&mut at, CELLS)?;
        let (mut tint, mut biome) = (None, vec![0; BIOME_CELLS]);
        if v2 {
            let (flags, rest) = at.split_first()?;
            at = rest;
            if flags & 1 != 0 {
                tint = Some(unpack(&mut at, CELLS)?);
            }
            biome = unpack(&mut at, BIOME_CELLS)?;
        }
        let mut prev = 0u8;
        let height = high
            .iter()
            .zip(&low)
            .map(|(h, d)| {
                prev = prev.wrapping_add(*d);
                i16::from_be_bytes([*h, prev])
            })
            .collect();
        Some(Self {
            color,
            height,
            depth,
            tint,
            biome,
            dirty: false,
            change: 0,
            used: 0,
            #[cfg(feature = "switch-minimap")]
            reservation: None,
        })
    }

    #[cfg(any(feature = "switch-minimap", test))]
    fn snapshot(&self) -> Self {
        Self {
            color: self.color.clone(), height: self.height.clone(), depth: self.depth.clone(),
            tint: self.tint.clone(), biome: self.biome.clone(), dirty: self.dirty, change: self.change, used: 0,
            #[cfg(feature = "switch-minimap")]
            reservation: None,
        }
    }

    #[cfg(feature = "switch-minimap")]
    fn bytes_in_memory(&self) -> usize {
        self.color.capacity() + self.height.capacity() * size_of::<i16>() + self.depth.capacity()
            + self.tint.as_ref().map_or(0, Vec::capacity) + self.biome.capacity()
    }
}

/// PackBits-style runs: a control byte under 128 is that many + 1 literal bytes, 128 and over
/// repeats the next byte (control - 126) times. Prefixed with the packed length.
fn pack(plane: &[u8], out: &mut Vec<u8>) {
    let start = out.len();
    out.extend_from_slice(&[0; 4]);
    pack_data(plane, out);
    let len = (out.len() - start - 4) as u32;
    out[start..start + 4].copy_from_slice(&len.to_le_bytes());
}

fn pack_data(plane: &[u8], out: &mut Vec<u8>) {
    let mut i = 0;
    while i < plane.len() {
        let b = plane[i];
        let mut run = 1;
        while run < 129 && i + run < plane.len() && plane[i + run] == b {
            run += 1;
        }
        if run >= 3 {
            out.push((run + 126) as u8);
            out.push(b);
            i += run;
            continue;
        }
        let from = i;
        i += 1;
        while i < plane.len() && i - from < 128 {
            if i + 2 < plane.len() && plane[i] == plane[i + 1] && plane[i] == plane[i + 2] {
                break;
            }
            i += 1;
        }
        out.push((i - from - 1) as u8);
        out.extend_from_slice(&plane[from..i]);
    }
}

/// One plane of `cells` bytes; None for anything else. Never makes more than `cells` bytes,
/// whatever the file says (a run past the end is an error, not a bigger plane).
fn unpack(at: &mut &[u8], cells: usize) -> Option<Vec<u8>> {
    let len = u32::from_le_bytes(at.get(..4)?.try_into().ok()?) as usize;
    let end = len.checked_add(4)?;
    let mut src = at.get(4..end)?;
    *at = &at[end..];
    let mut out = Vec::with_capacity(cells);
    while let Some((&control, rest)) = src.split_first() {
        let n = if control < 128 { control as usize + 1 } else { control as usize - 126 };
        if out.len() + n > cells {
            return None;
        }
        if control < 128 {
            out.extend_from_slice(rest.get(..n)?);
            src = &rest[n..];
        } else {
            let b = *rest.first()?;
            out.resize(out.len() + n, b);
            src = &rest[1..];
        }
    }
    (out.len() == cells).then_some(out)
}

/// What reading a region's file gave.
enum Read {
    Region(Region),
    /// No file there.
    Missing,
    /// A file that could not be read or is no region.
    Broken,
}

#[inline]
pub fn split(x: i32, z: i32) -> ((i32, i32), usize) {
    let key = (x.div_euclid(REGION), z.div_euclid(REGION));
    let i = (z.rem_euclid(REGION) * REGION + x.rem_euclid(REGION)) as usize;
    (key, i)
}

/// The mod's data files. The game hands out one for the life of the process, and a wasm mod
/// runs on one thread.
#[derive(Clone, Copy)]
struct Files(&'static dyn ConfigFiles);
// SAFETY: wasm mods are single-threaded (threads and shared memory are off for them); the
// bounds are only there because `Hooks` asks for them.
unsafe impl Send for Files {}
unsafe impl Sync for Files {}

/// Changed regions an eviction writes at most in one call.
const EVICT_WRITES: usize = 2;

// Every reservation includes a tint plane, which can be added later without a second allocation vote.
#[cfg(feature = "switch-minimap")]
const REGION_RESERVED_BYTES: usize = CELLS * 5 + BIOME_CELLS + size_of::<Region>();
#[cfg(feature = "switch-minimap")]
const CACHE_BYTES: usize = 5_500_000;
#[cfg(feature = "switch-minimap")]
type RegionKey = (i32, i32);

#[cfg(feature = "switch-minimap")]
#[derive(Clone, Default)]
struct CacheBudget(std::sync::Arc<std::sync::atomic::AtomicUsize>);

#[cfg(feature = "switch-minimap")]
struct Reservation(CacheBudget);

#[cfg(feature = "switch-minimap")]
impl CacheBudget {
    fn reserve(&self) -> Option<Reservation> {
        use std::sync::atomic::Ordering::Relaxed;
        self.0.try_update(Relaxed, Relaxed, |current| {
            let next = current + REGION_RESERVED_BYTES;
            (next <= CACHE_BYTES).then_some(next)
        }).ok()?;
        Some(Reservation(self.clone()))
    }
}

#[cfg(feature = "switch-minimap")]
impl Drop for Reservation {
    fn drop(&mut self) {
        self.0.0.fetch_sub(REGION_RESERVED_BYTES, std::sync::atomic::Ordering::Relaxed);
    }
}

pub struct Store {
    /// At most this many regions stay in memory (about 1.3 MiB each).
    keep: usize,
    files: Option<Files>,
    /// `<world>/<dimension>`, the folder the regions are in; none with no world open.
    dir: Option<String>,
    regions: HashMap<(i32, i32), Region>,
    /// Regions that have a file.
    on_disk: HashSet<(i32, i32)>,
    /// Regions asked for and not read yet.
    wanted: Vec<(i32, i32)>,
    /// Regions whose file is there and could not be read (or is far too big): left as they
    /// are, never read again nor written this session.
    broken: HashSet<(i32, i32)>,
    /// Set when a region was found broken; the owner says so once and clears it.
    pub broke: bool,
    clock: u64,
    /// Bumped whenever a column or a loaded region changes: what was drawn from it is stale.
    pub revision: u64,
    #[cfg(feature = "switch-minimap")]
    cache: Option<CacheBudget>,
    #[cfg(feature = "switch-minimap")]
    encoding: Option<(RegionKey, codec::Encoder)>,
    #[cfg(feature = "switch-minimap")]
    decoding: Option<(RegionKey, codec::Decoder, Reservation)>,
    #[cfg(feature = "switch-minimap")]
    absent: std::collections::VecDeque<RegionKey>,
    #[cfg(feature = "switch-minimap")]
    retry_write_at: u64,
    #[cfg(feature = "switch-minimap")]
    retry_read_at: u64,
    #[cfg(feature = "switch-minimap")]
    pub(crate) pressure: bool,
}

impl Default for Store {
    fn default() -> Self {
        Self::keeping(64)
    }
}

impl Store {
    pub fn keeping(keep: usize) -> Self {
        Self {
            keep,
            files: None,
            dir: None,
            regions: HashMap::new(),
            on_disk: HashSet::new(),
            wanted: Vec::new(),
            broken: HashSet::new(),
            broke: false,
            clock: 0,
            revision: 0,
            #[cfg(feature = "switch-minimap")]
            cache: None,
            #[cfg(feature = "switch-minimap")]
            encoding: None,
            #[cfg(feature = "switch-minimap")]
            decoding: None,
            #[cfg(feature = "switch-minimap")]
            absent: std::collections::VecDeque::new(),
            #[cfg(feature = "switch-minimap")]
            retry_write_at: 0,
            #[cfg(feature = "switch-minimap")]
            retry_read_at: 0,
            #[cfg(feature = "switch-minimap")]
            pressure: false,
        }
    }

    #[cfg(feature = "switch-minimap")]
    pub(crate) fn tracked(keep: usize) -> Self {
        Self { cache: Some(CacheBudget::default()), ..Self::keeping(keep) }
    }

    pub(crate) fn empty_like(&self, keep: usize) -> Self {
        Self {
            #[cfg(feature = "switch-minimap")]
            cache: self.cache.clone(),
            ..Self::keeping(keep)
        }
    }

    /// Open with no files behind it: for tests.
    #[cfg(test)]
    pub fn open_memory(&mut self) {
        self.close();
        self.dir = Some("mem".into());
    }

    /// Reads now every region with a file that the blocks from `min` to `max` (x, z) are in,
    /// while `more` allows. False when it had to stop before all were in memory.
    pub fn load_area(&mut self, min: [i32; 2], max: [i32; 2], mut more: impl FnMut() -> bool) -> bool {
        for rz in min[1].div_euclid(REGION)..=max[1].div_euclid(REGION) {
            for rx in min[0].div_euclid(REGION)..=max[0].div_euclid(REGION) {
                let key = (rx, rz);
                #[cfg(feature = "switch-minimap")]
                if self.cache.is_some() {
                    self.want(key);
                    continue;
                }
                if self.on_disk.contains(&key) && !self.regions.contains_key(&key) {
                    if !more() {
                        return false;
                    }
                    self.load(key);
                }
            }
        }
        true
    }

    /// How many regions are queued to be read.
    pub fn waiting(&self) -> usize {
        self.wanted.len()
    }

    /// Every region there is, in memory or in a file.
    pub fn known(&self) -> Vec<(i32, i32)> {
        let mut keys: HashSet<(i32, i32)> = self.on_disk.clone();
        keys.extend(self.regions.keys().copied());
        let mut keys: Vec<_> = keys.into_iter().collect();
        keys.sort();
        keys
    }

    /// The region, read from its file now when it isn't in memory.
    pub fn load(&mut self, key: (i32, i32)) -> Option<&Region> {
        if !self.regions.contains_key(&key) {
            #[cfg(feature = "switch-minimap")]
            if self.cache.is_some() {
                self.want(key);
                return None;
            }
            if !self.on_disk.contains(&key) || self.broken.contains(&key) {
                return None;
            }
            let region = match self.read(key) {
                Read::Region(region) => region,
                Read::Missing => {
                    self.on_disk.remove(&key);
                    return None;
                }
                Read::Broken => {
                    self.mark_broken(key);
                    return None;
                }
            };
            self.insert(key, region);
        }
        self.touch(key);
        self.regions.get(&key)
    }

    /// Opens `dir`'s regions in a store that holds none: [`take`](Self::take) an open one first.
    pub fn open(&mut self, files: &'static dyn ConfigFiles, dir: String) {
        debug_assert!(!self.dirty(), "opened over unsaved regions");
        self.close();
        #[cfg(feature = "switch-minimap")]
        if self.cache.is_some() {
            self.files = Some(Files(files));
            self.dir = Some(dir);
            return;
        }
        if let Ok(folder) = ConfigPath::new(&dir) {
            let mut after: Option<String> = None;
            while let Ok(page) = files.list(&folder, after.as_deref(), 512) {
                crate::TIMING_COUNT[2].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(last) = page.last() else { break };
                after = Some(last.name.clone());
                for entry in &page {
                    if let Some(key) = parse_name(&entry.name) {
                        self.on_disk.insert(key);
                        if entry.stat.len > FILE_MAX as u64 {
                            self.broken.insert(key);
                            self.broke = true;
                        }
                    }
                }
            }
        }
        self.files = Some(Files(files));
        self.dir = Some(dir);
        self.revision += 1;
    }

    /// Forgets everything, written or not: [`take`](Self::take) a store to keep what changed.
    pub fn close(&mut self) {
        #[cfg(feature = "switch-minimap")]
        {
            self.encoding = None;
            self.decoding = None;
            self.absent.clear();
            self.retry_write_at = 0;
            self.retry_read_at = 0;
            self.pressure = false;
        }
        self.regions.clear();
        self.on_disk.clear();
        self.wanted.clear();
        self.broken.clear();
        self.dir = None;
        self.revision += 1;
    }

    pub fn loaded(&self) -> usize {
        self.regions.len()
    }

    /// The store as it is, regions, files and all, leaving this one closed. What changed in
    /// it is written by whoever holds it now, a region at a time (`save(1)`): a hook call has
    /// no time to write many at once.
    pub fn take(&mut self) -> Store {
        let mut fresh = self.empty_like(self.keep);
        fresh.revision = self.revision + 1;
        std::mem::replace(self, fresh)
    }

    /// The folder it is open on.
    pub fn dir(&self) -> Option<&str> {
        self.dir.as_deref()
    }

    /// Marks everything drawn from it stale: for a store taken back into use.
    pub fn bump(&mut self) {
        self.revision += 1;
    }

    /// Whether a region in memory changed since it was written.
    pub fn dirty(&self) -> bool {
        self.regions.iter().any(|(k, r)| r.dirty && !self.broken.contains(k))
    }

    pub fn is_open(&self) -> bool {
        self.dir.is_some()
    }

    /// The region in memory, if it is. One with a file that isn't read yet is queued for
    /// [`pump`](Self::pump) and answers None until then.
    pub fn region(&self, key: (i32, i32)) -> Option<&Region> {
        self.regions.get(&key)
    }

    /// Queues `key` for reading when it has a file and isn't in memory.
    pub fn want(&mut self, key: (i32, i32)) {
        let wanted = self.on_disk.contains(&key);
        #[cfg(feature = "switch-minimap")]
        let wanted = if self.cache.is_some() {
            !self.absent.contains(&key) && self.decoding.as_ref().is_none_or(|(reading, _, _)| *reading != key)
        } else { wanted };
        if wanted
            && !self.broken.contains(&key)
            && !self.regions.contains_key(&key)
            && !self.wanted.contains(&key)
        {
            #[cfg(feature = "switch-minimap")]
            if self.cache.is_some() && self.wanted.len() >= 128 {
                self.wanted.remove(0);
            }
            self.wanted.push(key);
        }
    }

    /// Marks the regions in memory around `keys` as in use, so they aren't dropped.
    pub fn touch(&mut self, key: (i32, i32)) {
        self.clock += 1;
        if let Some(region) = self.regions.get_mut(&key) {
            region.used = self.clock;
        }
    }

    /// Reads up to `budget` queued regions. True when one came in.
    #[cfg(not(feature = "switch-minimap"))]
    pub fn pump(&mut self, budget: usize) -> bool {
        let mut loaded = false;
        for _ in 0..budget {
            let Some(key) = self.wanted.pop() else { break };
            if self.regions.contains_key(&key) || self.broken.contains(&key) {
                continue;
            }
            match self.read(key) {
                Read::Region(region) => {
                    self.insert(key, region);
                    loaded = true;
                }
                // Gone since the folder was listed: nothing there to keep.
                Read::Missing => {
                    self.on_disk.remove(&key);
                }
                Read::Broken => self.mark_broken(key),
            }
        }
        if loaded {
            self.revision += 1;
        }
        loaded
    }

    fn path(&self, key: (i32, i32)) -> Option<ConfigPath> {
        ConfigPath::new(&format!("{}/r.{}.{}.bin", self.dir.as_ref()?, key.0, key.1)).ok()
    }

    /// Reads region `key`'s file. Only a file that is not there is `Missing`: one that could
    /// not be read or decoded is `Broken`, and must not be written over with an empty region.
    fn read(&self, key: (i32, i32)) -> Read {
        let (Some(files), Some(path)) = (self.files, self.path(key)) else { return Read::Broken };
        crate::TIMING_COUNT[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        match files.0.read(&path) {
            Ok(bytes) => Region::decode(&bytes).map_or(Read::Broken, Read::Region),
            Err(mod_api::ConfigFileError::NotFound) => Read::Missing,
            Err(_) => Read::Broken,
        }
    }

    fn mark_broken(&mut self, key: (i32, i32)) {
        #[cfg(feature = "switch-minimap")]
        if self.cache.is_some() && self.broken.len() >= 128 && let Some(&old) = self.broken.iter().next() {
            self.broken.remove(&old);
        }
        self.broken.insert(key);
        self.regions.remove(&key);
        self.broke = true;
    }

    fn insert(&mut self, key: (i32, i32), mut region: Region) {
        self.clock += 1;
        region.used = self.clock;
        self.regions.insert(key, region);
        #[cfg(feature = "switch-minimap")]
        if self.cache.is_some() {
            return;
        }
        if self.regions.len() > self.keep {
            self.evict(key);
        }
    }

    /// Drops the regions used longest ago. A changed one is written first, but at most
    /// `EVICT_WRITES` a call (a write is a few ms, and this runs inside a hook's scan): the
    /// others stay in memory, a little over `keep`, until the periodic saves have written them.
    fn evict(&mut self, newest: (i32, i32)) {
        let mut by_age: Vec<((i32, i32), u64)> = self.regions.iter().map(|(k, r)| (*k, r.used)).collect();
        by_age.sort_by_key(|e| e.1);
        let mut over = self.regions.len().saturating_sub(self.keep.saturating_sub(8));
        let mut writes = 0;
        for (key, _) in by_age {
            if over == 0 {
                break;
            }
            if key == newest {
                continue;
            }
            let dirty = self.regions.get(&key).is_some_and(|r| r.dirty) && !self.broken.contains(&key);
            if dirty {
                // Past twice `keep` (writes keep failing: a full disk) one is dropped unwritten,
                // as memory has to end somewhere.
                let must = self.regions.len() > 2 * self.keep;
                let written = writes < EVICT_WRITES && {
                    writes += 1;
                    self.save_region(key)
                };
                if !written && !must {
                    continue;
                }
            }
            self.regions.remove(&key);
            over -= 1;
        }
    }

    /// The region for writing a scanned column: read from its file or made empty. None for a
    /// region whose file could not be read: nothing is written into it, so it is never saved.
    fn region_mut(&mut self, key: (i32, i32)) -> Option<&mut Region> {
        if self.broken.contains(&key) {
            return None;
        }
        if !self.regions.contains_key(&key) {
            #[cfg(feature = "switch-minimap")]
            if self.cache.is_some() {
                if !self.absent.contains(&key) {
                    self.want(key);
                    return None;
                }
                let reservation = self.reserve_region()?;
                let mut region = Region::empty();
                region.reservation = Some(reservation);
                self.insert(key, region);
                self.pressure = false;
                return self.regions.get_mut(&key);
            }
            let region = if self.on_disk.contains(&key) {
                match self.read(key) {
                    Read::Region(region) => region,
                    Read::Missing => Region::empty(),
                    Read::Broken => {
                        self.mark_broken(key);
                        return None;
                    }
                }
            } else {
                Region::empty()
            };
            self.insert(key, region);
        }
        self.clock += 1;
        let region = self.regions.get_mut(&key)?;
        region.used = self.clock;
        Some(region)
    }

    /// Writes one scanned chunk's 256 columns (`z * 16 + x`). True when anything changed.
    /// `tint` is left as it was when None.
    pub fn put_chunk(
        &mut self,
        chunk: (i32, i32),
        color: &[u8; 256],
        height: &[i16; 256],
        depth: &[u8; 256],
        tint: Option<&[u8; 256]>,
    ) -> bool {
        if !self.is_open() {
            return false;
        }
        let (key, base) = split(chunk.0 * 16, chunk.1 * 16);
        let Some(region) = self.region_mut(key) else { return false };
        let mut changed = false;
        for z in 0..16 {
            let row = base + z * REGION as usize;
            let src = z * 16;
            if region.color[row..row + 16] != color[src..src + 16]
                || region.height[row..row + 16] != height[src..src + 16]
                || region.depth[row..row + 16] != depth[src..src + 16]
            {
                region.color[row..row + 16].copy_from_slice(&color[src..src + 16]);
                region.height[row..row + 16].copy_from_slice(&height[src..src + 16]);
                region.depth[row..row + 16].copy_from_slice(&depth[src..src + 16]);
                changed = true;
            }
            let Some(tint) = tint else { continue };
            let any = tint[src..src + 16].iter().any(|t| *t != 0);
            if region.tint.is_none() && any {
                region.tint = Some(vec![0; CELLS]);
            }
            if let Some(plane) = &mut region.tint
                && plane[row..row + 16] != tint[src..src + 16]
            {
                plane[row..row + 16].copy_from_slice(&tint[src..src + 16]);
                changed = true;
            }
        }
        if changed {
            region.dirty = true;
            region.change += 1;
            self.revision += 1;
        }
        changed
    }

    /// Sets the biome of the 4 x 4 cell `x`, `z` is in.
    pub fn put_biome(&mut self, x: i32, z: i32, biome: u8) {
        if !self.is_open() {
            return;
        }
        let (key, i) = biome_split(x, z);
        let Some(region) = self.region_mut(key) else { return };
        if region.biome[i] != biome {
            region.biome[i] = biome;
            region.dirty = true;
            region.change += 1;
        }
    }

    /// The legend index of the biome at `x`, `z`: 0 when it wasn't read or isn't in memory.
    pub fn biome(&self, x: i32, z: i32) -> u8 {
        let (key, i) = biome_split(x, z);
        self.regions.get(&key).map_or(0, |r| r.biome[i])
    }

    /// The legend index of the tint at `x`, `z`, 0 for none.
    pub fn tint(&self, x: i32, z: i32) -> u8 {
        let (key, i) = split(x, z);
        self.regions.get(&key).and_then(|r| r.tint.as_ref()).map_or(0, |t| t[i])
    }

    /// One column as stored: colour, height, depth. None while its region isn't in memory.
    pub fn column(&self, x: i32, z: i32) -> Option<(u8, i16, u8)> {
        let (key, i) = split(x, z);
        let region = self.regions.get(&key)?;
        Some((region.color[i], region.height[i], region.depth[i]))
    }

    fn save_region(&mut self, key: (i32, i32)) -> bool {
        let Some(region) = self.regions.get(&key) else { return false };
        if !region.dirty || self.broken.contains(&key) {
            return false;
        }
        let (Some(files), Some(path)) = (self.files, self.path(key)) else { return false };
        crate::TIMING_COUNT[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let ok = files.0.write(&path, &region.encode()).is_ok();
        if ok {
            self.on_disk.insert(key);
            if let Some(region) = self.regions.get_mut(&key) {
                region.dirty = false;
            }
        }
        ok
    }

    /// Writes up to `budget` changed regions. Returns how many it wrote.
    #[cfg(any(not(feature = "switch-minimap"), test))]
    pub fn save(&mut self, budget: usize) -> usize {
        let dirty: Vec<(i32, i32)> = self
            .regions
            .iter()
            .filter(|(k, r)| r.dirty && !self.broken.contains(k))
            .map(|(k, _)| *k)
            .take(budget)
            .collect();
        dirty.into_iter().filter(|key| self.save_region(*key)).count()
    }
}

#[cfg(feature = "switch-minimap")]
impl Store {
    fn reserve_region(&mut self) -> Option<Reservation> {
        let cache = self.cache.as_ref()?.clone();
        let reservation = cache.reserve().or_else(|| {
            self.drop_oldest_clean();
            cache.reserve()
        });
        self.pressure = reservation.is_none();
        reservation
    }

    pub(crate) fn drop_oldest_clean(&mut self) {
        if let Some((&key, _)) = self.regions.iter().filter(|(_, region)| !region.dirty)
            .min_by_key(|(_, region)| region.used)
        {
            self.regions.remove(&key);
            self.revision += 1;
        }
    }

    pub(crate) fn scan_waiting(&self, chunk: (i32, i32)) -> bool {
        let (key, _) = split(chunk.0 * 16, chunk.1 * 16);
        !self.regions.contains_key(&key) && !self.broken.contains(&key)
            && (self.pressure || self.cache.is_some() && !self.absent.contains(&key))
    }

    pub(crate) fn decoding(&self) -> bool {
        self.decoding.is_some()
    }

    pub(crate) fn pause_reads(&mut self) {
        if let Some((key, _, _)) = self.decoding.take() {
            self.want(key);
        }
    }

    pub(crate) fn retire(&mut self) {
        self.decoding = None;
        self.wanted.clear();
        self.regions.retain(|_, region| region.dirty);
    }

    pub(crate) fn read_step(&mut self, now: u64) -> bool {
        if let Some((key, mut decoder, reservation)) = self.decoding.take() {
            match decoder.step() {
                Some(false) => self.decoding = Some((key, decoder, reservation)),
                Some(true) => {
                    let mut region = decoder.finish();
                    region.reservation = Some(reservation);
                    self.insert(key, region);
                    self.revision += 1;
                }
                None => self.mark_broken(key),
            }
            return true;
        }
        if now < self.retry_read_at { return false; }
        let Some(key) = self.wanted.pop() else { return false };
        if self.regions.contains_key(&key) || self.broken.contains(&key) { return true; }
        let (Some(files), Some(path)) = (self.files, self.path(key)) else { return false };
        if !self.on_disk.contains(&key) {
            match files.0.stat(&path) {
                Ok(Some(stat)) if stat.len <= FILE_MAX as u64 => {
                    if self.on_disk.len() >= 512 && let Some(&old) = self.on_disk.iter().next() {
                        self.on_disk.remove(&old);
                    }
                    self.on_disk.insert(key);
                    self.wanted.push(key);
                }
                Ok(Some(_)) => self.mark_broken(key),
                Ok(None) | Err(mod_api::ConfigFileError::NotFound) => self.remember_missing(key),
                Err(_) => {
                    self.retry_read_at = now + 2000;
                    self.wanted.push(key);
                }
            }
            return true;
        }
        let Some(reservation) = self.reserve_region() else {
            self.wanted.insert(0, key);
            self.retry_read_at = now + 250;
            return false;
        };
        crate::TIMING_COUNT[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        match files.0.read(&path) {
            Ok(bytes) => {
                match codec::Decoder::new(bytes) {
                    Some(decoder) => self.decoding = Some((key, decoder, reservation)),
                    None => self.mark_broken(key),
                }
            }
            Err(mod_api::ConfigFileError::NotFound) => self.remember_missing(key),
            Err(_) => {
                self.retry_read_at = now + 2000;
                self.wanted.push(key);
            }
        }
        true
    }

    fn remember_missing(&mut self, key: RegionKey) {
        self.on_disk.remove(&key);
        if self.absent.len() == 128 { self.absent.pop_front(); }
        if !self.absent.contains(&key) { self.absent.push_back(key); }
    }

    pub(crate) fn encoding(&self) -> bool {
        self.encoding.is_some()
    }

    pub(crate) fn write_failed(&self) -> bool {
        self.retry_write_at != 0
    }

    pub(crate) fn write_step(&mut self, now: u64) -> bool {
        if now < self.retry_write_at { return true; }
        let Some(files) = self.files else { return false };
        if self.encoding.is_none() {
            let Some((&key, region)) = self.regions.iter().filter(|(k, r)| r.dirty && !self.broken.contains(k))
                .min_by_key(|(_, r)| r.used) else { return false };
            self.encoding = Some((key, codec::Encoder::new(region)));
            return true;
        }
        let (key, mut encoder) = self.encoding.take().unwrap();
        if !encoder.ready() {
            encoder.step();
            self.encoding = Some((key, encoder));
            return true;
        }
        let Some(path) = self.path(key) else { return false };
        if !self.write_region(files, &path, key, encoder.version(), &encoder.bytes, now) {
            self.encoding = Some((key, encoder));
        }
        true
    }

    /// Attempts one write of the latest region without finishing its compressed snapshot.
    /// A rejected write still consumes this hook's attempt.
    pub(crate) fn write_on_shutdown(&mut self, now: u64) -> bool {
        if now < self.retry_write_at { return false; }
        let Some(files) = self.files else { return false };
        let Some((&key, region)) = self.regions.iter()
            .filter(|(key, region)| region.dirty && !self.broken.contains(key))
            .min_by_key(|(_, region)| region.used) else { return false };
        let Some(path) = self.path(key) else { return false };
        let version = region.change;
        if let Some((_, encoder)) = self.encoding.take_if(|(active, _)| *active == key)
            && encoder.ready() && encoder.version() == version
        {
            self.write_region(files, &path, key, version, &encoder.bytes, now);
        } else {
            let mut buffer = Vec::new();
            codec::encode_for_shutdown(region, &mut buffer);
            self.write_region(files, &path, key, version, &buffer, now);
        }
        true
    }

    fn write_region(
        &mut self, files: Files, path: &ConfigPath, key: RegionKey, version: u64, bytes: &[u8], now: u64,
    ) -> bool {
        crate::TIMING_COUNT[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if files.0.write(path, bytes).is_err() {
            self.retry_write_at = now + 2000;
            return false;
        }
        self.absent.retain(|&missing| missing != key);
        if let Some(region) = self.regions.get_mut(&key) && region.change == version {
            region.dirty = false;
        }
        self.retry_write_at = 0;
        self.pressure = false;
        true
    }

    pub(crate) fn bytes_in_memory(&self) -> usize {
        self.regions.values().map(Region::bytes_in_memory).sum::<usize>()
            + self.regions.capacity() * size_of::<(RegionKey, Region)>()
            + self.wanted.capacity() * size_of::<RegionKey>()
            + self.absent.capacity() * size_of::<RegionKey>()
            + (self.on_disk.capacity() + self.broken.capacity()) * size_of::<RegionKey>()
            + self.encoding.as_ref().map_or(0, |(_, job)| job.bytes_in_memory())
            + self.decoding.as_ref().map_or(0, |(_, job, _)| job.bytes_in_memory())
    }
}

fn biome_split(x: i32, z: i32) -> ((i32, i32), usize) {
    let key = (x.div_euclid(REGION), z.div_euclid(REGION));
    let cell = |v: i32| (v.rem_euclid(REGION) / BIOME_CELL) as usize;
    (key, cell(z) * BIOME_SIDE + cell(x))
}

/// What the tint and biome numbers in the regions stand for, one table per world, in
/// `<world>/legend.txt`: a line `b <biome id>` or `t <RRGGBB>` per entry, in index order from 1.
#[derive(Default)]
pub struct Legend {
    biomes: Vec<String>,
    tints: Vec<[u8; 3]>,
    pub dirty: bool,
    /// Bumped when a tint is added.
    pub revision: u64,
}

impl Legend {
    pub fn decode(text: &str) -> Self {
        let mut legend = Self::default();
        for line in text.lines() {
            match line.split_once('\t') {
                Some(("b", id)) if legend.biomes.len() < 255 => legend.biomes.push(id.to_string()),
                Some(("t", hex)) if legend.tints.len() < 255 => {
                    let rgb = u32::from_str_radix(hex, 16).unwrap_or(0);
                    legend.tints.push([(rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8]);
                }
                _ => {}
            }
        }
        legend
    }

    pub fn encode(&self) -> String {
        let mut out = String::from("# atlas legend v1: what the biome (b) and tint (t) numbers in the regions mean, from 1\n");
        for id in &self.biomes {
            out.push_str(&format!("b\t{id}\n"));
        }
        for [r, g, b] in &self.tints {
            out.push_str(&format!("t\t{r:02X}{g:02X}{b:02X}\n"));
        }
        out
    }

    /// The index of biome `id`, added when new; 0 once 255 are taken.
    pub fn biome_index(&mut self, id: &str) -> u8 {
        if let Some(i) = self.biomes.iter().position(|b| b == id) {
            return i as u8 + 1;
        }
        if self.biomes.len() >= 255 {
            return 0;
        }
        self.biomes.push(id.to_string());
        self.dirty = true;
        self.biomes.len() as u8
    }

    pub fn biome_id(&self, index: u8) -> Option<&str> {
        self.biomes.get((index as usize).checked_sub(1)?).map(String::as_str)
    }

    /// The index of tint `rgb` (0xRRGGBB), rounded to steps of 4 a channel so blends between
    /// biomes share entries; added when new, the nearest one once 255 are taken.
    pub fn tint_index(&mut self, rgb: u32) -> u8 {
        let q = |shift: u32| (((rgb >> shift) & 255) as u8) & 0xFC | 2;
        let want = [q(16), q(8), q(0)];
        if let Some(i) = self.tints.iter().position(|t| *t == want) {
            return i as u8 + 1;
        }
        if self.tints.len() >= 255 {
            let far = |t: &[u8; 3]| (0..3).map(|c| (i32::from(t[c]) - i32::from(want[c])).pow(2)).sum::<i32>();
            return self.tints.iter().enumerate().min_by_key(|(_, t)| far(t)).map_or(0, |(i, _)| i as u8 + 1);
        }
        self.tints.push(want);
        self.dirty = true;
        self.revision += 1;
        self.tints.len() as u8
    }

    /// The tints by index, entry 0 unused.
    pub fn tints(&self) -> impl Iterator<Item = [u8; 3]> + '_ {
        std::iter::once([0; 3]).chain(self.tints.iter().copied())
    }
}

fn parse_name(name: &str) -> Option<(i32, i32)> {
    let mut parts = name.strip_prefix("r.")?.strip_suffix(".bin")?.split('.');
    let key = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
    parts.next().is_none().then_some(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "switch-minimap")]
    #[test]
    fn interrupted_writes_keep_the_file_and_acknowledge_only_the_frozen_region() {
        use mod_api::{ConfigEntry, ConfigEntryKind, ConfigFileError, ConfigStat};
        use std::sync::{Mutex, atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed}};

        struct Disk {
            path: ConfigPath,
            bytes: Mutex<Vec<u8>>,
            refused: AtomicBool,
            reads: AtomicUsize,
        }
        impl ConfigFiles for Disk {
            fn read(&self, path: &ConfigPath) -> Result<Vec<u8>, ConfigFileError> {
                assert_eq!(path, &self.path);
                self.reads.fetch_add(1, Relaxed);
                Ok(self.bytes.lock().unwrap().clone())
            }
            fn write(&self, path: &ConfigPath, bytes: &[u8]) -> Result<(), ConfigFileError> {
                assert_eq!(path, &self.path);
                if self.refused.load(Relaxed) { return Err(ConfigFileError::Io("SD full".into())); }
                *self.bytes.lock().unwrap() = bytes.to_vec();
                Ok(())
            }
            fn list(&self, _: &ConfigPath, _: Option<&str>, _: u32) -> Result<Vec<ConfigEntry>, ConfigFileError> {
                panic!("the Switch fetches only requested regions")
            }
            fn stat(&self, path: &ConfigPath) -> Result<Option<ConfigStat>, ConfigFileError> {
                assert_eq!(path, &self.path);
                Ok(Some(ConfigStat::from(mod_api::__private::built::ConfigStat {
                    kind: ConfigEntryKind::File, len: self.bytes.lock().unwrap().len() as u64, modified_millis: 0,
                })))
            }
        }
        let directory = "sp/w_Test_/overworld/cave.4";
        let previous = Region::empty().encode();
        let disk = Box::leak(Box::new(Disk {
            path: ConfigPath::new(&format!("{directory}/r.0.0.bin")).unwrap(),
            bytes: Mutex::new(previous.clone()), refused: AtomicBool::new(true), reads: AtomicUsize::new(0),
        }));
        let mut waiting = Store::tracked(4);
        waiting.open(disk, directory.into());
        waiting.want((0, 0));
        assert!(waiting.read_step(0)); // stat discovers the file without reading its contents
        let cache = waiting.cache.clone().unwrap();
        let reservations: Vec<_> = (0..4).map(|_| cache.reserve().unwrap()).collect();
        assert!(!waiting.read_step(1));
        assert_eq!(disk.reads.load(Relaxed), 0);
        drop(reservations);
        assert!(waiting.read_step(251));
        assert!(waiting.decoding());
        waiting.pause_reads();
        assert!(!waiting.decoding());
        assert_eq!(cache.0.load(Relaxed), 0);
        assert!(waiting.read_step(252));
        assert_eq!(disk.reads.load(Relaxed), 2);
        drop(waiting);
        let reload = || {
            let mut store = Store::tracked(4);
            store.open(disk, directory.into());
            store.want((0, 0));
            for now in 0..250 { store.read_step(now); }
            store
        };
        let mut store = reload();
        assert!(store.put_chunk((0, 0), &[7; 256], &[33; 256], &[0; 256], None));
        assert!(store.write_step(300));
        assert!(store.write_step(301));
        assert!(store.put_chunk((0, 0), &[9; 256], &[34; 256], &[0; 256], None));
        for now in 302..650 { store.write_step(now); }
        assert!(store.write_failed());
        assert_eq!(*disk.bytes.lock().unwrap(), previous);
        store.drop_oldest_clean();
        assert_eq!(store.column(1, 1), Some((9, 34, 0)));

        disk.refused.store(false, Relaxed);
        assert!(store.write_step(3000));
        assert_eq!(reload().column(1, 1), Some((7, 33, 0)));
        assert!(store.dirty());
        for now in 3001..3300 { store.write_step(now); }
        assert!(!store.dirty());
        store.drop_oldest_clean();
        assert_eq!(store.column(1, 1), None);
        assert_eq!(reload().column(1, 1), Some((9, 34, 0)));
    }

    #[cfg(feature = "switch-minimap")]
    #[test]
    fn shutdown_snapshot_is_readable_as_mmr2() {
        let mut region = Region::empty();
        region.tint = Some(vec![5; CELLS]);
        region.biome[7] = 9;
        for (index, height) in [(0, -63), (15, 319), (16, -33), (127, 254), (128, 257), (CELLS - 1, 295)] {
            region.height[index] = height;
            region.color[index] = 7;
            region.depth[index] = 3;
        }
        let mut bytes = vec![255; FILE_MAX];
        codec::encode_for_shutdown(&region, &mut bytes);
        assert!(bytes.starts_with(b"MMR2"));
        let restored = Region::decode(&bytes).unwrap();
        assert_eq!(restored.color, region.color);
        assert_eq!(restored.depth, region.depth);
        assert_eq!(restored.height, region.height);
        assert_eq!(restored.tint, region.tint);
        assert_eq!(restored.biome, region.biome);
    }

    #[test]
    fn budgeted_region_codec_reads_legacy_files_and_finishes_a_snapshot_in_steps() {
        fn plane(out: &mut Vec<u8>, cells: usize, value: u8) {
            // Independent fixture: two-byte repeat records of 128 samples.
            out.extend_from_slice(&((cells / 128 * 2) as u32).to_le_bytes());
            for _ in 0..cells / 128 {
                out.extend_from_slice(&[254, value]);
            }
        }
        for extended in [false, true] {
            let mut input = if extended { b"MMR2".to_vec() } else { b"MMR1".to_vec() };
            for value in [7, 3, 0xFF, 0xFE] {
                plane(&mut input, CELLS, value);
            }
            if extended {
                input.push(1);
                plane(&mut input, CELLS, 2);
                plane(&mut input, BIOME_CELLS, 4);
            }
            let snapshot = codec::decode_in_steps(input).unwrap();
            assert_eq!(snapshot.color[0], 7);
            assert_eq!(snapshot.depth[0], 3);
            assert_eq!(snapshot.height[..3], [-2, -4, -6]);
            assert_eq!(snapshot.tint.as_ref().map(|plane| plane[0]), extended.then_some(2));
            assert_eq!(snapshot.biome[0], if extended { 4 } else { 0 });
            let mut encoder = codec::Encoder::new(&snapshot);
            assert!(!encoder.step());
            while !encoder.step() {}
            let decoded = Region::decode(&encoder.bytes).unwrap();
            assert_eq!(decoded.height, snapshot.height);
            assert_eq!(decoded.color, snapshot.color);
            assert_eq!(decoded.depth, snapshot.depth);
            assert_eq!(decoded.tint, snapshot.tint);
            assert_eq!(decoded.biome, snapshot.biome);
        }
    }

    #[test]
    fn a_region_survives_its_file() {
        let mut region = Region::empty();
        for i in 0..CELLS {
            region.color[i] = ((i / 700) % 62) as u8;
            region.height[i] = ((i % 512) as i16 - 64) + ((i / 9000) as i16);
            region.depth[i] = if i % 5000 < 300 { (i % 11) as u8 } else { 0 };
        }
        region.height[77] = -64;
        region.height[78] = 319;
        // The 0.2 format: the planes up to the heights.
        let mut old = region.encode();
        old.truncate(old.len() - 1 - 4 - packed_len(&region.biome));
        old[..4].copy_from_slice(MAGIC_V1);
        let back = Region::decode(&old).expect("reads a 0.2 file");
        assert_eq!(back.color, region.color);
        assert_eq!(back.height, region.height);
        assert!(back.tint.is_none() && back.biome.iter().all(|b| *b == 0));

        let mut tint = vec![0u8; CELLS];
        tint[5000..9000].fill(3);
        region.tint = Some(tint);
        region.biome[77] = 9;
        let bytes = region.encode();
        assert!(bytes.len() < CELLS * 2, "{}", bytes.len());
        let back = Region::decode(&bytes).expect("decodes");
        assert_eq!(back.color, region.color);
        assert_eq!(back.height, region.height);
        assert_eq!(back.depth, region.depth);
        assert_eq!(back.tint, region.tint);
        assert_eq!(back.biome, region.biome);
        assert!(Region::decode(&bytes[..bytes.len() - 3]).is_none());
        assert!(Region::decode(b"nope").is_none());
    }

    fn packed_len(plane: &[u8]) -> usize {
        let mut out = Vec::new();
        pack(plane, &mut out);
        out.len() - 4
    }

    #[test]
    fn the_legend_keeps_its_numbers() {
        let mut legend = Legend::default();
        assert_eq!(legend.biome_index("minecraft:plains"), 1);
        assert_eq!(legend.biome_index("minecraft:swamp"), 2);
        assert_eq!(legend.biome_index("minecraft:plains"), 1);
        let grass = legend.tint_index(0x91BD59);
        assert_eq!(legend.tint_index(0x90BC58), grass, "close colours share an entry");
        assert_ne!(legend.tint_index(0x6A7039), grass);
        let back = Legend::decode(&legend.encode());
        assert_eq!(back.biome_id(2), Some("minecraft:swamp"));
        assert_eq!(back.tints().collect::<Vec<_>>(), legend.tints().collect::<Vec<_>>());
        for i in 0..400u32 {
            assert_ne!(legend.tint_index(i * 0x030507), 0);
        }
        assert_eq!(legend.tints().count(), 256);
    }

    #[test]
    fn a_bad_file_never_makes_a_big_plane() {
        // A run of 129 bytes, again and again, says far more than a plane holds.
        let mut bomb = Vec::new();
        let runs = 40_000u32;
        bomb.extend_from_slice(&(runs * 2).to_le_bytes());
        for _ in 0..runs {
            bomb.extend_from_slice(&[255, 7]);
        }
        let mut at = &bomb[..];
        assert!(unpack(&mut at, CELLS).is_none());
        let mut file = MAGIC.to_vec();
        file.extend_from_slice(&bomb);
        assert!(Region::decode(&file).is_none());
        // A length past the end, and one that wraps round.
        let mut at: &[u8] = &[0xFF, 0xFF, 0xFF, 0xFF, 1, 2];
        assert!(unpack(&mut at, 4).is_none());
        // Too long to be a region at all.
        let mut huge = Region::empty().encode();
        huge.resize(FILE_MAX + 1, 0);
        assert!(Region::decode(&huge).is_none());
        // The worst a real plane packs to still fits.
        let noise: Vec<u8> = (0..CELLS).map(|i| (i * 7 % 251) as u8 ^ (i >> 3) as u8).collect();
        assert!(6 * (packed_len(&noise) + 4) + 9 <= FILE_MAX);
    }

    #[test]
    fn a_broken_region_is_never_written() {
        let mut store = Store::keeping(8);
        store.open_memory();
        store.on_disk.insert((0, 0));
        store.broken.insert((0, 0));
        assert!(!store.put_chunk((0, 0), &[5; 256], &[64; 256], &[0; 256], None));
        store.put_biome(1, 1, 3);
        assert!(store.region((0, 0)).is_none() && store.load((0, 0)).is_none());
        assert_eq!(store.save(10), 0);
        // Its neighbour is written as ever.
        assert!(store.put_chunk((40, 0), &[5; 256], &[64; 256], &[0; 256], None));
    }

    #[test]
    fn eviction_never_drops_a_changed_region_it_could_not_write() {
        // No files behind it: nothing can be written, so every changed region stays.
        let mut store = Store::keeping(10);
        store.open_memory();
        for i in 0..20 {
            assert!(store.put_chunk((i * 32, 0), &[5; 256], &[64; 256], &[0; 256], None));
        }
        assert_eq!(store.loaded(), 20);
        assert!(store.dirty());
        // A layer taken away keeps them all for whoever writes them; the one left is empty.
        let revision = store.revision;
        let taken = store.take();
        assert_eq!(taken.loaded(), 20);
        assert!(taken.dirty() && taken.dir() == Some("mem"));
        assert!(!store.dirty() && !store.is_open() && store.revision > revision);
    }

    #[test]
    fn an_empty_region_is_tiny() {
        assert!(Region::empty().encode().len() < 20_000);
    }

    #[test]
    fn names_and_cells() {
        assert_eq!(parse_name("r.-3.12.bin"), Some((-3, 12)));
        assert_eq!(parse_name("r.1.bin"), None);
        assert_eq!(parse_name("waypoints.txt"), None);
        assert_eq!(split(-1, -1), ((-1, -1), CELLS - 1));
        assert_eq!(split(512, 0), ((1, 0), 0));
    }
}

