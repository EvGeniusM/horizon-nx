"""Integration checks for the native bench-reset helper. Only temporary SD trees."""
import hashlib
from itertools import product
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from unittest.mock import patch

import atlas_bench
import nx_profiles
from test_atlas_bench import ControlFixture

BINARY = Path(sys.argv.pop(1)).resolve() if __name__ == "__main__" else None
TARGET = atlas_bench.FOLDER
WORLD = "bench/saves/" + atlas_bench.WORLD
TOOLS = Path(__file__).parent.resolve()
NEAR = "dimensions/minecraft/overworld/region/r.2.2.mca"
FAR = "dimensions/minecraft/overworld/region/r.9.9.mca"


def digest(data):
    return hashlib.sha256(data).hexdigest()


class FrameLaunch(ControlFixture, unittest.TestCase):
    def profile(self, smoke, variant, *, evidence=False, mode="performance", detailed=False):
        source = self.root / f"{smoke}-{variant}-{evidence}-{mode}" / TARGET
        (self.city / "level.dat").write_bytes(b"seed")
        member = self.frame_member(evidence=evidence) if variant != "A" else None
        nro = self.frame_binary(evidence=evidence, detailed=detailed)
        atlas_bench.stage(source, nro, member, self.city, variant, smoke, runtime=self.runtime,
                          scenario="farm-idle-v1", mode=mode,
                          cpu_epsilon_us=0 if mode != "performance" and not smoke else None)
        run = source.parent / "run"
        nx_profiles.new(source, run)
        boot = run / "boot"
        nx_profiles.archive(run, boot, reusable=True)
        root = boot
        if smoke:
            root = run / "data"
            root.mkdir()
            (boot / "profile.hzb").rename(root / "profile.hzb")
        nx_profiles.archive(run, root / "world.hzb")
        return root, boot

    def launch(self, root, boot, success=True):
        args = ["--launch", root] if root == boot else ["--launch-smoke", root, boot]
        run = subprocess.run([BINARY, *args], text=True, capture_output=True)
        self.assertEqual(run.returncode == 0, success, run.stdout + run.stderr)
        return Path(run.stdout.strip())

    def test_frame_requirements_round_trip(self):
        for smoke, variant, mode in product((False, True), "ABC", ("performance", "frames", "diagnostics")):
            with self.subTest(smoke=smoke, variant=variant, mode=mode):
                root, boot = self.profile(smoke, variant, evidence=True, mode=mode, detailed=True)
                template = json.loads((root.parent.parent / TARGET / "bench.json").read_bytes())
                self.assertIn("frame_requirements", template)
                req = template["frame_requirements"]
                ids = ["appleskin_hzn", "zoom"] if variant == "A" else ["appleskin_hzn", "world_atlas", "zoom"]
                self.assertEqual([item["id"] for item in req["components"]], ids)
                expected = {"A": (None, None, None), "B": (True, 0, 0), "C": (True, 15, 1)}
                self.assertEqual((req["auto"], req["radar_mask"], req["expected_blips"]), expected[variant])
                self.assertEqual((req["backend"], req["render_path"]), ("deko3d", "wgpu"))
                launch = self.launch(root, boot)
                result = json.loads((launch / "bench.json").read_bytes())
                self.assertEqual(result["mode"], mode)
                if mode == "performance":
                    self.assertNotIn("frame_detail", result)
                else:
                    memory = mode == "diagnostics"
                    self.assertEqual(result["frame_detail"], dict(
                        cpu_epsilon_us=None if smoke else 0, gpu="frame_total",
                        diagnostics=["memory"] if memory else [], memory_period_us=10_000_000 if memory else None))
                self.assertEqual(result["frame_requirements"], req)
                self.assertEqual(result["probes"], int(variant in ("B", "C")))
                self.assertNotEqual(result["capture"], template["capture"])
                reserved = json.loads((root.parent / "bench.json").read_bytes())
                self.assertNotEqual(result["capture"], reserved["capture"])
                self.assertEqual(reserved["frame_requirements"], req)

    def test_v3_launch_twice(self):
        for smoke in (False, True):
            for variant in "ABC":
                with self.subTest(smoke=smoke, variant=variant):
                    root, boot = self.profile(smoke, variant)
                    inputs = [p for d in {root, boot} for p in d.iterdir()]
                    before_inputs = [digest(p.read_bytes()) for p in inputs]
                    first = self.launch(root, boot)
                    (first / "route.started").touch()
                    before_first = nx_profiles.inventory(first)
                    world = root / "play/saves" / atlas_bench.WORLD
                    options = root / "play/options.txt"
                    original = options.read_bytes()
                    (world / "level.dat").write_bytes(b"used")
                    options.write_bytes(b"changed")
                    second = self.launch(root, boot)
                    self.assertNotEqual(first.name, second.name)
                    self.assertEqual(second.parent, root / "results")
                    meta = json.loads((second / "bench.json").read_bytes())
                    self.assertEqual(meta["capture"], second.name)
                    route = (second / "route.json").read_bytes()
                    self.assertEqual(digest(route), meta["sha256"]["route.json"])
                    self.assertEqual(route, nx_profiles.scenario(meta))
                    self.assertEqual((world / "level.dat").read_bytes(), b"seed")
                    self.assertEqual(options.read_bytes(), original)
                    self.assertEqual(before_inputs, [digest(p.read_bytes()) for p in inputs])
                    self.assertEqual(before_first, nx_profiles.inventory(first))
                    if smoke:
                        for path in boot.iterdir():
                            (root / path.name).write_bytes(path.read_bytes())
                        before = nx_profiles.inventory(root)
                        self.launch(root, root, False)
                        self.assertEqual(nx_profiles.inventory(root), before)

    def test_v3_rejects_before_scratch(self):
        for evidence in (False, True):
            for smoke in (False, True):
                with self.subTest(smoke=smoke, evidence=evidence):
                    self.reject_changes(smoke, evidence)

        self.reject_changes(False, True, "diagnostics")

    def reject_changes(self, smoke, evidence, mode="performance"):
        root, boot = self.profile(smoke, "B", evidence=evidence, mode=mode, detailed=mode != "performance")
        old = self.launch(root, boot)
        (old / "route.started").touch()
        (root / "play/options.txt").write_bytes(b"keep")
        run = root.parent
        source = run / TARGET
        meta = json.loads((source / "bench.json").read_bytes())
        self.assertEqual("frame_requirements" in meta, evidence)
        original = (source / "route.json").read_bytes()
        new_cases = ("no_modes", "no_evidence", "boolean", "unknown", "empty", "wrong_mode", "missing",
                     "id", "hash", "runtime", "mask", "extra_id") if evidence else ()
        detail_cases = ("no_detail", "old_modes", "bad_epsilon", "bad_gpu", "bad_period", "extra_source",
                        "duplicate_modes") if mode != "performance" else ("unexpected_detail",)
        duplicates = {"dup_mode": ("mode", "null"), "dup_id": ("id", "null"),
                      "dup_evidence": ("frame_evidence", "true"), "dup_cpu": ("cpu_epsilon_us", "-1")
                      } if mode != "performance" else {}
        for case in (*duplicates, *detail_cases, *new_cases, "mode_object", "mode", "smoke",
                     "variant", "capture", "command", "nbt", "marker", "extra",
                     "probes", "world", "nro", "play", "build", "bench/horizon-mods.txt",
                     *atlas_bench.launch_files(smoke, True), "radar"):
            with self.subTest(case=case):
                route = json.loads(original)
                changed = json.loads(json.dumps(meta))
                edited = None
                if case.endswith(".txt"):
                    edited = (source / case).read_bytes()
                    data = edited + b"changed"
                    if case == "bench/horizon-mods.txt":
                        data = edited.replace(b"mod.world_atlas:true", b"mod.world_atlas:false")
                    self.assertNotEqual(data, edited)
                    (source / case).write_bytes(data)
                    changed["sha256"][case] = digest(data)
                    if not case.startswith("bench/"):
                        (boot / case).write_bytes(data)
                elif case == "mode_object":
                    changed["mode"] = {mode: None}
                elif case == "unexpected_detail":
                    changed["frame_detail"] = None
                elif case == "no_detail":
                    del changed["frame_detail"]
                elif case == "old_modes":
                    changed["build"]["frame_modes"] = ["performance"]
                elif case == "duplicate_modes":
                    changed["build"]["frame_modes"].append("diagnostics")
                elif case == "bad_epsilon":
                    changed["frame_detail"]["cpu_epsilon_us"] = True
                elif case == "bad_gpu":
                    changed["frame_detail"]["gpu"] = "disabled"
                elif case == "bad_period":
                    changed["frame_detail"]["memory_period_us"] = 1
                elif case == "extra_source":
                    changed["frame_detail"]["diagnostics"].append("other")
                elif case == "no_modes":
                    del changed["build"]["frame_modes"]
                elif case == "no_evidence":
                    del changed["build"]["frame_evidence"]
                elif case in ("boolean", "unknown"):
                    changed["build"]["frame_evidence"] = True if case == "boolean" else 2
                elif case in ("empty", "wrong_mode"):
                    changed["build"]["frame_modes"] = [] if case == "empty" else ["frames"]
                elif case == "missing":
                    del changed["frame_requirements"]
                elif case in ("id", "hash", "runtime", "mask", "extra_id"):
                    req = changed["frame_requirements"]
                    if case == "extra_id":
                        req["components"].append(req["components"][0])
                    elif case == "mask":
                        req["radar_mask"] = 15
                    elif case == "runtime":
                        req["runtime_sha256"] = digest(b"other")
                    else:
                        req["components"][0]["id" if case == "id" else "sha256"] = digest(b"other")
                elif case == "command":
                    route["steps"]["1"] = ["chat /kill @s"]
                elif case == "nbt":
                    route["steps"]["6"][0] = route["steps"]["6"][0].replace("NoAI:1b", "NoAI:0b")
                elif case == "marker":
                    route["steps"]["5"] = route["steps"][str(route["ticks"])]
                elif case == "extra":
                    changed["sha256"]["unexpected"] = digest(b"")
                elif case == "world":
                    changed["world_sha256"] = digest(b"other")
                elif case == "nro":
                    (boot / "horizon.nro").write_bytes(b"other")
                elif case == "play":
                    (root / "play/.atlas-play-v1").unlink()
                elif case == "build":
                    del changed["build"]["sha256"], changed["original"]
                elif case == "radar":
                    name = next(key for key in changed["sha256"] if key.endswith("/radar_items"))
                    (source / name).write_bytes(b"true")
                    changed["sha256"][name] = digest(b"true")
                elif case not in duplicates:
                    changed[case] = dict(mode="frames", smoke=0, variant="M0", capture="dense_B_short",
                                         probes=True)[case]
                data = nx_profiles.encode(route)
                changed["sha256"]["route.json"] = digest(data)
                (source / "route.json").write_bytes(data)
                passport = nx_profiles.encode(changed)
                if case in duplicates:
                    key, invalid = duplicates[case]
                    field = f'"{key}":'.encode()
                    self.assertIn(field, passport)
                    passport = passport.replace(field, field + invalid.encode() + b"," + field, 1)
                (source / "bench.json").write_bytes(passport)
                (run / "manifest.json").write_bytes(nx_profiles.encode(nx_profiles.inventory(source)))
                # Bypass only the PC policy so the real packer recomputes all archive hashes.
                with patch.object(nx_profiles, "verified_inputs", return_value=(meta, original)):
                    nx_profiles.archive(run, run / Path(case).name, reusable=True)
                (run / Path(case).name / "profile.hzb").replace(root / "profile.hzb")
                before = nx_profiles.inventory(root)
                try:
                    self.launch(root, boot, False)
                    self.assertEqual(before, nx_profiles.inventory(root))
                finally:
                    if edited is not None:
                        (source / case).write_bytes(edited)
                        if not case.startswith("bench/"):
                            (boot / case).write_bytes(edited)
                if case == "nro":
                    (boot / "horizon.nro").write_bytes((source / "horizon.nro").read_bytes())
                if case == "play":
                    (root / "play/.atlas-play-v1").write_bytes(b"AtlasSpruce263\n")


class Restore(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.sd = self.root / "switch"
        self.live = self.sd / TARGET
        self.helper = self.sd / "bench-reset"
        self.helper.mkdir(parents=True)
        self.world = self.live / WORLD
        (self.world / "dimensions").mkdir(parents=True)
        (self.world / "level.dat").write_bytes(b"seed")
        (self.world / "dimensions/r.0.0.mca").touch()
        (self.world / NEAR).parent.mkdir(parents=True)
        (self.world / NEAR).write_bytes(b"route")
        (self.world / FAR).write_bytes(b"unvisited")
        (self.live / "bench/horizon-mods").mkdir()
        (self.live / "perf").mkdir()
        for name, data in {"args.txt": "--game-dir bench --world AtlasSpruce263\n",
                           "env.txt": "HORIZON_ATLAS_BENCH=AtlasSpruce263\n", "client.txt": "\n",
                           "bench/options.txt": "horizonSwitchCpuHigh:true\n", "horizon.nro": "binary",
                           "bench/horizon-mods.txt": "", "bench/horizon-wasm-std.wasm": "runtime"}.items():
            (self.live / name).write_text(data)
        route = atlas_bench.route(False, False, farm="dense", capture="dense_M0_original")
        (self.live / "route.json").write_text(json.dumps(route, indent=2))
        meta = dict(variant="M0", farm="dense", smoke=False, capture="dense_M0_original", route_version=2,
                    world_sha256=digest(json.dumps([(NEAR, digest(b"route")), (FAR, digest(b"unvisited")),
                                                   ("dimensions/r.0.0.mca", digest(b"")),
                                                   ("level.dat", digest(b"seed"))]).encode()),
                    sha256={p.relative_to(self.live).as_posix(): digest(p.read_bytes())
                            for p in self.live.rglob("*") if p.is_file() and not p.is_relative_to(self.world)})
        (self.live / "bench.json").write_text(json.dumps(meta))
        for name in ("one", "two", "three"):
            self.pack("new", "switch/" + TARGET, name)
        self.pack("seed", "one", "switch/bench-reset/world.hzb")
        self.request("two", "one")
        for name in ("bench.json", "route.json"):
            (self.live / name).write_bytes((self.root / "one" / name).read_bytes())
        self.play()

    def pack(self, *args):
        subprocess.run([sys.executable, TOOLS / "nx_profiles.py", *args], check=True,
                       env=dict(os.environ, HORIZON_BENCH_ROOT=str(self.root)), stdout=subprocess.DEVNULL)

    def request(self, new, previous):
        self.pack("request", new, previous, "switch/bench-reset/next.hzb")

    def play(self):
        (self.world / "level.dat").write_bytes(b"used")  # same size, different bytes
        (self.world / "entities").mkdir()
        (self.world / "entities" / "new").write_bytes(b"spawned")
        (self.live / "bench/options.txt").write_text("changed")
        (self.live / "route.started").touch()
        (self.live / "route.done").write_text("done")
        (self.live / "report.json").write_text("report")

    def restore(self, success=True):
        result = subprocess.run([BINARY, self.sd], text=True, capture_output=True)
        self.assertEqual(result.returncode == 0, success, result.stdout + result.stderr)

    def test_two_runs_restore_exact_world_without_rewriting_identical_files(self):
        empty = self.world / "dimensions/r.0.0.mca"
        os.utime(empty, (10, 10))
        for name in ("two", "three"):
            self.restore()
            for item in ("bench.json", "route.json", "bench/options.txt"):
                self.assertEqual((self.live / item).read_bytes(), (self.root / name / TARGET / item).read_bytes())
            self.assertEqual((self.world / "level.dat").read_bytes(), b"seed")
            self.assertFalse((self.world / "entities").exists())
            self.assertEqual(empty.stat().st_mtime, 10)
            self.assertFalse((self.live / "route.started").exists())
            self.assertFalse((self.live / "route.done").exists())
            self.assertTrue(any(f.read_text() == "report" for f in self.helper.rglob("report.json")))
            self.play()
            self.restore(False)  # consumed request must not clear a played run
            self.assertTrue((self.live / "route.started").exists())
            if name == "two":
                (self.helper / "next.hzb").unlink()
                self.request("three", "two")

    def test_resume_after_passport_write_requires_the_same_request(self):
        # Power loss after the new passport landed but before removing the old lock.
        old = json.loads((self.live / "bench.json").read_text())["capture"]
        archive = self.helper / "history" / old
        archive.mkdir(parents=True)
        (self.live / "bench.json").rename(archive / "bench.json")
        data = (self.root / "two" / "bench.json").read_bytes()
        (self.live / "bench.json").write_bytes(data)
        lock = self.live / "route.started"
        lock.write_text(digest(data))
        request = self.helper / "next.hzb"
        request.rename(self.helper / "paused.hzb")
        self.request("three", "one")
        self.restore(False)
        self.assertEqual(lock.read_text(), digest(data))
        self.assertEqual((self.world / "level.dat").read_bytes(), b"used")
        request.unlink()
        (self.helper / "paused.hzb").rename(request)
        self.restore()
        self.assertFalse(lock.exists())
        self.assertEqual((self.world / "level.dat").read_bytes(), b"seed")
        self.play()
        self.restore(False)
        self.assertTrue(lock.exists())

    def test_another_save_blocks_reset_before_any_changes(self):
        other = self.world.parent / "another"
        other.mkdir()
        (other / "level.dat").write_bytes(b"keep")
        self.restore(False)
        self.assertEqual((other / "level.dat").read_bytes(), b"keep")
        self.assertFalse((self.helper / "history").exists())
        self.assertEqual((self.world / "level.dat").read_bytes(), b"used")

    def test_corrupt_pack_and_wrong_binary_leave_the_last_run_intact(self):
        for file in (self.helper / "world.hzb", self.helper / "next.hzb", self.live / "horizon.nro"):
            data = file.read_bytes()
            file.write_bytes(data[:-1] + bytes([data[-1] ^ 1]))
            self.restore(False)
            self.assertTrue((self.live / "route.done").is_file())
            self.assertEqual((self.world / "level.dat").read_bytes(), b"used")
            file.write_bytes(data)

    def test_repeat_without_reset_or_new_inputs_after_interrupted_and_complete_runs(self):
        self.pack("reusable", "two", "installed")
        profile = self.root / "installed"
        # The same immutable inputs are read on every process start.
        seed = self.helper / "world.hzb"
        seed.rename(profile / "world.hzb")
        originals = {p.name: digest(p.read_bytes()) for p in profile.iterdir()}
        captures = set()
        for attempt in range(3):
            run = subprocess.run([BINARY, "--launch", profile], check=True, capture_output=True, text=True)
            result = Path(run.stdout.strip())
            meta = json.loads((result / "bench.json").read_text())
            capture = meta["capture"]
            self.assertNotIn(capture, captures)
            captures.add(capture)
            self.assertEqual(result.name, capture)
            self.assertEqual(result.parent, profile / "results")
            route = (result / "route.json").read_bytes()
            self.assertIn(b"farm_" + capture.encode(), route)
            self.assertEqual(digest(route), meta["sha256"]["route.json"])
            self.assertFalse((result / "route.started").exists())
            game = profile / "play"
            world = game / "saves" / atlas_bench.WORLD
            self.assertEqual((world / "level.dat").read_bytes(), b"seed")
            self.assertFalse((world / "entities").exists())
            self.assertFalse((game / "horizon-mods/.horizon-mod-data").exists())
            self.assertFalse((game / "horizon-mod-data").exists())
            self.assertTrue((game / "options.txt").read_text().startswith("horizonSwitchCpuHigh:true"))
            if attempt:
                self.assertEqual((game / ".horizon-cache/warm").read_bytes(), b"keep")
            (game / ".horizon-cache").mkdir(exist_ok=True)
            (game / ".horizon-cache/warm").write_bytes(b"keep")
            (world / "level.dat").write_bytes(b"used")
            (world / "entities").mkdir()
            (world / "entities/cows").write_bytes(b"100")
            (game / "horizon-mods/.horizon-mod-data").mkdir()
            (game / "horizon-mod-data").mkdir()
            (game / "horizon-mod-data/map").write_bytes(b"from the previous run")
            (game / "options.txt").write_text("changed")
            (result / "route.started").touch()
            if attempt:
                (result / "route.done").touch()
            (result / "sample.csv").write_text(capture)
        for capture in captures:
            self.assertEqual((profile / "results" / capture / "sample.csv").read_text(), capture)
        for name, sha in originals.items():
            self.assertEqual(digest((profile / name).read_bytes()), sha)

    def test_used_regions_are_fresh_before_measurement_and_other_regions_load_on_demand(self):
        profile = self.root / "installed"
        self.pack("reusable", "two", "installed")
        (self.helper / "world.hzb").rename(profile / "world.hzb")
        args = [BINARY, "--launch", profile]
        subprocess.run(args, check=True, capture_output=True)
        world = profile / "play/saves" / atlas_bench.WORLD
        close = world / NEAR
        far = world / FAR
        self.assertEqual(close.read_bytes(), b"route")
        self.assertFalse(far.exists())
        close.write_bytes(b"dirty")
        subprocess.run([*args, f"saves/{atlas_bench.WORLD}/{FAR}"], check=True, capture_output=True)
        self.assertEqual(close.read_bytes(), b"route")
        self.assertEqual(far.read_bytes(), b"unvisited")

    def test_reusable_does_not_clean_an_unowned_game_directory(self):
        self.pack("reusable", "two", "installed")
        profile = self.root / "installed"
        (self.helper / "world.hzb").rename(profile / "world.hzb")
        (profile / "play").mkdir()
        other = profile / "play/options.txt"
        other.write_text("important")
        run = subprocess.run([BINARY, "--launch", profile], capture_output=True)
        self.assertNotEqual(run.returncode, 0)
        self.assertEqual(other.read_text(), "important")

    def test_links_cannot_escape_the_dedicated_save(self):
        other = self.root / "other"
        other.mkdir()
        (other / "save").write_bytes(b"important")
        (self.world / "link").symlink_to(other, target_is_directory=True)
        self.restore(False)
        self.assertEqual((other / "save").read_bytes(), b"important")
        self.assertEqual((self.world / "level.dat").read_bytes(), b"used")


if __name__ == "__main__":
    unittest.main()
