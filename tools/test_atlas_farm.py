import hashlib
import json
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

    def test_world_camera_moves_in_separate_windows_and_returns_to_its_heading(self):
        for short in (False, True):
            steps = bench.route(short, farm="dense")["steps"]
            marks = {cmd[len(bench.MARK):]: int(t) for t, v in steps.items() for cmd in v
                     if cmd.startswith(bench.MARK)}
            self.assertEqual(marks["farm_look"] - marks["farm"], 120 if short else 1240)
            looks = {int(t): tuple(map(float, cmd.split()[1:])) for t, v in steps.items()
                     for cmd in v if cmd.startswith("look ")}
            for scene, end, pitch in (("city_look", "platform", 10), ("farm_look", "map", 45)):
                poses = [looks.pop(t) for t in range(marks[scene], marks[end])]
                self.assertGreaterEqual(len(poses), 60)
                self.assertEqual(poses[0], (180, pitch))
                self.assertEqual((poses[-1][0] % 360, poses[-1][1]), (180, pitch))
                self.assertTrue(all(abs(x - y) < 10 for a, b in zip(poses, poses[1:]) for x, y in zip(a, b)))
                yaw, tilt = zip(*poses)
                if scene == "city_look":
                    self.assertAlmostEqual(yaw[-1] - yaw[0], 360)
                    self.assertGreater(max(tilt) - min(tilt), 20)
                else:
                    self.assertLess(min(yaw), 130)
                    self.assertGreater(max(yaw), 230)
                    self.assertGreater(max(tilt), 75)
            self.assertFalse(looks)

    def test_smoke_allows_for_cold_world_entry_before_driving_the_camera(self):
        def marks(short):
            steps = bench.route(short, farm="dense")["steps"]
            return {cmd[len(bench.MARK):]: int(t) for t, v in steps.items() for cmd in v
                    if cmd.startswith(bench.MARK)}

        # Two cold emulator runs served the first queued teleports up to 30 s
        # after setup. Once ready, the destination can still take 8 s to settle.
        smoke, lite = marks(True), marks(False)
        self.assertGreater(smoke["surface1"], 30 * 20)
        for start, end in (("surface1", "cave1"), ("cave1", "city"), ("city", "city_look")):
            self.assertGreaterEqual(smoke[end] - smoke[start], lite[end] - lite[start])
        self.assertEqual(lite["surface1"], 3 * 20)

    def test_first_lite_route_is_still_verifiable(self):
        # Original manifest from the stationary C dense pilot, before route versioning.
        old = bench.route(farm="dense", route_version=1, capture="dense_C_0ec29fe825344db391fdc6d06ac7ffe3")
        self.assertEqual(hashlib.sha256(json.dumps(old, indent=2).encode()).hexdigest(),
                         "04df10de422cf5033174f79357dca2f8448f849951bb5912b46a0aea891f47be")

    def test_a_requires_every_summon_and_a_full_minute_of_active_frames(self):
        steps = bench.route(farm="dense", atlas=False)["steps"]
        marks = [cmd[len(bench.MARK):] for step in steps.values() for cmd in step if cmd.startswith(bench.MARK)]
        positions = ["1537.500000, 82.000000, 1027.500000", "1529.500000, -37.000000, 1016.500000",
                     "1456.500000, 107.000000, 1069.500000", "1456.500000, 205.000000, 1068.500000"]
        log = "".join("[CHAT] Teleported AtlasBench to " + pos + "\n" for pos in positions)
        log += "[CHAT] Summoned new Cow\n" * 100
        rows = ["us,scene,event,values"]
        frames = {"farm": 1200, "city_look": 240, "farm_look": 240}
        for name in marks:
            for _ in range(frames.get(name, 1)):
                rows.append(f"{len(rows)*50000},{name},frame,50,5,4,0.2,0")
        rows.append(f"{len(rows)*50000},finish,end,0")
        report = bench.analyse(rows, "A", log, farm="dense")
        self.assertEqual(report["errors"], [])
        rejected = bench.analyse(rows, "A", log + "Horizon: replay: look 180 45: failed", farm="dense")
        self.assertFalse(rejected["complete"])
        truncated = [row.replace(",farm_look,frame,50,", ",farm_look,frame,25,") for row in rows]
        self.assertIn("farm_look shorter than 10 active seconds",
                      bench.analyse(truncated, "A", log, farm="dense")["errors"])
        old = [row for row in rows if "_look," not in row]
        self.assertTrue(bench.analyse(old, "A", log, farm="dense", route_version=1)["complete"])
        self.assertFalse(bench.analyse(old, "A", log, farm="dense")["complete"])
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
                           ("route_version", 2), ("smoke", True), ("complete", False), ("repeat", 2), ("farm", "sparse")):
            runs = self.series()
            runs[2][key] = value
            with self.subTest(key=key), self.assertRaises(ValueError):
                bench.atlas_farm.compare(runs, "old", "new")

    def test_pilots_without_measured_clocks_cannot_count_as_lite_series(self):
        for key, value in (("pilot", True), ("clocks", None)):
            runs = self.series()
            for run in runs:
                run[key] = value
            with self.subTest(key=key), self.assertRaises(ValueError):
                bench.atlas_farm.compare(runs, "old", "new")

    def test_turning_cost_does_not_change_stationary_target(self):
        runs = self.series()
        for run in runs:
            run["route_version"] = 2
            for name in ("city_look", "farm_look"):
                ms = 32 if run["variant"] == "C" else 25
                run["scenes"][name] = {"wall_ms": {"p95": ms}}
        result = bench.atlas_farm.compare(runs, "old", "new")
        self.assertTrue(result["radar_target"])
        for scene in ("city_look", "farm_look"):
            self.assertEqual(result["camera"][scene]["atlas_delta_ms"], 7)
            self.assertEqual(result["camera"][scene]["after_radar_ms"], 7)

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
