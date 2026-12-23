// game-module-cfg: any(test, target_os = "horizon")
//! Snapshot once before activation and again after the last interval.
//! Only fixed-size times and counters change in between.
use super::{
    Game,
    frame_cpu::{CalibrationKind, FrameCpu, ObservationError, Work},
    frame_diagnostics::{SnapshotSummary, Status},
    frame_session::{Failure, FailureCode},
    pad::PadObservation,
};
use crate::frame_offline::OfflineStatus;
use horizon_mod_runtime::{
    frame_bench::{
        Mode,
        cpu::Source,
        gpu::GpuStatus,
        live::SourceSummary,
        spans::{Phase, Track},
        wire::{Details, Metadata, Variant},
    },
    frame_probes::{Counts, Pair},
};
use serde::{
    Serialize, Serializer,
    ser::{SerializeMap, SerializeSeq},
};
use serde_json::{Value, json};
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

#[cfg(target_os = "horizon")]
pub(super) use horizon_nx::{HeapPeak, frame_heap_peak};

#[cfg(not(target_os = "horizon"))]
#[derive(Clone, Copy)]
pub(super) struct HeapPeak {
    pub source: &'static str,
    pub arena_peak_bytes: usize,
    pub heap_limit_bytes: usize,
}

#[cfg(not(target_os = "horizon"))]
pub(super) fn frame_heap_peak() -> Option<HeapPeak> {
    None
}

#[derive(Serialize)]
#[serde(untagged)]
pub(super) enum HeapEvidence {
    Measured {
        source: &'static str,
        scope: &'static str,
        before_peak_bytes: usize,
        arena_peak_bytes: usize,
        heap_limit_bytes: usize,
    },
    Unavailable {
        unavailable: &'static str,
    },
}

impl HeapEvidence {
    fn from_samples(before: Option<HeapPeak>, after: Option<HeapPeak>) -> Self {
        let unavailable = match (before, after) {
            (None, _) => "before_unavailable",
            (_, None) => "after_unavailable",
            (Some(a), Some(b))
                if a.source == b.source
                    && a.heap_limit_bytes == b.heap_limit_bytes
                    && a.arena_peak_bytes <= b.arena_peak_bytes =>
            {
                return Self::Measured {
                    source: b.source,
                    scope: "process_start_to_host_sources",
                    before_peak_bytes: a.arena_peak_bytes,
                    arena_peak_bytes: b.arena_peak_bytes,
                    heap_limit_bytes: b.heap_limit_bytes,
                };
            }
            _ => "inconsistent_samples",
        };
        Self::Unavailable { unavailable }
    }
}

fn component_bytes(components: &[Component], runtime: &str) -> usize {
    components.iter().fold(runtime.len(), |n, c| {
        n.saturating_add(c.id.len() + c.version.len() + c.execution.len() + c.sha256.len())
    })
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
        let bytes = component_bytes(&components, &self.runtime);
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

pub(super) struct Detail<'a> {
    pub tracks: &'a Details,
    pub sources: Option<&'a SourceSummary>,
    pub cpu: Option<&'a FrameCpu>,
    pub gpu_supported: bool,
    pub gpu_coverage: &'static str,
    pub snapshots: SnapshotSummary,
}

// Stream source tables. Constructing a JSON map per row for all 1024
// sources at once would exceed the reserved export space.
struct Sources<'a>(&'a SourceSummary);
impl Serialize for Sources<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.0.sources.len()))?;
        for source in &self.0.sources {
            seq.serialize_element(&json!({
                "phase":source.phase as u8, "mod_id":source.mod_id, "hook_id":source.hook_id,
                "starts":source.starts,"zero_us":source.zero_us,
                "clipped_start":source.clipped_start,"rows":source.rows,
            }))?;
        }
        seq.end()
    }
}
struct Hooks<'a>(&'a SourceSummary);
impl Serialize for Hooks<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_map(self.0.hook_names())
    }
}

fn lane(track: &Track) -> Value {
    let c = track.counts();
    json!({"confirmed":track.complete(),"starts":c.starts,"zero_us":c.zero_us,
        "clipped_start":c.clipped_start,"rows":c.rows,"lost":c.lost,
        "stack_peak":c.stack_peak,"transition_peak":c.transition_peak,"output_peak":c.output_peak})
}

fn calibration(cpu: &FrameCpu) -> Value {
    let config = cpu.config();
    let c = cpu.calibration();
    let kind = match c.kind {
        CalibrationKind::Fixed => "fixed",
        CalibrationKind::Pilot => "pilot",
        CalibrationKind::Unavailable => "unavailable",
        CalibrationKind::Disabled => "disabled",
    };
    let pairs = c.pairs.as_ref().map(|pairs| {
        pairs
            .iter()
            .map(|p| {
                let error = match p.error {
                    None => Value::Null,
                    Some(ObservationError::CounterRollback) => json!("counter_rollback"),
                    Some(ObservationError::Read { start, end }) => {
                        json!({"kind":"read","start":start,"end":end})
                    }
                };
                let work = match p.kind {
                    Work::Busy => "busy",
                    Work::Sleep => "sleep",
                };
                json!({"kind":work, "requested_us":p.requested_us, "wall_us":p.wall_us,
            "delta_ticks":p.delta_ticks,"error":error})
            })
            .collect::<Vec<_>>()
    });
    let available = config.source != Source::Unavailable;
    json!({"kind":kind,"freq_hz":available.then_some(config.freq_hz),
        "epsilon_us":available.then_some(config.epsilon_us),
        "thread_ticks_error":c.thread_ticks_error,"deprecated_error":c.deprecated_error,
        "pairs":pairs})
}

fn pair(p: Pair) -> Value {
    json!({"calls":p.calls,"replies":p.replies})
}

fn detail_fields(record: &mut Value, d: &Detail<'_>, counts: Option<Counts>) {
    if let Some(cpu) = d.cpu {
        record["cpu"] = json!(match cpu.config().source {
            Source::ThreadTicks => "thread_ticks",
            Source::Deprecated => "deprecated",
            Source::Unavailable => "unavailable",
        });
        record["calibration"] = calibration(cpu);
    }
    let mut statuses = std::collections::BTreeMap::new();
    for row in d.tracks.gpu.records() {
        let status = match row.status {
            GpuStatus::Ok => "ok",
            GpuStatus::Unsupported => "unsupported",
            GpuStatus::Busy => "busy",
            GpuStatus::Cancelled => "cancelled",
            GpuStatus::ReadError => "read_error",
            GpuStatus::InvalidTicks => "invalid_ticks",
            GpuStatus::PendingAtClose => "pending_at_close",
            GpuStatus::Pending => unreachable!("sealed ledger"),
        };
        *statuses.entry(status).or_insert(0_u64) += 1;
    }
    record["gpu_support"] = json!(d.gpu_supported);
    record["gpu_coverage"] = json!(d.gpu_coverage);
    record["gpu_statuses"] = json!(statuses);
    record["lanes"] = json!({"main":lane(&d.tracks.main),"server":lane(&d.tracks.server)});
    if let Some(c) = counts {
        record["sampled"] = json!(c.sampled.map(pair));
        record["pairs"] = json!(c.pairs.map(|row| row.map(pair)));
    }
    let wait = |phase| {
        let calls = d
            .sources
            .into_iter()
            .flat_map(|s| &s.sources)
            .filter(|s| s.phase == phase)
            .map(|s| s.starts)
            .sum::<u64>();
        if calls == 0 {
            json!({"status":"unobserved"})
        } else {
            json!({"status":"measured","pairs":calls})
        }
    };
    record["wait_sources"] =
        json!({"events":wait(Phase::EventWait),"server":wait(Phase::ServerWait)});
    record["snapshots"] = Value::Array(
        d.snapshots
            .into_iter()
            .flatten()
            .map(|snap| {
                let status = match snap.status {
                    Status::Ok => "ok",
                    Status::Failed => "failed",
                    Status::ZeroUs => "zero_us",
                    Status::Missed => "missed",
                };
                json!({"ordinal":snap.ordinal,"status":status,"at_us":snap.at_us,
            "end_us":snap.end_us,"span_id":snap.span_id})
            })
            .collect(),
    );
}

pub(super) fn write_once(
    result: &Path,
    e: &Evidence,
    mode: Mode,
    detail: Option<Detail<'_>>,
    memory: Option<(&super::frame_window::FrameWindow, Option<HeapPeak>)>,
) -> io::Result<()> {
    let detailed = mode != Mode::Performance;
    let mode = match mode {
        Mode::Performance => "performance",
        Mode::Frames => "frames",
        Mode::Diagnostics => "diagnostics",
    };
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
    let mut record = json!({
        "schema": 1, "capture": e.meta.run_id.as_str(),
        "manifest_sha256": format!("{digest:x}"),
        "variant": variant, "mode": mode,
        "components": e.observed, "runtime_sha256": e.runtime_hash,
        "render_path": rendered.then_some("wgpu"), "backend": rendered.then_some("deko3d"),
        "offline": e.offline, "input": input, "camera": e.start_us.map(|_|"first_person"),
        "cpu": (!detailed).then_some("disabled"),
        "gpu": if detailed {"frame_total"} else {"disabled"},
        "gpu_coverage": if detailed {"unknown"} else {"unmeasured"},
        "start_us": e.start_us, "end_us": e.end_us,
        "activation_us": e.activation_us, "ready_us": e.ready_us,
        "hooks": hooks, "atlas": atlas, "failure": e.failure,
    });
    if let Some(d) = &detail {
        detail_fields(&mut record, d, e.counts);
    }
    let logs = result.join("logs");
    if !logs.try_exists()? {
        std::fs::create_dir(&logs)?;
    }
    let path = logs.join("frame-host-v1.jsonl");
    super::frame_session::write_verified(&path, |out| {
        let mut json = serde_json::Serializer::new(&mut *out);
        let mut fields = json.serialize_map(None)?;
        for (name, value) in record.as_object().unwrap() {
            fields.serialize_entry(name, value)?;
        }
        if let Some(sources) = detail.and_then(|d| d.sources) {
            fields.serialize_entry("hook_names", &Hooks(sources))?;
            fields.serialize_entry("sources", &Sources(sources))?;
        }
        if let Some((window, before)) = memory {
            let expected = component_bytes(&e.expected, &e.runtime);
            let observed = component_bytes(
                e.observed.as_deref().unwrap_or_default(),
                e.runtime_hash.as_deref().unwrap_or_default(),
            );
            // CSV verification and source serialization have finished. Stream
            // this fixed-size tail directly, without building more JSON nodes.
            let heap = HeapEvidence::from_samples(before, frame_heap_peak());
            let budget = window.memory_budget(expected.max(observed), heap);
            fields.serialize_entry("memory_budget", &budget)?;
        }
        SerializeMap::end(fields)?;
        out.write_all(b"\n")
    })
}
