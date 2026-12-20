"""Bind a synthetic Switch result to a staged PC profile."""

from contextlib import redirect_stdout
import io
import json
from pathlib import Path
import subprocess
import sys
import unittest
from unittest.mock import patch

if sys.platform != "linux":
    raise unittest.SkipTest("NX profiles require Linux directory descriptors")

TOOLS = Path(__file__).resolve().parents[1] / "tools"
sys.path.insert(0, str(TOOLS))
try:
    import atlas_bench as bench
    import nx_frames
    import nx_profiles
    from test_atlas_bench import ControlFixture
finally:
    sys.path.pop(0)


class FrameRun(ControlFixture, unittest.TestCase):
    def test_one_result_is_bound_to_its_template(self):
        source, run = self.root / "source", self.root / "run"
        bench.stage(source, self.frame_binary(), None, self.city, "A", True, runtime=self.runtime,
                    scenario="farm-idle-v1", mode="performance")
        nx_profiles.new(source, run)
        template = run / "bench.json"
        meta = json.loads(template.read_bytes())
        capture = meta["capture"] = "dense_A_" + "b" * 32
        result = self.root / capture
        (result / "logs").mkdir(parents=True)
        route, manifest = result / "route.json", result / "bench.json"
        route.write_bytes(nx_profiles.scenario(meta))
        meta["sha256"]["route.json"] = bench.digest(route)
        manifest.write_text(json.dumps(meta, sort_keys=True, indent=2))
        (result / "route.started").touch()
        done = result / "route.done"
        done.write_text("atlas-farm-dense-v3-smoke")
        log = result / "logs/latest.log"
        log.write_text(f"Horizon: Atlas Bench capture {capture}\n")
        csv = result / "frames-v1.csv"
        checks = [(12280000, "server"), (900000, "client"), (890000, "server"),
                  (6000010, "client"), (12270000, "client")]

        def record(end=12250000, ready=checks, draw="drawn", last=12019999):
            n = len(ready)
            csv.write_text(
                f"run,nx-frame-v1,{capture},performance,farm-idle-v1,A,6020000,{end-6020000},0,"
                f"disabled,,,disabled,4096,0,0,0,5,{bench.digest(manifest)}\n"
                "frame,0,6020000,6040000,drawn,0,0,,disabled,\n"
                f"frame,1,6040000,{last},{draw},2,0,,disabled,\n"
                f"frame,2,{last},{end},drawn,1,0,,disabled,\n"
                + "".join(f"check,ready,{t},1456.5,205,1068.5,-180,45,0,100,100,0,{side},,,ok\n"
                          for t, side in ready)
                + f"end,{capture},{end},3,0,0,{n},0,0,0,0,0,3,0,0,0,{n},complete\n")

        record(ready=checks[:-1])
        self.assertTrue(nx_frames.read_trace(csv, run_id=capture, manifest_sha256=bench.digest(manifest)).comparable)
        command = [sys.executable, "-B", TOOLS / "nx.py", "bench", "frames-check", result, "--template", template]
        # The child has no synthetic package hashes. Check routing and partial
        # evidence there and exercise the complete profile in this process.
        rejected = subprocess.run(command, capture_output=True, text=True)
        self.assertNotEqual(rejected.returncode, 0)
        self.assertEqual(json.loads(rejected.stdout)["frames"], 3)

        sys.path.insert(0, str(TOOLS))
        try:
            from nx_frame_run import check_run, main
        finally:
            sys.path.pop(0)

        def check(**kwargs):
            if kwargs:
                record(**kwargs)
            return check_run(result, template)

        def reject(**kwargs):
            report = check(**kwargs)
            self.assertFalse(report["valid"], report)
            self.assertTrue(report["errors"])
            return report

        self.assertIn("ready", str(reject()["errors"]))
        record()
        before = nx_profiles.inventory(self.root)
        good = check()
        self.assertTrue(good["valid"], good)
        self.assertEqual((good["frames"], good["duration_us"]), (3, 6_230_000))
        self.assertEqual(good, check())
        argv = ["frames-check", str(result), "--template", str(template)]
        with patch.object(sys, "argv", argv), redirect_stdout(io.StringIO()) as out:
            self.assertEqual(main(), 0)
        self.assertEqual(json.loads(out.getvalue()), good)
        self.assertEqual(nx_profiles.inventory(self.root), before)
        skipped = reject(draw="skipped")
        self.assertEqual((skipped["complete"], skipped["frames"]), (True, 3))
        reject(end=12019999, last=12019998)
        self.assertTrue(check(end=12020000)["valid"])
        reject(last=12020000)
        for end, limit, reason in [(599_000_000, 600_000_000, "run timeout"),
                                   (12_250_000, 22_250_000, "final server timeout")]:
            with self.subTest(timeout=reason):
                ready = [(limit, "server"), *checks[1:4], (end, "client")]
                self.assertTrue(check(end=end, ready=ready)["valid"])
                ready[0] = (limit + 1, "server")
                late = reject(end=end, ready=ready)
                self.assertIn(reason, late["errors"])
                self.assertEqual((late["complete"], late["frames"]), (True, 3))
        reject(ready=checks[:-1] + [checks[1]])
        reject(ready=checks[:-1] + [(12270000, "server")])
        reject(ready=checks[:3] + [(5899999, "client"), checks[-1]])
        record()
        log.write_text(log.read_text() + "wasm mod zoom: export 23: initialized\n")
        self.assertTrue(check()["valid"])
        for path, replacement in [
            (log, "Horizon: Atlas Bench capture other"),
            (log, log.read_text() + "wasm refusal: stopped"),
            (log, log.read_text() + "WARN wasm mod zoom refused: initialization failed"),
            (log, log.read_text() + "WARN wasm depth refusal: nested past depth 64"),
            (log, log.read_text() + "WARN wasm mod zoom export 23: busy"),
            (log, log.read_text() + "wasm mod example stopped its group"),
            (done, done.read_text() + "\n"),
            (route, route.read_text().replace(capture, "other")),
            (manifest, manifest.read_text() + " "),
            (csv, csv.read_text().replace("1456.5", "1457.51", 1)),
            (csv, csv.read_text().replace(",4096,", ",4095,")),
            (csv, csv.read_text().replace(",0,100,100,", ",0,100,99,", 1)),
            (run / bench.FOLDER / "horizon.nro", "changed"),
        ]:
            with self.subTest(path=path):
                data = path.read_bytes()
                path.write_text(replacement)
                reject()
                path.write_bytes(data)
        extra = result / "profile.hzperf"
        extra.touch()
        reject()
        extra.unlink()
        extra.symlink_to(template)
        reject()
        extra.unlink()
        self.assertIn("template", str(check_run(result, manifest)["errors"]))
        self.assertIn("template", str(check_run(result, run / "route.json")["errors"]))
        meta["sha256"]["horizon.nro"] = "a" * 64
        manifest.write_bytes(nx_profiles.encode(meta))
        self.assertTrue(reject(draw="drawn")["complete"])
        csv.write_text(csv.read_text().split("end,")[0])
        manifest.unlink()
        partial = reject()
        self.assertFalse(partial["complete"])
        self.assertEqual(partial["frames"], 3)
        self.assertIn("missing_end", str(partial["errors"]))
