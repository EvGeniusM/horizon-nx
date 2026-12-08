use super::{BIOME_CELLS, CELLS, FILE_MAX, MAGIC, MAGIC_V1, Region, pack_data};

const CELLS_PER_STEP: usize = 8192;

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
