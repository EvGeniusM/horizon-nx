import unittest

import atlas_bench as bench


class FarmRouteTest(unittest.TestCase):
    def test_isolated_farms_have_the_same_workload_and_separate_cells(self):
        for density, count in (("dense", 1), ("sparse", 100)):
            steps = bench.route(farm=density)["steps"]
            control = bench.route(farm=density, atlas=False)["steps"]
            self.assertEqual(control, {t: [a for a in v if "atlasbench" not in a] for t, v in steps.items()})
            marks = {cmd[len(bench.MARK):]: int(t) for t, v in steps.items() for cmd in v
                     if cmd.startswith(bench.MARK)}
            self.assertLess(marks["cave1"], marks["city"])
            self.assertGreaterEqual(marks["farm"] - marks["warmup"], 200)
            self.assertGreaterEqual(marks["map"] - marks["farm"], 1200)
            cows = [cmd.split() for v in steps.values() for cmd in v if "/summon minecraft:cow" in cmd]
            self.assertEqual(len(cows), 100)
            self.assertEqual(len({(float(c[3]) // 2, float(c[5]) // 2) for c in cows}), count)

    def test_a_requires_every_summon_and_a_full_minute_of_active_frames(self):
        steps = bench.route(farm="dense", atlas=False)["steps"]
        marks = [cmd[len(bench.MARK):] for step in steps.values() for cmd in step if cmd.startswith(bench.MARK)]
        positions = ["1537.500000, 82.000000, 1027.500000", "1529.500000, -37.000000, 1016.500000",
                     "1456.500000, 107.000000, 1069.500000", "1456.500000, 205.000000, 1068.500000"]
        log = "".join("[CHAT] Teleported AtlasBench to " + pos + "\n" for pos in positions)
        log += "[CHAT] Summoned new Cow\n" * 100
        rows = ["us,scene,event,values"]
        for name in marks:
            for _ in range(1200 if name == "farm" else 1):
                rows.append(f"{len(rows)*50000},{name},frame,50,5,4,0.2,0")
        rows.append(f"{len(rows)*50000},finish,end,0")
        report = bench.analyse(rows, "A", log, farm="dense")
        self.assertEqual(report["errors"], [])
        staged = [row.replace(",farm,", ",farm_abc123,") for row in rows]
        ok = bench.analyse(staged, "A", log, farm="dense", capture="abc123")
        self.assertTrue(ok["complete"])
        swapped = bench.analyse(staged, "A", log, farm="dense", capture="abc456")
        self.assertFalse(swapped["complete"])
        self.assertFalse(bench.analyse(rows, "A", log.rsplit("[CHAT]", 1)[0], farm="dense")["complete"])
        rows.remove(next(r for r in rows if ",farm," in r))
        self.assertFalse(bench.analyse(rows, "A", log, farm="dense")["complete"])

    def test_phase_costs_are_from_atlas_callbacks_not_whole_game_hud(self):
        rows = ["us,scene,event,values", "4,farm,probe,6,0,0,0,0,1,0,0,0,0,0,0",
                "7,farm,hook,53,58,900,4096,ok", "9,farm,probe,7,1,0,2,1,0,0,0,0,0,0,0",
                "10,farm,hook,32,237,501,2048,ok", "11,farm,frame,19,10,7,2.4,0", "12,finish,end,0"]
        s = bench.analyse(rows)["scenes"]["farm"]
        self.assertEqual(s["phases_us"]["atlas_hud"]["p95"], 237)
        self.assertEqual(s["phases_us"]["atlas_frame"]["p95"], 58)
        self.assertEqual(s["hud_ms"]["p95"], 2.4)


class PairingTest(unittest.TestCase):
    def series(self, density="dense"):
        runs = []
        for i in range(1, 4):
            for variant, member, ms in [("A", None, 20), ("B", "old", 20.25), ("B", "new", 20.25),
                                        ("C", "old", 23.25), ("C", "new", 21.25)]:
                n = 1 if density == "dense" and member == "new" else 100
                scene = {"wall_ms": {"p95": ms}, "peak_blips": n, "radar": {"visible_peak": n},
                         "phases_us": {p: {"p95": 220} for p in ("scan", "atlas_hud", "atlas_frame")}}
                runs.append(dict(variant=variant, complete=True, farm=density, member=member,
                                 repeat=i, clocks=[1020, 460, 1600], common="identical", smoke=False,
                                 csv=str(len(runs)), scenes={"farm": scene, "pan": {"radar": {"visible_peak": 0}, "min_entities": 101,
                                                                 "peak_blips": n, "min_blips": n}}))
        return runs

    def test_requires_consistent_pairs_and_marks_noise_inconclusive(self):
        runs = self.series()
        result = bench.atlas_farm.compare(runs, "old", "new")
        self.assertTrue(result["radar_target"])
        self.assertEqual(result["atlas_delta_ms"], 1.25)
        runs[3]["scenes"]["farm"]["wall_ms"]["p95"] = 20
        self.assertIsNone(bench.atlas_farm.compare(runs, "old", "new")["radar_target"])

    def test_rejects_reuse_mixed_profiles_and_incomplete_groups(self):
        for key, value in (("clocks", [1020, 768, 1600]), ("common", "other"), ("csv", "0"),
                           ("smoke", True), ("complete", False), ("repeat", 2), ("farm", "sparse")):
            runs = self.series()
            runs[2][key] = value
            with self.subTest(key=key), self.assertRaises(ValueError):
                bench.atlas_farm.compare(runs, "old", "new")

    def test_sparse_uses_frame_regression_and_separate_phase_budgets(self):
        runs = self.series("sparse")
        for run in runs:
            if run["member"] == "new" and run["variant"] == "C":
                run["scenes"]["farm"]["wall_ms"]["p95"] = 25
                run["scenes"]["farm"]["phases_us"]["scan"]["p95"] = 1200
        result = bench.atlas_farm.compare(runs, "old", "new")
        self.assertFalse(result["radar_target"])
        self.assertFalse(result["phase_targets"]["scan"])
        self.assertFalse(result["atlas_target"])

    def test_missing_pan_samples_do_not_prove_offscreen_culling(self):
        for key in ("radar", "min_entities"):
            series = self.series()
            del series[4]["scenes"]["pan"][key]
            with self.subTest(key=key), self.assertRaises(ValueError):
                bench.atlas_farm.compare(series, "old", "new")
