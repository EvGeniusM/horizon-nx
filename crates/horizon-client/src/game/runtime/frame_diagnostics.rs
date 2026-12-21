// game-module-cfg: any(test, target_os = "horizon")
//! Memory checks for the two fixed diagnostic slots, relative to T[0].
use horizon_mod_runtime::frame_bench::{Mode, live, spans::Phase, wire::Check};
use serde_json::Value;
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Status {
    Missed,
    Failed,
    ZeroUs,
    Ok,
}

#[derive(Clone, Copy)]
pub(super) struct Snapshot {
    pub ordinal: u32,
    pub status: Status,
    pub at_us: Option<u64>,
    pub end_us: Option<u64>,
    pub span_id: Option<u64>,
}

pub(super) type SnapshotSummary = Option<[Snapshot; 2]>;

pub(super) struct Snapshots {
    start_us: u64,
    last_slot: u64,
    summary: SnapshotSummary,
}

impl Snapshots {
    pub(super) fn new(mode: Mode, smoke: bool, start_us: u64) -> Self {
        let summary = (mode == Mode::Diagnostics && !smoke).then(|| {
            [1, 2].map(|ordinal| Snapshot {
                ordinal,
                status: Status::Missed,
                at_us: None,
                end_us: None,
                span_id: None,
            })
        });
        Self {
            start_us,
            last_slot: 0,
            summary,
        }
    }

    /// The entry timestamp of poll_control decides eligibility. Skipped slots
    /// stay missed, even with a final frame extending beyond the target.
    pub(super) fn due(&mut self, now_us: u64) -> Option<u32> {
        let slots = self.summary.as_mut()?;
        let slot = now_us.checked_sub(self.start_us)? / 10_000_000;
        if slot <= self.last_slot {
            return None;
        }
        self.last_slot = slot;
        let snapshot = slots.get_mut(usize::try_from(slot - 1).ok()?)?;
        snapshot.status = Status::Failed;
        Some(snapshot.ordinal)
    }

    pub(super) fn poll(&mut self, now_us: u64, game: &super::Game<'_>) -> Option<Check> {
        let ordinal = self.due(now_us)?;
        self.collect_with(ordinal, || game.memory_value(), Instant::now)
    }

    fn collect_with(
        &mut self,
        ordinal: u32,
        collect: impl FnOnce() -> Value,
        mut now: impl FnMut() -> Instant,
    ) -> Option<Check> {
        let record = &mut self.summary.as_mut()?[ordinal as usize - 1];
        let scope = live::scope_with(Phase::MemorySnapshot, &mut now);
        let ok = {
            let value = collect();
            let rows = super::memory::flatten_report(&value);
            !value.is_null() && !rows.is_empty()
        };
        let result = scope.finish_recorded_with(now)?;
        record.at_us = Some(result.start_us);
        record.end_us = Some(result.end_us);
        if result.start_us == result.end_us {
            record.status = Status::ZeroUs;
            return None;
        }
        let span_id = result.span_id?;
        record.span_id = Some(span_id);
        if ok {
            record.status = Status::Ok;
        }
        Some(Check::Snapshot {
            at_us: result.start_us,
            span_id,
            ordinal,
            ok,
        })
    }

    pub(super) fn finish(&self) -> SnapshotSummary {
        self.summary
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use horizon_mod_runtime::frame_bench::{
        gpu::RunId,
        spans::{Edge, Lane, Limits, Track},
    };
    use serde_json::json;
    use std::time::Duration;

    const OPEN: u64 = 123_456;

    fn run(
        mode: Mode,
        smoke: bool,
        controls: &[u64],
        mut collect: impl FnMut() -> Value,
        (delay, cost): (u64, u64),
    ) -> (SnapshotSummary, Vec<Check>) {
        let run = RunId::new("memory").unwrap();
        let origin = Instant::now();
        let limits = Limits {
            spans: 8,
            depth: 2,
            transition: 0,
        };
        live::arm(run, origin, Track::new(Lane::Main, limits)).unwrap();
        live::edge(run, Edge::Open, OPEN).unwrap();
        let mut snapshots = Snapshots::new(mode, smoke, OPEN);
        let mut checks = vec![];
        for &t in controls {
            let control =
                live::scope_with(Phase::Control, || origin + Duration::from_micros(OPEN + t));
            let at = control.start_us().unwrap();
            let mut end = at;
            if let Some(ordinal) = snapshots.due(at) {
                end += delay + cost;
                let mut times = [t + delay, t + delay + cost].into_iter();
                if let Some(check) = snapshots.collect_with(ordinal, &mut collect, || {
                    origin + Duration::from_micros(OPEN + times.next().unwrap())
                }) {
                    checks.push(check);
                }
            }
            control.finish_with(|| origin + Duration::from_micros(end));
        }
        live::edge(run, Edge::Close, OPEN + 32_000_000).unwrap();
        let track = live::take(run).unwrap();
        let memory: Vec<_> = track
            .spans()
            .filter(|s| s.meta.phase == Phase::MemorySnapshot)
            .collect();
        assert_eq!(memory.len(), checks.len());
        for (span, check) in memory.iter().zip(&checks) {
            assert!(
                track
                    .spans()
                    .any(|parent| Some(parent.meta.id) == span.parent_id
                        && parent.meta.phase == Phase::Control)
            );
            let Check::Snapshot { at_us, span_id, .. } = check else {
                panic!()
            };
            assert_eq!(span.meta.phase, Phase::MemorySnapshot);
            assert_eq!((span.start_us, span.meta.id), (*at_us, *span_id));
        }
        (snapshots.finish(), checks)
    }

    #[test]
    fn first_control_in_each_slot() {
        let schedule = |times: &[u64]| {
            let (summary, checks) = run(
                Mode::Diagnostics,
                false,
                times,
                || json!({"heap": 2}),
                (0, 1),
            );
            let mut ids = vec![];
            for check in checks {
                let Check::Snapshot {
                    ordinal,
                    at_us,
                    ok: true,
                    ..
                } = check
                else {
                    panic!()
                };
                let record = summary.unwrap()[ordinal as usize - 1];
                assert_eq!(
                    (record.ordinal, record.at_us, record.status),
                    (ordinal, Some(at_us), Status::Ok)
                );
                ids.push(ordinal);
            }
            ids
        };
        assert_eq!(
            schedule(&[9_999_999, 10_000_000, 10_000_001, 20_001_000]),
            [1, 2]
        );
        assert_eq!(schedule(&[21_000_000, 31_000_000]), [2]);
        assert!(schedule(&[30_000_000]).is_empty());
        for (mode, smoke) in [
            (Mode::Diagnostics, true),
            (Mode::Frames, false),
            (Mode::Performance, false),
        ] {
            let (summary, _) = run(
                mode,
                smoke,
                &[11_000_000, 25_000_000, 31_000_000],
                || panic!(),
                (0, 0),
            );
            assert!(summary.is_none());
        }
    }

    #[test]
    fn lost_row_never_has_a_check_reference() {
        let run = RunId::new("full").unwrap();
        let origin = Instant::now();
        let limits = Limits {
            spans: 0,
            depth: 1,
            transition: 0,
        };
        live::arm(run, origin, Track::new(Lane::Main, limits)).unwrap();
        live::edge(run, Edge::Open, OPEN).unwrap();
        let mut snapshots = Snapshots::new(Mode::Diagnostics, false, OPEN);
        let start = OPEN + 10_000_000;
        let ordinal = snapshots.due(start).unwrap();
        let mut times = [start, start + 1].into_iter();
        let check = snapshots.collect_with(
            ordinal,
            || json!({"heap": 2}),
            || origin + Duration::from_micros(times.next().unwrap()),
        );
        assert!(check.is_none());
        let lost = snapshots.finish().unwrap()[0];
        assert_eq!((lost.status, lost.span_id), (Status::Failed, None));
        assert_eq!((lost.at_us, lost.end_us), (Some(start), Some(start + 1)));
        assert_eq!(live::take(run).unwrap().lost(), 1);
    }

    #[test]
    fn failures_short_calls_and_missed_slots() {
        for value in [Value::Null, json!({})] {
            let (summary, checks) = run(
                Mode::Diagnostics,
                false,
                &[21_000_000, 31_000_000],
                || value.clone(),
                (1, 2),
            );
            let [missed, failed] = summary.unwrap();
            assert_eq!(
                (missed.status, missed.at_us, missed.span_id),
                (Status::Missed, None, None)
            );
            assert_eq!(
                (failed.status, failed.at_us),
                (Status::Failed, Some(OPEN + 21_000_001))
            );
            assert!(matches!(
                checks.as_slice(),
                [Check::Snapshot {
                    ordinal: 2,
                    ok: false,
                    ..
                }]
            ));
        }
        let (summary, checks) = run(
            Mode::Diagnostics,
            false,
            &[10_000_000],
            || json!({"heap": 3}),
            (1, 0),
        );
        let zero = summary.unwrap()[0];
        assert!(checks.is_empty());
        assert_eq!((zero.status, zero.span_id), (Status::ZeroUs, None));
        assert_eq!(zero.at_us, Some(OPEN + 10_000_001));
        assert_eq!(zero.at_us, zero.end_us);
    }
}
