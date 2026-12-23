"""Cross-language frame trace checks, using synthetic data only."""

import csv
from pathlib import Path
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
SAMPLE = ROOT / "crates/horizon-mod-runtime/tests/data/nx-frame-v1.csv"
sys.path.insert(0, str(ROOT / "tools"))
try:
    from nx_frames import read_trace
    from nx_frame_timing import breakdown
finally:
    sys.path.pop(0)


def read(path):
    return read_trace(path, run_id="sample_1", manifest_sha256="ab" * 32)


def sample():
    with SAMPLE.open() as stream:
        return list(csv.reader(stream))


def load(rows):
    with tempfile.TemporaryDirectory() as tmp:
        path = Path(tmp) / "trace.csv"
        with path.open("w", newline="") as stream:
            csv.writer(stream, lineterminator="\n").writerows(rows)
        return read(path)


def synthetic(walls, spans=(), mode="frames"):
    header, *_, end = sample()
    n = len(walls)
    header[3] = mode
    header[6:8] = [0, sum(walls)]
    header[10:12] = [1_000_000, 10]
    frames, gpus = [], []
    start = 0
    for i, wall in enumerate(walls):
        frame = ["frame", i, start, start + wall, "drawn", 0, 0, 0, "ok", ""]
        if mode == "performance":
            header[9:13] = ["disabled", "", "", "disabled"]
            frame[7:9] = ["", "disabled"]
        else:
            gpus.append(["gpu", i, "frame_total", "", "", "unsupported", ""])
        frames.append(frame)
        start += wall
    main = sum(s[1] == "main" for s in spans)
    counts = [n, main, len(spans) - main, len(gpus), 0]
    header[13:18] = counts
    end[2:7] = [start, n, len(spans), len(gpus), 0]
    end[12:17] = counts
    return [header, *frames, *spans, *gpus, end]


class Reader(unittest.TestCase):
    def assert_invalid(self, rows, code):
        trace = load(rows)
        self.assertFalse(trace.complete)
        self.assertFalse(trace.comparable)
        self.assertIn(code, {i.code for i in trace.issues}, trace.issues)
        self.assertTrue(all(i.line > 0 for i in trace.issues))
        return trace

    def test_shared_trace(self):
        for trace in [read(SAMPLE), load(sample()[:1] + sample()[-2:0:-1] + sample()[-1:])]:
            self.assertTrue(trace.complete, trace.issues)
            self.assertEqual(len(trace.spans), 6)
            self.assertEqual(trace.spans[4].parent_id, 3)
            self.assertEqual([f.thread_cpu_raw_us for f in trace.frames], [8, 12])
            self.assertEqual([f.off_cpu_us for f in trace.frames], [2, 0])
            self.assertEqual([f.gpu_us for f in trace.frames], [7, 4])
            self.assertEqual(trace.checks[0].population, 100)

    def test_main_phase_codes(self):
        for phase in [*range(15, 20), *range(21, 39), *range(40, 48)]:
            with self.subTest(phase=phase):
                trace = load(synthetic([2], [span(1, phase, 0, 2)]))
                self.assertTrue(trace.complete, trace.issues)
                self.assertEqual(breakdown(trace).frames[0].phase_us, {phase: 2})
                self.assert_invalid(synthetic([2], [span(1, phase, 0, 2, lane="server")]), "phase_lane")
        self.assert_invalid(synthetic([2], [span(1, 20, 0, 2)]), "phase_lane")

    def test_idle_only_wraps_the_main_thread(self):
        idle = span(1, 5, 0, 5)
        trace = load(synthetic([5], [idle]))
        self.assertTrue(trace.complete, trace.issues)
        frame = breakdown(trace).frames[0]
        self.assertEqual(frame.phase_us, {})
        self.assertEqual(frame.unattributed_us, 5)
        self.assert_invalid(synthetic([5], [span(1, 5, 0, 5, lane="server")]), "phase_lane")

    def test_broken_trace(self):
        cases = [
            (0, 1, "nx-frame-v2", "version"), (0, 2, "foreign", "run_id"),
            (0, 18, "cd" * 32, "manifest"), (0, 14, "4", "capacity"),
            (0, 7, "21", "window"), (0, 3, "other", "mode"),
            (1, 5, "-1", "integer"), (1, 5, 2**32, "integer"),
            (2, 2, "1011", "frame_boundary"), (2, 1, "0", "duplicate_frame"),
            (2, 1, "3", "frame_id"), (3, 4, "39", "phase"),
            (4, 3, "2", "cycle"), (3, 3, "2", "cycle"),
            (4, 3, "6", "parent_lane"), (4, 3, "99", "missing_parent"),
            (4, 6, "1011", "outside_parent"), (5, 5, "1007", "overlap"),
            (5, 7, "1", "clipped_start"), (5, 8, "1", "clipped_end"),
            (5, 9, "1", "start_frame"), (8, 9, "0", "start_frame"),
            (8, 2, "1", "duplicate_span"), (9, 1, "3", "gpu_key"),
            (9, 2, "pass", "gpu_pass"), (10, 1, "0", "duplicate_gpu"),
            (9, 5, "busy", "gpu_value"), (9, 4, "", "gpu_value"),
            (11, 3, "NaN", "pose"), (-1, 3, "5", "counts"),
            (-1, 7, "1", "loss"), (-1, 12, "0", "peaks"),
            (-1, 17, "overflow", "overflow"), (-1, 1, "other", "run_id"),
        ]
        for row, col, value, code in cases:
            with self.subTest(row=row, col=col, code=code):
                rows = sample()
                rows[row][col] = value
                trace = self.assert_invalid(rows, code)
                self.assertGreaterEqual(len(trace.frames), 1)
        self.assert_invalid(sample()[:-1], "missing_end")
        rows = sample()
        rows[1].pop()
        self.assertIn(("fields", 2), [(i.code, i.line) for i in self.assert_invalid(rows, "fields").issues])
        rows = sample()
        rows.pop(10)
        self.assert_invalid(rows, "missing_gpu")
        rows = sample()
        rows.insert(4, rows[0])
        self.assert_invalid(rows, "duplicate_run")
        rows = sample()
        rows.append(rows[-1])
        self.assert_invalid(rows, "duplicate_end")

    def test_cpu_unavailable(self):
        rows = sample()
        rows[0][9:12] = ["unavailable", "", ""]
        for frame in rows[1:3]:
            frame[7:] = ["", "unavailable", ""]
        for mode in ("frames", "diagnostics"):
            rows[0][3] = mode
            trace = load(rows)
            self.assertTrue(trace.complete, trace.issues)
            run = trace.run
            self.assertEqual((run.cpu_source, run.freq_hz, run.epsilon_us), ("unavailable", None, None))
            for f in trace.frames:
                self.assertEqual((f.cpu_status, f.thread_cpu_us, f.delta_ticks, f.off_cpu_us),
                                 ("unavailable", None, None, None))
            stats = breakdown(trace)
            self.assertEqual((stats.all_frames.cpu_valid, stats.long.cpu_valid), (0, 0))
        for row, col, value, code in [
            (0, 10, 0, "cpu_config"), (0, 11, 0, "cpu_config"),
            (1, 7, 0, "cpu_value"), (2, 9, 0, "cpu_value"),
            (2, 8, "read_error", "cpu_value"), (2, 8, "disabled", "cpu_value"),
        ]:
            changed = [r[:] for r in rows]
            changed[row][col] = value
            self.assert_invalid(changed, code)
        rows[0] = sample()[0]
        self.assert_invalid(rows, "cpu_value")
        rows = synthetic([10], mode="performance")
        rows[1][8] = "unavailable"
        self.assert_invalid(rows, "cpu_value")
        rows[0][9] = "unavailable"
        self.assert_invalid(rows, "performance_details")

    def test_cpu_table(self):
        for raw, status, value, off in [
            (0, "ok", 0, 45000), (45000, "ok", 45000, 0),
            (45002, "clamped_jitter", 45000, 0), (45010, "clamped_jitter", 45000, 0),
            (45011, "out_of_range", None, None),
        ]:
            rows = synthetic([45000])
            rows[1][7:] = [value, status, raw if raw > 45000 else ""]
            t = load(rows)
            self.assertTrue(t.complete, t.issues)
            f = t.frames[0]
            self.assertEqual((f.thread_cpu_raw_us, f.thread_cpu_us, f.off_cpu_us), (raw, value, off))
        for status in ("read_error", "thread_changed", "source_changed", "rollback"):
            rows = synthetic([10])
            rows[1][7:] = ["", status, ""]
            t = load(rows)
            self.assertTrue(t.complete)
            self.assertIsNone(t.frames[0].off_cpu_us)
        for col, value in [(7, 11), (8, "ok"), (8, "read_error"), (9, 345), (9, "")]:
            rows = sample()
            rows[2][col] = value
            self.assert_invalid(rows, "cpu_value")
        for col, value in [(10, 0), (10, ""), (11, "")]:
            rows = sample()
            rows[0][col] = value
            self.assert_invalid(rows, "cpu_config")

    def test_cpu_errors_must_share_a_boundary(self):
        for status in ("read_error", "thread_changed", "source_changed"):
            rows = synthetic([10, 20, 10])
            rows[2][7:] = ["", status, ""]
            t = self.assert_invalid(rows, "cpu_boundary")
            self.assertIn(("cpu_boundary", 3), [(i.code, i.line) for i in t.issues])
            rows[1][7:] = ["", status, ""]
            self.assertTrue(load(rows).complete)
        rows = synthetic([10] * 5)
        for i, status in [(2, "read_error"), (3, "read_error"), (4, "thread_changed")]:
            rows[i][7:] = ["", status, ""]
        self.assertTrue(load(rows).complete)
        rows[3][8] = "thread_changed"
        self.assert_invalid(rows, "cpu_boundary")
        for value, status, ticks in [("", "rollback", ""), ("", "out_of_range", 31),
                                     (20, "clamped_jitter", 21)]:
            rows = synthetic([10, 20, 10])
            rows[2][7:] = [value, status, ticks]
            self.assertTrue(load(rows).complete)

    def test_gpu_and_exclusions(self):
        for status, value in [("ok", 0), ("busy", None), ("pending_at_close", None)]:
            rows = sample()
            rows[9][4:6] = [value, status]
            t = load(rows)
            self.assertTrue(t.complete, t.issues)
            self.assertEqual((t.frames[0].gpu_status, t.frames[0].gpu_us), (status, value))
        for col, value in [(4, "skipped"), (6, 32)]:
            rows = synthetic([10, 20], mode="performance")
            rows[1][col] = value
            t = load(rows)
            self.assertTrue(t.complete)
            self.assertEqual(len(t.frames), 2)
            self.assertFalse(t.comparable)
        rows = synthetic([10], mode="performance")
        self.assertTrue(load(rows).comparable)
        rows.insert(2, sample()[9])
        self.assert_invalid(rows, "performance_details")

    def test_zero_window_can_be_inspected_but_not_compared(self):
        t = load(synthetic([0, 0], mode="performance"))
        self.assertTrue(t.complete)
        self.assertFalse(t.comparable)
        self.assertTrue(load(synthetic([0, 1], mode="performance")).comparable)

    def test_snapshots(self):
        rows = sample()
        rows[0][3] = "diagnostics"
        rows[4][4] = "14"
        rows[11] = ["check", "snapshot", 1001, *([""] * 8), 0, "memory", 2, 1, "ok"]
        t = load(rows)
        self.assertTrue(t.complete, t.issues)
        rows[11][13] = 3
        self.assert_invalid(rows, "snapshot_span")
        rows[0][3] = "frames"
        self.assert_invalid(rows, "snapshot_mode")

    def test_partial_file_preserves_first_records(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "truncated.csv"
            path.write_bytes(SAMPLE.read_bytes()[:-1])
            t = read(path)
            self.assertFalse(t.complete)
            self.assertEqual(len(t.frames), 2)
            self.assertIn(("encoding", 13), [(i.code, i.line) for i in t.issues])
        rows = synthetic([10, 5], mode="performance")
        rows[0][7] = rows[-1][2] = 20
        rows[-1][7] = 1
        rows[-1][-1] = "overflow"
        t = self.assert_invalid(rows, "overflow")
        self.assertEqual([f.end_us for f in t.frames], [10, 15])
        self.assertEqual(t.end.losses[0], 1)
        rows = sample()
        rows[8][2] = "1"
        t = self.assert_invalid(rows, "duplicate_span")
        self.assertEqual(t.spans[1].lane, "main")
        rows = synthetic([10], mode="performance")
        rows[1][7] = 0
        self.assert_invalid(rows, "cpu_value")


def span(key, phase, start, end, parent="", lane="main"):
    return ["span", lane, key, parent, phase, start, end, 0, 0, "", "", "", "", ""]


class Timing(unittest.TestCase):
    def test_two_frames_end_to_end(self):
        result = breakdown(read(SAMPLE))
        first, second = result.frames
        self.assertEqual([f.wall_us for f in result.frames], [10, 10])
        self.assertEqual([f.self_us[3] for f in result.frames], [1, 1])
        self.assertEqual([f.self_us[4] for f in result.frames], [1, 2])
        self.assertEqual([f.unattributed_us for f in result.frames], [5, 3])
        self.assertEqual([f.server_us for f in result.frames], [10, 2])
        self.assertEqual([f.server_starts for f in result.frames], [0, 0])
        self.assertEqual([(g.start_us, g.end_us, g.before, g.after) for f in result.frames for g in f.gaps],
                         [(1000, 1001, None, 10), (1004, 1008, 10, 11),
                          (1013, 1015, 11, 13), (1019, 1020, 13, None)])
        self.assertEqual([sum(f.phase_us.values()) for f in result.frames], [5, 7])
        self.assertEqual(result.span_count, 6)
        self.assertEqual(result.covered_us, 12)
        self.assertEqual(result.wall_us, 20)
        self.assertFalse(result.coverage_ok)
        self.assertEqual(first.parts[3].key, ("sample_1", 0, 3))
        self.assertTrue(first.parts[3].continues)
        self.assertTrue(second.parts[3].continued)
        self.assertEqual([f.parts[3].total_us for f in result.frames], [2, 3])
        with self.assertRaises(ValueError):
            breakdown(load(sample()[:-1]))

    def test_component_crosses_boundary(self):
        parent, child = 1, 2
        hud = span(parent, 11, 8, 13)
        call = span(child, 12, 9, 12, parent)
        frames = breakdown(load(synthetic([10, 10], [hud, call]))).frames
        self.assertEqual([f.self_us[parent] for f in frames], [1, 1])
        self.assertEqual([f.self_us[child] for f in frames], [1, 2])
        without = breakdown(load(synthetic([10, 10], [hud]))).frames
        self.assertEqual([f.self_us[parent] for f in without], [2, 3])
        self.assertEqual([f.gaps for f in frames], [f.gaps for f in without])
        for f in frames + without:
            self.assertEqual(sum(f.phase_us.values()) + f.unattributed_us, f.wall_us)

    def test_accounting_invariants(self):
        for start in range(6):
            for stop in range(start + 1, 7):
                for left in range(start, stop):
                    for right in range(left + 1, stop + 1):
                        for child in (4, 11, 12):
                            spans = [span(1, 11, start, stop), span(2, child, left, right, 1)]
                            result = breakdown(load(synthetic([3, 3], spans)))
                            for i, f in enumerate(result.frames):
                                # Independent oracle: charge the deepest active leaf each microsecond.
                                ids = [2 if left <= t < right else 1 if start <= t < stop else 0
                                       for t in range(3 * i, 3 * i + 3)]
                                self.assertEqual(f.self_us.get(1, 0), ids.count(1))
                                self.assertEqual(f.self_us.get(2, 0), 0 if child == 4 else ids.count(2))
                                gaps = ids.count(0) + (ids.count(2) if child == 4 else 0)
                                self.assertEqual(f.unattributed_us, gaps)
                                self.assertEqual(sum(f.phase_us.values()) + gaps, 3)
                                if child == 11:
                                    self.assertEqual(f.phase_us.get(11, 0), 3 - gaps)

    def test_server_and_gpu_do_not_fill_main_gaps(self):
        main = [span(1, 10, 0, 2), span(2, 13, 2, 3)]
        rows = synthetic([4, 4, 4], main + [span(3, 20, 1, 11, lane="server")])
        rows[-2][4:6] = [9, "ok"]
        with_server = breakdown(load(rows)).frames
        without = breakdown(load(synthetic([4, 4, 4], main))).frames
        self.assertEqual([f.server_us for f in with_server], [3, 4, 3])
        self.assertEqual([f.server_starts for f in with_server], [1, 0, 0])
        self.assertEqual([f.unattributed_us for f in with_server], [1, 4, 4])
        self.assertEqual([(f.phase_us, f.gaps) for f in with_server], [(f.phase_us, f.gaps) for f in without])

    def test_quality(self):
        spans = [span(1, 10, 0, 2080)]
        result = breakdown(load(synthetic([100] * 19 + [200], spans)))
        self.assertEqual(result.p95_us, 100)
        self.assertEqual(result.long.count, 20)
        self.assertTrue(result.coverage_ok)
        rows = synthetic([100] * 19 + [200, 200], spans + [span(2, 10, 2100, 2280)])
        rows[1][7:] = [100, "clamped_jitter", 101]
        rows[20][7:] = [200, "clamped_jitter", 201]
        rows[21][7:] = ["", "read_error", ""]
        result = breakdown(load(rows))
        self.assertEqual(result.p95_us, 200)
        self.assertEqual((result.covered_us, result.wall_us), (2260, 2300))
        self.assertTrue(result.all_frames.coverage_ok)
        self.assertEqual(result.long.coverage, 0.9)
        self.assertFalse(result.coverage_ok)
        self.assertEqual((result.all_frames.cpu_valid, result.all_frames.clamped_jitter), (20, 2))
        self.assertEqual((result.long.cpu_valid, result.long.clamped_jitter), (1, 1))
        self.assertEqual(result.long.missing_cpu, [20])
        self.assertFalse(result.long.cpu_complete)
        self.assertEqual([f.id for f in result.frames if f.coverage_warning], [19, 20])
        exact = breakdown(load(synthetic([20], [span(1, 10, 0, 19)])))
        self.assertTrue(exact.coverage_ok)
        self.assertFalse(exact.frames[0].coverage_warning)

    def test_undefined_coverage(self):
        light = breakdown(load(synthetic([10], mode="performance")))
        self.assertIsNone(light.covered_us)
        self.assertIsNone(light.frames[0].self_us)
        self.assertIsNone(light.frames[0].gaps)
        self.assertIsNone(light.long.cpu_valid)
        self.assertIsNone(light.coverage_ok)
        empty = breakdown(load(synthetic([0, 0])))
        self.assertIsNone(empty.all_frames.coverage)
        self.assertIsNone(empty.coverage_ok)
        self.assertEqual(empty.wall_us, 0)
