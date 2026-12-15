"""Integration checks for the native bench-reset helper. Only temporary SD trees."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import atlas_bench

BINARY = Path(sys.argv.pop(1)).resolve() if __name__ == "__main__" else None
TARGET = atlas_bench.FOLDER
WORLD = "bench/saves/" + atlas_bench.WORLD
TOOLS = Path(__file__).parent.resolve()


def digest(data):
    return hashlib.sha256(data).hexdigest()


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
                    world_sha256=digest(json.dumps([("dimensions/r.0.0.mca", digest(b"")),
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
