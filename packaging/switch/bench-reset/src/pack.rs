//! A bounded index followed by the files in bytewise path order. Validate both
//! archives completely before modifying the previous run. No executable payloads.
use super::{check, tick};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::path::Path;

pub const WORLD: &str = "bench/saves/AtlasSpruce263/";

#[derive(Deserialize)]
pub struct Entry {
    pub size: u64,
    pub sha256: String,
}

#[derive(Deserialize)]
pub struct Index {
    pub world_sha256: String,
    pub previous: Option<String>,
    pub files: BTreeMap<String, Entry>,
    pub dirs: BTreeSet<String>,
}

pub struct Pack {
    pub index: Index,
    data: BufReader<File>,
    offsets: BTreeMap<String, u64>,
}

fn allowed(name: &str, seed: bool, dir: bool) -> bool {
    if seed {
        return name.starts_with(WORLD);
    }
    if name.starts_with("bench/horizon-mods/") {
        return true;
    }
    if dir {
        return matches!(name, "bench/" | "bench/saves/" | "perf/");
    }
    matches!(
        name,
        "bench.json"
            | "route.json"
            | "args.txt"
            | "env.txt"
            | "client.txt"
            | "bench/options.txt"
            | "bench/horizon-mods.txt"
            | "bench/horizon-wasm-std.wasm"
    )
}

fn safe_path(name: &str) -> bool {
    name.len() <= 512
        && name.split('/').all(|part| {
            !part.is_empty()
                && !part.ends_with('.')
                && part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.+".contains(&c))
        })
}

impl Index {
    fn validate(&self, seed: bool) -> io::Result<()> {
        check(self.previous.is_none() == seed, "wrong pack type")?;
        let mut names = BTreeSet::new();
        for (key, dir) in self
            .dirs
            .iter()
            .map(|k| (k, true))
            .chain(self.files.keys().map(|k| (k, false)))
        {
            let path = if dir {
                key.strip_suffix('/').unwrap_or("")
            } else {
                key
            };
            check(
                safe_path(path)
                    && allowed(key, seed, dir)
                    && names.insert(path.to_ascii_lowercase()),
                "invalid or colliding path",
            )?;
            if key != WORLD
                && let Some((parent, _)) = path.rsplit_once('/')
            {
                check(self.dirs.contains(&format!("{parent}/")), "missing parent")?;
            }
        }
        if seed {
            check(
                self.files.contains_key(&format!("{WORLD}level.dat")),
                "missing level.dat",
            )?;
            // Same component ordering and JSON separators as atlas_bench.stage.
            // Keys and hex hashes have a restricted ASCII alphabet.
            let mut rows: Vec<_> = self.files.iter().collect();
            rows.sort_by(|a, b| Path::new(a.0).cmp(Path::new(b.0)));
            let pairs: Vec<_> = rows
                .into_iter()
                .map(|(key, entry)| format!(r#"["{}", "{}"]"#, &key[WORLD.len()..], entry.sha256))
                .collect();
            let id = Sha256::digest(format!("[{}]", pairs.join(", ")));
            check(
                format!("{id:x}") == self.world_sha256,
                "world fingerprint mismatch",
            )?;
        } else {
            for required in [
                "bench.json",
                "route.json",
                "args.txt",
                "env.txt",
                "client.txt",
                "bench/options.txt",
                "bench/horizon-mods.txt",
                "bench/horizon-wasm-std.wasm",
            ] {
                check(self.files.contains_key(required), "incomplete run inputs")?;
            }
            for required in ["bench/saves/", "bench/horizon-mods/", "perf/"] {
                check(self.dirs.contains(required), "incomplete run folders")?;
            }
        }
        Ok(())
    }
}

/// Keep peak memory independent of region size and service HOME during long reads.
pub fn stream(mut src: impl Read, mut dst: impl Write) -> io::Result<String> {
    let mut buffer = vec![0; 128 * 1024];
    let mut sha = Sha256::new();
    loop {
        tick()?;
        let n = src.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        sha.update(&buffer[..n]);
        dst.write_all(&buffer[..n])?;
    }
    Ok(format!("{:x}", sha.finalize()))
}

impl Pack {
    pub fn open(path: &Path, seed: bool) -> io::Result<Self> {
        let mut pack = Self::indexed(path, seed)?;
        for entry in pack.index.files.values() {
            check(
                stream(pack.data.by_ref().take(entry.size), io::sink())? == entry.sha256,
                "damaged payload",
            )?;
        }
        Ok(pack)
    }

    /// The game verifies only the entries it consumes in extract(). A complete
    /// preflight via open() remains mandatory for in-place maintenance.
    pub fn indexed(path: &Path, seed: bool) -> io::Result<Self> {
        let mut data = BufReader::new(File::open(path)?);
        let mut prefix = [0; 44];
        data.read_exact(&mut prefix)?;
        check(&prefix[..8] == b"NXBENCH1", "unknown archive format")?;
        let len = u32::from_le_bytes(prefix[8..12].try_into().unwrap()) as usize;
        check(len <= 1 << 20, "oversized index")?;
        let mut header = vec![0; len];
        data.read_exact(&mut header)?;
        check(Sha256::digest(&header)[..] == prefix[12..], "damaged index")?;
        let index: Index = serde_json::from_slice(&header)?;
        index.validate(seed)?;
        let mut offset = (prefix.len() + len) as u64;
        let mut offsets = BTreeMap::new();
        for (key, entry) in &index.files {
            offsets.insert(key.clone(), offset);
            offset = offset
                .checked_add(entry.size)
                .ok_or_else(|| io::Error::other("pack too large"))?;
        }
        check(
            data.get_ref().metadata()?.len() == offset,
            "truncated or oversized archive",
        )?;
        Ok(Self {
            index,
            data,
            offsets,
        })
    }

    pub fn extract(&mut self, name: &str, dst: impl Write) -> io::Result<()> {
        self.data.seek(SeekFrom::Start(self.offsets[name]))?;
        let entry = &self.index.files[name];
        check(
            stream(self.data.by_ref().take(entry.size), dst)? == entry.sha256,
            "archive changed during restore",
        )
    }

    pub fn text(&mut self, name: &str) -> io::Result<String> {
        check(self.index.files[name].size <= 1 << 20, "oversized metadata")?;
        let mut bytes = vec![];
        self.extract(name, &mut bytes)?;
        String::from_utf8(bytes).map_err(io::Error::other)
    }
}
