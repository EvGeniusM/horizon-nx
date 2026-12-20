// game-module-cfg: any(test, target_os = "horizon")
//! Main-client owner of a verified farm run. Only boundary, tick, draw and
//! exclusion updates run during recording.
use super::{
    Game,
    frame_farm::{self, Farm, FarmError},
    frame_window::{Edge, FrameWindow, WRITE_BUFFER_BYTES},
};
use horizon_mod_runtime::frame_bench::{
    Draw, flags,
    gpu::RunId,
    wire::{Check, Metadata, Reason},
};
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
    Client,
    Measuring,
    Final(u64),
    Finished,
}

pub(super) struct Session {
    result: PathBuf,
    id: RunId,
    pub(super) route_sha256: [u8; 32],
    name: String,
    pub(super) origin: Option<Instant>,
    stage: Stage,
    farm: Farm,
    window: FrameWindow,
    opened: bool,
    invalid: bool,
}

fn failed(e: impl std::fmt::Debug) -> io::Error {
    io::Error::other(format!("farm capture: {e:?}"))
}

impl Session {
    pub(super) fn new(
        meta: Metadata,
        smoke: bool,
        result: PathBuf,
        route_sha256: [u8; 32],
    ) -> Self {
        Self {
            result,
            id: meta.run_id,
            route_sha256,
            name: String::new(),
            origin: None,
            stage: Stage::Armed,
            farm: Farm::new(Vec::new()),
            window: FrameWindow::new(meta, smoke),
            opened: false,
            invalid: false,
        }
    }
    #[cfg(target_os = "horizon")]
    pub(super) fn launch() -> crate::Result<Option<Box<Self>>> {
        use horizon_mod_runtime::frame_bench::wire::Variant;
        let Some(f) = crate::atlas_session::frame_launch() else {
            return Ok(None);
        };
        let meta = Metadata {
            run_id: RunId::new(&f.capture).map_err(failed)?,
            variant: match f.variant {
                'A' => Variant::A,
                'B' => Variant::B,
                'C' => Variant::C,
                _ => return Err("invalid farm variant".into()),
            },
            probes: f.probes,
            manifest_sha256: f.manifest_sha256,
        };
        Ok(Some(Box::new(Self::new(
            meta,
            f.smoke,
            f.result.clone(),
            f.route_sha256,
        ))))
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
            Stage::Server | Stage::Client => at > 120_000_000,
            Stage::Final(end) => at.saturating_sub(end) > 10_000_000,
            _ => false,
        };
        if expired {
            self.finish(Reason::Timeout)?;
            return Err(failed("farm timed out"));
        }
        Ok(at)
    }
    pub(super) fn preparing(&self) -> bool {
        matches!(self.stage, Stage::Server | Stage::Client)
    }
    pub(super) fn prepare(&mut self, game: &mut Game<'_>) -> io::Result<()> {
        let at = self.time(Instant::now())?;
        if self.stage == Stage::Server {
            let Some(check) = self.farm.step(game, at).map_err(failed)? else {
                return Ok(());
            };
            self.window.check(check).map_err(failed)?;
            self.stage = Stage::Client;
        }
        match self.farm.client_check(game, at) {
            Ok(check) => {
                self.window.check(check).map_err(failed)?;
                self.stage = Stage::Measuring;
            }
            Err(FarmError::Waiting) => {}
            Err(e) => return Err(failed(e)),
        }
        Ok(())
    }
    pub(super) fn exclude(&mut self, bits: u32) {
        // During setup only explicit input/focus events reach this method.
        // World flags are sampled by observe_frame only once the client is ready.
        if bits != 0 && !matches!(self.stage, Stage::Armed | Stage::Finished) {
            self.invalid = true;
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
        self.window.draw(Draw::Drawn)
    }
    fn boundary(&mut self, game: &Game<'_>, now: Instant) -> io::Result<()> {
        if self.stage != Stage::Measuring {
            return Ok(());
        }
        let at = self.time(now)?;
        self.exclude(frame_farm::flags(game));
        match self.window.boundary(at).map_err(failed)? {
            Edge::CheckBeforeOpen | Edge::Closed => {
                self.window
                    .check(self.farm.client_check(game, at).map_err(failed)?)
                    .map_err(failed)?;
                if self.opened {
                    self.stage = Stage::Final(at);
                }
            }
            Edge::Opened => self.opened = true,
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
            return self.final_reply(reply);
        }
        Ok(false)
    }
    pub(super) fn finish(&mut self, reason: Reason) -> io::Result<()> {
        if self.stage == Stage::Finished {
            return Ok(());
        }
        self.stage = Stage::Finished;
        if reason != Reason::Complete {
            log::warn!("Atlas Bench {}: {reason:?}", self.id.as_str());
        }
        if !self.opened {
            return Ok(());
        }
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
        if reason == Reason::Complete && !self.invalid && !self.window.overflowed() {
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
                s.exclude(bits)
            }
        }
    }
    pub(super) fn poll_frame(&mut self, now: Instant) -> crate::Result<()> {
        if let Some(mut s) = self.frame_session.take() {
            let result = s.poll(self, now);
            self.frame_session = Some(s);
            if result? {
                self.request_client_quit();
            }
        }
        Ok(())
    }
    pub(super) fn stop_frame(&mut self, timeout: bool) {
        if let Some(s) = &mut self.frame_session
            && let Err(e) = s.finish(if timeout {
                Reason::Timeout
            } else {
                Reason::Incomplete
            })
        {
            log::error!("Atlas Bench export failed: {e}");
        }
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
    pub(super) fn open_test(&mut self) {
        use horizon_mod_runtime::frame_bench::wire::CheckSource::*;
        self.window.check(Self::ready(1, Server)).unwrap();
        self.window.check(Self::ready(2, Client)).unwrap();
        self.window.boundary(3).unwrap();
        assert_eq!(self.window.boundary(5000003), Ok(Edge::CheckBeforeOpen));
        self.window.check(Self::ready(5000004, Client)).unwrap();
        assert_eq!(self.window.boundary(5000005), Ok(Edge::Opened));
        self.opened = true;
        self.stage = Stage::Measuring;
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
