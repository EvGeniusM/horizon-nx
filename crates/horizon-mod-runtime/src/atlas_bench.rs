//! Local Switch test capture. Only the private SP route starts one. No file traffic in hooks.
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

static ACTIVE: AtomicBool = AtomicBool::new(false);
static RUN: Mutex<Option<(Run, PathBuf)>> = Mutex::new(None);

#[derive(Clone, Copy)]
pub enum Outcome {
    Ok,
    Refused,
    Fault,
    OutOfFuel,
}

/// One outer Atlas call, including any reentrant guest calls using its fuel.
/// Count only payloads crossing the host API, excluding the diagnostic channel.
#[derive(Default)]
pub struct HookStats {
    calls: u32,
    incoming: u64,
    outgoing: u64,
    failure: Option<(u32, Outcome)>,
}

impl HookStats {
    pub fn request(&mut self, bytes: u32) {
        self.calls += 1;
        self.incoming += u64::from(bytes);
    }

    pub fn reply(&mut self, bytes: u32) {
        self.outgoing += u64::from(bytes);
    }

    pub fn observe(&mut self, id: u32, outcome: Outcome) {
        // A fault stops the whole group. Only the first fault explains the stop,
        // even if the outer guest later returns normally or traps while unwinding.
        if matches!(outcome, Outcome::Ok)
            || matches!(self.failure, Some((_, Outcome::Fault | Outcome::OutOfFuel)))
        {
            return;
        }
        if self.failure.is_none() || !matches!(outcome, Outcome::Refused) {
            self.failure = Some((id, outcome));
        }
    }
}

enum Event {
    Frame([f32; 4], bool),
    Hook(u32, u64, u64, usize, HookStats),
    Guest([u32; 12]),
}

struct Run {
    origin: Instant,
    scenes: Vec<String>,
    events: Vec<(u64, usize, Event)>,
    dropped: usize,
}

impl Run {
    fn new() -> Self {
        Self {
            origin: Instant::now(),
            scenes: vec!["start".into()],
            events: Vec::with_capacity(240_000),
            dropped: 0,
        }
    }

    fn mark(&mut self, name: &str) {
        if self.scenes.len() < 256
            && !name.is_empty()
            && name.len() <= 48
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            self.scenes.push(name.to_owned());
        } else {
            self.dropped += 1;
        }
    }

    fn push(&mut self, event: Event) {
        if self.events.len() < self.events.capacity() {
            self.events.push((
                self.origin.elapsed().as_micros() as u64,
                self.scenes.len() - 1,
                event,
            ));
        } else {
            self.dropped += 1;
        }
    }

    fn write(&self, mut w: impl Write) -> io::Result<()> {
        writeln!(w, "us,scene,event,values")?;
        for (us, scene, event) in &self.events {
            write!(w, "{us},{},", self.scenes[*scene])?;
            match event {
                Event::Frame([wall, cpu, gpu, hud], excluded) => {
                    writeln!(w, "frame,{wall},{cpu},{gpu},{hud},{}", u8::from(*excluded))?
                }
                Event::Hook(id, elapsed, fuel, memory, sample) => {
                    let (origin, outcome) = sample.failure.unwrap_or((0, Outcome::Ok));
                    let status = match outcome {
                        Outcome::Ok => "ok",
                        Outcome::Fault => "fault",
                        Outcome::OutOfFuel => "fuel",
                        Outcome::Refused => "refused",
                    };
                    writeln!(
                        w,
                        "hook,{id},{elapsed},{fuel},{memory},{status},{},{},{},{origin}",
                        sample.calls, sample.incoming, sample.outgoing
                    )?;
                }
                Event::Guest(values) => {
                    write!(w, "probe")?;
                    for v in values {
                        write!(w, ",{v}")?;
                    }
                    writeln!(w)?;
                }
            }
        }
        writeln!(
            w,
            "{},{},end,{}",
            self.origin.elapsed().as_micros(),
            self.scenes.last().unwrap(),
            self.dropped
        )?;
        w.flush()
    }
}

/// Farm scripts summon entities. Reserve the profile before the first command,
/// even if this session never reaches the final tick or the CSV writer.
pub fn claim_farm(script: &Path) -> io::Result<()> {
    if script.with_extension("done").try_exists()? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "completed route",
        ));
    }
    std::fs::File::create_new(script.with_extension("started"))?.sync_all()
}

pub fn start(script: &Path) {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let path = script.with_file_name(format!("atlas-{stamp}.csv"));
    *RUN.lock().unwrap() = Some((Run::new(), path));
    ACTIVE.store(true, Ordering::Relaxed);
}

pub fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

fn record(f: impl FnOnce(&mut Run)) {
    if active()
        && let Some((run, _)) = RUN.lock().unwrap().as_mut()
    {
        f(run);
    }
}

pub fn mark(name: &str) {
    record(|r| r.mark(name));
}

pub fn frame(ms: [f32; 4], excluded: bool) {
    record(|r| r.push(Event::Frame(ms, excluded)));
}

pub fn hook(id: u32, us: u64, fuel: u64, bytes: usize, sample: HookStats) {
    record(|r| r.push(Event::Hook(id, us, fuel, bytes, sample)));
}

// Fixed-size little-endian messages from the diagnostic world_atlas build. No guest-provided
// filenames, lengths or strings escape the transport.
fn decode(bytes: &[u8]) -> Option<[u32; 12]> {
    let words: &[u8; 48] = bytes.try_into().ok()?;
    Some(std::array::from_fn(|i| {
        u32::from_le_bytes(words[i * 4..i * 4 + 4].try_into().unwrap())
    }))
}

pub fn probe(bytes: &[u8]) -> bool {
    let Some(words) = decode(bytes) else {
        return false;
    };
    record(|r| r.push(Event::Guest(words)));
    true
}

pub fn finish() -> io::Result<()> {
    ACTIVE.store(false, Ordering::Relaxed);
    let taken = RUN.lock().unwrap().take();
    if let Some((run, path)) = taken {
        let file = std::fs::File::create_new(path)?;
        run.write(io::BufWriter::with_capacity(128 * 1024, file))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn farm_route_is_single_use_even_after_an_interrupted_run() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("nx-farm-{}-{nonce}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let script = dir.join("route.json");
        claim_farm(&script).unwrap();
        assert_eq!(
            claim_farm(&script).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        std::fs::remove_file(script.with_extension("started")).unwrap();
        std::fs::write(script.with_extension("done"), "legacy").unwrap();
        assert_eq!(
            claim_farm(&script).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        std::fs::remove_file(script.with_extension("done")).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn nested_stop_survives_outer_success_and_a_refusal_is_not_a_stop() {
        let mut run = Run::new();
        let mut sample = HookStats::default();
        sample.request(12);
        sample.reply(8);
        sample.observe(35, Outcome::Refused);
        sample.request(4);
        sample.observe(88, Outcome::OutOfFuel);
        sample.observe(41, Outcome::Fault);
        sample.observe(77, Outcome::Ok);
        run.push(Event::Hook(77, 52, 999, 65536, sample));
        let mut output = Vec::new();
        run.write(&mut output).unwrap();
        let csv = String::from_utf8(output).unwrap();
        assert_eq!(csv.lines().filter(|l| l.contains(",hook,")).count(), 1);
        assert!(csv.contains(",hook,77,52,999,65536,fuel,2,16,8,88"));
    }

    #[test]
    fn incomplete_and_overflowing_runs_cannot_look_complete() {
        let mut run = Run::new();
        run.mark("intro");
        run.push(Event::Frame([25., 8., -1., 1.], true));
        run.mark("city");
        run.push(Event::Frame([15., 6., 5., 0.3], false));
        let mut refused = HookStats::default();
        refused.observe(7, Outcome::Refused);
        run.push(Event::Hook(7, 35, 420, 65536, refused));
        let mut exhausted = HookStats::default();
        exhausted.observe(7, Outcome::OutOfFuel);
        run.push(Event::Hook(7, 43, 500, 65536, exhausted));
        let mut output = Vec::new();
        run.write(&mut output).unwrap();
        let csv = String::from_utf8(output).unwrap();
        assert!(csv.contains(",intro,frame,25,8,-1,1,1"));
        assert!(csv.contains(",city,frame,15,6,5,0.3,0"));
        assert!(csv.contains(",city,hook,7,35,420,65536,refused"));
        assert!(csv.contains(",city,hook,7,43,500,65536,fuel"));
        assert!(!csv.contains(",finish,"));
        let limit = run.events.capacity();
        for _ in 0..limit {
            run.push(Event::Guest([0; 12]));
        }
        assert_eq!(run.dropped, 4);
    }

    #[test]
    fn accepts_only_a_fixed_size_little_endian_probe() {
        assert_eq!(decode(&[0; 47]), None);
        assert_eq!(decode(&[0; 49]), None);
        let mut data = [0; 48];
        data[44..].copy_from_slice(&4321u32.to_le_bytes());
        assert_eq!(decode(&data).unwrap()[11], 4321);
    }
}
