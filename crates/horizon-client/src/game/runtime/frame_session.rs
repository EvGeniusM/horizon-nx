// game-module-cfg: any(test, target_os = "horizon")
//! Main-client owner of a verified farm run. Only boundary, tick, draw and
//! exclusion updates run during recording.
use super::{
    Game,
    frame_evidence::{self, Evidence},
    frame_farm::{self, Farm, FarmError},
    frame_window::{Edge, FrameWindow, WRITE_BUFFER_BYTES},
    pad::PadObservation,
};
use horizon_mod_runtime::frame_bench::{
    Draw, flags,
    gpu::RunId,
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
    pub(super) input: PadObservation,
    pub(super) failure: Option<Failure>,
    result: PathBuf,
    id: RunId,
    pub(super) route_sha256: [u8; 32],
    name: String,
    pub(super) origin: Option<Instant>,
    stage: Stage,
    farm: Farm,
    window: FrameWindow,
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

pub(super) fn record_startup_failure(
    owner: &std::sync::OnceLock<()>,
    result: &std::path::Path,
    meta: Metadata,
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
    frame_evidence::write_once(result, &evidence)
}

#[cfg(target_os = "horizon")]
pub(crate) fn report_frame_startup_failure(code: FailureCode) {
    let Some(f) = crate::atlas_session::frame_launch() else {
        return;
    };
    if f.requirements.is_none() {
        return;
    }
    if let Err(err) = launch_metadata(f)
        .and_then(|meta| record_startup_failure(&RESULT_CLAIMED, &f.result, meta, code))
    {
        eprintln!("Atlas Bench startup record failed: {err}");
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
        result: PathBuf,
        route_sha256: [u8; 32],
    ) -> Self {
        Self {
            evidence: None,
            input: PadObservation::Unavailable,
            failure: None,
            result,
            id: meta.run_id,
            route_sha256,
            name: String::new(),
            origin: None,
            stage: Stage::Armed,
            farm: Farm::new(Vec::new()),
            window: FrameWindow::new(meta, smoke),
            opened: false,
            input_observed: false,
        }
    }
    #[cfg(target_os = "horizon")]
    pub(super) fn launch() -> crate::Result<Option<Box<Self>>> {
        let Some(f) = crate::atlas_session::frame_launch() else {
            return Ok(None);
        };
        let meta = launch_metadata(f)?;
        let _ = RESULT_CLAIMED.set(());
        let mut session = Self::new(
            Metadata { ..meta },
            f.smoke,
            f.result.clone(),
            f.route_sha256,
        );
        if let Some(req) = &f.requirements {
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
        Ok(Some(Box::new(session)))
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
            Stage::Final(end) => at.saturating_sub(end) > 10_000_000,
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
        // ready() only reads fixed state. Never poll a closed or foreign run.
        if self.evidence.as_ref().is_some_and(|e| e.armed) {
            probes::ready(self.id).err().map(Self::probe_code)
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
        self.client_ready(self.farm.client_check(game, at))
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
    pub(super) fn fail_once(&mut self, code: FailureCode) {
        if self.failure.is_some() {
            return;
        }
        // A guest may already have failed before this input/exit event.
        let code = self.pending_probe_error().unwrap_or(code);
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
    fn boundary(&mut self, game: &Game<'_>, now: Instant) -> io::Result<()> {
        if self.stage != Stage::Measuring {
            return Ok(());
        }
        let at = self.time(now)?;
        self.exclude_world(frame_farm::flags(game));
        self.advance_window(at, |farm| farm.client_check(game, at))
    }
    pub(super) fn advance_window(
        &mut self,
        at: u64,
        client_check: impl FnOnce(&Farm) -> Result<Check, FarmError>,
    ) -> io::Result<()> {
        if !self.opened
            && let Some(code) = self.pending_probe_error()
        {
            return Err(self.reject(code));
        }
        let edge = self.window.boundary(at).map_err(failed)?;
        if matches!(edge, Edge::Advanced | Edge::Closed) && self.window.overflowed() {
            self.fail_once(FailureCode::Overflow);
        }
        match edge {
            Edge::CheckBeforeOpen | Edge::Closed => {
                if edge == Edge::Closed {
                    if let Some(e) = &mut self.evidence {
                        e.end_us = Some(at);
                        e.armed = false;
                        match probes::close(self.id) {
                            Ok(counts) => e.counts = Some(counts),
                            Err(err) => {
                                self.fail_once(Self::probe_code(err));
                            }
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
                    if let Err(err) = probes::open(self.id) {
                        return Err(self.reject(Self::probe_code(err)));
                    }
                    e.start_us = Some(at);
                }
                self.opened = true;
            }
            _ => {}
        }
        Ok(())
    }
    pub(super) fn final_reply(&mut self, reply: Option<Check>) -> io::Result<bool> {
        let Some(check) = reply else { return Ok(false) };
        self.window.check(check).map_err(failed)?;
        self.finish(Reason::Complete)?;
        Ok(true)
    }
    fn poll(&mut self, game: &Game<'_>, now: Instant) -> io::Result<bool> {
        if self.preparing() {
            self.time(now)?;
        }
        if let Stage::Final(_) = self.stage {
            let at = self.time(now)?;
            let reply = self.farm.finish(game, at).map_err(failed)?;
            if reply.is_some()
                && let Some(e) = &mut self.evidence
            {
                let observed = e.inspect(game);
                self.confirm_final(observed);
            }
            return self.final_reply(reply);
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
            frame_evidence::write_once(&self.result, e)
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
        let mut out = VerifiedWriter {
            dest: BufWriter::with_capacity(WRITE_BUFFER_BYTES, File::create_new(&path)?),
            hash: Sha256::new(),
            len: 0,
        };
        self.window.write(&mut out, reason)?;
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

struct VerifiedWriter {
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
    pub(super) fn frame_boundary(&mut self, now: Instant) -> crate::Result<()> {
        if let Some(mut s) = self.frame_session.take() {
            let result = s.boundary(self, now);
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
        self.window.boundary(3).unwrap();
        self.stage = Stage::Measuring;
    }
    pub(super) fn open_test(&mut self) {
        use horizon_mod_runtime::frame_bench::wire::CheckSource::Client;
        self.warmup_test();
        assert_eq!(self.window.boundary(5000003), Ok(Edge::CheckBeforeOpen));
        self.window.check(Self::ready(5000004, Client)).unwrap();
        assert_eq!(self.window.boundary(5000005), Ok(Edge::Opened));
        self.opened = true;
    }
    pub(super) fn close_test(&mut self) {
        use horizon_mod_runtime::frame_bench::wire::CheckSource::Client;
        self.window.boundary(5020005).unwrap();
        self.tick();
        self.tick();
        self.window.boundary(5040005).unwrap();
        self.tick();
        assert_eq!(self.window.boundary(11200005), Ok(Edge::Closed));
        self.window.check(Self::ready(11200006, Client)).unwrap();
        self.stage = Stage::Final(11200005);
    }
}
