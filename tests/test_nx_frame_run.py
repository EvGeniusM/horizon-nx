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
    from nx_frame_run import check_run, main
    import nx_frames
    import nx_profiles
    from test_atlas_bench import ControlFixture
finally:
    sys.path.pop(0)


class FrameRun(ControlFixture, unittest.TestCase):
    def result(self, variant, smoke, evidence=True):
        folder = self.root / f"{variant}-{smoke}-{evidence}"
        folder.mkdir()
        source, run = folder / bench.FOLDER, folder / "run"
        member = self.frame_member(evidence=evidence) if variant != "A" else None
        bench.stage(source, self.frame_binary(evidence=evidence), member, self.city, variant, smoke,
                    runtime=self.runtime,
                    scenario="farm-idle-v1", mode="performance")
        nx_profiles.new(source, run)
        template = run / "bench.json"
        meta = json.loads(template.read_bytes())
        capture = meta["capture"] = f"dense_{variant}_" + "b" * 32
        result = folder / capture
        (result / "logs").mkdir(parents=True)
        route, manifest = result / "route.json", result / "bench.json"
        route.write_bytes(nx_profiles.scenario(meta))
        meta["sha256"]["route.json"] = bench.digest(route)
        manifest.write_text(json.dumps(meta, sort_keys=True, indent=2))
        (result / "route.started").touch()
        done = result / "route.done"
        done.write_text(bench.route_for_manifest(meta)["name"])
        log = result / "logs/latest.log"
        log.write_text(f"Horizon: Atlas Bench capture {capture}\n")
        return result, template, meta

    def capture(self, variant, smoke=False, evidence=True):
        result, template, meta = self.result(variant, smoke, evidence)
        count = 300 if smoke else 1500
        start = 16_000_000
        duration = count * 20_000
        end = start + duration
        digest = bench.digest(result / "bench.json")
        checks = [(890000, "server"), (900000, "client"), (15900010, "client"),
                  (end + 10000, "client"), (end + 20000, "server")]
        (result / "frames-v1.csv").write_text(
            f"run,nx-frame-v1,{result.name},performance,farm-idle-v1,{variant},{start},{duration},"
            f"{meta['probes']},disabled,,,disabled,4096,0,0,0,5,{digest}\n"
            + "".join(f"frame,{i},{t},{t+20000},drawn,1,0,,disabled,\n"
                      for i, t in enumerate(range(start, end, 20000)))
            + "".join(f"check,ready,{t},1456.5,205,1068.5,-180,45,0,100,100,0,{side},,,ok\n"
                      for t, side in checks)
            + f"end,{result.name},{end},{count},0,0,5,0,0,0,0,0,{count},0,0,0,5,complete\n")
        if not evidence:
            return result, template, None
        req = meta["frame_requirements"]
        enabled, radar = variant != "A", variant == "C"
        calls = 1 if enabled else 0
        record = dict(schema=1, capture=result.name, manifest_sha256=digest, variant=variant,
                      mode="performance", components=req["components"], runtime_sha256=req["runtime_sha256"],
                      render_path="wgpu", backend="deko3d", input="neutral", camera="first_person",
                      cpu="disabled", gpu="disabled", gpu_coverage="unmeasured", failure=None,
                      offline=dict(single_player=True, updates_blocked=True, services_blocked=True),
                      start_us=start, end_us=end, activation_us=0 if enabled else None,
                      ready_us=800000 if enabled else None,
                      hooks={k: dict(calls=calls, replies=calls) for k in ("tick", "frame", "hud")},
                      atlas=None)
        if enabled:
            record["atlas"] = dict(auto=True, radar_mask=15 if radar else 0, radar_calls=int(radar),
                                   queries=int(radar), min_entities=100 if radar else None,
                                   min_blips=int(radar), max_blips=int(radar), visible_peak=int(radar))
        return result, template, record

    def test_offline_logs_require_new_template(self):
        for evidence in (True, False):
            result, template, record = self.capture("A", evidence=evidence)
            if evidence:
                (result / "logs/frame-host-v1.jsonl").write_text(json.dumps(record) + "\n")
            log = result / "logs/latest.log"
            marker = log.read_text()
            for message in ("Horizon update: check failed: dns error",
                            "Failed to request Minecraft Services public key",
                            "Received malformed Minecraft Services public key data",
                            "dns error: discovery.minecraftservices.com"):
                with self.subTest(evidence=evidence, message=message):
                    log.write_text(message + "\n" + marker)
                    report = check_run(result, template)
                    self.assertEqual(report["valid"], not evidence, report)
                    self.assertFalse(report["eligible"])
                    if evidence:
                        self.assertIn("latest.log", str(report["errors"]))

    def test_frame_evidence_binds_actual_run(self):
        result, template, record = self.capture("B")
        log = result / "logs/latest.log"
        marker_only = check_run(result, template)
        self.assertTrue(marker_only["complete"])
        self.assertFalse(marker_only["valid"])
        marker = log.read_text()
        for extra in ("Loaded 0 mods\n", "wasm mod example: message\n" + json.dumps(record) + "\n"):
            log.write_text(marker + extra)
            forged = check_run(result, template)
            self.assertFalse(forged["valid"] or forged["evidence_verified"])
        log.write_text(marker)
        (result / "logs/frame-host-v1.jsonl").write_text(json.dumps(record) + "\n")
        good_b = check_run(result, template)
        self.assertTrue(good_b["valid"] and good_b["eligible"], good_b)
        result, template, smoke_record = self.capture("A", smoke=True)
        (result / "logs/frame-host-v1.jsonl").write_text(json.dumps(smoke_record) + "\n")
        smoke = check_run(result, template)
        self.assertTrue(smoke["valid"] and smoke["evidence_verified"], smoke)
        self.assertFalse(smoke["eligible"])
        result, template, _ = self.capture("A", evidence=False)
        archive = check_run(result, template)
        self.assertTrue(archive["valid"], archive)
        self.assertFalse(archive["evidence_verified"] or archive["eligible"])
        (result / "logs/frame-host-v1.jsonl").write_text(json.dumps(record) + "\n")
        self.assertFalse(check_run(result, template)["valid"])

    def test_frame_evidence_rejects_mismatch(self):
        for variant in "ABC":
            result, template, record = self.capture(variant)
            host = result / "logs/frame-host-v1.jsonl"

            def check(data):
                host.write_text(json.dumps(data) + "\n")
                return check_run(result, template)

            good = check(record)
            self.assertTrue(good["eligible"], good)
            if variant == "A":
                bad = [dict(activation_us=0), dict(atlas={}),
                       dict(hooks=dict(record["hooks"], frame=dict(calls=1, replies=1)))]
            elif variant == "C":
                bad = [dict(atlas=dict(record["atlas"], **change)) for change in (
                    dict(min_entities=99), dict(queries=0), dict(radar_calls=0), dict(visible_peak=0),
                    dict(min_blips=100, max_blips=100, visible_peak=100))]
            else:
                hooks, components = record["hooks"], record["components"]
                bad = [
                    dict(schema=True), dict(variant="A"), dict(mode="frames"), dict(capture="other"),
                    dict(manifest_sha256=bench.digest(template)), dict(runtime_sha256="0" * 64),
                    dict(components=[]), dict(components=components + components[:1]),
                    dict(components=[dict(components[0], probes=0)] + components[1:]),
                    dict(backend="other"), dict(render_path=None), dict(cpu="enabled"),
                    dict(gpu="enabled"), dict(gpu_coverage=None), dict(camera="third_person"),
                    dict(offline=dict(record["offline"], updates_blocked=1)),
                    dict(input="active"), dict(start_us=16_000_000.0), dict(end_us=46_000_001),
                    dict(ready_us=900001), dict(activation_us=False), dict(activation_us=800001),
                    dict(hooks=dict(hooks, hud=dict(calls=1, replies=0))),
                    dict(hooks={k: dict(calls=0, replies=0) for k in hooks}),
                    dict(failure=dict(stage="window", code="missed_reply")),
                ]
                bad.extend(dict(hooks=dict(hooks, tick=dict(calls=v, replies=v)))
                           for v in (True, 1.0, -1, 2**64))
                bad.extend(dict(atlas=dict(record["atlas"], **change)) for change in (
                    dict(auto=False), dict(radar_mask=15), dict(queries=1), dict(radar_calls=False),
                    dict(min_entities=0), dict(max_blips=0.0)))
            for change in bad:
                with self.subTest(variant=variant, change=change):
                    report = check(dict(record, **change))
                    self.assertTrue(report["complete"])
                    self.assertFalse(report["valid"] or report["evidence_verified"] or report["eligible"], report)
        result, template, record = self.capture("B", smoke=True)
        host = result / "logs/frame-host-v1.jsonl"
        line = json.dumps(record).encode() + b"\n"
        for raw in (line + line, line + b"\n", line[:-1], line[:-3] + b"\n", b"\xff\n",
                    line.replace(b'"schema":', b'"schema": 1, "schema":'),
                    *(line.replace(b'"schema": 1', b'"schema": ' + n) for n in (b"NaN", b"Infinity", b"-Infinity"))):
            with self.subTest(raw=raw[:25]):
                host.write_bytes(raw)
                self.assertFalse(check_run(result, template)["valid"])

        manifest, csv = result / "bench.json", result / "frames-v1.csv"
        old = bench.digest(manifest)
        meta = json.loads(manifest.read_bytes())
        del meta["frame_requirements"], meta["build"]["frame_evidence"], meta["build"]["frame_modes"]
        manifest.write_bytes(nx_profiles.encode(meta))
        csv.write_text(csv.read_text().replace(old, bench.digest(manifest)))
        host.unlink()
        downgraded = check_run(result, template)
        self.assertTrue(downgraded["complete"], downgraded)
        self.assertFalse(downgraded["valid"])

    def test_frame_evidence_diagnostics(self):
        result, template, record = self.capture("B")
        host = result / "logs/frame-host-v1.jsonl"
        del record["input"]
        host.write_text(json.dumps(record) + "\n")
        self.assertFalse(check_run(result, template)["valid"])
        record["input"] = "unavailable"
        host.write_text(json.dumps(record) + "\n")
        report = check_run(result, template)
        self.assertTrue(report["valid"] and report["warnings"], report)
        self.assertFalse(report["eligible"])
        csv = result / "frames-v1.csv"
        csv.write_text(csv.read_text().split("end,")[0])
        failure = dict(stage="final", code="timeout")
        record.update(input="neutral", failure=failure)
        host.write_text(json.dumps(record) + "\n")
        report = check_run(result, template)
        self.assertEqual((report["frames"], report["failure"]), (1500, failure))
        self.assertFalse(report["valid"] or report["complete"])
        csv.unlink()
        failure = dict(stage="setup", code="offline")
        record.update(start_us=None, end_us=None, input=None, hooks=None, failure=failure)
        host.write_text(json.dumps(record) + "\n")
        report = check_run(result, template)
        self.assertEqual((report["frames"], report["failure"]), (0, failure))
        self.assertFalse(report["valid"] or report["evidence_verified"])

        for change in (dict(capture="other"), dict(manifest_sha256=bench.digest(template)),
                       dict(mode="frames"), dict(variant="C"), dict(schema=True)):
            with self.subTest(foreign=change):
                host.write_text(json.dumps(dict(record, input="unavailable", **change)) + "\n")
                foreign = check_run(result, template)
                self.assertFalse(foreign["valid"])
                self.assertIsNone(foreign["failure"])
                self.assertIsNone(foreign["input"])
                self.assertFalse(foreign["warnings"])

    def test_one_result_is_bound_to_its_template(self):
        result, template, meta = self.result("A", True, evidence=False)
        capture, run = result.name, template.parent
        route, manifest = result / "route.json", result / "bench.json"
        done, log = result / "route.done", result / "logs/latest.log"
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
