// game-module-cfg: any(test, target_os = "horizon")
//! Main-client owner of a verified farm run. Only boundary, tick, draw and
//! exclusion updates run during recording.
use super::{
    Game, Renderer,
    frame_cpu::FrameCpu,
    frame_diagnostics::{Snapshots, Status},
    frame_evidence::{self, Evidence},
    frame_farm::{self, Farm, FarmError},
    frame_server::ServerLink,
    frame_window::{Edge, FrameWindow, WRITE_BUFFER_BYTES},
    pad::PadObservation,
};
use horizon_mod_runtime::frame_bench::{
    Boundary, CaptureError, Draw, Mode,
    cpu::Sample,
    flags,
    gpu::{GpuKey, GpuStatus, RunId},
    live,
    spans::{self, Track},
    wire::{Check, Metadata, Reason},
};
use horizon_mod_runtime::frame_probes::{self as probes, ProbeError, Variant};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, BufWriter, Write},
    path::PathBuf,
    time::Instant,
};

#[derive(PartialEq, Eq)]
enum Stage {
    Armed,
    Server,
    AwaitSource,
    Client,
    Measuring,
    Final(u64),
    Finished,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum FailureStage {
    Setup,
    Activation,
    Export,
    Warmup,
    Window,
    Final,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FailureCode {
    Composition,
    Disabled,
    Refused,
    Renderer,
    Offline,
    Command,
    Settings,
    Source,
    Write,
    Focus,
    Input,
    Perspective,
    Paused,
    World,
    Loading,
    Failed,
    Timeout,
    Incomplete,
    Overflow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) struct Failure {
    pub(super) stage: FailureStage,
    pub(super) code: FailureCode,
}

pub(super) struct Session {
    pub(super) evidence: Option<Evidence>,
    heap_before: Option<frame_evidence::HeapPeak>,
    pub(super) input: PadObservation,
    pub(super) failure: Option<Failure>,
    result: PathBuf,
    id: RunId,
    pub(super) route_sha256: [u8; 32],
    name: String,
    pub(super) origin: Option<Instant>,
    stage: Stage,
    farm: Farm,
    pub(super) window: FrameWindow,
    fixed_us: Option<u64>,
    cpu: Option<FrameCpu>,
    main_armed: bool,
    server: Option<ServerLink>,
    sources: Option<live::SourceSummary>,
    pub(super) snapshots: Option<Snapshots>,
    gpu_key: Option<GpuKey>,
    next_frame: u32,
    gpu_supported: bool,
    gpu_coverage: &'static str,
    device_changed: bool,
    final_received: bool,
    opened: bool,
    input_observed: bool,
}

fn failed(e: impl std::fmt::Debug) -> io::Error {
    io::Error::other(format!("farm capture: {e:?}"))
}

// A validated profile reserves its result before option parsing and resource loading.
// Once Game takes ownership, only the session may report a failure, even if its write fails.
#[cfg(target_os = "horizon")]
static RESULT_CLAIMED: std::sync::OnceLock<()> = std::sync::OnceLock::new();

pub(super) struct Launch(Option<Box<Session>>);

impl Launch {
    pub(super) fn new(owner: &std::sync::OnceLock<()>, session: Session) -> io::Result<Self> {
        owner
            .set(())
            .map_err(|_| failed("result already claimed"))?;
        Ok(Self(Some(Box::new(session))))
    }

    pub(super) fn attach(mut self) -> Box<Session> {
        self.0.take().unwrap()
    }
}

// Game construction can still fail after reserving the result. The entry
// fallback no longer owns it, so report loading failure until Game takes over.
impl Drop for Launch {
    fn drop(&mut self) {
        if let Some(session) = &mut self.0 {
            session.fail_once(FailureCode::Loading);
            if let Err(err) = session.finish(Reason::Incomplete) {
                log::error!("Atlas Bench startup record failed: {err}");
            }
        }
    }
}

pub(super) fn record_startup_failure(
    owner: &std::sync::OnceLock<()>,
    result: &std::path::Path,
    meta: Metadata,
    mode: Mode,
    code: FailureCode,
) -> io::Result<()> {
    if owner.set(()).is_err() {
        return Ok(());
    }
    let mut evidence = Evidence::new(meta, Vec::new(), String::new(), 0, 0);
    evidence.failure = Some(Failure {
        stage: FailureStage::Setup,
        code,
    });
    frame_evidence::write_once(result, &evidence, mode, None, None)
}

#[cfg(target_os = "horizon")]
pub(crate) fn report_frame_startup_failure(code: FailureCode) {
    let Some(f) = crate::atlas_session::frame_launch() else {
        return;
    };
    if f.requirements.is_none() {
        return;
    }
    if let Err(err) = launch_metadata(f).and_then(|meta| {
        record_startup_failure(&RESULT_CLAIMED, &f.result, meta, launch_mode(f), code)
    }) {
        eprintln!("Atlas Bench startup record failed: {err}");
    }
}

#[cfg(target_os = "horizon")]
fn launch_mode(f: &crate::atlas_session::FrameLaunch) -> Mode {
    use crate::atlas_session::FrameMode;
    match f.mode {
        FrameMode::Performance => Mode::Performance,
        FrameMode::Frames => Mode::Frames,
        FrameMode::Diagnostics => Mode::Diagnostics,
    }
}

#[cfg(target_os = "horizon")]
fn launch_metadata(f: &crate::atlas_session::FrameLaunch) -> io::Result<Metadata> {
    Ok(Metadata {
        run_id: RunId::new(&f.capture).map_err(failed)?,
        variant: match f.variant {
            'A' => Variant::A,
            'B' => Variant::B,
            'C' => Variant::C,
            _ => return Err(failed("invalid farm variant")),
        },
        probes: f.probes,
        manifest_sha256: f.manifest_sha256,
    })
}

impl Session {
    pub(super) fn new(
        meta: Metadata,
        smoke: bool,
        mode: Mode,
        fixed_us: Option<u64>,
        result: PathBuf,
        route_sha256: [u8; 32],
    ) -> Self {
        Self {
            evidence: None,
            heap_before: frame_evidence::frame_heap_peak(),
            input: PadObservation::Unavailable,
            failure: None,
            result,
            id: meta.run_id,
            route_sha256,
            name: String::new(),
            origin: None,
            stage: Stage::Armed,
            farm: Farm::new(Vec::new()),
            window: FrameWindow::new(meta, smoke, mode),
            fixed_us,
            cpu: None,
            main_armed: false,
            server: None,
            sources: None,
            snapshots: None,
            gpu_key: None,
            next_frame: 0,
            gpu_supported: false,
            gpu_coverage: "unknown",
            device_changed: false,
            final_received: false,
            opened: false,
            input_observed: false,
        }
    }
    #[cfg(target_os = "horizon")]
    pub(super) fn launch() -> crate::Result<Option<Launch>> {
        let Some(f) = crate::atlas_session::frame_launch() else {
            return Ok(None);
        };
        let meta = launch_metadata(f)?;
        let session = Self::new(
            Metadata { ..meta },
            f.smoke,
            launch_mode(f),
            f.detail.as_ref().and_then(|d| d.cpu_epsilon_us),
            f.result.clone(),
            f.route_sha256,
        );
        let mut pending = Launch::new(&RESULT_CLAIMED, session)?;
        if let Some(req) = &f.requirements {
            let session = pending.0.as_mut().unwrap();
            let bytes = req
                .components
                .iter()
                .fold(req.runtime_sha256.len(), |n, c| {
                    n.saturating_add(
                        c.id.len() + c.version.len() + c.execution.len() + c.sha256.len(),
                    )
                });
            session.bind_evidence(meta, req.expected_blips.unwrap_or(0), bytes, || {
                let expected = req
                    .components
                    .iter()
                    .map(|c| frame_evidence::Component {
                        id: c.id.clone(),
                        version: c.version.clone(),
                        execution: c.execution.clone(),
                        sha256: c.sha256.clone(),
                        probes: c.probes,
                    })
                    .collect();
                (expected, req.runtime_sha256.clone())
            })?;
        }
        Ok(Some(pending))
    }
    // Never clone unbounded version strings just to reject the profile.
    pub(super) fn bind_evidence(
        &mut self,
        meta: Metadata,
        blips: u32,
        bytes: usize,
        snapshot: impl FnOnce() -> (Vec<frame_evidence::Component>, String),
    ) -> io::Result<()> {
        let limit = self.window.component_budget();
        if bytes > limit {
            self.evidence = Some(Evidence::new(meta, Vec::new(), String::new(), blips, limit));
            self.fail_once(FailureCode::Overflow);
            self.finish(Reason::Incomplete)?;
            return Err(failed("component evidence exceeds frame budget"));
        }
        let (expected, runtime) = snapshot();
        self.evidence = Some(Evidence::new(meta, expected, runtime, blips, limit));
        Ok(())
    }
    pub(super) fn armed(&self) -> bool {
        self.stage == Stage::Armed
    }
    pub(super) fn start(&mut self, commands: Vec<String>, name: String) {
        self.name = name;
        self.farm = Farm::new(commands);
        log::info!("Horizon: Atlas Bench capture {}", self.id.as_str());
        self.origin = Some(Instant::now());
        self.stage = Stage::Server;
    }
    pub(super) fn time(&mut self, now: Instant) -> io::Result<u64> {
        let at = self
            .origin
            .and_then(|t| now.checked_duration_since(t))
            .and_then(|d| u64::try_from(d.as_micros()).ok())
            .ok_or_else(|| failed("invalid frame time"))?;
        let expired = match self.stage {
            Stage::Server | Stage::Client | Stage::AwaitSource => at > 120_000_000,
            Stage::Final(end) => !self.final_received && at.saturating_sub(end) > 10_000_000,
            _ => false,
        };
        if expired {
            self.finish(Reason::Timeout)?;
            return Err(failed("farm timed out"));
        }
        Ok(at)
    }
    fn reject(&mut self, code: FailureCode) -> io::Error {
        self.fail_once(code);
        failed(code)
    }
    fn probe_code(error: ProbeError) -> FailureCode {
        match error {
            ProbeError::Settings | ProbeError::Radar => FailureCode::Settings,
            ProbeError::Overflow => FailureCode::Overflow,
            _ => FailureCode::Source,
        }
    }
    fn pending_probe_error(&self) -> Option<FailureCode> {
        // Never poll a closed or foreign run.
        if self.evidence.as_ref().is_some_and(|e| e.armed) {
            probes::first_failure(self.id).map(Self::probe_code)
        } else {
            None
        }
    }
    pub(super) fn activate(
        &mut self,
        at: u64,
        command: impl FnOnce(&str) -> bool,
    ) -> io::Result<bool> {
        let Some(e) = &mut self.evidence else {
            return Ok(true);
        };
        if !e.armed {
            if e.observed.as_ref() != Some(&e.expected) {
                return Err(self.reject(FailureCode::Composition));
            }
            if !matches!(e.meta.variant, Variant::A) {
                self.stage = Stage::AwaitSource;
            }
            if let Err(err) = probes::arm(self.id, e.meta.variant, e.blips) {
                return Err(self.reject(Self::probe_code(err)));
            }
            e.armed = true;
            if !matches!(e.meta.variant, Variant::A) {
                e.activation_us = Some(at);
                if !command("atlasbench start") {
                    return Err(self.reject(FailureCode::Command));
                }
                return Ok(false);
            }
        }
        match probes::ready(self.id) {
            Ok(false) => return Ok(false),
            Err(err) => return Err(self.reject(Self::probe_code(err))),
            Ok(true) => {}
        }
        if e.activation_us.is_some() {
            e.ready_us.get_or_insert(at);
        }
        self.stage = Stage::Client;
        Ok(true)
    }
    pub(super) fn preparing(&self) -> bool {
        matches!(
            self.stage,
            Stage::Server | Stage::Client | Stage::AwaitSource
        )
    }
    pub(super) fn prepare(&mut self, game: &mut Game<'_>) -> io::Result<()> {
        let at = self.time(Instant::now())?;
        if self.stage == Stage::Server {
            let Some(check) = self.farm.step(game, at).map_err(failed)? else {
                return Ok(());
            };
            self.server_ready(check)?;
        }
        if let Some(e) = &mut self.evidence
            && !e.armed
        {
            let Some(server) = game.native_client_server() else {
                return Ok(());
            };
            if !server.integrated_local
                || server.save_folder.as_deref() != Some("AtlasSpruce263")
                || game.is_published()
            {
                return Err(self.reject(FailureCode::World));
            }
            if let Err(code) = e.inspect(game) {
                return Err(self.reject(code));
            }
        }
        // File verification may take time. Charge it to the same setup deadline.
        let at = self.time(Instant::now())?;
        if !self.activate(at, |line| game.client_mod_command(line))? {
            return Ok(());
        }
        if self.window.mode != Mode::Performance && self.cpu.is_none() {
            if !self.main_armed {
                let track = self.arm_main()?;
                self.server = Some(ServerLink::arm(game, self.id, self.origin.unwrap(), track)?);
            }
            let link = self.server.as_mut().unwrap();
            if link.try_take()?.is_some() {
                self.server = None;
                return Err(self.reject(FailureCode::Source));
            }
            if !link.armed() {
                return Ok(());
            }
            self.select_cpu(FrameCpu::prepare(self.window.mode, self.fixed_us))?;
        }
        let at = self.time(Instant::now())?;
        self.client_ready(self.farm.client_check(game, at))
    }
    pub(super) fn arm_main(&mut self) -> io::Result<Track> {
        let d = self.window.capture.details.as_mut().unwrap();
        if self.evidence.as_ref().is_some_and(|e| e.armed) {
            probes::watch_losses(self.id, d).map_err(failed)?;
        }
        d.arm_main(self.id, self.origin.unwrap()).map_err(failed)?;
        self.main_armed = true;
        if let Some(e) = &self.evidence {
            let ids: Vec<_> = e.expected.iter().map(|c| c.id.as_str()).collect();
            live::register_components(&ids).map_err(failed)?;
        }
        Ok(std::mem::replace(&mut d.server, ServerLink::empty_track()))
    }
    pub(super) fn select_cpu(&mut self, cpu: FrameCpu) -> io::Result<()> {
        self.window
            .capture
            .clock
            .configure_cpu(cpu.config())
            .map_err(failed)?;
        self.cpu = Some(cpu);
        Ok(())
    }

    pub(super) fn server_ready(&mut self, check: Check) -> io::Result<()> {
        self.window.check(check).map_err(failed)?;
        self.stage = Stage::Client;
        Ok(())
    }
    pub(super) fn client_ready(&mut self, check: Result<Check, FarmError>) -> io::Result<()> {
        match check {
            Ok(check) => {
                self.window.check(check).map_err(failed)?;
                self.stage = Stage::Measuring;
            }
            Err(FarmError::Waiting) => {}
            Err(e) => return Err(failed(e)),
        }
        Ok(())
    }
    fn losses(&self) -> bool {
        self.window.overflowed()
            || self.main_armed && live::lost(self.id).is_some_and(|n| n != 0)
            || self.server.as_ref().is_some_and(|link| link.lost() != 0)
    }
    pub(super) fn fail_once(&mut self, code: FailureCode) {
        if self.failure.is_some() {
            return;
        }
        // The guest may already have failed before this input, loss or exit.
        let code = self.pending_probe_error().unwrap_or_else(|| {
            if self.losses() {
                FailureCode::Overflow
            } else {
                code
            }
        });
        let stage = match self.stage {
            Stage::Armed | Stage::Server | Stage::Client => FailureStage::Setup,
            Stage::AwaitSource => FailureStage::Activation,
            Stage::Measuring if !self.opened => FailureStage::Warmup,
            Stage::Measuring => FailureStage::Window,
            Stage::Final(_) => FailureStage::Final,
            Stage::Finished => return,
        };
        self.failure.get_or_insert(Failure { stage, code });
    }

    pub(super) fn observe_input(&mut self, state: PadObservation) {
        if self.stage == Stage::Measuring {
            // No sample yet is unavailable, but only a real gap sticks.
            if !self.input_observed
                || state == PadObservation::Active
                || self.input == PadObservation::Neutral
            {
                self.input = state;
            }
            self.input_observed = true;
        }
        if state == PadObservation::Active {
            self.intervention();
        }
    }

    pub(super) fn observe_camera(&mut self, changed: bool) {
        if changed && self.stage == Stage::Measuring {
            self.fail_once(FailureCode::Perspective);
            self.exclude(flags::INTERVENTION);
        }
    }

    fn exclude_world(&mut self, bits: u32) {
        // Only camera and pose checks set INTERVENTION in frame_farm.
        if bits & flags::INTERVENTION != 0 {
            self.fail_once(FailureCode::Perspective);
        }
        self.exclude(bits);
    }

    pub(super) fn exclude(&mut self, bits: u32) {
        // During setup only explicit input/focus events reach this method.
        if bits != 0 && !matches!(self.stage, Stage::Armed | Stage::Finished) {
            self.fail_once(if bits & flags::FOCUS_LOST != 0 {
                FailureCode::Focus
            } else if bits & flags::INTERVENTION != 0 {
                FailureCode::Input
            } else if bits & flags::WORLD_CHANGED != 0 {
                FailureCode::World
            } else if bits & flags::PAUSED != 0 {
                FailureCode::Paused
            } else if bits & flags::LOADING != 0 {
                FailureCode::Loading
            } else {
                FailureCode::Failed
            });
            self.window.exclude(bits);
        }
    }
    pub(super) fn intervention(&mut self) {
        self.exclude(flags::INTERVENTION)
    }
    pub(super) fn tick(&mut self) {
        self.window.tick()
    }
    pub(super) fn drawn(&mut self) {
        if self.opened
            && self.stage == Stage::Measuring
            && let Some(e) = &mut self.evidence
        {
            e.drawn = true;
        }
        self.window.draw(Draw::Drawn)
    }
    pub(super) fn announce(&mut self) {
        // A draw that never made it to the renderer still owns a GPU row.
        if let Some(key) = self.take_key() {
            self.receive_gpu(key, Err(GpuStatus::Cancelled), 0);
        }
        if self.window.needs_sample()
            && let Some(server) = &self.server
        {
            server.announce();
        }
    }

    pub(super) fn sample_with(&self, read: impl FnOnce(&FrameCpu) -> Sample) -> Sample {
        if self.stage == Stage::Measuring && self.window.needs_sample() {
            read(self.cpu.as_ref().expect("prepared before warmup"))
        } else {
            Sample::Disabled
        }
    }

    fn boundary(&mut self, game: &Game<'_>, now: Instant, cpu: Sample) -> io::Result<()> {
        if self.stage != Stage::Measuring {
            return Ok(());
        }
        let at = match self.time(now) {
            Ok(at) => at,
            Err(error) => {
                self.publish(spans::Edge::Cancel, 0)?;
                return Err(error);
            }
        };
        self.advance(Boundary { at_us: at, cpu }, |farm| {
            farm.client_check(game, at)
        })
    }
    fn publish(&self, edge: spans::Edge, at: u64) -> io::Result<()> {
        if self.main_armed {
            if let Some(link) = &self.server {
                link.publish(edge, at);
            }
            match live::edge(self.id, edge, at) {
                Ok(()) | Err(CaptureError::Overflow) => (),
                Err(error) => return Err(failed(error)),
            }
        }
        Ok(())
    }

    pub(super) fn advance(
        &mut self,
        now: Boundary,
        client_check: impl FnOnce(&Farm) -> Result<Check, FarmError>,
    ) -> io::Result<()> {
        let at = now.at_us;
        if let Some(code) = self.pending_probe_error() {
            if !self.opened {
                self.publish(spans::Edge::Cancel, at)?;
                return Err(self.reject(code));
            }
            // Keep recording the whole window after a probe error. A later
            // capacity loss is still visible in the CSV footer.
            self.fail_once(code);
        }
        let attempt = self.window.boundary(now);
        // No validation, farm command or I/O between the decision and publication.
        let transition = match attempt {
            Ok(Edge::Opened) => {
                self.opened = true;
                spans::Edge::Open
            }
            Ok(Edge::Advanced) => spans::Edge::Advance,
            Ok(Edge::Closed) => spans::Edge::Close,
            _ => spans::Edge::Cancel,
        };
        self.publish(transition, at)?;
        let edge = attempt.map_err(failed)?;
        if self.losses() {
            self.fail_once(FailureCode::Overflow);
        }
        if matches!(edge, Edge::Opened | Edge::Advanced)
            && let Some(d) = &mut self.window.capture.details
        {
            let frame = self.next_frame;
            self.next_frame += 1;
            match d.gpu.issue(frame, None) {
                Ok(key) => self.gpu_key = Some(key),
                Err(CaptureError::Overflow) => self.fail_once(FailureCode::Overflow),
                Err(error) => return Err(failed(error)),
            }
        }
        match edge {
            Edge::CheckBeforeOpen | Edge::Closed => {
                if edge == Edge::Closed {
                    if let Some(e) = &mut self.evidence {
                        e.end_us = Some(at);
                        e.armed = false;
                        match probes::close(self.id) {
                            Ok(counts) => e.counts = Some(counts),
                            Err(err) => self.fail_once(Self::probe_code(err)),
                        }
                    }
                    self.stage = Stage::Final(at);
                }
                self.window
                    .check(client_check(&self.farm).map_err(failed)?)
                    .map_err(failed)?;
            }
            Edge::Opened => {
                if let Some(e) = &mut self.evidence {
                    e.start_us = Some(at);
                    if let Err(err) = probes::open(self.id) {
                        return Err(self.reject(Self::probe_code(err)));
                    }
                }
                if self.window.mode == Mode::Diagnostics && !self.window.smoke {
                    self.snapshots = Some(Snapshots::new(self.window.mode, false, at));
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn take_key(&mut self) -> Option<GpuKey> {
        self.gpu_key.take()
    }

    pub(super) fn receive_gpu(&mut self, key: GpuKey, answer: Result<u64, GpuStatus>, at: u64) {
        let Some(d) = &mut self.window.capture.details else {
            return;
        };
        let received_in = match self.stage {
            Stage::Measuring if self.opened => self
                .next_frame
                .checked_sub(1)
                .filter(|&id| (id as usize) < d.gpu.records().len()),
            Stage::Final(end) if at.saturating_sub(end) <= 1_000_000 => None,
            _ => return,
        };
        // Old runs and duplicate replies cannot mutate the ledger.
        let _ = d.gpu.resolve(key, received_in, answer);
    }

    pub(super) fn drain_renderer(&mut self, renderer: &mut Renderer, lost: bool) {
        if self.window.mode == Mode::Performance || !self.opened || self.stage == Stage::Finished {
            return;
        }
        let origin = self.origin.unwrap();
        renderer.drain_frame_gpu(|key, result| {
            if let Ok(at) = live::at_us(origin, Instant::now()) {
                self.receive_gpu(key, result, at);
            }
        });
        if lost {
            self.device_changed = true;
            self.gpu_coverage = "unknown";
            let expired = matches!(self.stage, Stage::Final(end)
                if live::at_us(origin, Instant::now()).is_ok_and(|at| at.saturating_sub(end) > 1_000_000));
            if !expired && let Some(d) = &mut self.window.capture.details {
                let received = if matches!(self.stage, Stage::Measuring) {
                    self.next_frame
                        .checked_sub(1)
                        .filter(|&id| (id as usize) < d.gpu.records().len())
                } else {
                    None
                };
                d.gpu.cancel_pending(received);
            }
        } else if !self.device_changed {
            self.gpu_supported = renderer.frame_gpu_supported();
            self.gpu_coverage = renderer.frame_gpu_coverage();
        }
    }

    pub(super) fn record_snapshot(&mut self, check: Option<Check>) {
        // Record the first bad slot immediately, even when it has no CSV row.
        if matches!(check, Some(Check::Snapshot { ok: false, .. }))
            || self.snapshots.as_ref().is_some_and(Snapshots::has_failure)
        {
            self.fail_once(FailureCode::Incomplete);
        }
        if let Some(check) = check
            && let Err(error) = self.window.capture.check(check)
        {
            self.fail_once(if error == CaptureError::Overflow {
                FailureCode::Overflow
            } else {
                FailureCode::Source
            });
        }
    }

    fn take_server(&mut self) -> io::Result<()> {
        if let Some(link) = &mut self.server
            && let Some(track) = link.try_take()?
        {
            let timed_out = link.timed_out();
            self.window.capture.details.as_mut().unwrap().server = track;
            self.server = None;
            if timed_out {
                self.fail_once(FailureCode::Timeout);
            } else if self.losses() {
                self.fail_once(FailureCode::Overflow);
            }
        }
        Ok(())
    }

    pub(super) fn drain(
        &mut self,
        at: u64,
        request: impl FnOnce(&mut Farm) -> Result<Option<Check>, FarmError>,
    ) -> io::Result<bool> {
        let Stage::Final(end) = self.stage else {
            return Ok(false);
        };
        if !self.final_received
            && let Some(check) = request(&mut self.farm).map_err(failed)?
        {
            self.window.check(check).map_err(failed)?;
            self.final_received = true;
        }
        self.take_server()?;
        if let Some(d) = &mut self.window.capture.details {
            if d.gpu.pending() > 0 && at.saturating_sub(end) < 1_000_000 {
                return Ok(false);
            }
            d.gpu.seal();
        }
        Ok(self.final_received && self.server.is_none())
    }

    fn poll(&mut self, game: &Game<'_>, now: Instant) -> io::Result<bool> {
        if self.opened
            && self.failure.is_none()
            && let Some(code) = self.pending_probe_error()
        {
            self.fail_once(code);
        }
        if self.main_armed && self.losses() {
            self.fail_once(FailureCode::Overflow);
        }
        if self.preparing() {
            self.time(now)?;
        }
        if let Stage::Final(_) = self.stage {
            let at = self.time(now)?;
            if self.drain(at, |farm| farm.finish(game, at))? {
                if let Some(e) = &mut self.evidence {
                    let observed = e.inspect(game);
                    self.confirm_final(observed);
                }
                self.finish(Reason::Complete)?;
                return Ok(true);
            }
        }
        Ok(false)
    }
    pub(super) fn confirm_final(&mut self, observed: Result<(), FailureCode>) {
        match observed {
            Ok(()) => {
                if let Some(e) = &mut self.evidence {
                    e.confirmed = true;
                }
            }
            Err(code) => self.fail_once(code),
        }
    }
    pub(super) fn fail_step(&mut self) {
        self.fail_once(FailureCode::Failed);
        if let Err(err) = self.finish(Reason::Incomplete) {
            log::error!("Atlas Bench export failed: {err}");
        }
    }
    fn reclaim(&mut self) {
        let interrupted = self.window.interrupted_at();
        if let Some(link) = &self.server {
            if let Some(end) = interrupted {
                link.abort_at(end);
            } else if !self.opened {
                link.abort();
            }
        }
        if self.main_armed {
            if matches!(self.stage, Stage::Final(_)) {
                match live::take_sources(self.id) {
                    Ok(sources) => self.sources = Some(sources),
                    Err(error) => self.fail_once(if error == CaptureError::Overflow {
                        FailureCode::Overflow
                    } else {
                        FailureCode::Source
                    }),
                }
            }
            match live::take(self.id) {
                Ok(track) => self.window.capture.details.as_mut().unwrap().main = track,
                Err(_) => self.fail_once(FailureCode::Source),
            }
            self.main_armed = false;
        }
        if !self.opened {
            // No trace to recover. Dropping the detached link releases its slot.
            self.server = None;
            return;
        }
        // Normal completion drains from the event loop. On terminal shutdown
        // there is no further poll, but the integrated thread is still alive.
        while self.server.is_some() {
            if self.take_server().is_err() {
                self.server = None;
                self.fail_once(FailureCode::Source);
            } else if self.server.is_some() {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        if interrupted.is_some() {
            self.window.capture.interrupt();
        }
        if let Some(d) = &mut self.window.capture.details {
            d.gpu.seal();
        }
        if self.losses() {
            self.fail_once(FailureCode::Overflow);
        }
    }

    pub(super) fn finish(&mut self, reason: Reason) -> io::Result<()> {
        if self.stage == Stage::Finished {
            return Ok(());
        }
        match reason {
            Reason::Complete => {}
            Reason::Timeout => self.fail_once(FailureCode::Timeout),
            Reason::Incomplete => self.fail_once(FailureCode::Incomplete),
            Reason::Overflow => self.fail_once(FailureCode::Overflow),
        }
        if let Some(e) = &self.evidence {
            if e.armed {
                probes::abort(self.id);
            }
            if reason == Reason::Complete && (!e.confirmed || e.counts.is_none() || !e.drawn) {
                self.fail_once(FailureCode::Incomplete);
            }
        }
        self.reclaim();
        let mut snapshots = self.snapshots.as_ref().and_then(Snapshots::finish);
        if let Some(end) = self.window.interrupted_at()
            && let Some(entries) = &mut snapshots
        {
            for snapshot in entries {
                if snapshot.at_us.is_some_and(|at| at >= end) {
                    snapshot.status = Status::Missed;
                    snapshot.at_us = None;
                    snapshot.end_us = None;
                    snapshot.span_id = None;
                } else if snapshot.end_us.is_some_and(|at| at > end) {
                    snapshot.status = Status::Failed;
                    snapshot.end_us = Some(end);
                }
            }
        }
        if reason == Reason::Complete
            && (!self.final_received
                || !self
                    .window
                    .capture
                    .view()
                    .is_ok_and(|view| view.footer.reason == Reason::Complete)
                || snapshots
                    .is_some_and(|entries| entries.iter().any(|entry| entry.status != Status::Ok)))
        {
            self.fail_once(FailureCode::Incomplete);
        }
        self.stage = Stage::Finished;
        if reason != Reason::Complete {
            log::warn!("Atlas Bench {}: {reason:?}", self.id.as_str());
        }
        let csv = if self.opened {
            self.write_csv(reason)
        } else {
            Ok(())
        };
        if csv.is_err() {
            self.failure.get_or_insert(Failure {
                stage: FailureStage::Export,
                code: FailureCode::Write,
            });
        }
        if let Some(e) = &mut self.evidence {
            if self.opened && e.end_us.is_none() {
                e.end_us = self.window.interrupted_at();
            }
            e.failure = self.failure;
            e.input = self.input;
            let detail =
                self.window
                    .capture
                    .details
                    .as_ref()
                    .map(|tracks| frame_evidence::Detail {
                        tracks,
                        cpu: self.cpu.as_ref(),
                        sources: self.sources.as_ref(),
                        gpu_supported: self.gpu_supported,
                        gpu_coverage: self.gpu_coverage,
                        snapshots,
                    });
            frame_evidence::write_once(
                &self.result,
                e,
                self.window.mode,
                detail,
                Some((&self.window, self.heap_before)),
            )
            .inspect_err(|err| log::error!("Atlas Bench host record failed: {err}"))?;
        }
        csv?;
        if self.opened && reason == Reason::Complete && self.failure.is_none() {
            self.write_done()
                .inspect_err(|err| log::error!("Atlas Bench route.done failed: {err}"))?;
        }
        Ok(())
    }
    fn write_csv(&self, reason: Reason) -> io::Result<()> {
        let path = self.result.join("frames-v1.csv");
        write_verified(&path, |out| self.window.write(out, reason))
    }
    fn write_done(&self) -> io::Result<()> {
        let path = self.result.join("route.done");
        let mut done = File::create_new(&path)?;
        if let Err(e) = done
            .write_all(self.name.as_bytes())
            .and_then(|_| done.sync_all())
        {
            drop(done);
            std::fs::remove_file(path)?;
            return Err(e);
        }
        Ok(())
    }
}

pub(super) fn write_verified(
    path: &std::path::Path,
    write: impl FnOnce(&mut VerifiedWriter) -> io::Result<()>,
) -> io::Result<()> {
    let mut out = VerifiedWriter {
        dest: BufWriter::with_capacity(WRITE_BUFFER_BYTES, File::create_new(path)?),
        hash: Sha256::new(),
        len: 0,
    };
    write(&mut out)?;
    out.flush()?;
    out.dest.get_ref().sync_all()?;
    drop(out.dest);
    let mut hash = Sha256::new();
    let len = io::copy(&mut File::open(path)?, &mut hash)?;
    if len != out.len || hash.finalize() != out.hash.finalize() {
        return Err(failed("frame export mismatch"));
    }
    Ok(())
}

pub(super) struct VerifiedWriter {
    dest: BufWriter<File>,
    hash: Sha256,
    len: u64,
}
impl Write for VerifiedWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.dest.write(buf)?;
        self.hash.update(&buf[..n]);
        self.len += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.dest.flush()
    }
}

impl Game<'_> {
    pub(super) fn announce_frame(&mut self) {
        self.observe_frame();
        if let Some(s) = &mut self.frame_session {
            s.announce();
        }
    }

    pub(super) fn frame_snapshot(&mut self, control_us: u64) {
        if let Some(mut s) = self.frame_session.take() {
            if s.stage == Stage::Measuring
                && let Some(snapshots) = &mut s.snapshots
            {
                let check = snapshots.poll(control_us, s.origin.unwrap(), self);
                s.record_snapshot(check);
            }
            self.frame_session = Some(s);
        }
    }

    pub(super) fn frame_boundary(&mut self, now: Instant) -> crate::Result<()> {
        if let Some(mut s) = self.frame_session.take() {
            let cpu = s.sample_with(FrameCpu::sample);
            let result = s.boundary(self, now, cpu);
            if result.is_err() {
                s.fail_step();
            }
            self.frame_session = Some(s);
            result?;
        }
        Ok(())
    }
    pub(super) fn observe_frame(&mut self) {
        if let Some(s) = &self.frame_session
            && s.stage == Stage::Measuring
        {
            let bits = frame_farm::flags(self);
            if let Some(s) = &mut self.frame_session {
                s.exclude_world(bits)
            }
        }
    }
    pub(super) fn poll_frame(&mut self, now: Instant) -> crate::Result<()> {
        if let Some(mut s) = self.frame_session.take() {
            let result = s.poll(self, now);
            if result.is_err() {
                s.fail_step();
            }
            self.frame_session = Some(s);
            if result? {
                self.request_client_quit();
            }
        }
        Ok(())
    }
    pub(super) fn stop_frame(&mut self, timeout: bool) {
        let Some(mut s) = self.frame_session.take() else {
            return;
        };
        if matches!(s.stage, Stage::Final(_))
            && let Some(e) = &mut s.evidence
        {
            let observed = e.inspect(self);
            s.confirm_final(observed);
        }
        if let Err(e) = s.finish(if timeout {
            Reason::Timeout
        } else {
            Reason::Incomplete
        }) {
            log::error!("Atlas Bench export failed: {e}");
        }
        self.frame_session = Some(s);
    }
}

#[cfg(test)]
impl Session {
    pub(super) fn interrupt_owner(&self, owner: &mut super::frame_server::ServerSlot) {
        let end = self.window.interrupted_at().unwrap();
        self.server.as_ref().unwrap().abort_at(end);
        owner.return_at(end + 100);
    }

    pub(super) fn test_arm(&mut self, available: bool) -> super::frame_server::ServerSlot {
        let track = self.arm_main().unwrap();
        let (link, slot) =
            super::frame_server::ServerSlot::armed(self.id, self.origin.unwrap(), track);
        self.server = Some(link);
        self.select_cpu(if available {
            FrameCpu::fixed_test()
        } else {
            FrameCpu::prepare(self.window.mode, None)
        })
        .unwrap();
        self.gpu_supported = true;
        slot
    }

    pub(super) fn advance_window(
        &mut self,
        at_us: u64,
        client_check: impl FnOnce(&Farm) -> Result<Check, FarmError>,
    ) -> io::Result<()> {
        self.announce();
        let cpu = self.sample_with(FrameCpu::sample);
        self.advance(Boundary { at_us, cpu }, client_check)
    }

    pub(super) fn final_reply(&mut self, reply: Option<Check>) -> io::Result<bool> {
        let Stage::Final(at) = self.stage else {
            return Ok(false);
        };
        if !self.drain(at, |_| Ok(reply))? {
            return Ok(false);
        }
        self.finish(Reason::Complete)?;
        Ok(true)
    }

    pub(super) fn ready(
        at_us: u64,
        source: horizon_mod_runtime::frame_bench::wire::CheckSource,
    ) -> Check {
        Check::Ready {
            at_us,
            source,
            pose: [0.; 5],
            cramming: 0,
            summoned: 100,
            population: 100,
            flags: 0,
        }
    }
    pub(super) fn preparing_test(result: PathBuf) -> Self {
        use horizon_mod_runtime::frame_bench::wire::Variant;
        let mut s = Self::new(
            Metadata {
                run_id: RunId::new("farm").unwrap(),
                variant: Variant::A,
                probes: 0,
                manifest_sha256: [0; 32],
            },
            true,
            Mode::Performance,
            None,
            result,
            [0; 32],
        );
        s.start(vec![], "atlas-farm-dense-v3-smoke".into());
        s
    }
    pub(super) fn opened(result: PathBuf) -> Self {
        let mut s = Self::preparing_test(result);
        s.open_test();
        s
    }
    pub(super) fn warmup_test(&mut self) {
        use horizon_mod_runtime::frame_bench::wire::CheckSource::*;
        self.window.check(Self::ready(1, Server)).unwrap();
        self.window.check(Self::ready(2, Client)).unwrap();
        self.window
            .boundary(Boundary {
                at_us: 3,
                cpu: Sample::Disabled,
            })
            .unwrap();
        self.stage = Stage::Measuring;
    }
    pub(super) fn open_test(&mut self) {
        use horizon_mod_runtime::frame_bench::wire::CheckSource::Client;
        self.warmup_test();
        assert_eq!(
            self.window.boundary(Boundary {
                at_us: 5000003,
                cpu: Sample::Disabled
            }),
            Ok(Edge::CheckBeforeOpen)
        );
        self.window.check(Self::ready(5000004, Client)).unwrap();
        assert_eq!(
            self.window.boundary(Boundary {
                at_us: 5000005,
                cpu: Sample::Disabled
            }),
            Ok(Edge::Opened)
        );
        self.opened = true;
    }
    pub(super) fn close_test(&mut self) {
        use horizon_mod_runtime::frame_bench::wire::CheckSource::Client;
        self.window
            .boundary(Boundary {
                at_us: 5020005,
                cpu: Sample::Disabled,
            })
            .unwrap();
        self.tick();
        self.tick();
        self.window
            .boundary(Boundary {
                at_us: 5040005,
                cpu: Sample::Disabled,
            })
            .unwrap();
        self.tick();
        assert_eq!(
            self.window.boundary(Boundary {
                at_us: 11200005,
                cpu: Sample::Disabled
            }),
            Ok(Edge::Closed)
        );
        self.window.check(Self::ready(11200006, Client)).unwrap();
        self.stage = Stage::Final(11200005);
    }
}

#[cfg(test)]
impl Session {
    pub(super) fn log_test_sources(&self) -> [u64; 4] {
        let summary = self.sources.as_ref().unwrap();
        let names = summary.hook_names().collect::<Vec<_>>();
        println!("hooks {names:?}");
        let mut atlas = [0u64; 4];
        for src in &summary.sources {
            if src.mod_id == Some(2) && src.phase == spans::Phase::ModCall {
                let name = names
                    .iter()
                    .find(|(id, _)| Some(*id) == src.hook_id)
                    .map(|(_, name)| *name);
                let group = match name {
                    Some("client_tick_post") => 0,
                    Some("render_frame_pre") => 1,
                    Some("render_gui_post") => 2,
                    _ => 3,
                };
                atlas[group] += src.starts;
            }
            println!(
                "{:?} {:?} {:?} starts={} rows={} zero_us={}",
                src.phase, src.mod_id, src.hook_id, src.starts, src.rows, src.zero_us
            );
        }
        atlas
    }
}
