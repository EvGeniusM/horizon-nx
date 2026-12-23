from contextlib import redirect_stderr, redirect_stdout
import hashlib
import zipfile
import gzip
import io
import json
import os
import struct
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import atlas_bench as bench


class AtlasBenchTest(unittest.TestCase):
    def test_the_package_is_enabled_only_in_the_atlas_variants(self):
        self.assertIn("mod.world_atlas:true", bench.mod_settings("B").splitlines())
        self.assertEqual(bench.mod_settings("B"), bench.mod_settings("C"))
        self.assertNotIn("mod.world_atlas:true", bench.mod_settings("A").splitlines())
        self.assertEqual(bench.mod_settings("A").splitlines(), ["mod.appleskin_hzn:true", "mod.zoom:true"])
        self.assertNotIn("mod.coords_hud:true", bench.mod_settings("C").splitlines())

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

    def test_route_leaves_headroom_at_sixty_fps_and_preserves_storage_windows(self):
        scenario = bench.route()
        steps = list(scenario["steps"].items())
        names = {cmd[0].removeprefix(bench.MARK): int(tick) for tick, cmd in steps}
        # Ryujinx B: about 12-13 events per frame and 13 per tick. Allow 14 each.
        self.assertLess(scenario["ticks"] * (14 + 3 * 14), 240_000)
        self.assertEqual(names["finish"] - names["idle"], 90 * 20)
        for i in range(1, 4):
            self.assertEqual(names[f"cave{i}"] - names[f"surface{i}"], 10 * 20)
            back = "return" if i == 3 else f"surface{i+1}"
            self.assertEqual(names[back] - names[f"cave{i}"], 10 * 20)

    def test_busy_cache_does_not_count_as_a_failed_sd_write(self):
        report = bench.analyse([
            "us,scene,event,values", "1,cave1,probe,4,4,0,0,0,1,4,0,100,0,0,0",
            "2,cave1,probe,5,2,400,1,0,0,0,0,1,0,0,0", "3,finish,end,0"])
        self.assertIn("storage warning", report["errors"])
        self.assertNotIn("cave1 storage error", report["errors"])
        self.assertEqual(report["storage_warnings"], ["cave1"])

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

    def test_a_late_blank_cave_upload_invalidates_the_previous_one(self):
        samples = [(3, "probe", [8, 0, 0, 0, 0, 0, 1, 1, 0, 0, 0, 0]),
                   (5, "probe", [8, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0])]
        scene = bench.metrics(samples, set())
        self.assertEqual(scene["uploads_ms"]["minimap_cave"], 0)
        self.assertFalse(scene["last_upload"]["nonempty"])

    def test_a_read_does_not_confirm_a_write_and_shutdown_errors_count(self):
        report = bench.analyse([
            "us,scene,event,values", "1,idle,probe,5,1,400,1,0,0,0,0,0,0,0,0",
            "2,idle,probe,4,4,50,1,0,0,3,2,1,0,0,1",
            "3,finish,probe,5,2,400,0,1,0,0,0,0,0,0,0", "4,finish,end,0"])
        self.assertIn("no successful region writes", report["errors"])
        self.assertIn("finish storage error", report["errors"])
        self.assertIn("idle backlog", report["errors"])

    def test_nested_fault_in_companion_log_invalidates_outer_success(self):
        errors = set()
        events = bench.runtime_errors(
            "wasm mod libworld_atlas.so stopped its group: Hook 15, depth 2, "
            "active execution budget 5000000: fuel exhausted (budget 5000000)\n"
            "wasm refusal: libworld_atlas.so hook 27: refused\n"
            "wasm mod libother.so stopped its group: unrelated", errors)
        self.assertEqual(events, {"fuel": 1, "refused": 1})
        self.assertIn("Atlas runtime error in game log", errors)

    def test_second_launch_rotates_the_first_log_to_gzip(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            message = "[CHAT] Teleported AtlasBench to 1537.500000, 82.000000, 1027.500000"
            (root / "latest.log").write_text(message)
            (root / "first.log.gz").write_bytes(gzip.compress(message.encode()))
            for name in ("latest.log", "first.log.gz"):
                with self.subTest(name=name):
                    self.assertEqual(bench.read_log(root / name), message)

    def test_control_needs_the_actual_teleports_in_order(self):
        high = "[CHAT] Teleported AtlasBench to 1537.500000, 82.000000, 1027.500000"
        low = "[CHAT] Teleported AtlasBench to 1529.500000, -37.000000, 1016.500000"
        first = "[CHAT] Teleported AtlasBench to 1456.500000, 107.000000, 1069.500000"
        rows = ["us,scene,event,values", "4,finish,end,0"]
        ok = [first] + [high, low] * 3 + [high]
        self.assertNotIn("teleport log mismatch", bench.analyse(rows, "A", "\n".join(ok))["errors"])
        ok[3] = low
        self.assertIn("teleport log mismatch", bench.analyse(rows, "A", "\n".join(ok))["errors"])

    def test_warm_run_requires_readback_and_clean_regions_need_no_rewrite(self):
        rows = ["us,scene,event,values", "1,idle,probe,5,1,400,1,0,0,0,0,0,0,0,0",
                "2,idle,probe,4,0,0,0,0,0,1,1,1,1,0,0", "3,finish,end,0"]
        warm = bench.analyse(rows, warm=True)
        self.assertNotIn("no successful region writes", warm["errors"])
        self.assertNotIn("no successful region reads", warm["errors"])
        self.assertIn("no successful region reads", bench.analyse(rows[:1] + rows[2:], warm=True)["errors"])

    def test_only_fresh_profile_folders_can_be_staged(self):
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ):
            os.environ.pop("HORIZON_BENCH_ROOT", None)
            path = Path(tmp) / "bench"
            path.mkdir()
            with self.assertRaises(FileExistsError):
                bench.stage(Path(tmp), None, None, None, "B", False)

    def test_three_disagreeing_pairs_are_inconclusive(self):
        self.assertIsNone(bench.paired_delta([10, 10, 10], [11, 9, 12]))
        self.assertIsNone(bench.paired_delta([10, 20, 30], [10.01, 20.01, 55]))
        self.assertEqual(bench.paired_delta([20, 20, 20], [18, 17, 16]), -3)


class ControlFixture:
    def setUp(self):
        self.enterContext(patch.dict(os.environ))
        os.environ.pop("HORIZON_BENCH_ROOT", None)
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.city = self.root / "city"
        (self.city / "dimensions").mkdir(parents=True)
        (self.city / "level.dat").touch()
        self.runtime = self.root / "runtime"
        self.runtime.touch()
        self.enterContext(patch.object(bench, "RUNTIME_SHA256", bench.digest(self.runtime)))
        self.enterContext(patch.object(bench.ryujinx, "PACKAGES", self.root))
        self.log = self.root / "latest.log"
        positions = ["1537.500000, 82.000000, 1027.500000", "1529.500000, -37.000000, 1016.500000",
                     "1456.500000, 107.000000, 1069.500000", "1456.500000, 205.000000, 1068.500000"]
        self.log.write_text("".join(f"[CHAT] Teleported AtlasBench to {p}\n" for p in positions)
                            + "[CHAT] Summoned new Cow\n" * 100)

    def cli(self, *args):
        with patch.object(sys, "argv", ["atlas_bench.py", *map(str, args)]), redirect_stdout(io.StringIO()) as out:
            bench.main()
        return json.loads(out.getvalue()) if out.getvalue() else None

    def binary(self, version, *, passport=True):
        folder = self.root / version
        folder.mkdir(exist_ok=True)
        nro = folder / "test.nro"
        data = bytearray(0x4200)
        struct.pack_into("<4sII", data, 16, b"NRO0", 0, 0x100)
        data[0x100:0x104] = b"ASET"
        struct.pack_into("<QQ", data, 0x118, 0x100, 0x4000)
        data[0x3260:0x3260 + len(version)] = version.encode()
        nro.write_bytes(data)
        sha = bench.digest(nro)
        (folder / "SHA256SUMS").write_text(f"{sha}  test.nro\n")
        owner = "EvGeniusM" if version.endswith("M") else "JohnUzoka"
        release = dict(schema=2, target="switch", repository=owner + "/horizon-nx",
                       version=version, tag="v" + version, revision="a" * 40)
        nro.with_suffix(".nro.release.json").write_text(json.dumps(release))
        if passport:
            build = dict(revision="a" * 40, sha256=sha, inputs={"image": "d" * 64},
                         features=["switch-mods"] if version.endswith("M") else [])
            (folder / "build.json").write_text(json.dumps(build))
        return nro

    def frame_binary(self, *, evidence=False, detailed=False, version='1.2.3', override_id=None):
        mods = bench.ryujinx.MODS.copy()
        for name in bench.atlas_farm.common_mods():
            if evidence:
                mod = override_id or name.split("-")[0]
                with zipfile.ZipFile(self.root / name, "w") as z:
                    z.writestr(zipfile.ZipInfo("horizon-mod.toml"), f'id="{mod}"\nversion="{version}"')
            else:
                (self.root / name).touch()
            mods[name] = bench.digest(self.root / name)
        self.enterContext(patch.object(bench.ryujinx, "MODS", mods))
        nro = self.binary("0.3.6M")
        path = nro.parent / "build.json"
        build = json.loads(path.read_text())
        if evidence:
            build.update(frame_modes=["performance"], frame_evidence=1)
            if detailed:
                build["frame_modes"] += ["frames", "diagnostics"]
            build["features"].append("deko3d")
        path.write_text(json.dumps(dict(build, frame_route_version=3, capture_log=True)))
        return nro

    def frame_member(self, *, malformed=False, evidence=False):
        member = self.root / "probe.hmod"
        wasm = b"atlasbench"
        with zipfile.ZipFile(member, "w") as z:
            z.writestr("mod.wasm", wasm)
            info = 'wasm="invalid"' if malformed else f'[wasm]\nsha512="{hashlib.sha512(wasm).hexdigest()}"'
            version = 'version="0.4.1"\n' if evidence else ""
            z.writestr("horizon-mod.toml", f'id="world_atlas"\n{version}{info}')
        return member


class ControlProfileTest(ControlFixture, unittest.TestCase):
    def stage_idle(self, *args):
        with redirect_stderr(io.StringIO()) as errors:
            try:
                self.cli(*args)
            except SystemExit:
                self.fail(errors.getvalue())

    def test_idle_route_round_trip(self):
        capture = "dense_A_" + "0" * 32
        digests = {}
        for v in (1, 2):
            route = bench.route(False, False, farm="dense", capture=capture, route_version=v)
            digests[v] = hashlib.sha256(json.dumps(route, indent=2).encode()).hexdigest()
        self.assertEqual(digests[1], "2aed4333ab286177551269a51a8786c1669f908b514c92d9353fc2c7af53e714")
        self.assertEqual(digests[2], "992e697ffdd92a24a9fef780a4c41fdff1d0c6aadb2deddfa39aac551dd4146c")
        folder = self.root / bench.FOLDER
        self.stage_idle("stage", folder, self.frame_binary(), self.city, "--variant", "A", "--runtime", self.runtime,
                 "--scenario", "farm-idle-v1", "--mode", "performance")
        meta = json.loads((folder / "bench.json").read_text())
        route_bytes = (folder / "route.json").read_bytes()
        route = json.loads(route_bytes)
        self.assertEqual((meta["route_version"], meta["scenario"], meta["mode"]), (3, "farm-idle-v1", "performance"))
        self.assertNotIn("frame_requirements", meta)
        self.assertNotIn("frame_evidence", meta["build"])
        self.assertEqual(meta["probes"], 0)
        self.assertEqual(route["steps"]["106"], [f"chat /profiler mark farm_{meta['capture']}"])
        self.assertEqual(json.dumps(bench.route_for_manifest(meta), indent=2).encode(), route_bytes)
        self.assertNotIn("HORIZON_NX_FRAME_SMOKE", (folder / "env.txt").read_text())
        bench.validate_manifest(meta)
        for path in ("bench/options.txt", "env.txt", "args.txt"):
            with self.subTest(path=path), self.assertRaises(ValueError):
                bench.validate_manifest(meta | {"sha256": meta["sha256"] | {path: "0" * 64}})

        for flags in ([], ["--farm", "dense"]):
            with redirect_stderr(io.StringIO()) as errors, self.assertRaises(SystemExit):
                self.cli("report", self.runtime, "--log", self.log, "--variant", "A",
                         "--bench", folder / "bench.json", *flags)
            self.assertIn("v3", errors.getvalue())

    def test_idle_probes_require_an_instrumented_package(self):
        nro = self.frame_binary()
        member = self.frame_member()
        for variant in "BC":
            folder = self.root / variant
            self.stage_idle("stage", folder, nro, member, self.city, "--variant", variant, "--runtime", self.runtime,
                     "--smoke", "--scenario", "farm-idle-v1", "--mode", "performance")
            meta = json.loads((folder / "bench.json").read_text())
            self.assertEqual(meta["probes"], 1)
            self.assertEqual(bench.validate_manifest(meta)["member"], bench.digest(member))
            self.assertIn("HORIZON_NX_FRAME_SMOKE=1", (folder / "env.txt").read_text())
            meta["probes"] = 0
            with self.assertRaises(ValueError):
                bench.validate_manifest(meta)

    def test_frame_capabilities_keep_v2_route(self):
        folder = self.root / bench.FOLDER
        bench.stage(folder, self.frame_binary(evidence=True), None, self.city, "A", False,
                    runtime=self.runtime, farm="dense")
        meta = json.loads((folder / "bench.json").read_bytes())
        self.assertEqual(meta["route_version"], 2)
        self.assertNotIn("frame_requirements", meta)
        bench.validate_manifest(meta)
        with self.assertRaises(ValueError):
            bench.validate_manifest(meta | {"frame_requirements": None})

    def test_duplicate_capability_before_stage(self):
        nro = self.frame_binary(evidence=True, detailed=True)
        path = nro.parent / "build.json"
        path.write_text(path.read_text().replace('"frame_evidence":', '"frame_evidence":true,"frame_evidence":'))
        folder = self.root / bench.FOLDER
        with self.assertRaises(ValueError):
            bench.stage(folder, nro, None, self.city, "A", False, runtime=self.runtime,
                        scenario="farm-idle-v1", mode="frames")
        self.assertFalse(folder.exists())

    def test_invalid_idle_inputs_leave_no_directory(self):
        nro = self.frame_binary()
        folder = self.root / bench.FOLDER
        pair = ["--scenario", "farm-idle-v1", "--mode", "performance"]

        def reject(variant, flags, *member):
            with redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as error:
                self.cli("stage", folder, nro, *member, self.city, "--runtime", self.runtime,
                         "--variant", variant, *flags)
            self.assertEqual(error.exception.code, 2)
            self.assertFalse(folder.exists())

        for flags in (pair[:2], pair[2:], pair + ["--farm", "sparse"], pair[:-1] + ["frames"]):
            reject("A", flags)
        reject("A", pair[:-1] + ["diagnostics"])
        reject("A", pair + ["--cpu-epsilon-us", "0"])
        for variant in ("BASE", "M0", "B"):
            reject(variant, pair)
        reject("C", pair, self.runtime)
        reject("C", pair, self.frame_member(malformed=True))
        reject("A", pair, self.runtime)
        self.frame_binary(evidence=True, version=" ")
        reject("A", pair)
        self.frame_binary(evidence=True, override_id="unexpected")
        reject("A", pair)
        self.frame_binary(evidence=True)
        reject("B", pair, self.frame_member())
        path = nro.parent / "build.json"
        valid = json.loads(path.read_text())
        for field, value in (("frame_modes", None), ("frame_evidence", None), ("frame_evidence", True),
                             ("frame_evidence", 2), ("frame_modes", []), ("frame_modes", ["frames"]),
                             ("features", ["switch-mods"])):
            build = valid.copy()
            if value is None:
                del build[field]
            else:
                build[field] = value
            path.write_text(json.dumps(build))
            with self.subTest(field=field, value=value):
                reject("A", pair)
        path.write_text(json.dumps(valid))
        for mode in ("frames", "diagnostics"):
            reject("A", pair[:-1] + [mode])
        self.frame_binary(evidence=True, detailed=True)
        for value in ("-1", str(2**64), "1.5"):
            reject("A", pair[:-1] + ["frames", "--cpu-epsilon-us", value])
        self.stage_idle("stage", folder, nro, self.city, "--runtime", self.runtime, "--variant", "A",
                        *pair[:-1], "frames", "--cpu-epsilon-us", str(2**64 - 1))
        meta = json.loads((folder / "bench.json").read_bytes())
        self.assertEqual(meta["frame_detail"], dict(cpu_epsilon_us=2**64 - 1, gpu="frame_total",
                                                  diagnostics=[], memory_period_us=None))
        folder = self.root / "other" / bench.FOLDER
        self.binary("0.3.6M")
        reject("A", pair)

    def test_profiles_cannot_be_staged_in_the_checkout_or_through_a_link_to_it(self):
        repo = self.root / "game"
        repo.mkdir()
        (self.root / "link").symlink_to(repo)
        nro = self.binary("0.3.6")
        with patch.object(bench, "__file__", str(repo / "tools/atlas_bench.py")):
            for dest in (repo, self.root / "link"):
                with self.subTest(dest=dest), self.assertRaises(ValueError):
                    bench.stage(dest / bench.FOLDER, nro, None, self.city, "BASE",
                                False, runtime=self.runtime, farm="dense")
                self.assertFalse((repo / bench.FOLDER).exists())

    def test_configured_root_requires_a_new_folder_and_rejects_escape_before_writing(self):
        root = self.root / "private"
        os.environ["HORIZON_BENCH_ROOT"] = str(root)
        existing = root / "existing" / bench.FOLDER
        existing.mkdir(parents=True)
        (root / "link").symlink_to(self.root)
        nro = self.binary("0.3.6")
        for path in (existing, self.root / bench.FOLDER, root / ".." / bench.FOLDER, root / "link" / bench.FOLDER):
            with self.subTest(path=path), self.assertRaises((ValueError, FileExistsError)):
                bench.stage(path, nro, None, self.city, "BASE", False, runtime=self.runtime, farm="dense")
            self.assertFalse((path / "bench").exists())
        self.cli("stage", "--variant", "BASE", "--runtime", self.runtime, "--farm", "dense",
                 Path("fresh") / bench.FOLDER, nro, self.city)
        self.assertTrue((root / "fresh" / bench.FOLDER / "bench.json").is_file())

    def test_controls_stage_without_atlas_and_round_trip_to_a_paired_report(self):
        mods = bench.ryujinx.MODS.copy()
        self.enterContext(patch.object(bench.ryujinx, "MODS", mods))
        reports = []
        for variant in ("BASE", "M0", "A"):
            nro = self.binary("0.3.6" if variant == "BASE" else "0.3.6M")
            if variant == "A":
                for name in ("appleskin_hzn-0.2.3.hmod", "zoom-3.0.3.hmod"):
                    (self.root / name).write_text(name)
                    mods[name] = bench.digest(self.root / name)
            for i in range(1, 4):
                folder = self.root / f"{variant}{i}" / bench.FOLDER
                options = ("--variant", variant, "--farm", "sparse")
                self.cli("stage", folder, nro, self.city, "--runtime", self.runtime, *options)
                staged = folder / "bench"
                expected = ["appleskin_hzn-0.2.3.hmod", "zoom-3.0.3.hmod"] if variant == "A" else []
                self.assertEqual(sorted(p.name for p in (staged / "horizon-mods").iterdir()), expected)
                steps = json.loads((folder / "route.json").read_text())["steps"]
                rows = ["us,scene,event,values"]
                for actions in steps.values():
                    for action in actions:
                        self.assertNotIn("/atlasbench", action)
                        if action.startswith(bench.MARK):
                            scene = action.removeprefix(bench.MARK)
                            self.assertLessEqual(len(scene), 48)
                            count = 1200 if scene.startswith("farm_sparse_") else 200 if scene.endswith("_look") else 1
                            for _ in range(count):
                                rows.append(f"{len(rows)*50000},{scene},frame,50,5,4,0.2,0")
                rows.append(f"{len(rows)*50000},finish,end,0")
                csv = folder / "report.csv"
                csv.write_text("\n".join(rows))
                log = folder / "latest.log"
                capture = json.loads((folder / "bench.json").read_text())["capture"]
                log.write_text(f"[INFO] Horizon: Atlas Bench capture {capture}\n" + self.log.read_text())
                result = self.cli("report", csv, "--log", log, "--bench", folder / "bench.json",
                                  "--repeat", i, "--clocks", 1020, 460, 1600, *options)
                self.assertTrue(result["complete"])
                path = folder / "report.json"
                path.write_text(json.dumps(result))
                reports.append(path)
        with self.assertRaisesRegex(ValueError, "log capture"):
            self.cli("report", csv, "--log", reports[0].parent / "latest.log", "--bench", folder / "bench.json",
                     "--repeat", i, "--clocks", 1020, 460, 1600, *options)
        result = self.cli("compare", "--controls", *reports)
        self.assertTrue(result["scenes"]["farm"]["M0-BASE"]["inconclusive"])
        runs = [json.loads(p.read_text()) for p in reports]
        runs[1]["game_log"] = runs[0]["game_log"]
        with self.assertRaisesRegex(ValueError, "reused game log"):
            bench.atlas_farm.compare(runs, controls=True)

    def test_current_and_archived_controls_check_the_release_channel(self):
        for version in ("0.3.6", "0.3.6M", "0.3.8", "0.3.8M"):
            with self.subTest(version=version):
                folder = self.root / version / bench.FOLDER
                variant = "M0" if version.endswith("M") else "BASE"
                bench.stage(folder, self.binary(version), None, self.city, variant, False,
                            runtime=self.runtime, farm="dense")
                meta = json.loads((folder / "bench.json").read_text())
                bench.validate_manifest(meta)
                meta["release"]["repository"] = "other/horizon-nx"
                with self.assertRaisesRegex(ValueError, "channel"):
                    bench.validate_manifest(meta)

    def test_empty_controls_require_the_correct_build(self):
        for variant, version in (("BASE", "0.3.6M"), ("M0", "0.3.6")):
            with self.subTest(variant=variant), self.assertRaises(ValueError):
                bench.stage(self.root / variant / bench.FOLDER, self.binary(version), None, self.city,
                            variant, False, runtime=self.runtime, farm="dense")

    def test_missing_passport_or_extra_package_invalidates_a_control(self):
        folder = self.root / bench.FOLDER
        nro = self.binary("0.3.6M", passport=False)
        with self.assertRaisesRegex(ValueError, "build.json"):
            bench.stage(self.root / "no-passport" / bench.FOLDER, nro, None, self.city, "M0",
                        False, runtime=self.runtime, farm="dense")
        bench.stage(folder, self.binary("0.3.6M"), None, self.city, "M0", False, runtime=self.runtime, farm="dense")
        meta = json.loads((folder / "bench.json").read_text())
        meta["sha256"]["bench/horizon-mods/unwanted.hmod"] = "0" * 64
        with self.assertRaises(ValueError):
            bench.validate_manifest(meta)

    def test_a_keeps_the_old_optional_member_syntax_without_an_atlas_file_or_passport(self):
        mods = bench.ryujinx.MODS.copy()
        for name in mods:
            if not name.startswith("world_atlas-"):
                (self.root / name).touch()
                mods[name] = bench.digest(self.root / name)
        self.enterContext(patch.object(bench.ryujinx, "MODS", mods))
        self.cli("stage", self.root / bench.FOLDER, self.binary("0.3.6M", passport=False),
                 "missing.hmod", self.city, "--variant", "A", "--runtime", self.runtime, "--farm", "dense")
        self.assertFalse(any((self.root / bench.FOLDER / "bench/horizon-mods").glob("world_atlas*")))


class HookProfileTest(unittest.TestCase):
    def test_nested_fuel_exhaustion_belongs_to_one_outer_hook(self):
        rows = ["us,scene,event,values", "10,farm,frame,17,6,3,0.5,0",
                "15,farm,hook,77,30,940,65536,fuel,1,0,8,88",
                "18,farm,hook,99,45,370,131072,refused,3,16,24,99", "50,finish,end,0"]
        scene = bench.analyse(rows)["scenes"]["farm"]
        self.assertEqual(scene["outcomes"], {"fuel": 1, "refused": 1})
        self.assertEqual(scene["stops"], 1)
        self.assertEqual(scene["hooks"]["77"]["failure_hooks"], {"88": 1})
        self.assertEqual(scene["hooks"]["99"]["traffic"], {"calls": 3, "in_bytes": 16, "out_bytes": 24})
        self.assertEqual(scene["hooks"]["99"]["peak_bytes"], 131072)

    def test_refusal_is_distinct_from_a_stopped_group_in_legacy_captures(self):
        errors = set()
        events = bench.runtime_errors("wasm refusal: libworld_atlas.so hook 27: refused", errors)
        self.assertEqual(events, {"refused": 1})
        self.assertFalse(errors)
        rows = ["us,scene,event,values", "1,city,frame,20,10,5,0.5,0", "2,city,hook,99,15,50,100,refused",
                "3,finish,end,0"]
        report = bench.analyse(rows)
        self.assertEqual(report["scenes"]["city"]["stops"], 0)
        self.assertNotIn("city hook failure", report["errors"])
        self.assertNotIn("fault or refused hook", report["errors"])

    def test_distinguishes_continuous_backlog_from_wait_for_a_slot(self):
        report = bench.analyse([
            "us,scene,event,values",
            "1000,city,probe,4,1,2,0,0,0,4,0,1,0,0,0",
            "1200,city,probe,10,4,125,1,0,0,0,0,0,0,0,0",
            "51000,city,probe,4,0,2,0,0,0,3,1,1,0,0,0",
            "52000,city,probe,10,4,0,0,1,0,0,0,0,0,0,0",
            "53000,finish,end,0"])
        storage = report["scenes"]["city"]["storage"]
        self.assertEqual(report["longest_continuous_backlog_ms"], 50)
        self.assertEqual(storage["slot_wait_ms_peak"], 125)
        self.assertEqual(storage["slot_wait_ms_end"], 0)
        self.assertEqual(storage["resident_peak"], 4)
        self.assertEqual(storage["decoding_peak"], 1)
