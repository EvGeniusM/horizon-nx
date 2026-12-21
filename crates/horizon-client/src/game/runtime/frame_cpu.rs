// game-module-cfg: any(test, target_os = "horizon")
//! Preflight and boundary reads for the frame thread's cumulative CPU counter.

use horizon_mod_runtime::frame_bench::{
    Mode,
    cpu::{CpuConfig, Sample, Source},
};

const PILOT_EPSILON_US: u64 = 10;
const BUSY_PAIRS: usize = 32;
const SLEEP_PAIRS: usize = 4;
const BUSY_US: u64 = 1000;
const SLEEP_US: u64 = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Work {
    Busy,
    Sleep,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ObservationError {
    Read {
        start: Option<u32>,
        end: Option<u32>,
    },
    CounterRollback,
}

#[derive(Debug)]
pub(super) struct Observation {
    pub kind: Work,
    pub requested_us: u64,
    pub wall_us: u64,
    pub delta_ticks: Option<u64>,
    pub error: Option<ObservationError>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CalibrationKind {
    Disabled,
    Unavailable,
    Fixed,
    Pilot,
}

pub(super) struct Calibration {
    pub kind: CalibrationKind,
    pub thread_ticks_error: Option<u32>,
    pub deprecated_error: Option<u32>,
    pub pairs: Option<Box<[Observation; BUSY_PAIRS + SLEEP_PAIRS]>>,
}

pub(super) struct FrameCpu {
    config: CpuConfig,
    calibration: Calibration,
}

impl FrameCpu {
    /// Call on the frame thread before warmup.
    pub(super) fn prepare(mode: Mode, fixed_us: Option<u64>) -> Self {
        if mode == Mode::Performance {
            return Self::inactive(CalibrationKind::Disabled, None, None);
        }

        #[cfg(target_os = "horizon")]
        {
            use horizon_nx::profiler::{THREAD_TICK_HZ, current_thread_handle, read_thread_ticks};
            use std::time::{Duration, Instant};

            let epoch = Instant::now();
            let cpu = Self::prepare_with(
                fixed_us,
                current_thread_handle(),
                THREAD_TICK_HZ,
                read_thread_ticks,
                || epoch.elapsed().as_micros() as u64,
                |us| std::thread::sleep(Duration::from_micros(us)),
            );
            if let (Some(current), Some(deprecated)) = (
                cpu.calibration.thread_ticks_error,
                cpu.calibration.deprecated_error,
            ) {
                log::warn!(
                    "Frame CPU: ThreadTickCount failed ({current:#x}), ThreadTickCountDeprecated failed ({deprecated:#x})"
                );
            }
            cpu
        }

        #[cfg(not(target_os = "horizon"))]
        {
            let _ = fixed_us;
            Self::inactive(CalibrationKind::Unavailable, None, None)
        }
    }

    fn inactive(
        kind: CalibrationKind,
        thread_ticks_error: Option<u32>,
        deprecated_error: Option<u32>,
    ) -> Self {
        Self {
            config: CpuConfig {
                thread_id: 0,
                source: Source::Unavailable,
                freq_hz: 0,
                epsilon_us: 0,
            },
            calibration: Calibration {
                kind,
                thread_ticks_error,
                deprecated_error,
                pairs: None,
            },
        }
    }

    #[cfg(test)]
    pub(super) fn fixed_test() -> Self {
        Self::prepare_with(
            Some(0),
            1,
            19_200_000,
            |_, _| Ok(0),
            || 0,
            |_| unreachable!(),
        )
    }

    fn prepare_with(
        fixed_us: Option<u64>,
        handle: u32,
        freq_hz: u64,
        mut read: impl FnMut(u32, bool) -> Result<u64, u32>,
        mut now: impl FnMut() -> u64,
        mut sleep: impl FnMut(u64),
    ) -> Self {
        let (source, thread_ticks_error) = match read(handle, false) {
            Ok(_) => (Source::ThreadTicks, None),
            Err(current) => match read(handle, true) {
                Ok(_) => (Source::Deprecated, Some(current)),
                Err(deprecated) => {
                    return Self::inactive(
                        CalibrationKind::Unavailable,
                        Some(current),
                        Some(deprecated),
                    );
                }
            },
        };
        let (kind, pairs) = if fixed_us.is_some() {
            (CalibrationKind::Fixed, None)
        } else {
            let pairs = std::array::from_fn(|i| {
                let kind = if i < BUSY_PAIRS {
                    Work::Busy
                } else {
                    Work::Sleep
                };
                observe(
                    kind,
                    &mut || read(handle, source == Source::Deprecated),
                    &mut now,
                    &mut sleep,
                )
            });
            (CalibrationKind::Pilot, Some(Box::new(pairs)))
        };
        Self {
            config: CpuConfig {
                thread_id: u64::from(handle),
                source,
                freq_hz,
                epsilon_us: fixed_us.unwrap_or(PILOT_EPSILON_US),
            },
            calibration: Calibration {
                kind,
                thread_ticks_error,
                deprecated_error: None,
                pairs,
            },
        }
    }

    pub(super) fn config(&self) -> CpuConfig {
        self.config
    }

    /// Take one CPU reading after the caller has recorded the wall timestamp.
    pub(super) fn sample(&self) -> Sample {
        #[cfg(target_os = "horizon")]
        {
            use horizon_nx::profiler::{current_thread_handle, read_thread_ticks};
            self.sample_with(current_thread_handle, read_thread_ticks)
        }

        #[cfg(not(target_os = "horizon"))]
        self.sample_with(
            || unreachable!("no NX thread handle on the host"),
            |_, _| unreachable!("no NX CPU counter on the host"),
        )
    }

    fn sample_with(
        &self,
        current_thread: impl FnOnce() -> u32,
        read: impl FnOnce(u32, bool) -> Result<u64, u32>,
    ) -> Sample {
        if self.calibration.kind == CalibrationKind::Disabled {
            return Sample::Disabled;
        }
        let source = self.config.source;
        if source == Source::Unavailable {
            return Sample::Unavailable;
        }
        let handle = current_thread();
        if u64::from(handle) != self.config.thread_id {
            return Sample::ThreadChanged;
        }
        match read(handle, source == Source::Deprecated) {
            Ok(ticks) => Sample::Reading {
                thread_id: self.config.thread_id,
                source,
                ticks,
            },
            Err(_) => Sample::ReadError,
        }
    }

    pub(super) fn calibration(&self) -> &Calibration {
        &self.calibration
    }
}

fn observe(
    kind: Work,
    read: &mut impl FnMut() -> Result<u64, u32>,
    now: &mut impl FnMut() -> u64,
    sleep: &mut impl FnMut(u64),
) -> Observation {
    let requested_us = match kind {
        Work::Busy => BUSY_US,
        Work::Sleep => SLEEP_US,
    };
    let start_us = now();
    let start = read();
    let end_us = match kind {
        Work::Busy => loop {
            let at_us = now();
            if at_us - start_us >= requested_us {
                break at_us;
            }
            std::hint::spin_loop();
        },
        Work::Sleep => {
            sleep(requested_us);
            now()
        }
    };
    let end = read();
    let (delta_ticks, error) = match (start, end) {
        (Ok(a), Ok(b)) if b >= a => (Some(b - a), None),
        (Ok(_), Ok(_)) => (None, Some(ObservationError::CounterRollback)),
        (a, b) => (
            None,
            Some(ObservationError::Read {
                start: a.err(),
                end: b.err(),
            }),
        ),
    };
    Observation {
        kind,
        requested_us,
        wall_us: end_us - start_us,
        delta_ticks,
        error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use horizon_mod_runtime::frame_bench::{
        Boundary,
        cpu::{CpuStatus, pair},
    };
    use std::cell::Cell;

    const HZ: u64 = 19_200_000;
    const HANDLE: u32 = 17;

    fn ticks(us: u64) -> u64 {
        (us * 192).div_ceil(10)
    }

    fn at(at_us: u64, cpu: Sample) -> Boundary {
        Boundary { at_us, cpu }
    }

    fn fixed(read: impl FnMut(u32, bool) -> Result<u64, u32>) -> FrameCpu {
        FrameCpu::prepare_with(
            Some(10),
            HANDLE,
            HZ,
            read,
            || unreachable!(),
            |_| unreachable!(),
        )
    }

    #[test]
    fn choose_once_and_recover() {
        let cpu = fixed(|_, deprecated| Err(if deprecated { 5 } else { 4 }));
        assert!(matches!(
            cpu.sample_with(
                || panic!("no current-thread query"),
                |_, _| { panic!("no reads with either source unavailable") }
            ),
            Sample::Unavailable
        ));
        let calibration = cpu.calibration();
        assert_eq!(calibration.kind, CalibrationKind::Unavailable);
        assert_eq!(calibration.thread_ticks_error, Some(4));
        assert_eq!(calibration.deprecated_error, Some(5));
        assert!(calibration.pairs.is_none());
        assert_eq!(cpu.config().source, Source::Unavailable);
        assert_eq!(cpu.config().freq_hz, 0);
        assert_eq!(cpu.config().epsilon_us, 0);

        let current = FrameCpu::prepare_with(
            Some(42),
            HANDLE,
            HZ,
            |handle, deprecated| {
                assert_eq!(handle, HANDLE);
                assert!(!deprecated);
                Ok(0)
            },
            || panic!("fixed tolerance must not run a pilot"),
            |_| panic!("fixed tolerance must not run a pilot"),
        );
        assert_eq!(current.config().source, Source::ThreadTicks);
        assert_eq!(current.config().epsilon_us, 42);

        let mut probes = Vec::new();
        let cpu = fixed(|handle, deprecated| {
            probes.push((handle, deprecated));
            if deprecated { Ok(0) } else { Err(4) }
        });
        assert_eq!(probes, [(HANDLE, false), (HANDLE, true)]);
        assert_eq!(cpu.config().source, Source::Deprecated);
        assert_eq!(cpu.config().epsilon_us, 10);
        let calibration = cpu.calibration();
        assert_eq!(calibration.kind, CalibrationKind::Fixed);
        assert_eq!(calibration.thread_ticks_error, Some(4));
        assert_eq!(calibration.deprecated_error, None);
        assert!(calibration.pairs.is_none());
        let sample = |result| {
            cpu.sample_with(
                || HANDLE,
                |handle, deprecated| {
                    assert_eq!(handle, HANDLE);
                    assert!(deprecated);
                    result
                },
            )
        };
        let config = cpu.config();
        let base = u64::MAX - 2 * ticks(45_011);
        let a = at(0, sample(Ok(base)));
        let lost = at(1000, sample(Err(4)));
        let b = at(2000, sample(Ok(base + 2 * ticks(1000))));
        let c = at(3000, sample(Ok(base + 3 * ticks(1000))));
        assert_eq!(pair(config, a, lost).status, CpuStatus::ReadError);
        assert_eq!(pair(config, lost, b).status, CpuStatus::ReadError);
        assert_eq!(pair(config, b, c).thread_cpu_us, Some(1000));
        assert_eq!(pair(config, b, at(3000, b.cpu)).thread_cpu_us, Some(0));

        let changed = cpu.sample_with(
            || HANDLE + 1,
            |_, _| panic!("must not read from a different thread"),
        );
        assert_eq!(
            pair(config, b, at(3000, changed)).status,
            CpuStatus::ThreadChanged
        );

        use CpuStatus::{ClampedJitter, OutOfRange};
        let raw_us = [45_000, 45_002, 45_010, 45_011].map(|us| {
            let b = at(u64::MAX, sample(Ok(base + ticks(us))));
            pair(config, a, b).thread_cpu_us.unwrap()
        });
        assert_eq!(raw_us, [45000, 45002, 45010, 45011]);
        let deltas = raw_us.map(|us| pair(config, a, at(45_000, sample(Ok(base + ticks(us))))));
        assert_eq!(
            deltas.map(|d| d.status),
            [CpuStatus::Ok, ClampedJitter, ClampedJitter, OutOfRange]
        );
        assert_eq!(
            deltas.map(|d| d.thread_cpu_us.map(|us| 45_000 - us)),
            [Some(0), Some(0), Some(0), None]
        );
    }

    fn pilot(sleep_cpu_us: u64, fail_at: Option<usize>) -> FrameCpu {
        let wall = Cell::new(0);
        let after_now = Cell::new(false);
        let mut reads = 0;
        let mut sleeps = 0;
        let cpu = FrameCpu::prepare_with(
            None,
            HANDLE,
            HZ,
            |handle, deprecated| {
                assert_eq!(handle, HANDLE);
                assert!(!deprecated);
                let read = reads;
                reads += 1;
                if read == 0 {
                    return Ok(0);
                }
                assert!(after_now.replace(false));
                let pair = (read - 1) / 2;
                let start = ticks(20_000 * pair as u64);
                if fail_at == Some(read) {
                    return Err(123);
                }
                if (read - 1).is_multiple_of(2) {
                    Ok(start)
                } else if pair < 32 {
                    Ok(start + ticks(1000 + [0, 2, 10][pair % 3]))
                } else {
                    Ok(start + ticks(sleep_cpu_us))
                }
            },
            || {
                after_now.set(true);
                wall.set(wall.get() + 1);
                wall.get()
            },
            |us| {
                assert_eq!(us, 10_000);
                assert!(!after_now.get());
                sleeps += 1;
                wall.set(wall.get() + 10_099);
            },
        );
        assert_eq!(reads, 1 + 2 * 36);
        assert_eq!(sleeps, 4);
        cpu
    }

    fn raw_us(cpu: &FrameCpu, observation: &Observation) -> Option<u64> {
        let config = cpu.config();
        let reading = |ticks| Sample::Reading {
            thread_id: config.thread_id,
            source: config.source,
            ticks,
        };
        pair(
            config,
            at(0, reading(0)),
            at(u64::MAX, reading(observation.delta_ticks?)),
        )
        .thread_cpu_us
    }

    #[test]
    fn busy_and_sleep_are_separate() {
        let cpu = pilot(100, None);
        assert_eq!(cpu.calibration().kind, CalibrationKind::Pilot);
        let pairs = cpu.calibration().pairs.as_ref().unwrap();
        assert_eq!(cpu.config().epsilon_us, 10);
        assert_eq!(cpu.config().freq_hz, HZ);
        let busy = &pairs[..32];
        assert!(busy.iter().all(|p| p.kind == Work::Busy
            && p.requested_us == 1000
            && p.wall_us == 1000
            && p.error.is_none()));
        assert_eq!(
            busy.iter()
                .filter_map(|p| raw_us(&cpu, p).map(|us| us.saturating_sub(p.wall_us)))
                .max(),
            Some(10)
        );
        for p in &pairs[32..] {
            assert_eq!(
                (p.kind, p.requested_us, p.wall_us),
                (Work::Sleep, 10_000, 10_100)
            );
            assert_eq!(
                p.wall_us.checked_sub(raw_us(&cpu, p).unwrap()),
                Some(10_000)
            );
            assert!(p.error.is_none());
        }

        let cpu = pilot(10_100, Some(2));
        assert_eq!(cpu.calibration().kind, CalibrationKind::Pilot);
        let pairs = cpu.calibration().pairs.as_ref().unwrap();
        assert_eq!(
            pairs[0].error,
            Some(ObservationError::Read {
                start: None,
                end: Some(123)
            })
        );
        assert_eq!(pairs[0].delta_ticks, None);
        assert!(pairs[1].error.is_none());
        assert!(
            pairs[32..]
                .iter()
                .all(|p| Some(p.wall_us) == raw_us(&cpu, p))
        );
    }

    #[test]
    #[cfg(not(target_os = "horizon"))]
    fn host_does_not_substitute_wall_time() {
        let disabled = FrameCpu::prepare(Mode::Performance, None);
        assert!(matches!(disabled.sample(), Sample::Disabled));
        assert_eq!(disabled.calibration().kind, CalibrationKind::Disabled);
        let unavailable = FrameCpu::prepare(Mode::Diagnostics, Some(42));
        assert!(matches!(unavailable.sample(), Sample::Unavailable));
        assert_eq!(unavailable.calibration().kind, CalibrationKind::Unavailable);
        assert_eq!(unavailable.calibration().thread_ticks_error, None);
        assert_eq!(unavailable.calibration().deprecated_error, None);
        assert_eq!(unavailable.config().freq_hz, 0);
    }
}
