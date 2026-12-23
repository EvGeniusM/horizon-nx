"""Effects come from predeclared pairs and fresh evidence, never report files."""

from contextlib import redirect_stderr
import io
import json
import sys
import unittest

from test_nx_frame_series import SeriesFixture, TOOLS, series, write

sys.path.insert(0, str(TOOLS))
try:
    import nx_frame_compare as compare
finally:
    sys.path.pop(0)


def pairs(deltas, count=97):
    def run(p95, n):
        return dict(p95_us=p95, frames=n, duration_us=30_000_000)

    return [dict(left=run(20_000, 100*i), right=run(20_000+d, count*i))
            for i, d in enumerate(deltas, 1)]


class Effects(unittest.TestCase):
    def test_direction_and_spread(self):
        for values, median, spread, direction, positive, negative, unstable in (
            ((6, 10, 17), 10, 11, "increase", 3, 0, True),
            ((2, 3, 4), 3, 2, "increase", 2, 0, False),
            ((-1, 10, 11), 10, 12, "mixed", 2, 0, True),
            ((0, 3, 4), 3, 4, "mixed", 2, 0, True),
            ((-3, -4, -5), -4, 2, "decrease", 0, 3, False),
        ):
            with self.subTest(values=values):
                summary = compare.summarize("atlas", pairs([v*1000 for v in values]))
                self.assertEqual(summary["median_us"], median*1000)
                self.assertEqual(summary["spread_us"], spread*1000)
                self.assertEqual(summary["direction"], direction)
                self.assertEqual(summary["positive_count"], positive)
                self.assertEqual(summary["negative_count"], negative)
                self.assertEqual(summary["unstable"], unstable)
                self.assertEqual(summary["reproducible"], max(positive, negative) == 3)
                self.assertIsNone(summary["budget_passed"])

    def test_budget(self):
        for deltas, count, ok in (((1, 1000, 5000), 97, True),
                                  ((1, 1001, 5000), 100, False),
                                  ((1, 2, 3), 96, False)):
            s = compare.summarize("frames", pairs(deltas, count))
            self.assertEqual(s["budget_passed"], ok)
            self.assertEqual(s["median_loss_pct"], 100-count)
        self.assertIsNone(compare.summarize("memory", pairs([9000]*3))["budget_passed"])


class Comparison(SeriesFixture, unittest.TestCase):
    def test_reversed_order_and_independent_series(self):
        frames = self.trial("frames")
        atlas = self.trial("atlas")
        data = compare.compare_all([frames, atlas])
        self.assertFalse(data["delivery_complete"])
        self.assertEqual(data["missing"], ["memory"])
        f, a = data["series"]
        self.assertTrue(f["valid"], f["errors"])
        self.assertFalse(f["summary"]["budget_passed"])
        self.assertEqual([p["order"] for p in f["pairs"]], ["PF", "FP", "PF"])
        self.assertEqual([p["delta_us"] for p in f["pairs"]], [29_980_000]*3)
        self.assertEqual(a["summary"]["median_us"], 0)
        self.assertEqual(sum(r["reason"] == "pilot" for s in (f, a) for r in s["excluded"]), 3)
        write(frames / "summary.json", {"fps": 500})
        self.assertEqual(compare.compare_all([frames, atlas]), data)
        path = series.load_series(frames)[3].result / "frames-v1.csv"
        path.write_text("changed")
        f, a = compare.compare_all([frames, atlas])["series"]
        self.assertIsNone(f["complete"])
        self.assertIsNone(f["qualification"])
        self.assertIs(f["valid"], False)
        self.assertIn("position 4", str(f["errors"]))
        self.assertTrue(a["valid"], a["errors"])

    def test_interrupted_pair(self):
        folder = self.trial("atlas", 5)
        broken = compare.compare_series(folder)
        self.assertIs(broken["complete"], False)
        self.assertIsNotNone(broken["qualification"])
        self.assertIs(broken["valid"], False)
        self.assertIsNone(broken["summary"])
        self.assertEqual(broken["pairs"][2]["left"]["fps"], 50)
        self.assertIsNone(broken["pairs"][2]["right"])
        before, _, _ = self.launch("P")
        series.reserve(folder, before)
        series.reject(folder, "interrupted", write(self.root / "after.json", dict(ids=self.ids)))
        failed = compare.compare_series(folder)
        self.assertEqual(len(failed["pairs"]), 2)
        self.assertEqual([r["reason"] for r in failed["excluded"][-2:]], ["superseded", "interrupted"])

    def test_series_recheck(self):
        folder = self.trial("memory")
        slot = series.load_series(folder)[2]
        entry = folder / "journal/000005.json"
        original = series.read_object(entry)
        self.assertTrue(compare.compare_series(folder)["valid"])
        host = slot.result / "logs/frame-host-v1.jsonl"
        for path, changes in (
            (host, dict(input="unavailable")), (host, dict(snapshots=[])),
            (slot.result / "bench.json", dict(smoke=True)),
            (slot.result / "bench.json", dict(frame_requirements=None)),
            (slot.result / "bench.json", dict(build={})),
            (slot.result / "bench.json", dict(variant="A")),
            (self.root / original["observation_path"], dict(mhz=["?", "?", "?"])),
        ):
            with self.subTest(changes=changes):
                backup = path.read_bytes()
                write(path, series.read_object(path) | changes)
                # Re-sign the inventory so that the reader must check the actual evidence.
                record = original | series.result_hashes(slot.result)
                record["observation_sha256"] = series.digest(self.root / original["observation_path"])
                record.pop("checksum")
                write(entry, dict(record, checksum=series.fingerprint(record)))
                result = compare.compare_series(folder)
                self.assertFalse(result["valid"])
                self.assertIsNone(result["summary"])
                self.assertTrue(result["errors"])
                self.assertNotIn(str(self.root), json.dumps(result))
                path.write_bytes(backup)
                write(entry, original)
        write(entry, dict(original, position=4))
        self.assertFalse(compare.compare_series(folder)["valid"])

    def test_cross_series_reuse(self):
        atlas = self.trial("atlas")
        frames = self.trial("frames", 0)
        previous = series.load_series(atlas)[1]
        series.reserve(frames, self.root / previous.record["before_path"])
        result = series.bind(frames, previous.result, self.root / previous.record["observation_path"])
        self.assertEqual(result["status"], "accepted")
        a, b = compare.compare_all([atlas, frames])["series"]
        for item in (a, b):
            self.assertFalse(item["valid"])
            self.assertIn("capture", str(item["errors"]))
            self.assertIn("trace", str(item["errors"]))

    def test_journal_requires_result_hashes(self):
        folder = self.trial("atlas")
        entry = folder / "journal/000003.json"
        record = series.read_object(entry)
        for key in ("inventory_sha256", "manifest_sha256", "checksum"):
            record.pop(key)
        write(entry, dict(record, checksum=series.fingerprint(record)))
        self.assertFalse(compare.compare_series(folder)["valid"])

    def test_output_is_new_and_outside_inputs(self):
        folder = self.trial("memory")
        output = self.root / "output"
        self.assertEqual(compare.main([str(folder), "--out", str(output)]), 0)
        data = (output / "comparison.json").read_text()
        self.assertNotIn(str(self.root), data)
        self.assertFalse(json.loads(data)["delivery_complete"])
        self.assertEqual(len(list((output / "runs").glob("*/summary.json"))), 9)
        with redirect_stderr(io.StringIO()):
            self.assertEqual(compare.main([str(folder), "--out", str(output)]), 1)
        self.assertEqual((output / "comparison.json").read_text(), data)
        unsafe = series.load_series(folder)[0].result / "publication"
        with redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as error:
            compare.main([str(folder), "--out", str(unsafe)])
        self.assertEqual(error.exception.code, 2)
        self.assertFalse(unsafe.exists())

    def test_relative_nro_spelling(self):
        config = self.config("frames")
        data = series.read_object(config)
        data["nro"] = "./" + data["nro"]
        folder = self.root / "series/frames"
        series.freeze(write(config, data), folder)
        result = compare.compare_series(folder)
        self.assertFalse(result["complete"])
        self.assertIn("position 1", str(result["errors"]))

    def test_rejected_link_does_not_consume_an_accepted_run(self):
        atlas = self.trial("atlas", 2)
        frames = self.trial("frames", 0)
        original = series.load_series(atlas)[1]
        for folder, order in ((atlas, "PAAP"), (frames, "PFFPPF")):
            before, _, _ = self.launch("P")
            series.reserve(folder, before)
            rejected = series.bind(folder, original.result, self.root / original.record["observation_path"])
            self.assertEqual(rejected["status"], "rejected")
            for label in order:
                before, result, observation = self.launch(label)
                series.reserve(folder, before)
                self.assertEqual(series.bind(folder, result, observation)["status"], "accepted")
        runs = self.root / "published"
        runs.mkdir()
        f, a = compare.compare_all([frames, atlas], runs)["series"]
        for item in (a, f):
            self.assertTrue(item["valid"], item["errors"])
            self.assertEqual(item["excluded"][-1]["capture"], original.result.name)
            self.assertFalse(item["excluded"][-1]["report"])
        self.assertTrue(a["pairs"][0]["right"]["report"])
        summary = series.read_object(runs / original.result.name / "summary.json")
        self.assertTrue(summary["clocks"]["verified"])

    def test_invalid_frozen_order_does_not_drop_other_series(self):
        atlas = self.trial("atlas")
        frames = self.trial("frames", 1)
        plan = frames / "plan.json"
        write(plan, dict(series.read_object(plan), order=[]))
        (frames / "plan.sha256").write_text(series.digest(plan))
        output = self.root / "comparison"
        self.assertEqual(compare.main([str(frames), str(atlas), "--out", str(output)]), 1)
        f, a = series.read_object(output / "comparison.json")["series"]
        self.assertIsNone(f["complete"])
        self.assertIs(f["valid"], False)
        self.assertTrue(f["errors"])
        self.assertTrue(a["valid"], a["errors"])

    def test_superseded_launch_cannot_count_in_another_series(self):
        atlas = self.trial("atlas", 1)
        frames = self.trial("frames", 1)
        before, _, _ = self.launch("F")
        series.reserve(frames, before)
        series.reject(frames, "interrupted", write(self.root / "after.json", dict(ids=self.ids)))
        previous = series.load_series(frames)[0]
        self.assertEqual(previous.status, "superseded")
        series.reserve(atlas, self.root / previous.record["before_path"])
        reused = series.bind(atlas, previous.result, self.root / previous.record["observation_path"])
        self.assertEqual(reused["status"], "accepted")
        for folder, order in ((atlas, "PAAP"), (frames, "PFFPPF")):
            for label in order:
                before, result, observation = self.launch(label)
                series.reserve(folder, before)
                self.assertEqual(series.bind(folder, result, observation)["status"], "accepted")
        f, a = compare.compare_all([frames, atlas])["series"]
        self.assertTrue(f["valid"], f["errors"])
        self.assertTrue(a["complete"])
        self.assertFalse(a["valid"])
        self.assertIsNone(a["summary"])
        self.assertIn("capture", str(a["errors"]))
        self.assertIn("trace", str(a["errors"]))
