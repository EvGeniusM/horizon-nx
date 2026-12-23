"""Clock admission uses the new bytes from this launch, including both window edges."""

from contextlib import redirect_stdout
import hashlib
import io
import json
import unittest

from test_nx_frame_compare import SeriesFixture, compare, series, write


TITLE = "0100123456789ABC"
HEADER = ("timestamp,profile,app_tid,cpu_hz,gpu_hz,mem_hz,cpu_real_hz,gpu_real_hz,"
          "mem_real_hz,soc_milliC,avg_mw\n")
RATES = "1224000000,460800000,1600000000"
REFERENCE = dict(device="Switch Lite", console_mode="handheld_charging_usb", cache="warm",
                 source="HOC 2.1.0", profile="USB fixed", method="hoc-csv-v1", unit="MHz",
                 mhz=["1224", "460.8", "1600"], step_mhz=[None]*3, rounding=["exact"]*3,
                 title_id=TITLE, utc_offset_minutes=300)


def marker(capture):
    return f"[00:00:00] [Render thread/INFO]: Horizon: Atlas Bench capture {capture}\n"


def samples(day):
    # The origin is local midnight, five hours ahead of UTC. The guarded window
    # runs from +15.000 to +48.000 seconds, crossing neither end of this file.
    midnight = 1767207600000 + day * 86400000
    prefix = HEADER + f"{midnight-500},other,0000000000000001,{RATES},{RATES},40000,0\n"
    rows = []
    for i in range(101):
        cpu = 1219000000 if i % 2 else 1229000000
        rows.append(f"{midnight+500*i},handheld_charging_usb,{TITLE.lower()},{RATES},"
                    f"{cpu},460800000,1599900000,42000,-1\n")
    return prefix, rows


def baseline(prefix):
    return dict(bytes=len(prefix), sha256=hashlib.sha256(prefix.encode()).hexdigest(), clocks=REFERENCE)


class HocSeries(SeriesFixture, unittest.TestCase):
    def launch(self, label):
        before, result, path = super().launch(label)
        write(self.root / "conditions.json", series.read_object(self.root / "conditions.json") | dict(clocks=REFERENCE))
        log = result / "logs/latest.log"
        log.write_text(marker(result.name) + log.read_text().split("\n", 1)[1])
        prefix, rows = samples(len(self.ids))
        write(before, series.read_object(before) | dict(hoc=baseline(prefix)))
        csv = path.with_name("hoc-context.csv")
        csv.write_text(prefix + "".join(rows))
        write(path, series.read_object(path) | REFERENCE | dict(evidence=csv.name, evidence_sha256=series.digest(csv)))
        write(path.with_name("after.json"), dict(ids=self.ids[::-1], throttled=False))
        return before, result, path

    def change_gpu(self, path):
        csv = path.with_name("hoc-context.csv")
        lines = csv.read_text().splitlines(True)
        lines[50] = lines[50].replace("460800000", "614400000")
        csv.write_text("".join(lines))
        write(path, series.read_object(path) | dict(evidence_sha256=series.digest(csv)))

    def test_pilot_rejects_rehashed_gpu_switch(self):
        path = self.root / self.qualification["pilots"][1]["observation"]
        self.change_gpu(path)
        with self.assertRaisesRegex(ValueError, "HOC"):
            series.qualify(self.pilots, self.root / "inconsistent")

    def test_bind_rejects_rehashed_gpu_switch(self):
        folder = self.trial("atlas", 0)
        before, result, path = self.launch("A")
        series.reserve(folder, before)
        self.change_gpu(path)
        self.assertEqual(series.bind(folder, result, path)["status"], "rejected")

    def test_compare_rechecks_csv_after_resigning(self):
        folder = self.trial("atlas")
        self.assertTrue(compare.compare_series(folder)["valid"])
        journal = folder / "journal/000001.json"
        entry = series.read_object(journal)
        path = self.root / entry["observation_path"]
        self.change_gpu(path)
        entry["observation_sha256"] = series.digest(path)
        entry.pop("checksum")
        write(journal, dict(entry, checksum=series.fingerprint(entry)))
        result = compare.compare_series(folder)
        self.assertFalse(result["valid"])
        self.assertIsNone(result["summary"])

    def test_report_distinguishes_driver_and_sensor(self):
        self.assertIn("hoc", self.qualification["pilots"][0])
        self.assertEqual(self.qualification["pilots"][0]["hoc"]["samples"], 67)
        folder = self.trial("atlas", 1)
        slot, = series.load_series(folder)
        runs = self.root / "reports"
        runs.mkdir()
        _, issues = compare.facts(slot.result, slot.template, runs, plan=series.load_plan(folder), slot=slot)
        self.assertFalse(issues)
        clocks = series.read_object(runs / slot.result.name / "summary.json")["clocks"]
        self.assertEqual(clocks["mhz"], ["1224", "460.8", "1600"])
        self.assertEqual(clocks["hoc"]["real_min_hz"], [1219000000, 460800000, 1599900000])
        self.assertEqual(clocks["hoc"]["real_max_hz"], [1229000000, 460800000, 1599900000])
        self.assertEqual(clocks["hoc"]["max_gap_ms"], 500)

    def recheck(self):
        return series.qualification_inputs(self.root, series.read_object(self.pilots),
                                           series.read_object(self.root / "conditions.json"))

    def test_bad_evidence_never_falls_back_to_manual_fields(self):
        item = self.qualification["pilots"][0]
        path = self.root / item["observation"]
        csv = path.with_name("hoc-context.csv")
        before = path.with_name("before.json")
        old = series.read_object(before)
        obs = series.read_object(path)
        prefix, rows = samples(1)
        for what, changes in (
            ("missing prefix", dict(hoc=None)),
            ("unrelated prefix", dict(hoc=baseline(prefix) | dict(sha256="0"*64))),
            ("changed reference", dict(hoc=baseline(prefix) | dict(clocks={}))),
        ):
            with self.subTest(what=what), self.assertRaises(ValueError):
                write(before, old | changes)
                self.recheck()
        write(before, old)
        for changes in (dict(method=None), dict(profile=None), dict(throttled=None), dict(throttled=True)):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                write(path, obs | changes)
                self.recheck()
        for what, data in (
            ("no new sample", []), ("late start", rows[31:]), ("early stop", rows[:96]),
            ("gap", rows[:60]+rows[61:]), ("time reversal", rows[:80]+rows[79:]),
            ("second title session", rows + samples(2)[0].splitlines(True)[1:] + samples(2)[1]),
            ("persistent drift", [r.replace("1219000000", "1229000000") for r in rows]),
        ):
            with self.subTest(what=what), self.assertRaises(ValueError):
                csv.write_text(prefix + "".join(data))
                write(path, obs | dict(evidence_sha256=series.digest(csv)))
                self.recheck()
        for i, field, value in (
            (30, 2, "0000000000000000"), (96, 1, "handheld"), (42, 3, "1224000001"),
            (43, 5, "1331000000"), (44, 6, "1200000000"), (45, 7, "0"), (46, 8, "NaN"),
            (47, 8, "1598999999"), (48, 9, "70000"), (49, 10, "-6401"),
        ):
            with self.subTest(field=field, value=value), self.assertRaises(ValueError):
                row = rows[i].strip().split(",")
                row[field] = value
                csv.write_text(prefix + "".join(rows[:i] + [",".join(row)+"\n"] + rows[i+1:]))
                write(path, obs | dict(evidence_sha256=series.digest(csv)))
                self.recheck()

    def test_hoc_requires_exact_reference_and_valid_offset(self):
        conditions = series.read_object(self.root / "conditions.json")
        for delta in (dict(method="hoc-csv-v2"), dict(title_id="other"), dict(utc_offset_minutes=True),
                      dict(rounding=["nearest"]*3, step_mhz=["1"]*3)):
            with self.subTest(delta=delta), self.assertRaises(ValueError):
                series.validate_conditions(conditions | dict(clocks=REFERENCE | delta))

    def test_title_change_before_capture_does_not_hide_the_measured_window(self):
        path = self.root / self.qualification["pilots"][0]["observation"]
        prefix, rows = samples(1)
        prefix = HEADER + f"1767293998000,other,0000000000000001,{RATES},{RATES},40000,0\n"
        prelude = (f"1767293998500,other,{TITLE},{RATES},{RATES},40000,0\n"
                   f"1767293999000,other,0000000000000001,{RATES},{RATES},40000,0\n")
        before = path.with_name("before.json")
        write(before, series.read_object(before) | dict(hoc=baseline(prefix)))
        csv = path.with_name("hoc-context.csv")
        csv.write_text(prefix + prelude + "".join(rows))
        write(path, series.read_object(path) | dict(evidence_sha256=series.digest(csv)))
        self.assertTrue(self.recheck()["capture_ready"])

    def test_hoc_command_requires_throttle_review_before_writing(self):
        before, result, path = self.launch("A")
        path.unlink()
        after = write(path.with_name("after.json"), dict(ids=self.ids))
        args = ["hoc", str(result), "--template", str(self.root / "A/run/bench.json"),
                "--conditions", str(self.root / "conditions.json"), "--attempt", str(path.parent)]
        with redirect_stdout(io.StringIO()) as out:
            self.assertEqual(series.main(args), 0)
        preview = json.loads(out.getvalue())
        self.assertEqual(preview["hoc"]["samples"], 67)
        self.assertIsNone(preview["throttled"])
        self.assertFalse(preview["verified"])
        self.assertFalse(path.exists())
        with redirect_stdout(io.StringIO()):
            self.assertEqual(series.main(args + ["--write"]), 1)
            self.assertFalse(path.exists())
            write(after, dict(ids=self.ids, throttled=False))
            self.assertEqual(series.main(args + ["--write"]), 0)
            self.assertEqual(series.main(args + ["--write"]), 1)
        data = series.read_object(path)
        self.assertEqual(data["capture"], result.name)
        self.assertEqual(data["evidence_sha256"], series.digest(path.with_name("hoc-context.csv")))
        self.assertEqual(data["start_us"], 16000000)
        self.assertEqual(data["end_us"], 46000000)
        self.assertEqual(data["mhz"], ["1224", "460.8", "1600"])
        self.assertTrue(data["stable"])
        self.assertIs(data["throttled"], False)

    def reuse(self, path, day):
        # A different export still contains the very same measurements.
        prefix, rows = samples(day)
        before = path.with_name("before.json")
        write(before, series.read_object(before) | dict(hoc=baseline(prefix)))
        csv = path.with_name("hoc-context.csv")
        csv.write_text(prefix + "".join(rows[:-1]))
        write(path, series.read_object(path) | dict(evidence_sha256=series.digest(csv)))

    def test_pilots_cannot_share_a_sample_window(self):
        self.reuse(self.root / self.qualification["pilots"][2]["observation"], 1)
        with self.assertRaisesRegex(ValueError, "HOC"):
            self.recheck()

    def test_reservation_checks_hoc_prefix_and_clocks(self):
        folder = self.trial("atlas", 0)
        before, _, _ = self.launch("A")
        valid = series.read_object(before)
        for changes in (dict(bytes=True), dict(sha256=""), dict(clocks={})):
            with self.subTest(changes=changes), self.assertRaisesRegex(ValueError, "HOC"):
                write(before, valid | dict(hoc=valid["hoc"] | changes))
                series.reserve(folder, before)
        write(before, valid)
        self.assertFalse(series.status(folder)["open"])

    def test_bind_cannot_reuse_pilot_or_trial_window(self):
        for kind, day in (("atlas", 2), ("frames", 6)):
            with self.subTest(kind=kind):
                folder = self.trial(kind, 1)
                before, result, path = self.launch(self.orders[kind][1])
                self.reuse(path, day)
                series.reserve(folder, before)
                self.assertEqual(series.bind(folder, result, path)["status"], "rejected")

    def test_different_series_cannot_share_a_sample_window(self):
        atlas = self.trial("atlas")
        frames = self.trial("frames", 0)
        before, result, path = self.launch("P")
        self.reuse(path, 4)
        series.reserve(frames, before)
        self.assertEqual(series.bind(frames, result, path)["status"], "accepted")
        a, b = compare.compare_all([atlas, frames])["series"]
        self.assertFalse(a["valid"])
        self.assertTrue(any("HOC" in error for error in b["errors"]))

    def test_operator_report_of_throttling_overrides_synthetic_observation(self):
        path = self.root / self.qualification["pilots"][0]["observation"]
        after = path.with_name("after.json")
        write(after, series.read_object(after) | dict(throttled=True))
        with self.assertRaisesRegex(ValueError, "HOC"):
            self.recheck()

    def test_clock_rollback_across_the_preflight_boundary_is_ambiguous(self):
        path = self.root / self.qualification["pilots"][0]["observation"]
        prefix, rows = samples(1)
        prefix = HEADER + rows[-1]
        before = path.with_name("before.json")
        write(before, series.read_object(before) | dict(hoc=baseline(prefix)))
        csv = path.with_name("hoc-context.csv")
        csv.write_text(prefix + "".join(rows))
        write(path, series.read_object(path) | dict(evidence_sha256=series.digest(csv)))
        with self.assertRaisesRegex(ValueError, "HOC"):
            self.recheck()
