"""Frame report projections from the shared reader and staged captures."""

import csv
import json
from pathlib import Path
import sys
import tempfile
import unittest

from nx_frame_fixtures import FrameFixture, TOOLS
from test_nx_frames import breakdown, load, read, SAMPLE, sample, span, synthetic

sys.path.insert(0, str(TOOLS))
try:
    from nx_frame_run import Inspection, inspect_run
    from nx_frame_report import build_report, write_data
finally:
    sys.path.pop(0)


def project(trace):
    check = dict(capture="sample_1", complete=trace.complete, valid=trace.comparable,
                 eligible=trace.comparable, evidence_verified=False, warnings=[], errors=[])
    return build_report(Inspection(check, None, trace=trace,
                                   timing=breakdown(trace) if trace.complete else None))


class Projection(unittest.TestCase):
    def test_shared_sample(self):
        report = project(read(SAMPLE))
        rows = report.rows
        self.assertEqual([r["wall_us"] for r in rows], [10, 10])
        self.assertEqual([r["ticks"] for r in rows], [0, 0])
        multiple = sample()
        multiple[2][5] = 2
        self.assertEqual([r["ticks"] for r in project(load(multiple)).rows], [0, 2])
        self.assertEqual([r["self_hud_prepare_us"] for r in rows], [1, 1])
        self.assertEqual([r["total_hud_prepare_us"] for r in rows], [2, 3])
        self.assertEqual([r["self_mod_call_us"] for r in rows], [1, 2])
        self.assertEqual([r["mod_call_starts"] for r in rows], [1, 0])
        self.assertEqual([r["server_us"] for r in rows], [10, 2])
        self.assertEqual([r["server_starts"] for r in rows], [0, 0])
        self.assertTrue(report.detail["spans"]["6"]["clipped_start"])
        frames = report.detail["frames"]
        self.assertEqual(sum(len(f["gaps"]) for f in frames.values()), 4)
        self.assertTrue(next(p for p in frames["1"]["parts"] if p["span_id"] == 4)["continued"])
        for row in rows:
            own = sum(v for k, v in row.items() if k.startswith("self_"))
            self.assertEqual(own + row["unattributed_us"], row["wall_us"])
        quality = report.summary["all_frames"]
        self.assertEqual((quality["covered_us"], quality["unattributed_us"]), (12, 8))
        self.assertEqual(quality["coverage_without_events"], 9/20)
        self.assertEqual(quality["longest_gap"]["before"], 10)
        self.assertEqual(quality["longest_gap"]["after"], 11)
        self.assertEqual(quality["clamped_jitter"], 1)
        self.assertEqual((rows[1]["thread_cpu_raw_us"], rows[1]["off_cpu_us"]), (12, 0))

    def test_rank_draw_and_gaps(self):
        report = project(load(synthetic(range(1000, 21000, 1000))))
        self.assertEqual([report.summary[k] for k in ("p50_us", "p95_us", "p99_us")],
                         [10000, 19000, 20000])
        rows = synthetic([16670, 16671, 33330, 33331, 33331])
        rows[1][4] = "skipped"
        result = project(load(rows)).summary
        self.assertFalse(result["eligible"])
        self.assertEqual(result["long"]["frame_ids"], [3, 4])
        self.assertEqual(result["above_16670_fraction"], 4/5)
        self.assertEqual(result["above_33330_fraction"], 2/5)
        self.assertEqual(result["fps"], 4_000_000/133333)

    def test_disabled_unavailable_zero(self):
        perf = project(load(synthetic([2], mode="performance")))
        self.assertIsNone(perf.summary["all_frames"]["missing_cpu_fraction"])
        self.assertIsNone(perf.summary["all_frames"]["missing_gpu_fraction"])
        for key in ("self_events_us", "unattributed_us", "thread_cpu_us", "coverage_warning"):
            self.assertIsNone(perf.rows[0][key])
        data = synthetic([2])
        data[0][9:12] = ["unavailable", "", ""]
        data[1][7:9] = ["", "unavailable"]
        self.assertEqual(project(load(data)).summary["all_frames"]["missing_cpu_fraction"], 1)
        data = synthetic([2, 2, 2])
        data[1][7:10] = ["", "read_error", ""]
        data[3][7:10] = ["", "out_of_range", 13]
        report = project(load(data))
        self.assertEqual([r["thread_cpu_us"] for r in report.rows], [None, 0, None])
        self.assertEqual(report.rows[2]["thread_cpu_raw_us"], 13)
        self.assertEqual(report.summary["all_frames"]["missing_cpu"], [0, 2])
        self.assertEqual(report.summary["all_frames"]["missing_gpu_fraction"], 1)

    def test_idle_children_and_legacy_events(self):
        # A zero-duration call has no wire row. Only the enclosing Idle crosses both gaps.
        rows = synthetic([100000, 125000], [span(1, 5, 0, 225000),
                                            span(2, 45, 1000, 221000, parent=1)])
        trace = load(rows)
        self.assertTrue(trace.complete, trace.issues)
        report = project(trace)
        self.assertEqual([r["total_idle_us"] for r in report.rows], [100000, 125000])
        self.assertEqual([r["self_flush_logs_us"] for r in report.rows], [99000, 121000])
        self.assertEqual([r["unattributed_us"] for r in report.rows], [1000, 4000])
        for frame in report.detail["frames"].values():
            parts = {part["span_id"]: part for part in frame["parts"]}
            self.assertIsNone(parts[1]["self_us"])
            self.assertEqual(parts[2]["self_us"], parts[2]["total_us"])
        for r in report.rows:
            self.assertNotIn("self_idle_us", r)
            for column in ("self_applet_messages_us", "self_world_entry_us",
                           "self_server_packs_us", "self_events_us"):
                self.assertEqual(r[column], 0)
        self.assertEqual(report.summary["all_frames"]["coverage_without_events"], 220000 / 225000)
        legacy = project(load(synthetic([225000], [span(1, 10, 0, 225000)])))
        self.assertEqual(legacy.rows[0]["self_events_us"], 225000)
        self.assertEqual(legacy.rows[0]["total_idle_us"], 0)

    def test_events_excludes_only_own_time(self):
        data = synthetic([20], [span(1, 10, 0, 19), span(2, 33, 1, 16, parent=1)])
        report = project(load(data))
        group = report.summary["long"]
        self.assertEqual(group["coverage_without_events"], 15/20)
        self.assertTrue(group["coverage_ok"])
        self.assertFalse(report.rows[0]["coverage_warning"])
        self.assertEqual(group["gpu_success_fraction"], 0)

    def test_partial_rows_and_legacy_metadata_are_untrusted(self):
        data = sample()[:-1]
        data[1][8] = "=invalid"
        trace = load(data)
        trace.frames.reverse()
        meta = dict(build={"path": "/private/file"}, extra="/private/path",
                    sha256={"private/file": "a"*64}, frame_requirements={"extra": "/private/secret"})
        report = build_report(Inspection(dict(complete=False), meta, trace=trace))
        self.assertEqual([r["frame_id"] for r in report.rows], [0, 1])
        self.assertEqual(report.rows[0]["cpu_status"], "invalid")
        self.assertNotIn("private", json.dumps(report.summary))

    def test_bad_cpu_delta_is_only_available_as_rejected_input(self):
        data = sample()
        data[1][7] = 11
        trace = load(data)
        self.assertIn("cpu_value", [issue.code for issue in trace.issues])
        report = project(trace)
        self.assertEqual(report.rows[0]["cpu_status"], "invalid")
        self.assertIsNone(report.rows[0]["thread_cpu_us"])
        self.assertEqual(report.detail["frames"]["0"]["rejected_cpu"]["thread_cpu_us"], 11)
        self.assertEqual(report.rows[1]["cpu_status"], "clamped_jitter")

    def test_paths_in_public_labels_and_clock_observations(self):
        label = '</script><img src=x onerror=alert(1)> "Привет"'
        record = dict(hook_names={"1": label, "2": "file=/private/test", "3": "file=C:/private/log"})
        clocks = dict(mhz=["1020", "460.8", "1331"], verified=False, source="manual",
                      details=[{"path": "/private/test"}], log="private")
        summary = build_report(Inspection({}, None, evidence=record), clocks=clocks).summary
        self.assertEqual(summary["observed"]["hook_names"], {"1": label})
        self.assertEqual(summary["clocks"]["mhz"], clocks["mhz"])
        self.assertEqual(summary["clocks"]["source"], "manual")
        self.assertFalse(summary["clocks"]["verified"])
        self.assertNotIn("private", json.dumps(summary["clocks"]))
        clocks["source"] = "file=/private/readings"
        self.assertNotIn("private", json.dumps(build_report(Inspection({}, None), clocks=clocks).summary))

    def test_incomplete_export(self):
        partial = project(load(sample()[:2]))
        self.assertFalse(partial.rows[0]["complete"])
        self.assertNotIn("fps", partial.summary)
        self.assertNotIn("all_frames", partial.summary)
        absent = build_report(Inspection(dict(complete=False, errors=["result: /private/test"]), None))
        with tempfile.TemporaryDirectory() as tmp:
            out = Path(tmp) / "new"
            write_data(absent, out)
            self.assertEqual(len((out / "frames.csv").read_text().splitlines()), 1)
            self.assertNotIn("/private", (out / "summary.json").read_text())


class Export(FrameFixture, unittest.TestCase):
    def test_failure_retains_diagnosis_without_trusting_extra_host_fields(self):
        result, template, record = self.capture("A")
        failure = dict(stage="setup", code="input")
        record.update(input=None, failure=failure, start_us=None, end_us=None, log=str(self.root))
        (result / "frames-v1.csv").unlink()
        (result / "logs/frame-host-v1.jsonl").write_text(json.dumps(record) + "\n")
        report = build_report(inspect_run(result, template))
        self.assertFalse(report.summary["evidence_verified"])
        self.assertEqual(report.summary["failure"], failure)
        self.assertEqual(report.summary["observed"]["components"], record["components"])
        self.assertNotIn(str(self.root), json.dumps(report.summary))
        self.assertEqual(report.rows, [])

    def test_missing_manifest_does_not_assign_template_hashes_to_result(self):
        result, template, _ = self.capture("A")
        (result / "bench.json").unlink()
        run = inspect_run(result, template)
        summary = build_report(run).summary
        self.assertFalse(summary["valid"])
        self.assertFalse(summary["input_sha256"])
        self.assertIsNone(summary["world_sha256"])
        self.assertEqual(summary["expected_input_sha256"]["route.json"], run.template["sha256"]["route.json"])
        self.assertEqual(summary["expected"]["components"], run.template["frame_requirements"]["components"])

    def test_export_deterministic(self):
        result, template, record = self.detailed()
        record["lanes"]["main"]["private"] = str(self.root)
        record["calibration"]["sleep_off_cpu_us"] = str(self.root)
        (result / "logs/frame-host-v1.jsonl").write_text(json.dumps(record) + "\n")
        run = inspect_run(result, template)
        self.assertTrue(run.check["valid"], run.check)
        a, b = self.root / "a", self.root / "b"
        for out in (a, b):
            write_data(build_report(run), out)
        for file in ("frames.csv", "summary.json"):
            self.assertEqual((a / file).read_bytes(), (b / file).read_bytes())
            self.assertNotIn(str(self.root), (a / file).read_text(encoding="utf-8"))
        summary = json.loads((a / "summary.json").read_bytes())
        self.assertEqual(summary["buffer_fill"]["main"], 9/176000)
        self.assertEqual(summary["snapshots"], record["snapshots"])
        self.assertEqual(summary["observed"]["sampled"][0]["reply_fraction"], 0)
        self.assertEqual(summary["observed"]["lanes"]["main"]["zero_us"], 2)
        self.assertEqual(summary["trace_sha256"], run.check["trace_sha256"])
        with (a / "frames.csv").open() as stream:
            row, = csv.DictReader(stream)
        self.assertEqual(row["gpu_us"], "")
        self.assertEqual(row["thread_cpu_us"], "0")
        self.assertEqual(set(row), set(summary["columns"]))
        with self.assertRaises(FileExistsError):
            write_data(build_report(run), a)
