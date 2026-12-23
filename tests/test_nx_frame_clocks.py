"""Offline clock evidence, graphics settings and preflight CPU policy."""

from contextlib import redirect_stderr
from copy import deepcopy
import io
import json
import sys
import unittest

from nx_frame_fixtures import FrameFixture, TOOLS

sys.path.insert(0, str(TOOLS))
try:
    from nx_frame_clocks import calibration_choice, clock_check, world_settings
    from nx_frame_report import build_report, main
    from nx_frame_run import inspect_run
finally:
    sys.path.pop(0)


class Conditions(FrameFixture, unittest.TestCase):
    def test_clock_reference(self):
        folder, template, host = self.capture("A", smoke=True)
        (folder / "logs/frame-host-v1.jsonl").write_text(json.dumps(host) + "\n")
        run = inspect_run(folder, template)
        common = dict(device="lite", source="manual", console_mode="handheld", cache="warm")
        ref = dict(common, profile="stock", method="overlay", unit="MHz",
                   mhz=["1020", "460.8", "1331"], step_mhz=[None, "1", None],
                   rounding=["exact", "nearest", "exact"])
        obs = dict(common, capture=folder.name, start_us=16000000, end_us=22000000,
                   mhz=["1020", "461", "1331"], stable=True, throttled=False,
                   evidence_sha256="b"*64)
        original = deepcopy((ref, obs))
        result = clock_check(ref, obs, run)
        self.assertTrue(result["verified"], result)
        self.assertEqual(clock_check(ref, obs, run), result)
        projected = build_report(run, clocks=result).summary["clocks"]
        self.assertEqual(projected["reference"], ref)
        for value, valid in (("461.3", True), ("460.3", True), ("461.30000000000000000000000000001", False),
                             ("460", False), ("459", False), ("462", False), ("0", False), ("NaN", False),
                             ("Infinity", False), (461, False), (True, False)):
            with self.subTest(value=value):
                actual = clock_check(ref, dict(obs, mhz=["1020", value, "1331"]), run)
                self.assertIs(actual["verified"], valid)
        for value, valid in (("461.8", True), ("461.81", False)):
            actual = clock_check(dict(ref, step_mhz=[None, "4", None]),
                                 dict(obs, mhz=["1020", value, "1331"]), run)
            self.assertIs(actual["verified"], valid)
        for field, value in dict(capture="other", start_us=16000000.0, end_us=22000001,
                                 source="tool", profile="boost", unit="Hz", console_mode="docked", device="other", cache="cold",
                                 stable=1, throttled=0, evidence_sha256="bad",
                                 mhz=["1020.01", "461", "1331"]).items():
            with self.subTest(field=field):
                bad = clock_check(ref, obs | {field: value}, run)
                self.assertFalse(bad["verified"])
                self.assertTrue(any(e["field"].startswith(field) and e["code"] and "observed" in e
                                    for e in bad["errors"]))
        for change in (dict(step_mhz=[None, None, None]), dict(rounding=["exact"]*3),
                       dict(unit="Hz"), dict(step_mhz=[None, "0", None]), dict(mhz=None)):
            self.assertFalse(clock_check(ref | change, obs, run)["verified"])
        self.assertEqual((ref, obs), original)

    def test_busy_sleep(self):
        folder, template, host = self.detailed("frames", smoke=True, epsilon=None)
        busy = dict(kind="busy", requested_us=1000, wall_us=1000, delta_ticks=19200, error=None)
        sleep = dict(kind="sleep", requested_us=10000, wall_us=10100, delta_ticks=1920, error=None)
        pairs = [busy, dict(busy, delta_ticks=19239)] + [busy]*29 + [dict(busy, delta_ticks=19392)] + [sleep]*4
        host["calibration"].update(kind="pilot", epsilon_us=10, pairs=pairs)
        (folder / "logs/frame-host-v1.jsonl").write_text(json.dumps(host) + "\n")
        run = inspect_run(folder, template)
        result = calibration_choice([run])
        self.assertEqual(result["epsilon_us"], 10, result)
        self.assertEqual(result["pilots"][0]["sleep_off_cpu_us"], [10000]*4)
        self.assertEqual(result["pilots"][0]["pairs"], pairs)
        self.assertEqual(calibration_choice([run]), result)
        for ticks, expected in ((19680, 25), (19681, 25), (19700, None)):
            pairs[0] = dict(busy, delta_ticks=ticks)
            (folder / "logs/frame-host-v1.jsonl").write_text(json.dumps(host) + "\n")
            self.assertEqual(calibration_choice([inspect_run(folder, template)])["epsilon_us"], expected)
        changed = deepcopy(run)
        changed.check["mode"] = "performance"
        rejected = calibration_choice([changed])
        self.assertIsNone(rejected["epsilon_us"])
        self.assertEqual([(e["field"], e["observed"]) for e in rejected["errors"]],
                         [("pilots[0].mode", "performance")])
        for field, value in (("cpu", "deprecated"), ("freq_hz", True), ("valid", 1)):
            changed = deepcopy(run)
            changed.check[field] = value
            self.assertIsNone(calibration_choice([run, changed])["epsilon_us"])
        changed = deepcopy(run)
        changed.check["calibration"]["pilot_ok"] = 1
        self.assertIsNone(calibration_choice([changed])["epsilon_us"])
        for index, change in ((0, dict(error=dict(kind="read", start=1, end=None), delta_ticks=None)),
                              (-1, dict(delta_ticks=193920)), (0, dict(delta_ticks=True))):
            changed = deepcopy(run)
            changed.check["calibration"]["pairs"][index].update(change)
            bad = calibration_choice([changed])
            self.assertIsNone(bad["epsilon_us"])
            self.assertTrue(bad["errors"])

    def test_cli_unverified(self):
        folder, template, host = self.capture("A", smoke=True)
        (folder / "logs/frame-host-v1.jsonl").write_text(json.dumps(host) + "\n")
        out = self.root / "output"
        args = [str(folder), "--template", str(template), "--out", str(out)]
        values = ["1020.0", "460.80", "1331"]
        for invalid in (["--clocks", *values], ["--clock-source", "manual"],
                        ["--clocks", "NaN", "1", "1", "--clock-source", "manual"]):
            with redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                main(args + invalid)
            self.assertFalse(out.exists())
        self.assertEqual(main(args + ["--clocks", *values, "--clock-source", "manual"]), 0)
        data = json.loads((out / "summary.json").read_text())
        self.assertEqual(data["clocks"], dict(mhz=values, source="manual", verified=False))

    def test_world_settings(self):
        line = ("[info] Horizon: world settings: render distance 8, simulation distance 6, "
                "LOD Distance 32 (16 used), Far Detail Reduced, resolution scale 75%, "
                "VSync off, max fps 60; day time 120; player at x")
        result = world_settings(line + "\n" + line.replace("120", "122"))
        self.assertTrue(result["verified"], result)
        self.assertEqual(result["settings"], dict(render_distance=8, simulation_distance=6,
                         lod_distance=32, lod_used=16, far_detail="Reduced", resolution_scale=75,
                         vsync="off", max_fps=60))
        for log in ("", line.replace("75%", ""), line + "\n" + line.replace("off", "on")):
            self.assertFalse(world_settings(log)["verified"])
