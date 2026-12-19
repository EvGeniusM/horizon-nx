//! Restore only the isolated Atlas benchmark. A desktop run accepts a simulated
//! SD's switch directory. The NRO never takes paths from its arguments.
mod pack;

#[cfg(not(target_os = "horizon"))]
#[path = "../../../../crates/horizon-client/src/atlas_session.rs"]
mod atlas_session;

use pack::{Pack, WORLD};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

const PROFILE: &str = "Horizon-036M-Atlas-Bench";

fn check(condition: bool, why: &str) -> io::Result<()> {
    if condition {
        Ok(())
    } else {
        Err(io::Error::other(why))
    }
}

fn tick() -> io::Result<()> {
    #[cfg(target_os = "horizon")]
    if !horizon_nx::process_applet_messages() {
        return Err(io::Error::other("exit requested"));
    }
    Ok(())
}

#[derive(Deserialize)]
struct Passport {
    variant: String,
    farm: String,
    smoke: bool,
    route_version: u32,
    capture: String,
    world_sha256: String,
    sha256: BTreeMap<String, String>,
}

impl Passport {
    fn validate(&self) -> io::Result<()> {
        let prefix = format!("{}_{}_", self.farm, self.variant);
        check(
            !self.smoke
                && self.route_version == 2
                && matches!(self.farm.as_str(), "dense" | "sparse")
                && matches!(self.variant.as_str(), "BASE" | "M0" | "A" | "B" | "C")
                && self.capture.strip_prefix(&prefix).is_some_and(|id| {
                    id.len() == 32.min(43 - prefix.len())
                        && id.bytes().all(|c| c.is_ascii_hexdigit())
                }),
            "not a Switch farm v2 capture",
        )
    }
}

// SD does not support symlinks. On a PC reject them even if the target is missing.
fn kind(path: &Path) -> io::Result<Option<fs::FileType>> {
    #[cfg(target_os = "horizon")]
    let result = fs::metadata(path);
    #[cfg(not(target_os = "horizon"))]
    let result = fs::symlink_metadata(path);
    match result {
        Ok(m) if m.is_file() || m.is_dir() => Ok(Some(m.file_type())),
        Ok(_) => Err(io::Error::other("link or special file in benchmark")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn is_file(path: &Path) -> io::Result<bool> {
    let ty = kind(path)?;
    check(!ty.is_some_and(|t| t.is_dir()), "expected a file")?;
    Ok(ty.is_some())
}

fn directory(path: &Path) -> io::Result<()> {
    match kind(path)? {
        Some(t) => check(t.is_dir(), "expected a directory"),
        None => fs::create_dir(path),
    }
}

fn hash(path: &Path) -> io::Result<String> {
    pack::stream(File::open(path)?, io::sink())
}

fn replace(
    tmp: &Path,
    path: &Path,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    // All temporary files live in the helper's private folder on the same volume.
    if is_file(tmp)? {
        fs::remove_file(tmp)?;
    }
    let mut out = File::create_new(tmp)?;
    write(&mut out)?;
    out.sync_all()?;
    drop(out);
    // libnx cannot overwrite by rename. Only replace reproducible files under
    // the run lock. A retry will see a missing destination after a power loss.
    if is_file(path)? {
        fs::remove_file(path)?;
    }
    fs::rename(tmp, path)
}

fn validate_request(seed: &Pack, next: &mut Pack, live: &Path) -> io::Result<Passport> {
    let meta: Passport = serde_json::from_str(&next.text("bench.json")?)?;
    meta.validate()?;
    check(
        meta.world_sha256 == seed.index.world_sha256
            && meta.world_sha256 == next.index.world_sha256,
        "wrong world for request",
    )?;
    let nro = live.join("horizon.nro");
    check(
        is_file(&nro)? && meta.sha256.get("horizon.nro") == Some(&hash(&nro)?),
        "install the matching game NRO first",
    )?;
    check(
        meta.sha256.len() == next.index.files.len()
            && next
                .index
                .files
                .iter()
                .all(|(k, v)| k == "bench.json" || meta.sha256.get(k) == Some(&v.sha256)),
        "inputs disagree with bench.json",
    )?;
    let mark = format!("chat /profiler mark farm_{}", meta.capture);
    let route: serde_json::Value = serde_json::from_str(&next.text("route.json")?)?;
    check(
        route["steps"].as_object().is_some_and(|steps| {
            steps
                .values()
                .filter_map(|v| v.as_array())
                .flatten()
                .any(|v| v == &mark)
        }),
        "route does not identify this capture",
    )?;
    let args = next.text("args.txt")?;
    check(
        args.starts_with("--game-dir bench ")
            && args
                .split_ascii_whitespace()
                .collect::<Vec<_>>()
                .windows(2)
                .any(|p| p == ["--world", "AtlasSpruce263"])
            && next
                .text("env.txt")?
                .lines()
                .any(|s| s == "HORIZON_ATLAS_BENCH=AtlasSpruce263"),
        "not the isolated test save",
    )?;
    Ok(meta)
}

#[derive(Default)]
struct Plan {
    remove: Vec<PathBuf>,
    copy: Vec<String>,
    kept: usize,
    bytes: u64,
}

impl Plan {
    /// Walk managed subtrees only. Never prune another save, a user's unrelated
    /// settings, or files outside bench/. Record children before their parents.
    fn inspect(&mut self, live: &Path, dir: &str, seed: &Pack, next: &Pack) -> io::Result<()> {
        tick()?;
        check(
            dir.len() <= 768 && dir.matches('/').count() <= 48,
            "unexpectedly deep tree",
        )?;
        let root = live.join(dir.trim_end_matches('/'));
        if kind(&root)?.is_none() {
            return Ok(());
        }
        for entry in fs::read_dir(root)? {
            let item = entry?;
            let leaf = item
                .file_name()
                .into_string()
                .map_err(|_| io::Error::other("non-UTF8 path"))?;
            check(
                !leaf.contains(['/', '\\', ':']) && leaf != "." && leaf != "..",
                "invalid entry",
            )?;
            let key = format!("{dir}{leaf}");
            let path = item.path();
            let folder = kind(&path)?.is_some_and(|t| t.is_dir());
            if dir == "bench/saves/" {
                check(
                    folder && key == WORLD.trim_end_matches('/'),
                    "another save in bench/saves",
                )?;
            }
            if dir == "bench/"
                && !next.index.files.contains_key(&key)
                && !matches!(
                    leaf.as_str(),
                    "saves"
                        | "horizon-mods"
                        | ".horizon-cache"
                        | "config"
                        | "command_history.txt"
                        | "horizon-graphics.txt"
                )
            {
                return Err(io::Error::other(format!("unknown profile item {key}")));
            }
            let sub = format!("{key}/");
            let want_dir = seed.index.dirs.contains(&sub) || next.index.dirs.contains(&sub);
            let want_file =
                seed.index.files.contains_key(&key) || next.index.files.contains_key(&key);
            check(
                !(folder && want_file || !folder && want_dir),
                "entry type changed",
            )?;
            if folder {
                self.inspect(live, &sub, seed, next)?;
            }
            if !want_dir && !want_file {
                self.remove.push(path);
            }
        }
        Ok(())
    }

    fn compare(&mut self, live: &Path, pack: &Pack) -> io::Result<()> {
        for (key, entry) in &pack.index.files {
            tick()?;
            let path = live.join(key);
            if is_file(&path)?
                && fs::metadata(&path)?.len() == entry.size
                && (entry.size == 0 || hash(&path)? == entry.sha256)
            {
                self.kept += 1;
            } else {
                self.copy.push(key.clone());
                self.bytes += entry.size;
            }
        }
        Ok(())
    }

    fn apply(&self, live: &Path, tmp: &Path, seed: &mut Pack, next: &mut Pack) -> io::Result<()> {
        for path in &self.remove {
            tick()?;
            if kind(path)?.is_some_and(|t| t.is_dir()) {
                fs::remove_dir(path)?;
            } else {
                fs::remove_file(path)?;
            }
        }
        for dir in next.index.dirs.iter().chain(&seed.index.dirs) {
            directory(&live.join(dir.trim_end_matches('/')))?;
        }
        // Keep the old passport and single-use lock until every payload is in place.
        for key in self.copy.iter().filter(|s| *s != "bench.json") {
            let pack = if key.starts_with(WORLD) {
                &mut *seed
            } else {
                &mut *next
            };
            let path = live.join(key);
            replace(tmp, &path, |out| pack.extract(key, out))?;
            check(
                hash(&path)? == pack.index.files[key].sha256,
                "SD readback mismatch",
            )?;
        }
        Ok(())
    }
}

// The CSV and .hzperf already have unique filenames. Preserve the small files
// that would otherwise be replaced on the next launch, once per capture.
fn save_results(live: &Path, archive: &Path, tmp: &Path) -> io::Result<()> {
    for sub in ["run-home", "run-home/logs"] {
        check(
            !kind(&live.join(sub))?.is_some_and(|t| !t.is_dir()),
            "invalid log directory",
        )?;
    }
    for name in [
        "bench.json",
        "route.json",
        "report.json",
        "route.done",
        "route.started",
        "bench/options.txt",
        "run-home/logs/latest.log",
        "startup-trace.jsonl",
    ] {
        let path = live.join(name);
        let dest = archive.join(Path::new(name).file_name().unwrap());
        if is_file(&path)? {
            if !is_file(&dest)? {
                replace(tmp, &dest, |out| {
                    io::copy(&mut File::open(&path)?, out).map(|_| ())
                })?;
            }
            check(hash(&path)? == hash(&dest)?, "conflicting archived result")?;
        }
    }
    Ok(())
}

fn restore(switch: &Path) -> io::Result<()> {
    let start = Instant::now();
    let live = switch.join(PROFILE);
    let helper = switch.join("bench-reset");
    for dir in [switch, &helper, &live] {
        check(
            kind(dir)?.is_some_and(|t| t.is_dir()),
            "missing benchmark folder",
        )?;
    }
    let marker = live.join("route.started");
    check(is_file(&marker)?, "expected a previously started test run")?;
    for file in ["next.hzb", "world.hzb"] {
        check(is_file(&helper.join(file))?, "missing restore input")?;
    }
    status("Verifying request and clean world");
    let mut next = Pack::open(&helper.join("next.hzb"), false)?;
    let mut seed = Pack::open(&helper.join("world.hzb"), true)?;
    let meta = validate_request(&seed, &mut next, &live)?;
    let previous = next.index.previous.clone().unwrap();
    check(
        !previous.is_empty()
            && previous.len() <= 43
            && previous
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_')
            && previous != meta.capture,
        "invalid previous ID",
    )?;

    let history = helper.join("history");
    let archive = history.join(&previous);
    let passport = live.join("bench.json");
    let tmp = helper.join("write.part");
    for path in [&history, &archive] {
        check(
            kind(path)?.is_none_or(|t| t.is_dir()),
            "invalid history path",
        )?;
    }
    check(
        kind(&history.join(&meta.capture))?.is_none(),
        "already used capture",
    )?;
    let request_id = next.index.files["bench.json"].sha256.clone();
    // The game creates an empty lock once per run. Keep it in place until
    // commit, using its contents as a journal so a replay cannot unlock a
    // second run, even if power is lost just after the passport changes.
    let retry = fs::metadata(&marker)?.len() != 0;
    if retry {
        check(
            fs::metadata(&marker)?.len() == 64 && fs::read_to_string(&marker)? == request_id,
            "resume with the same request",
        )?;
    }
    let archived = archive.join("bench.json");
    let original = if retry { &archived } else { &passport };
    check(is_file(original)?, "missing previous passport")?;
    let old: Passport = serde_json::from_slice(&fs::read(original)?)?;
    old.validate()?;
    check(
        old.capture == previous && old.world_sha256 == meta.world_sha256,
        "previous run or world mismatch",
    )?;
    if retry && is_file(&passport)? {
        let current = hash(&passport)?;
        check(
            current == request_id || current == hash(&archived)?,
            "profile changed during restore",
        )?;
    }

    status("Comparing the isolated save");
    let mut plan = Plan::default();
    plan.inspect(&live, "bench/", &seed, &next)?;
    plan.compare(&live, &seed)?;
    plan.compare(&live, &next)?;
    directory(&history)?;
    directory(&archive)?;
    if !retry {
        save_results(&live, &archive, &tmp)?;
        let mut lock = File::options().write(true).open(&marker)?;
        lock.write_all(request_id.as_bytes())?;
        lock.sync_all()?;
    }
    status(&format!(
        "Restoring {} files, keeping {} unchanged",
        plan.copy.len(),
        plan.kept
    ));
    plan.apply(&live, &tmp, &mut seed, &mut next)?;
    for file in ["report.json", "startup-trace.jsonl", "route.done"] {
        let path = live.join(file);
        if is_file(&path)? {
            fs::remove_file(path)?;
        }
    }
    if plan.copy.iter().any(|key| key == "bench.json") {
        replace(&tmp, &passport, |out| next.extract("bench.json", out))?;
    }
    check(hash(&passport)? == request_id, "passport readback mismatch")?;
    fs::remove_file(marker)?;
    status(&format!(
        "Ready {}: {} bytes restored, {} stale entries removed, {:.2}s",
        meta.capture,
        plan.bytes,
        plan.remove.len(),
        start.elapsed().as_secs_f64()
    ));
    Ok(())
}

#[cfg(not(target_os = "horizon"))]
fn status(message: &str) {
    println!("{message}");
}

#[cfg(not(target_os = "horizon"))]
fn main() -> io::Result<()> {
    let root = std::env::args_os()
        .nth(1)
        .ok_or_else(|| io::Error::other("expected a simulated switch directory"))?;
    let smoke = root == "--launch-smoke";
    if root == "--launch" || smoke {
        use sha2::{Digest, Sha256};
        let dir = PathBuf::from(std::env::args_os().nth(2).expect("profile"));
        let session = if smoke {
            let boot = std::env::args_os().nth(3).expect("boot");
            atlas_session::begin_smoke(&dir, Path::new(&boot))?
        } else {
            atlas_session::begin(&dir, &dir.join("world.hzb"))?
        };
        let bytes = fs::read(session.result.join("bench.json"))?;
        let meta: serde_json::Value = serde_json::from_slice(&bytes)?;
        if let Some(frame) = atlas_session::frame_launch() {
            assert_eq!(meta["route_version"], 3);
            assert_eq!(meta["capture"], frame.capture);
            assert_eq!(meta["variant"], frame.variant.to_string());
            assert_eq!(meta["probes"], frame.probes);
            assert_eq!(frame.smoke, smoke);
            assert_eq!(frame.result, session.result);
            assert_eq!(frame.manifest_sha256, Sha256::digest(bytes)[..]);
            assert_eq!(
                frame.route_sha256,
                Sha256::digest(fs::read(frame.result.join("route.json"))?)[..]
            );
        } else {
            assert_eq!(meta["route_version"], 2);
        }
        for path in std::env::args_os().skip(if smoke { 4 } else { 3 }) {
            let path = session.game.join(path);
            atlas_session::ensure_region(&path);
        }
        assert_eq!(
            atlas_session::script(),
            Some(session.result.join("route.json"))
        );
        println!("{}", session.result.display());
        return Ok(());
    }
    restore(Path::new(&root))
}

#[cfg(target_os = "horizon")]
fn main() {
    horizon_nx::init();
    horizon_nx::run_on_main_stack(on_switch);
}

#[cfg(target_os = "horizon")]
unsafe extern "C" {
    fn consoleInit(console: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
    fn consoleUpdate(console: *mut std::ffi::c_void);
    fn consoleExit(console: *mut std::ffi::c_void);
}

#[cfg(target_os = "horizon")]
fn status(message: &str) {
    println!("{message}");
    eprintln!("[bench-reset] {message}");
    // SAFETY: on_switch initialized the default console on this thread.
    unsafe {
        consoleUpdate(std::ptr::null_mut());
    }
}

#[cfg(target_os = "horizon")]
fn on_switch() {
    if horizon_nx::nro_path() != Some("sdmc:/switch/bench-reset/bench-reset.nro") {
        eprintln!("Run from sdmc:/switch/bench-reset/");
        return;
    }
    // SAFETY: one default libnx console, used only here and by status on this thread.
    unsafe {
        consoleInit(std::ptr::null_mut());
    }
    let result = restore(Path::new("sdmc:/switch"));
    let delay = match result {
        Ok(()) => {
            status("Start Horizon Atlas Bench from the homebrew menu.");
            3
        }
        Err(e) => {
            status(&format!("Restore stopped: {e}. Do not start the game."));
            8
        }
    };
    horizon_nx::flush_logs();
    for _ in 0..delay * 10 {
        if tick().is_err() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    // SAFETY: no further console updates follow.
    unsafe {
        consoleExit(std::ptr::null_mut());
    }
}
