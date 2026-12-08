use super::{BIOME_CELLS, CELLS, FILE_MAX, MAGIC, MAGIC_V1, Region, pack_data};

const CELLS_PER_STEP: usize = 8192;

/// Emit valid MMR2 literals in fixed-size runs when no future hook can finish compression.
/// The normal background encoder still writes compressed regions.
#[cfg(feature = "switch-minimap")]
pub(super) fn encode_for_shutdown(region: &Region, out: &mut Vec<u8>) {
    out.clear();
    let planes = 4 + usize::from(region.tint.is_some());
    out.resize(5 + planes * (4 + CELLS / 128 * 129) + 4 + BIOME_CELLS / 128 * 129, 0);
    out[..4].copy_from_slice(MAGIC);
    let rest = literal_plane(&mut out[4..], &region.color);
    let rest = literal_plane(rest, &region.depth);
    let rest = literal_heights::<true>(rest, &region.height);
    let rest = literal_heights::<false>(rest, &region.height);
    let (tint_flag, mut rest) = rest.split_first_mut().unwrap();
    *tint_flag = u8::from(region.tint.is_some());
    if let Some(tint) = &region.tint {
        rest = literal_plane(rest, tint);
    }
    assert!(literal_plane(rest, &region.biome).is_empty());
}

#[cfg(feature = "switch-minimap")]
fn literal_heights<'a, const HIGH: bool>(out: &'a mut [u8], heights: &[i16]) -> &'a mut [u8] {
    let (runs, rest) = literal_runs(out, heights.len());
    let mut previous = 0;
    for (run, heights) in runs.iter_mut().zip(heights.as_chunks::<128>().0) {
        let (tag, plane) = run.split_first_mut().unwrap();
        *tag = 127;
        height_literals::<HIGH>(heights, previous, plane.try_into().unwrap());
        previous = heights[127] as u8;
    }
    rest
}

#[cfg(feature = "switch-minimap")]
fn literal_runs(out: &mut [u8], cells: usize) -> (&mut [[u8; 129]], &mut [u8]) {
    let bytes = cells / 128 * 129;
    let (prefix, out) = out.split_at_mut(4);
    prefix.copy_from_slice(&(bytes as u32).to_le_bytes());
    let (runs, rest) = out.split_at_mut(bytes);
    (runs.as_chunks_mut::<129>().0, rest)
}

#[cfg(feature = "switch-minimap")]
fn literal_plane<'a>(out: &'a mut [u8], cells: &[u8]) -> &'a mut [u8] {
    let (runs, rest) = literal_runs(out, cells.len());
    for (run, cells) in runs.iter_mut().zip(cells.as_chunks::<128>().0) {
        let (tag, plane) = run.split_first_mut().unwrap();
        *tag = 127;
        plane.copy_from_slice(cells);
    }
    rest
}

#[cfg(all(feature = "switch-minimap", not(target_arch = "wasm32")))]
fn height_literals<const HIGH: bool>(heights: &[i16; 128], mut previous: u8, out: &mut [u8; 128]) {
    for (out, &height) in out.iter_mut().zip(heights) {
        *out = if HIGH {
            (height >> 8) as u8
        } else {
            let next = height as u8;
            let delta = next.wrapping_sub(previous);
            previous = next;
            delta
        };
    }
}

#[cfg(all(feature = "switch-minimap", target_arch = "wasm32"))]
fn height_literals<const HIGH: bool>(heights: &[i16; 128], previous: u8, out: &mut [u8; 128]) {
    use core::arch::wasm32::*;
    let mut previous = u8x16_splat(previous);
    for (heights, out) in heights.as_chunks::<16>().0.iter().zip(out.as_chunks_mut::<16>().0) {
        // Each iteration reads two 16-byte halves and writes a full 16-byte output run.
        // The Atlas Wasmi runtime supports SIMD, and these intrinsics accept unaligned pointers.
        unsafe {
            let first = v128_load(heights.as_ptr().cast());
            let second = v128_load(heights.as_ptr().add(8).cast());
            let bytes = if HIGH {
                u8x16_shuffle::<1, 3, 5, 7, 9, 11, 13, 15, 17, 19, 21, 23, 25, 27, 29, 31>(first, second)
            } else {
                let low = u8x16_shuffle::<0, 2, 4, 6, 8, 10, 12, 14, 16, 18, 20, 22, 24, 26, 28, 30>(first, second);
                let before = u8x16_shuffle::<15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30>(previous, low);
                previous = low;
                u8x16_sub(low, before)
            };
            v128_store(out.as_mut_ptr().cast(), bytes);
        }
    }
}

#[derive(Clone, Copy)]
enum Plane {
    Color,
    Depth,
    HeightHigh,
    HeightLow,
    Tint,
    Biome,
}

impl Plane {
    fn len(self) -> usize {
        match self {
            Self::Biome => BIOME_CELLS,
            _ => CELLS,
        }
    }

    fn next(self, extended: bool, tint: bool) -> Option<Self> {
        Some(match self {
            Self::Color => Self::Depth,
            Self::Depth => Self::HeightHigh,
            Self::HeightHigh => Self::HeightLow,
            Self::HeightLow if !extended => return None,
            Self::HeightLow if tint => Self::Tint,
            Self::HeightLow | Self::Tint => Self::Biome,
            Self::Biome => return None,
        })
    }
}

/// A frozen region and its MMR2 output. A step appends complete PackBits records from
/// one part of a plane, so the file can keep the existing format across pauses.
pub(super) struct Encoder {
    snapshot: Region,
    plane: Option<Plane>,
    cursor: usize,
    prefix: usize,
    pub(super) bytes: Vec<u8>,
}

impl Encoder {
    pub(super) fn new(region: &Region) -> Self {
        let mut bytes = MAGIC.to_vec();
        bytes.extend_from_slice(&[0; 4]);
        Self {
            snapshot: region.snapshot(),
            plane: Some(Plane::Color),
            cursor: 0,
            prefix: MAGIC.len(),
            bytes,
        }
    }

    #[cfg(feature = "switch-minimap")]
    pub(super) fn version(&self) -> u64 {
        self.snapshot.change
    }

    #[cfg(feature = "switch-minimap")]
    pub(super) fn ready(&self) -> bool {
        self.plane.is_none()
    }

    pub(super) fn step(&mut self) -> bool {
        let Some(plane) = self.plane else { return true };
        let end = (self.cursor + CELLS_PER_STEP).min(plane.len());
        let span = self.cursor..end;
        let region = &self.snapshot;
        match plane {
            Plane::Color => pack_data(&region.color[span], &mut self.bytes),
            Plane::Depth => pack_data(&region.depth[span], &mut self.bytes),
            Plane::Tint => pack_data(&region.tint.as_ref().unwrap()[span], &mut self.bytes),
            Plane::Biome => pack_data(&region.biome[span], &mut self.bytes),
            Plane::HeightHigh | Plane::HeightLow => {
                let mut bytes = [0; CELLS_PER_STEP];
                for (out, i) in bytes.iter_mut().zip(span) {
                    *out = match plane {
                        Plane::HeightHigh => (region.height[i] >> 8) as u8,
                        _ => {
                            let prev = i.checked_sub(1).map_or(0, |j| region.height[j] as u8);
                            (region.height[i] as u8).wrapping_sub(prev)
                        }
                    };
                }
                pack_data(&bytes[..end - self.cursor], &mut self.bytes);
            }
        }
        self.cursor = end;
        if end == plane.len() {
            let packed = (self.bytes.len() - self.prefix - 4) as u32;
            self.bytes[self.prefix..self.prefix + 4].copy_from_slice(&packed.to_le_bytes());
            let tint = region.tint.is_some();
            if matches!(plane, Plane::HeightLow) {
                self.bytes.push(u8::from(tint));
            }
            self.plane = plane.next(true, tint);
            if self.plane.is_some() {
                self.prefix = self.bytes.len();
                self.bytes.extend_from_slice(&[0; 4]);
                self.cursor = 0;
            }
        }
        self.plane.is_none()
    }

    #[cfg(feature = "switch-minimap")]
    pub(super) fn bytes_in_memory(&self) -> usize {
        self.snapshot.bytes_in_memory() + self.bytes.capacity() + CELLS_PER_STEP
    }
}

/// Holds the encoded file and the partially decoded planes until the whole region is valid.
pub(super) struct Decoder {
    bytes: Vec<u8>,
    region: Region,
    extended: bool,
    plane: Option<Plane>,
    input: usize,
    end: usize,
    output: usize,
    prev: u8,
}

impl Decoder {
    pub(super) fn new(bytes: Vec<u8>) -> Option<Self> {
        let extended = bytes.starts_with(MAGIC);
        if bytes.len() > FILE_MAX || (!extended && !bytes.starts_with(MAGIC_V1)) {
            return None;
        }
        Some(Self {
            bytes,
            region: Region::empty(),
            extended,
            plane: Some(Plane::Color),
            input: MAGIC.len(),
            end: 0,
            output: 0,
            prev: 0,
        })
    }

    /// Returns None for a malformed file, or whether the last plane has been decoded.
    pub(super) fn step(&mut self) -> Option<bool> {
        let Some(plane) = self.plane else {
            return Some(true);
        };
        if self.output == 0 {
            let start = self.input + 4;
            let len =
                u32::from_le_bytes(self.bytes.get(self.input..start)?.try_into().ok()?) as usize;
            self.end = start.checked_add(len)?;
            if self.end > self.bytes.len() {
                return None;
            }
            self.input = start;
        }
        let target = (self.output + CELLS_PER_STEP).min(plane.len());
        while self.output < target {
            let src = self.bytes.get(self.input..self.end)?;
            let (&tag, payload) = src.split_first()?;
            let mut repeated = [0; 129];
            let (run, consumed) = if tag < 128 {
                let len = usize::from(tag) + 1;
                (payload.get(..len)?, len)
            } else {
                let len = usize::from(tag) - 126;
                repeated[..len].fill(*payload.first()?);
                (&repeated[..len], 1)
            };
            let from = self.output;
            self.output += run.len();
            if self.output > plane.len() {
                return None;
            }
            let span = from..self.output;
            match plane {
                Plane::Color => self.region.color[span].copy_from_slice(run),
                Plane::Depth => self.region.depth[span].copy_from_slice(run),
                Plane::Tint => self.region.tint.as_mut()?[span].copy_from_slice(run),
                Plane::Biome => self.region.biome[span].copy_from_slice(run),
                Plane::HeightHigh => {
                    for (height, &high) in self.region.height[span].iter_mut().zip(run) {
                        *height = i16::from_be_bytes([high, 0]);
                    }
                }
                Plane::HeightLow => {
                    for (height, &delta) in self.region.height[span].iter_mut().zip(run) {
                        self.prev = self.prev.wrapping_add(delta);
                        *height |= i16::from(self.prev);
                    }
                }
            }
            self.input += consumed + 1;
        }
        if self.output == plane.len() {
            if self.input != self.end {
                return None;
            }
            let tint = if self.extended && matches!(plane, Plane::HeightLow) {
                let flag = *self.bytes.get(self.input)?;
                self.input += 1;
                if flag & 1 != 0 {
                    self.region.tint = Some(vec![0; CELLS]);
                }
                flag & 1 != 0
            } else {
                false
            };
            self.plane = plane.next(self.extended, tint);
            self.output = 0;
        }
        Some(self.plane.is_none())
    }

    pub(super) fn finish(self) -> Region {
        self.region
    }

    #[cfg(feature = "switch-minimap")]
    pub(super) fn bytes_in_memory(&self) -> usize {
        self.bytes.capacity() + self.region.bytes_in_memory()
    }
}

#[cfg(test)]
pub(super) fn decode_in_steps(bytes: Vec<u8>) -> Option<Region> {
    let mut decoder = Decoder::new(bytes)?;
    while !decoder.step()? {}
    Some(decoder.finish())
}
