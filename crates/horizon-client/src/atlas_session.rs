//! An opt-in Atlas benchmark installation. Only the private play directory ever
//! receives saves. Results are per launch, including interrupted launches.
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(target_os = "horizon")]
#[path = "../../../packaging/switch/bench-reset/src/pack.rs"]
mod pack;
#[cfg(not(target_os = "horizon"))]
use crate::pack;
use pack::Pack;

#[path = "atlas_session/frame_profile.rs"]
mod frame_profile;
#[cfg(target_os = "horizon")]
pub use frame_profile::{FrameDetail, FrameMode};
pub use frame_profile::{FrameLaunch, FrameRequirements};

// Value normally keeps only the last occurrence of a key. Reject duplicates
// while decoding each object, including objects inside component arrays.
struct PassportValue(Value);

impl<'de> serde::Deserialize<'de> for PassportValue {
    fn deserialize<D: serde::Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = PassportValue;

            fn expecting(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                out.write_str("a JSON value with unique object keys")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut fields = serde_json::Map::new();
                while let Some(key) = map.next_key::<String>()? {
                    if fields.contains_key(&key) {
                        return Err(serde::de::Error::custom("duplicate JSON field"));
                    }
                    fields.insert(key, map.next_value::<PassportValue>()?.0);
                }
                Ok(PassportValue(Value::Object(fields)))
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Self::Value, A::Error> {
                let mut values = Vec::new();
                while let Some(value) = seq.next_element::<PassportValue>()? {
                    values.push(value.0);
                }
                Ok(PassportValue(Value::Array(values)))
            }

            fn visit_unit<E>(self) -> Result<Self::Value, E> {
                Ok(PassportValue(Value::Null))
            }

            fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E> {
                Ok(PassportValue(value.into()))
            }

            fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E> {
                Ok(PassportValue(value.into()))
            }

            fn visit_i64<E>(self, value: i64) -> Result<Self::Value, E> {
                Ok(PassportValue(value.into()))
            }

            fn visit_f64<E>(self, value: f64) -> Result<Self::Value, E> {
                Ok(PassportValue(value.into()))
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E> {
                Ok(PassportValue(value.into()))
            }
        }

        input.deserialize_any(Visitor)
    }
}

const MARK: &str = ".atlas-play-v1";
const SAVE: &str = "saves/AtlasSpruce263";
static ACTIVE: OnceLock<Session> = OnceLock::new();

pub struct Session {
    pub game: PathBuf,
    pub result: PathBuf,
    regions: Mutex<Pack>,
    frame: Option<FrameLaunch>,
}

fn check(ok: bool, message: &str) -> io::Result<()> {
    if ok {
        Ok(())
    } else {
        Err(io::Error::other(message))
    }
}

fn tick() -> io::Result<()> {
    // During startup this runs on the main thread. A later region read may
    // be on a world worker, which must not consume applet events.
    #[cfg(target_os = "horizon")]
    if ACTIVE.get().is_none() && !horizon_nx::process_applet_messages() {
        return Err(io::Error::other("exit requested"));
    }
    Ok(())
}

fn kind(path: &Path) -> io::Result<Option<fs::FileType>> {
    #[cfg(target_os = "horizon")]
    let result = fs::metadata(path);
    #[cfg(not(target_os = "horizon"))]
    let result = fs::symlink_metadata(path);
    match result {
        Ok(m) if m.is_file() || m.is_dir() => Ok(Some(m.file_type())),
        Ok(_) => Err(io::Error::other("link or special file in Atlas profile")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn directory(path: &Path) -> io::Result<()> {
    match kind(path)? {
        None => fs::create_dir(path),
        Some(t) => check(t.is_dir(), "expected Atlas directory"),
    }
}

// On SD, remove only the disposable contents owned by this installation.
// Do not use remove_dir_all: the Switch lacks the Unix *at calls it needs.
fn discard(path: &Path, depth: usize) -> io::Result<()> {
    let Some(ty) = kind(path)? else { return Ok(()) };
    if ty.is_file() {
        return fs::remove_file(path);
    }
    check(depth < 48, "unexpectedly deep scratch directory")?;
    for child in fs::read_dir(path)? {
        tick()?;
        discard(&child?.path(), depth + 1)?;
    }
    fs::remove_dir(path)
}

fn scratch(game: &Path) -> io::Result<()> {
    let marker = game.join(MARK);
    if kind(game)?.is_none() {
        fs::create_dir(game)?;
        File::create_new(marker)?.write_all(b"AtlasSpruce263\n")?;
    } else {
        check(
            kind(game)?.is_some_and(|t| t.is_dir())
                && kind(&marker)?.is_some_and(|t| t.is_file())
                && fs::read(marker)? == b"AtlasSpruce263\n",
            "unowned play directory",
        )?;
        // Keep the expensive engine cache warm. Never descend into other saves.
        directory(&game.join("saves"))?;
        for name in [
            SAVE,
            "horizon-mods",
            "horizon-mod-data",
            "config",
            "command_history.txt",
            "horizon-graphics.txt",
        ] {
            discard(&game.join(name), 0)?;
        }
    }
    directory(&game.join("saves"))
}

fn reserve(root: &Path, prefix: &str) -> io::Result<(String, PathBuf)> {
    let results = root.join("results");
    directory(&results)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    for attempt in 0..1024 {
        let hash = Sha256::digest(format!("{prefix}-{now}-{attempt}"));
        let mut id = format!("{prefix}{hash:x}");
        id.truncate((prefix.len() + 32).min(43));
        let dir = results.join(&id);
        match fs::create_dir(&dir) {
            Ok(()) => return Ok((id, dir)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other("no free Atlas result ID"))
}

fn write_entry(pack: &mut Pack, key: &str, path: &Path) -> io::Result<()> {
    let mut dst = File::create_new(path)?;
    pack.extract(key, &mut dst)?;
    dst.flush()
}

impl Session {
    fn prepare(root: &Path, world: &Path, boot: &Path, smoke: bool) -> io::Result<Self> {
        let mut profile = Pack::open(&root.join("profile.hzb"), false)?;
        check(
            profile.index.previous.as_deref() == Some("reusable"),
            "expected a reusable profile",
        )?;
        let mut seed = Pack::indexed(world, true)?;
        let mut meta = serde_json::from_str::<PassportValue>(&profile.text("bench.json")?)?.0;
        let variant = meta["variant"].as_str().unwrap_or_default();
        let farm = meta["farm"].as_str().unwrap_or_default();
        let prefix = format!("{farm}_{variant}_");
        let v3 = meta["route_version"] == 3;
        frame_profile::check_capabilities(&meta["build"])?;
        // Only args.txt is covered by the launch hashes. Check this before scratch().
        #[cfg(target_os = "horizon")]
        if v3 {
            check(
                std::env::args_os().nth(1).is_none(),
                "unexpected frame benchmark loader arguments",
            )?;
        }
        let old = meta["capture"].as_str().unwrap_or_default();
        check(
            matches!(farm, "dense" | "sparse")
                && matches!(variant, "BASE" | "M0" | "A" | "B" | "C")
                && (v3
                    || (!smoke
                        && meta["route_version"] == 2
                        && meta["smoke"] == false
                        && [
                            "scenario",
                            "mode",
                            "probes",
                            "frame_requirements",
                            "frame_detail",
                        ]
                        .iter()
                        .all(|key| meta.get(*key).is_none())))
                && old.strip_prefix(&prefix).is_some_and(|id| {
                    id.len() == 32.min(43 - prefix.len())
                        && id
                            .bytes()
                            .all(|c| c.is_ascii_hexdigit() && (!v3 || !c.is_ascii_uppercase()))
                })
                && meta["world_sha256"] == seed.index.world_sha256
                && seed.index.world_sha256 == profile.index.world_sha256,
            "incompatible farm, capture or world",
        )?;
        for name in ["horizon.nro", "args.txt", "client.txt", "env.txt"] {
            let hash = pack::stream(File::open(boot.join(name))?, io::sink())?;
            check(
                meta["sha256"][name] == hash,
                "installed files differ from profile",
            )?;
        }
        check(
            meta["sha256"]
                .as_object()
                .is_some_and(|hashes| hashes.len() == profile.index.files.len())
                && profile.index.files.iter().all(|(name, item)| {
                    name == "bench.json" || meta["sha256"][name] == item.sha256
                }),
            "profile differs from passport",
        )?;
        let route = profile.text("route.json")?;
        let mark = format!("chat /profiler mark farm_{old}");
        check(route.matches(&mark).count() == 1, "missing capture marker")?;
        let frame = v3
            .then(|| frame_profile::validate(&meta, &profile, smoke, &mark, &route))
            .transpose()?;
        // Until Session owns the detailed tracks, never silently record performance.
        #[cfg(target_os = "horizon")]
        if let Some(frame) = &frame {
            check(
                frame.mode == FrameMode::Performance,
                "detailed frame recording is not connected",
            )?;
        }
        let game = root.join("play");
        scratch(&game)?;
        for dir in profile.index.dirs.iter().chain(&seed.index.dirs) {
            if let Some(sub) = dir.strip_prefix("bench/") {
                directory(&game.join(sub.trim_end_matches('/')))?;
            }
        }
        for name in profile.index.files.keys().cloned().collect::<Vec<_>>() {
            if let Some(sub) = name.strip_prefix("bench/") {
                let path = game.join(sub);
                if kind(&path)?.is_some_and(|ty| ty.is_file()) {
                    fs::remove_file(&path)?;
                }
                write_entry(&mut profile, &name, &path)?;
            }
        }
        // All farm viewpoints are within eight chunks of the boundary
        // at (1536, 1024). Materialize the four adjacent regions (including
        // POI and entities) before timing, leaving distant regions lazy.
        for name in seed
            .index
            .files
            .keys()
            .filter(|n| {
                !n.ends_with(".mca")
                    || (n.contains("/minecraft/overworld/")
                        && matches!(
                            n.rsplit('/').next(),
                            Some("r.2.1.mca" | "r.2.2.mca" | "r.3.1.mca" | "r.3.2.mca")
                        ))
            })
            .cloned()
            .collect::<Vec<_>>()
        {
            if seed.index.files[&name].size != 0 || !name.ends_with(".mca") {
                write_entry(&mut seed, &name, &game.join(&name["bench/".len()..]))?;
            }
            seed.index.files.remove(&name);
        }
        let (id, result) = reserve(root, &prefix)?;
        let route = route.replace(&mark, &format!("chat /profiler mark farm_{id}"));
        let route_hash = Sha256::digest(route.as_bytes());
        meta["capture"] = Value::String(id.clone());
        meta["sha256"]["route.json"] = Value::String(format!("{route_hash:x}"));
        let manifest = serde_json::to_vec_pretty(&meta)?;
        File::create_new(result.join("route.json"))?.write_all(route.as_bytes())?;
        File::create_new(result.join("bench.json"))?.write_all(&manifest)?;
        let frame = frame.map(|profile| FrameLaunch {
            mode: profile.mode,
            detail: profile.detail,
            requirements: profile.requirements,
            capture: id,
            variant: profile.variant,
            smoke,
            probes: profile.probes,
            manifest_sha256: Sha256::digest(&manifest).into(),
            route_sha256: route_hash.into(),
            result: result.clone(),
        });
        Ok(Self {
            game,
            result,
            frame,
            regions: Mutex::new(seed),
        })
    }

    fn fetch(&self, path: &Path) -> io::Result<()> {
        let mut seed = self
            .regions
            .lock()
            .map_err(|_| io::Error::other("Atlas region lock"))?;
        let Some(path_str) = path.to_str() else {
            return Ok(());
        };
        let path_str = path_str.strip_prefix("sdmc:").unwrap_or(path_str);
        let relative = Path::new(path_str)
            .strip_prefix(&self.game)
            .unwrap_or_else(|_| Path::new(path_str));
        if !relative.starts_with(SAVE) {
            return Ok(());
        }
        let relative = relative.to_str().unwrap();
        let name = format!("bench/{relative}");
        let Some(entry) = seed.index.files.get(&name) else {
            return Ok(());
        };
        if entry.size != 0 && kind(path)?.is_none() {
            write_entry(&mut seed, &name, path)?;
        }
        seed.index.files.remove(&name);
        Ok(())
    }
}

pub fn begin(root: &Path, world: &Path) -> io::Result<&'static Session> {
    start(root, world, root, false)
}

pub fn begin_smoke(root: &Path, boot: &Path) -> io::Result<&'static Session> {
    check(root != boot, "expected separate smoke data")?;
    start(root, &root.join("world.hzb"), boot, true)
}

#[cfg(target_os = "horizon")]
pub fn frame_game() -> Option<&'static Path> {
    Some(ACTIVE.get()?.game.as_path())
}

pub fn frame_launch() -> Option<&'static FrameLaunch> {
    ACTIVE.get()?.frame.as_ref()
}

fn start(root: &Path, world: &Path, boot: &Path, smoke: bool) -> io::Result<&'static Session> {
    check(ACTIVE.get().is_none(), "Atlas launch already initialized")?;
    let session = Session::prepare(root, world, boot, smoke)?;
    ACTIVE
        .set(session)
        .map_err(|_| io::Error::other("duplicate Atlas launch"))?;
    Ok(ACTIVE.get().unwrap())
}

pub fn script() -> Option<PathBuf> {
    ACTIVE.get().map(|s| s.result.join("route.json"))
}

pub fn ensure_region(path: &Path) {
    if let Some(session) = ACTIVE.get() {
        // A corrupt seed must not look like missing terrain to the generator.
        if let Err(e) = session.fetch(path) {
            panic!("Atlas region {}: {e}", path.display());
        }
    }
}
