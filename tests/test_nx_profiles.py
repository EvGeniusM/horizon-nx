"""Exercise the local profile CLI against synthetic files only."""

from contextlib import redirect_stderr, redirect_stdout
import hashlib
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

if sys.platform != 'linux':
    raise unittest.SkipTest('NX profiles require Linux directory descriptors')

TOOLS = Path(__file__).resolve().parents[1] / "tools"
sys.path.insert(0, str(TOOLS))
try:
    import atlas_bench
    import nx_profiles
    from test_atlas_bench import ControlFixture
finally:
    sys.path.pop(0)


def sha(data):
    return hashlib.sha256(data).hexdigest()


class FrameProfiles(ControlFixture, unittest.TestCase):
    def reject(self, *args):
        with patch.object(sys, "argv", ["nx_profiles.py", *args]), redirect_stdout(io.StringIO()), \
                redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as error:
            nx_profiles.main()
        self.assertEqual(error.exception.code, 2)
        self.assertFalse((self.root / args[-1]).exists())

    def test_v2_rechecks_frame_build_before_new_and_archive(self):
        template = self.root / atlas_bench.FOLDER
        atlas_bench.stage(template, self.frame_binary(evidence=True), None, self.city, "A", False,
                          runtime=self.runtime, farm="dense")
        run = self.root / "run"
        nx_profiles.new(template, run)
        profile = run / atlas_bench.FOLDER
        meta = json.loads((profile / "bench.json").read_bytes())
        self.assertEqual(meta["route_version"], 2)
        meta["build"]["features"].remove("deko3d")
        for path in (profile, run):
            (path / "bench.json").write_bytes(nx_profiles.encode(meta))
        (run / "manifest.json").write_bytes(nx_profiles.encode(nx_profiles.inventory(profile)))

        with self.subTest(action="new"):
            with self.assertRaisesRegex(ValueError, "deko3d"):
                nx_profiles.new(profile, self.root / "new")
            self.assertFalse((self.root / "new").exists())
        with self.subTest(action="archive"):
            with self.assertRaisesRegex(ValueError, "deko3d"):
                nx_profiles.archive(run, self.root / "boot", reusable=True)
            self.assertFalse((self.root / "boot").exists())

    def test_duplicate_tolerance_before_new(self):
        source = self.root / "template"
        atlas_bench.stage(source, self.frame_binary(evidence=True, detailed=True), None, self.city,
                          "A", True, runtime=self.runtime, scenario="farm-idle-v1", mode="frames", cpu_epsilon_us=7)
        path = source / "bench.json"
        path.write_text(path.read_text().replace('"cpu_epsilon_us":', '"cpu_epsilon_us":-1,"cpu_epsilon_us":'))
        with self.assertRaises(ValueError):
            nx_profiles.new(source, self.root / "run")
        self.assertFalse((self.root / "run").exists())

    def test_frame_detail_rechecked_before_new(self):
        source = self.root / "template"
        atlas_bench.stage(source, self.frame_binary(evidence=True, detailed=True), None,
                          self.city, "A", True, runtime=self.runtime, scenario="farm-idle-v1", mode="frames")
        path = source / "bench.json"
        original = json.loads(path.read_bytes())
        detail, build = original["frame_detail"], original["build"]
        for change in (dict(mode="performance"), dict(mode="diagnostics"), dict(frame_detail=None),
                       dict(build=dict(build, frame_modes=["performance"])),
                       *(dict(frame_detail=dict(detail, cpu_epsilon_us=x)) for x in (False, 1.0, -1, 2**64)),
                       dict(frame_detail=dict(detail, memory_period_us=10_000_000)),
                       dict(frame_detail=dict(detail, gpu="disabled")),
                       dict(frame_detail=dict(detail, cpu="thread_ticks"))):
            path.write_bytes(nx_profiles.encode(original | change))
            with self.subTest(change=change), self.assertRaises(ValueError):
                nx_profiles.new(source, self.root / "run")
            self.assertFalse((self.root / "run").exists())

    def test_frame_requirements_recheck(self):
        source = self.root / "template"
        atlas_bench.stage(source, self.frame_binary(evidence=True), self.frame_member(evidence=True),
                          self.city, "B", True, runtime=self.runtime, scenario="farm-idle-v1", mode="performance")
        path = source / "bench.json"
        original = path.read_bytes()
        for case in ("id", "sha256", "version", "radar_mask", "missing", "extra", "runtime_sha256", "probes"):
            meta = json.loads(original)
            self.assertIn("frame_requirements", meta)
            req = meta["frame_requirements"]
            if case == "missing":
                del meta["frame_requirements"]
            elif case == "extra":
                req["components"].append(req["components"][0])
            elif case in ("radar_mask", "runtime_sha256"):
                req[case] = 15 if case == "radar_mask" else "0" * 64
            else:
                req["components"][0][case] = 0 if case == "probes" else "0" * 64
            path.write_bytes(nx_profiles.encode(meta))
            with self.subTest(case=case), self.assertRaises(ValueError):
                nx_profiles.new(source, self.root / "run")
            self.assertFalse((self.root / "run").exists())

    def test_v3_rechecks_package_after_hash_replacement(self):
        os.environ["HORIZON_BENCH_ROOT"] = str(self.root)
        nro = self.frame_binary()
        for variant in "BC":
            source = self.root / variant
            atlas_bench.stage(source, nro, self.frame_member(), self.city, variant, True, runtime=self.runtime,
                              scenario="farm-idle-v1", mode="performance")
            run = self.root / ("run" + variant)
            nx_profiles.new(source, run)
            nx_profiles.archive(run, run / "boot", reusable=True)
            profile = run / atlas_bench.FOLDER
            replacement = b"" if variant == "B" else self.frame_member(malformed=True).read_bytes()
            for folder in (source, profile):
                member = next((folder / "bench/horizon-mods").glob("world_atlas-*.hmod"))
                member.write_bytes(replacement)
                meta = json.loads((folder / "bench.json").read_text())
                meta["sha256"][str(member.relative_to(folder))] = sha(replacement)
                (folder / "bench.json").write_bytes(nx_profiles.encode(meta))
            (run / "bench.json").write_bytes((profile / "bench.json").read_bytes())
            (run / "manifest.json").write_bytes(nx_profiles.encode(nx_profiles.inventory(profile)))
            with self.subTest(variant=variant, action="new"):
                self.reject("new", source.name, "new" + variant)
            with self.subTest(variant=variant, action="reusable"):
                self.reject("reusable", run.name, "out" + variant)

    def test_v3_rejects_repeated_id_before_creating_run(self):
        os.environ["HORIZON_BENCH_ROOT"] = str(self.root)
        source = self.root / "template"
        atlas_bench.stage(source, self.frame_binary(), None, self.city, "A", True, runtime=self.runtime,
                          scenario="farm-idle-v1", mode="performance")
        capture = json.loads((source / "bench.json").read_text())["capture"]
        with patch.object(atlas_bench, "capture_id", return_value=capture):
            self.reject("new", source.name, "run")

    def test_v3_reusable_only(self):
        nro = self.frame_binary()
        template = self.root / atlas_bench.FOLDER
        for smoke in (False, True):
            with self.subTest(smoke=smoke):
                source = self.root / str(smoke) / template.name
                atlas_bench.stage(source, nro, None, self.city, "A", smoke, runtime=self.runtime,
                                  scenario="farm-idle-v1", mode="performance")
                before = nx_profiles.inventory(source)
                run = source.parent / "run"
                nx_profiles.new(source, run)
                profile = run / template.name
                self.assertEqual(nx_profiles.check(run / "manifest.json", profile)[0], 0)
                nx_profiles.archive(run, run / "seed.hzb")
                nx_profiles.archive(run, run / "boot", reusable=True)
                self.assertTrue((run / "boot/profile.hzb").is_file())
                self.assertEqual(nx_profiles.inventory(source), before)
                old = json.loads((source / "bench.json").read_text())
                new = json.loads((run / "bench.json").read_text())
                self.assertNotEqual(old["capture"], new["capture"])
                self.assertNotEqual(old["sha256"]["route.json"], new["sha256"]["route.json"])
                route = (source / "route.json").read_text()
                self.assertEqual(route.count(old["capture"]), 1)
                self.assertEqual(route.replace(old["capture"], new["capture"]), (run / "route.json").read_text())
                self.assertEqual(old["world_sha256"], new["world_sha256"])
                other = source.parent / "v2"
                atlas_bench.stage(other / template.name, nro, None, self.city, "A", False,
                                  runtime=self.runtime, farm="dense")
                legacy = source.parent / "legacy"
                nx_profiles.new(other / template.name, legacy)
                for current, previous in ((run, legacy), (legacy, run)):
                    with self.assertRaisesRegex(ValueError, "v3"):
                        nx_profiles.archive(current, run / "request.hzb", previous)
                for change in (dict(route_version=2), dict(capture="dense_A_short"), dict(mode="frames"),
                               dict(smoke=1), dict(probes=True), dict(variant="B")):
                    (source / "bench.json").write_text(json.dumps(old | change))
                    with self.assertRaises(ValueError):
                        nx_profiles.new(source, run / "bad")


class Profiles(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.source = self.root / "source"
        self.copy = self.root / "copy"
        (self.source / "perf").mkdir(parents=True)
        (self.source / ".hidden").mkdir()
        (self.source / ".hidden" / "option").write_bytes(b"yes")
        (self.source / "horizon.nro").write_bytes(b"binary")
        (self.source / "z").write_bytes(b"last")

    def cli(self, *args, status=0, root=None, via_horizon=False):
        command = ([TOOLS.parent / "horizon", "bench"] if via_horizon else
                   [sys.executable, "-B", TOOLS / "nx_profiles.py"])
        result = subprocess.run(
            [*command, *args],
            env=dict(os.environ, HORIZON_BENCH_ROOT=str(root or self.root)),
            capture_output=True, text=True,
        )
        self.assertEqual(result.returncode, status, result.stderr + result.stdout)
        self.assertNotIn("Traceback", result.stderr)
        return json.loads(result.stdout) if result.stdout else None

    def stage(self, variant="A", *, farm="dense", smoke=False):
        world = self.source / "bench" / "saves" / atlas_bench.WORLD
        (world / "dimensions").mkdir(parents=True)
        (world / "level.dat").write_bytes(b"zero")
        (world / "dimensions" / "area").write_bytes(b"map")
        files = [("dimensions/area", sha(b"map")), ("level.dat", sha(b"zero"))]
        capture = f"{farm}_{variant}_original"
        route = atlas_bench.route(smoke, variant in ("B", "C"), farm=farm, capture=capture)
        (self.source / "route.json").write_text(json.dumps(route, indent=2))
        meta = dict(variant=variant, farm=farm, smoke=smoke, capture=capture, route_version=2,
                    world_sha256=sha(json.dumps(files).encode()),
                    sha256={str(p.relative_to(self.source)): sha(p.read_bytes())
                            for p in self.source.rglob("*") if p.is_file() and world not in p.parents})
        (self.source / "bench.json").write_text(json.dumps(meta))
        return meta

    def switch_run(self, *, smoke=False):
        self.source = self.root / "template"
        (self.source / "bench/horizon-mods").mkdir(parents=True)
        (self.source / "perf").mkdir()
        for name in ("args.txt", "client.txt", "env.txt", "horizon.nro", "bench/options.txt",
                     "bench/horizon-mods.txt", "bench/horizon-wasm-std.wasm"):
            (self.source / name).write_bytes(name.encode())
        self.stage("BASE", farm="sparse", smoke=smoke)
        self.cli("new", "template", "run")
        return self.root / "run" / atlas_bench.FOLDER

    def test_seed_and_request_split_a_fresh_run_without_packing_the_executable(self):
        profile = self.switch_run()
        meta = json.loads((profile / "bench.json").read_text())
        previous = self.cli("new", "template", "old")["capture"]
        (self.root / "old" / atlas_bench.FOLDER / "route.started").touch()
        self.cli("seed", "run", "world.hzb")
        self.cli("request", "run", "old", "next.hzb")

        def check_archive(name, original, files, dirs):
            raw = (self.root / name).read_bytes()
            self.assertEqual(raw[:8], b"NXBENCH1")
            end = 44 + int.from_bytes(raw[8:12], "little")
            header = raw[44:end]
            self.assertEqual(raw[12:44], hashlib.sha256(header).digest())
            contents = {p: (profile / p).read_bytes() for p in files}
            entries = {p: {"size": len(v), "sha256": sha(v)} for p, v in contents.items()}
            self.assertEqual(json.loads(header.decode("ascii")), {
                "world_sha256": meta["world_sha256"], "previous": original, "files": entries, "dirs": dirs,
            })
            self.assertEqual(raw[end:], b"".join(contents[p] for p in sorted(contents)))

        world = "bench/saves/AtlasSpruce263/"
        check_archive("world.hzb", None, [world + "level.dat", world + "dimensions/area"],
                      [world, world + "dimensions/"])
        check_archive("next.hzb", previous, ["bench.json", "route.json", "args.txt", "client.txt", "env.txt",
                                             "bench/options.txt", "bench/horizon-mods.txt", "bench/horizon-wasm-std.wasm"],
                      ["bench/", "bench/horizon-mods/", "bench/saves/", "perf/"])

    def test_reusable_launcher_carries_only_boot_files_and_the_profile_template(self):
        profile = self.switch_run()
        self.cli("reusable", "run", "out", via_horizon=True)
        folder = self.root / "out"
        boot = {"horizon.nro", "args.txt", "env.txt", "client.txt"}
        self.assertEqual({p.name for p in folder.iterdir()}, boot | {"profile.hzb"})
        for name in boot:
            self.assertEqual((folder / name).read_bytes(), (profile / name).read_bytes())
        raw = (folder / "profile.hzb").read_bytes()
        self.assertEqual(raw[:8], b"NXBENCH1")
        end = 44 + int.from_bytes(raw[8:12], "little")
        self.assertEqual(raw[12:44], hashlib.sha256(raw[44:end]).digest())
        header = json.loads(raw[44:end])
        self.assertEqual(header["previous"], "reusable")
        self.assertEqual(header["world_sha256"], json.loads((profile / "bench.json").read_text())["world_sha256"])
        files = {"bench.json", "route.json", "args.txt", "client.txt", "env.txt", "bench/options.txt",
                 "bench/horizon-mods.txt", "bench/horizon-wasm-std.wasm"}
        self.assertEqual(set(header["files"]), files)
        self.assertEqual(raw[end:], b"".join((profile / name).read_bytes() for name in sorted(files)))
        self.cli("reusable", "run", "out", status=2)
        (profile / "route.started").touch()
        self.cli("reusable", "run", "dirty", status=2)
        self.assertFalse((self.root / "dirty").exists())

    def test_request_requires_a_distinct_previous_capture_for_the_same_world(self):
        self.switch_run()
        old = self.root / "old"
        old.mkdir()
        meta = json.loads((self.root / "run/bench.json").read_text())
        for fields in ({}, {"capture": "not-an-id"},
                       {"capture": "sparse_BASE_" + "0" * 31, "route_version": 1},
                       {"capture": "sparse_BASE_" + "0" * 31, "smoke": True},
                       {"capture": "sparse_BASE_" + "0" * 31, "world_sha256": "0" * 64}):
            (old / "bench.json").write_text(json.dumps(meta | fields))
            self.cli("request", "run", "old", "next.hzb", status=2)
            self.assertFalse((self.root / "next.hzb").exists())

    def test_archives_recheck_the_profile_against_manifest_and_staged_hashes(self):
        profile = self.switch_run()
        (profile / "perf/result").touch()
        self.cli("seed", "run", "world.hzb", status=2)
        (profile / "perf/result").unlink()
        for name in ("bench/saves/AtlasSpruce263/level.dat", "horizon.nro", "route.json"):
            path = profile / name
            before = path.read_bytes()
            path.write_bytes(b"edited")
            manifest = self.root / "run/manifest.json"
            manifest.unlink()
            self.cli("manifest", f"run/{atlas_bench.FOLDER}", "run/manifest.json")
            self.cli("seed", "run", "world.hzb", status=2)
            self.assertFalse((self.root / "world.hzb").exists())
            path.write_bytes(before)

    def test_world_paths_must_be_unambiguous_on_switch(self):
        self.switch_run()
        world = self.source / "bench/saves" / atlas_bench.WORLD
        for i, name in enumerate(("folder with spaces", "trailing.", "LEVEL.DAT", "Dimensions")):
            with self.subTest(name=name):
                (world / name).mkdir()
                self.cli("new", "template", f"other{i}")
                self.cli("seed", f"other{i}", f"{i}.hzb", status=2)
                self.assertFalse((self.root / f"{i}.hzb").exists())
                (world / name).rmdir()

    def test_no_smoke_archive(self):
        self.switch_run(smoke=True)
        self.cli("seed", "run", "world.hzb", status=2)
        self.assertFalse((self.root / "world.hzb").exists())

    def test_archive_outputs_are_exclusive_and_separate_from_inputs(self):
        self.switch_run()
        (self.root / "link").symlink_to(self.root / "run")
        (self.root / "world.hzb").write_bytes(b"keep")
        for output in ("run/nested.hzb", "link/nested.hzb", "world.hzb"):
            self.cli("seed", "run", output, status=2)
        self.assertFalse((self.root / "run/nested.hzb").exists())
        self.assertEqual((self.root / "world.hzb").read_bytes(), b"keep")

    def test_new_rekeys_farm_keeps_pristine_world_and_archives_inputs_outside_profile(self):
        original = self.stage("M0")
        captures = {original["capture"]}
        for run in ("r1", "r2"):
            self.cli("new", "source", run)
            archive = self.root / run
            profile = archive / atlas_bench.FOLDER
            self.cli("verify", f"{run}/manifest.json", f"{run}/{atlas_bench.FOLDER}")
            for name in ("bench.json", "route.json"):
                self.assertEqual((archive / name).read_bytes(), (profile / name).read_bytes())
            meta = json.loads((archive / "bench.json").read_text())
            capture = meta["capture"]
            self.assertRegex(capture, r"^dense_M0_[0-9a-f]{32}$")
            self.assertNotIn(capture, captures)
            captures.add(capture)
            route = (archive / "route.json").read_bytes()
            self.assertIn(f"farm_{capture}", route.decode())
            self.assertNotIn(b"/atlasbench", route)
            self.assertEqual(meta["sha256"]["route.json"], sha(route))
            self.assertEqual(meta["world_sha256"], original["world_sha256"])
            self.assertTrue((profile / "perf").is_dir())
            (profile / "bench" / "saves" / atlas_bench.WORLD / "level.dat").write_bytes(b"played")
        self.assertEqual(json.loads((self.source / "bench.json").read_text()), original)
        self.cli("new", "source", "r1", status=2)

    def test_dirty_world_changed_setting_and_untracked_result_each_block_new(self):
        self.stage()
        for name in (f"bench/saves/{atlas_bench.WORLD}/level.dat", ".hidden/option", "perf/result"):
            path = self.source / name
            before = path.read_bytes() if path.exists() else None
            path.write_bytes(b"modified")
            self.cli("new", "source", "run", status=2)
            self.assertFalse((self.root / "run").exists())
            if before is None:
                path.unlink()
            else:
                path.write_bytes(before)

    def test_cannot_relabel_variant_even_if_route_actions_are_identical(self):
        meta = self.stage("B")
        meta["variant"] = "C"
        (self.source / "bench.json").write_text(json.dumps(meta))
        self.cli("new", "source", "other", status=2)
        self.assertFalse((self.root / "other").exists())

    def test_same_size_corruption_and_extra_files_block_all_writes(self):
        self.cli("manifest", "source", "m.json")
        manifest = json.loads((self.root / "m.json").read_text())
        self.assertEqual(manifest["files"][".hidden/option"], {"size": 3, "sha256": sha(b"yes")})
        (self.copy / ".hidden").mkdir(parents=True)
        (self.copy / "perf").mkdir()
        (self.copy / ".hidden/option").write_bytes(b"bad")
        (self.copy / "old").write_bytes(b"extra")
        diff = self.cli("verify", "m.json", "copy", status=1)
        self.assertEqual(diff["missing"], ["horizon.nro", "z"])
        self.assertEqual(diff["extra"], ["old"])
        self.assertEqual(diff["changed"], [".hidden/option"])
        self.cli("resume", "m.json", "source", "copy", status=1)
        self.assertFalse((self.copy / "z").exists())
        self.assertEqual((self.copy / ".hidden/option").read_bytes(), b"bad")

    def test_directory_entry_cannot_hide_a_file_from_hash_checks(self):
        self.cli("manifest", "source", "m.json")
        path = self.root / "m.json"
        manifest = json.loads(path.read_text())
        del manifest["files"]["z"]
        manifest["dirs"].append("z")
        path.write_text(json.dumps(manifest))
        self.cli("verify", "m.json", "source", status=2)

    def test_resume_only_missing_including_empty_dirs_and_nro_last(self):
        self.cli("manifest", "source", "m.json")
        (self.copy / ".hidden").mkdir(parents=True)
        keep = self.copy / ".hidden/option"
        keep.write_bytes(b"yes")
        os.utime(keep, (5, 5))
        result = self.cli("resume", "m.json", "source", "copy")
        self.assertEqual(result["copied"], ["z", "horizon.nro"])
        self.assertEqual(keep.stat().st_mtime, 5)
        self.assertTrue((self.copy / "perf").is_dir())
        self.cli("verify", "m.json", "copy")
        self.assertEqual(self.cli("resume", "m.json", "source", "copy")["copied"], [])

    def test_resume_rejects_source_drift_before_writing(self):
        self.cli("manifest", "source", "m.json")
        self.copy.mkdir()
        (self.source / "z").write_bytes(b"lost")
        self.cli("resume", "m.json", "source", "copy", status=1)
        self.assertEqual(list(self.copy.iterdir()), [])

    def test_rejects_symlinks_even_within_root(self):
        self.cli("manifest", "source", "m.json")
        self.copy.mkdir()
        (self.copy / ".hidden").symlink_to(self.source / ".hidden")
        self.cli("resume", "m.json", "source", "copy", status=2)
        (self.root / "link").symlink_to(self.source)
        self.cli("manifest", "link/.hidden", "unsafe", status=2)
        (self.source / "alias").symlink_to(self.source / "z")
        self.cli("manifest", "source", "unsafe", status=2)
        self.assertFalse((self.root / "unsafe").exists())

    def test_disallows_project_root_overlaps_escape_and_overwriting_manifest(self):
        self.cli("manifest", "source", "m.json")
        self.cli("manifest", "source", "m.json", status=2)
        self.cli("manifest", "source", "source/m.json", status=2)
        self.cli("manifest", "source", "../bad.json", status=2)
        self.cli("manifest", "source", str(self.root / "bad.json"), status=2)
        self.cli("manifest", "source", "bad.json", status=2, root=TOOLS.parent)
        self.cli("resume", "m.json", "source", "source/partial", status=2)
        self.assertFalse((self.source / "partial").exists())
