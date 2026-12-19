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

    def test_broken_trace(self):
        cases = [
            (0, 1, "nx-frame-v2", "version"), (0, 2, "foreign", "run_id"),
            (0, 18, "cd" * 32, "manifest"), (0, 14, "4", "capacity"),
            (0, 7, "21", "window"), (0, 3, "other", "mode"),
            (1, 5, "-1", "integer"), (1, 5, 2**32, "integer"),
            (2, 2, "1011", "frame_boundary"), (2, 1, "0", "duplicate_frame"),
            (2, 1, "3", "frame_id"), (3, 4, "19", "phase"),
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
