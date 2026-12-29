use super::{MapRead, ReadResult, ReadStatus, Stamp, Window};
use std::time::Duration;

impl Window<'_, '_> {
    pub(super) fn read_biomes(
        &mut self,
        stamp: Stamp,
        positions: &[[i32; 3]],
        out: &mut [Option<String>],
    ) -> ReadResult {
        let mut result = self.stamp(stamp.chunk);
        if result.status != ReadStatus::Complete || result.stamp != stamp {
            result.status = ReadStatus::Stale;
            return result;
        }
        let Some(level) = self.game.native_client_level() else {
            result.status = ReadStatus::Stale;
            return result;
        };
        if out.len() < positions.len() {
            result.status = ReadStatus::Error;
            return result;
        }

        // A missing zoom neighbour invalidates the batch. Stage owned names
        // inside the timed loop so publishing the prefix needs no allocations.
        let mut names = [const { None }; 64];
        let mut count = 0;
        let mut left = self.left;
        let deadline = Duration::from_micros(self.tick.micros);
        for (&pos, slot) in positions.iter().zip(&mut names) {
            let [x, y, z] = pos;
            if [x >> 4, z >> 4] != stamp.chunk || !(self.tick.min_y..self.tick.max_y).contains(&y) {
                result.status = ReadStatus::Error;
                return result;
            }
            if self.started.elapsed() >= deadline {
                break;
            }
            let Some(name) = self.game.native_read_biome(level, pos) else {
                result.status = ReadStatus::Absent;
                return result;
            };
            let bytes = size_of::<Option<String>>() + name.len();
            if bytes > self.tick.bytes {
                result.status = ReadStatus::Error;
                return result;
            }
            if bytes > left {
                break;
            }
            if self.started.elapsed() >= deadline {
                break;
            }
            *slot = Some(name.to_owned());
            left -= bytes;
            count += 1;
        }

        out[..count].swap_with_slice(&mut names[..count]);
        self.left = left;
        result.count = count;
        if count < positions.len() {
            result.status = ReadStatus::More(count);
        }
        result
    }
}
