import tempfile
import unittest
from pathlib import Path

import atlas_bench as bench


class AtlasBenchTest(unittest.TestCase):
    def test_the_package_is_enabled_only_in_the_atlas_variants(self):
        self.assertIn("mod.world_atlas:true", bench.mod_settings("B").splitlines())
        self.assertEqual(bench.mod_settings("B"), bench.mod_settings("C"))
        self.assertNotIn("mod.world_atlas:true", bench.mod_settings("A").splitlines())
        self.assertIn("mod.coords_hud:true", bench.mod_settings("A").splitlines())

    def test_three_round_trips_and_ten_pans_finish_in_the_hud(self):
        scenario = bench.route()
        lines = [s for step in scenario["steps"].values() for s in step]
        self.assertEqual([s for s in lines if s in ("chat 1", "chat 2")],
                         ["chat 1", "chat 2"] * 3 + ["chat 1"])
        self.assertEqual([s.split()[-1] for s in lines if s.endswith((" east", " west"))],
                         ["east", "west"] * 10)
        self.assertEqual(lines[-3:], ["chat /atlasbench close", "chat /profiler mark finish", "quit"])
        self.assertEqual(scenario["steps"][str(scenario["ticks"])], ["quit"])
        self.assertEqual(bench.route(atlas=False)["ticks"], scenario["ticks"])
        self.assertFalse(any("atlasbench" in s for v in bench.route(atlas=False)["steps"].values() for s in v))

    def test_missing_gpu_is_unknown_and_excluded_frames_do_not_skew_fps(self):
        report = bench.analyse([
            "us,scene,event,values", "1,city,frame,400,40,20,30,1", "2,city,frame,16,5,-1,0.4,0",
            "3,city,frame,34,8,-1,0.5,0", "4,city,hook,7,80,5000000,999,fuel",
            "5,finish,end,1"])
        city = report["scenes"]["city"]
        self.assertEqual(city["fps"], 40)
        self.assertEqual(city["wall_ms"]["p95"], 34)
        self.assertEqual(city["over_33_pct"], 50)
        self.assertIsNone(city["gpu_ms"])
        self.assertEqual(city["outcomes"]["fuel"], 1)
        self.assertIn("dropped events", report["errors"])
        self.assertFalse(report["complete"])

    def test_truncated_capture_and_unmatched_phases_fail(self):
        report = bench.analyse(["us,scene,event,values", "0,city,probe,1,2,0,0,0,0,0,0,0,0,0,0"])
        self.assertIn("missing footer", report["errors"])
        self.assertIn("unpaired phase", report["errors"])

    def test_only_fresh_profile_folders_can_be_staged(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "bench"
            path.mkdir()
            with self.assertRaises(FileExistsError):
                bench.stage(Path(tmp), None, None, None, "B", False)

    def test_three_disagreeing_pairs_are_inconclusive(self):
        self.assertIsNone(bench.paired_delta([10, 10, 10], [11, 9, 12]))
        self.assertEqual(bench.paired_delta([20, 20, 20], [18, 17, 16]), -3)
