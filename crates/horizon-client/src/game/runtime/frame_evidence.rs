// game-module-cfg: any(test, target_os = "horizon")
//! Snapshot once before activation and again after the last interval.
//! Only fixed-size times and counters change in between.
use super::{
    Game,
    frame_session::{Failure, FailureCode},
    pad::PadObservation,
};
use crate::frame_offline::OfflineStatus;
use horizon_mod_runtime::{
    frame_bench::wire::{Metadata, Variant},
    frame_probes::{Counts, Pair},
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, Write},
    path::Path,
};

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(super) struct Component {
    pub id: String,
    pub version: String,
    pub execution: String,
    pub sha256: String,
    pub probes: bool,
}

pub(super) struct Evidence {
    pub meta: Metadata,
    byte_limit: usize,
    pub expected: Vec<Component>,
    pub runtime: String,
    pub blips: u32,
    pub observed: Option<Vec<Component>>,
    pub runtime_hash: Option<String>,
    pub offline: Option<OfflineStatus>,
    pub renderer: bool,
    pub drawn: bool,
    pub confirmed: bool,
    pub armed: bool,
    pub activation_us: Option<u64>,
    pub ready_us: Option<u64>,
    pub start_us: Option<u64>,
    pub end_us: Option<u64>,
    pub counts: Option<Counts>,
    pub failure: Option<Failure>,
    pub input: PadObservation,
}
impl Evidence {
    pub fn new(
        meta: Metadata,
        expected: Vec<Component>,
        runtime: String,
        blips: u32,
        byte_limit: usize,
    ) -> Self {
        Self {
            meta,
            byte_limit,
            expected,
            runtime,
            blips,
            observed: None,
            runtime_hash: None,
            offline: None,
            renderer: false,
            drawn: false,
            confirmed: false,
            armed: false,
            activation_us: None,
            ready_us: None,
            start_us: None,
            end_us: None,
            counts: None,
            failure: None,
            input: PadObservation::Unavailable,
        }
    }
    pub fn verify(
        &mut self,
        observed: Result<Vec<Component>, FailureCode>,
    ) -> Result<(), FailureCode> {
        self.observed = None;
        let mut components = observed?;
        let bytes = components.iter().fold(self.runtime.len(), |n, c| {
            n.saturating_add(c.id.len() + c.version.len() + c.execution.len() + c.sha256.len())
        });
        if bytes > self.byte_limit {
            return Err(FailureCode::Overflow);
        }
        components.sort_by_key(|c| self.expected.iter().position(|e| e.id == c.id));
        let matched = components == self.expected;
        self.observed = Some(components);
        matched.then_some(()).ok_or(FailureCode::Composition)
    }
    pub fn inspect(&mut self, game: &Game<'_>) -> Result<(), FailureCode> {
        self.verify(observe_components(game))?;
        let runtime = hash(&play()?.join("horizon-wasm-std.wasm"))?;
        let renderer = cfg!(all(
            target_os = "horizon",
            feature = "deko3d",
            feature = "switch-mods"
        )) && game
            .renderer
            .as_ref()
            .is_some_and(|r| r.info.backend == wgpu::Backend::Noop && r.info.driver == "deko3d");
        self.verify_environment(runtime, renderer, crate::frame_offline::snapshot())
    }
    pub fn verify_environment(
        &mut self,
        runtime: String,
        renderer: bool,
        status: OfflineStatus,
    ) -> Result<(), FailureCode> {
        self.runtime_hash = Some(runtime);
        self.renderer = renderer;
        if self.runtime_hash.as_ref() != Some(&self.runtime) {
            return Err(FailureCode::Composition);
        }
        if !renderer {
            return Err(FailureCode::Renderer);
        }
        let ok = status.single_player && status.services_blocked && status.updates_blocked;
        self.offline = Some(status);
        ok.then_some(()).ok_or(FailureCode::Offline)
    }
}

#[cfg(target_os = "horizon")]
fn play() -> Result<&'static Path, FailureCode> {
    crate::atlas_session::frame_game().ok_or(FailureCode::Composition)
}
#[cfg(not(target_os = "horizon"))]
fn play() -> Result<&'static Path, FailureCode> {
    Err(FailureCode::Composition)
}

fn hash(path: &Path) -> Result<String, FailureCode> {
    let mut digest = Sha256::new();
    let mut file = File::open(path).map_err(|_| FailureCode::Composition)?;
    io::copy(&mut file, &mut digest).map_err(|_| FailureCode::Composition)?;
    Ok(format!("{:x}", digest.finalize()))
}

pub(super) fn check_owner(
    installed: bool,
    enabled: bool,
    refused: bool,
) -> Result<(), FailureCode> {
    if !installed {
        return Err(FailureCode::Composition);
    }
    if refused {
        return Err(FailureCode::Refused);
    }
    if !enabled {
        return Err(FailureCode::Disabled);
    }
    Ok(())
}

pub(super) fn observe_components(game: &Game<'_>) -> Result<Vec<Component>, FailureCode> {
    let loaded = crate::save::level_mods::loaded().ok_or(FailureCode::Composition)?;
    let installed = mod_api::__private::installed_code_ids().collect::<Vec<_>>();
    if loaded.len() > 3 || loaded.len() != installed.len() {
        return Err(FailureCode::Composition);
    }
    let mods = play()?.join("horizon-mods");
    let mut components = Vec::with_capacity(loaded.len());
    for record in loaded {
        let id = record.id;
        check_owner(
            installed.contains(&id.as_str()),
            game.mods.code_owner_enabled(&id),
            crate::entry::code_refusal(&id).is_some(),
        )?;
        let name = match id.as_str() {
            "appleskin_hzn" => "appleskin_hzn-0.2.3.hmod",
            "world_atlas" => "world_atlas-0.4.1.hmod",
            "zoom" => "zoom-3.0.3.hmod",
            _ => return Err(FailureCode::Composition),
        };
        components.push(Component {
            probes: id == "world_atlas",
            id,
            version: record.version,
            execution: "wasm".into(),
            sha256: hash(&mods.join(name))?,
        });
    }
    Ok(components)
}

pub(super) fn write_once(result: &Path, e: &Evidence) -> io::Result<()> {
    let variant = match e.meta.variant {
        Variant::A => "A",
        Variant::B => "B",
        Variant::C => "C",
    };
    let input = match e.input {
        PadObservation::Neutral => "neutral",
        PadObservation::Unavailable => "unavailable",
        PadObservation::Active => "active",
    };
    let pair = |p: Pair| json!({"calls":p.calls,"replies":p.replies});
    let hooks = e
        .counts
        .map(|c| json!({"tick":pair(c.tick),"frame":pair(c.frame),"hud":pair(c.hud)}));
    let atlas = e.counts.filter(|_| variant != "A").map(|c| {
        json!({
            "auto": c.auto, "radar_mask": c.radar_mask, "radar_calls": c.radar_calls,
            "queries": c.queries, "min_entities": c.min_entities,
            "min_blips": c.min_blips, "max_blips": c.max_blips, "visible_peak": c.visible_peak,
        })
    });
    let rendered = e.renderer && e.drawn;
    let digest = sha2::digest::Output::<Sha256>::from(e.meta.manifest_sha256);
    let record = json!({
        "schema": 1, "capture": e.meta.run_id.as_str(),
        "manifest_sha256": format!("{digest:x}"),
        "variant": variant, "mode": "performance",
        "components": e.observed, "runtime_sha256": e.runtime_hash,
        "render_path": rendered.then_some("wgpu"), "backend": rendered.then_some("deko3d"),
        "offline": e.offline, "input": input, "camera": e.start_us.map(|_|"first_person"),
        "cpu": "disabled", "gpu": "disabled", "gpu_coverage": "unmeasured",
        "start_us": e.start_us, "end_us": e.end_us,
        "activation_us": e.activation_us, "ready_us": e.ready_us,
        "hooks": hooks, "atlas": atlas, "failure": e.failure,
    });
    let mut bytes = serde_json::to_vec(&record)?;
    bytes.push(b'\n');
    let logs = result.join("logs");
    if !logs.try_exists()? {
        std::fs::create_dir(&logs)?;
    }
    let path = logs.join("frame-host-v1.jsonl");
    let mut file = File::create_new(&path)?;
    file.write_all(&bytes)?;
    file.flush()?;
    file.sync_all()?;
    drop(file);
    if std::fs::read(path)? != bytes {
        return Err(io::Error::other("host record mismatch"));
    }
    Ok(())
}
