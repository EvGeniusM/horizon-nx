"""Two emulator invocations with a synthetic farm and a fake process."""

from contextlib import redirect_stdout
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
from types import SimpleNamespace
import unittest
from unittest.mock import patch

if sys.platform != "linux":
    raise unittest.SkipTest("NX profiles require Linux directory descriptors")

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tools"))
try:
    import atlas_bench as bench
    import nx_frame_smoke
    import nx_profiles
    import ryujinx
    from test_atlas_bench import ControlFixture
finally:
    sys.path.pop(0)


def detailed_trace(record, fault):
    start, end = record["start_us"], record["end_us"]
    capture, mode = record["capture"], record["mode"]
    hook_names = {"4": "client_tick_post", "5": "render_frame_pre", "6": "render_gui_post"}
    sources = [dict(phase=36, mod_id=None, hook_id=None, starts=1, zero_us=0, clipped_start=0, rows=1),
               dict(phase=3, mod_id=None, hook_id=None, starts=1, zero_us=1, clipped_start=0, rows=0)]
    sources += [dict(phase=12, mod_id=2, hook_id=hook, starts=1, zero_us=1, clipped_start=0, rows=0)
                for hook in (4, 5, 6)]
    main = dict(confirmed=True, starts=5, zero_us=4, clipped_start=0, rows=1,
                lost=0, output_peak=1, stack_peak=2, transition_peak=0)
    server = dict(main, starts=0, zero_us=0, clipped_start=1, stack_peak=1)
    gpu_support = fault in ("available", "gpu-missing")
    gpu_status = {"available": "ok", "gpu-missing": "pending_at_close"}.get(fault, "unsupported")
    cpu = "thread_ticks" if fault == "available" else "unavailable"
    calibration = (dict(kind="fixed", freq_hz=19200000, epsilon_us=7) if fault == "available"
                   else dict(kind="unavailable", thread_ticks_error=12, deprecated_error=13))
    record.update(cpu=cpu, gpu="frame_total", gpu_support=gpu_support,
                  gpu_coverage="complete" if fault == "available" else "unknown",
                  gpu_statuses={gpu_status: 1}, calibration=calibration, snapshots=[],
                  lanes=dict(main=main, server=server), sources=sources, hook_names=hook_names,
                  sampled=[dict(calls=int(i < 3), replies=0) for i in range(4)],
                  pairs=[[dict(calls=0, replies=0) for _ in range(4)] for _ in range(4)],
                  wait_sources={k: dict(status="unobserved") for k in ("events", "server")})
    if fault == "host-detail":
        del record["wait_sources"]
    run_cpu = "thread_ticks,19200000,7" if fault == "available" else "unavailable,,"
    frame_cpu = "0,ok" if fault == "available" else ",unavailable"
    rows = [
        f"run,nx-frame-v1,{capture},{mode},farm-idle-v1,B,{start},{end-start},1,"
        f"{run_cpu},frame_total,4096,176000,2048,4096,5,{record['manifest_sha256']}",
        f"frame,0,{start},{end},drawn,1,0,{frame_cpu},",
        f"span,main,1,,36,{start},{end},0,0,,,,,",
        f"span,server,9223372036854775809,,20,{start},{end},1,1,,1,,,",
    ]
    if gpu_status == "ok":
        rows.append(f"gpu,0,frame_total,,500,ok,")
    if gpu_status == "unsupported":
        rows.append("gpu,0,frame_total,,,unsupported,")
    footer = f"end,{capture},{end},1,2,1,5,0,0,0,0,0,1,1,1,1,5,complete"
    return rows, footer


def emit(run, folder, digit, fault=None):
    meta = json.loads((run / "bench.json").read_bytes())
    variant = meta["variant"]
    if fault == "mode":
        meta["mode"] = "diagnostics" if meta["mode"] == "frames" else "frames"
        meta["frame_detail"] = bench.frame_detail(meta["mode"], 7)
    mode = meta["mode"]
    capture = meta["capture"] = f"dense_{variant}_" + digit * 32
    result = folder / "results" / capture
    (result / "logs").mkdir(parents=True)
    (result / "logs/latest.log").write_text(f"Horizon: Atlas Bench capture {capture}\n")
    (result / "route.started").touch()
    (result / "route.done").write_text("atlas-farm-dense-v3-smoke")
    route = result / "route.json"
    route.write_bytes(nx_profiles.scenario(meta))
    meta["sha256"]["route.json"] = bench.digest(route)
    manifest = result / "bench.json"
    manifest.write_text(json.dumps(meta))
    checks = [(890000, "server"), (900000, "client"), (6000010, "client"),
              (12270000, "client"), (12280000, "server")]
    rows = [
        f"run,nx-frame-v1,{capture},performance,farm-idle-v1,{variant},6020000,6230000,{meta['probes']},"
        f"disabled,,,disabled,4096,0,0,0,5,{bench.digest(manifest)}",
        "frame,0,6020000,12250000,drawn,0,0,,disabled,",
    ]
    footer = f"end,{capture},12250000,1,0,0,5,0,0,0,0,0,1,0,0,0,5,complete"
    if "frame_requirements" in meta:
        req = meta["frame_requirements"]
        enabled = variant == "B"
        hooks = {key: dict(calls=int(enabled), replies=int(enabled)) for key in ("tick", "frame", "hud")}
        if fault == "hooks":
            del hooks["hud"]
        record = dict(schema=1, capture="other" if fault == "host" else capture,
                      manifest_sha256=bench.digest(manifest), variant=variant, mode=mode,
                      components=req["components"], runtime_sha256=req["runtime_sha256"],
                      render_path="wgpu", backend="deko3d", input="neutral", camera="first_person",
                      cpu="disabled", gpu="disabled", gpu_coverage="unmeasured", failure=None,
                      offline=dict(single_player=True, updates_blocked=True, services_blocked=True),
                      start_us=6020000, end_us=12250000, activation_us=0 if enabled else None,
                      ready_us=800000 if enabled else None, hooks=hooks, atlas=None)
        if enabled:
            record["atlas"] = dict(auto=True, radar_mask=0, radar_calls=0, queries=0,
                                   min_entities=None, min_blips=0, max_blips=0, visible_peak=0)
        if fault == "input-unavailable":
            record["input"] = "unavailable"
        if mode != "performance":
            rows, footer = detailed_trace(record, fault)
        if fault != "no-evidence":
            (result / "logs/frame-host-v1.jsonl").write_text(json.dumps(record) + "\n")
    rows.extend(f"check,ready,{t},1456.5,205,1068.5,-180,45,0,100,100,0,{side},,,ok"
                for t, side in checks)
    if fault != "window":
        rows.append(footer)
    (result / "frames-v1.csv").write_text("\n".join(rows) + "\n")
    return result


class FrameSmoke(ControlFixture, unittest.TestCase):
    def test_build_rejects_duplicate_release_fields(self):
        nro = self.frame_binary(evidence=True, detailed=True)
        source = self.root / bench.FOLDER
        bench.stage(source, nro, None, self.city, "A", False, runtime=self.runtime,
                    scenario="farm-idle-v1", mode="performance")
        meta = json.loads((source / "bench.json").read_bytes())
        nx_frame_smoke.verify_build(nro, meta)
        release = nro.with_suffix(".nro.release.json")
        release.write_text('{"schema": 0, ' + release.read_text()[1:])
        with self.assertRaises(ValueError):
            nx_frame_smoke.verify_build(nro, meta)

    def test_close_only_after_both_exit_messages(self):
        profile = self.root / "profile with spaces"
        evidence = profile / "cold"
        evidence.mkdir(parents=True)
        guest = ryujinx.game_log(profile)
        guest.parent.mkdir(parents=True)
        log = evidence / "ryujinx.log"
        switch = ("[Exit] workers or native creation/close operations remain; exiting through AM "
                  "before release hooks or filesystem teardown\n")
        stub = "00:05:01.010 |S| {Common} ServiceAm Exit: Stubbed. \r\n"
        target = dict(exe=r"C:\My Games\Ryujinx.exe", profile=r"C:\test $(ref)",
                      nro=r"C:\test $(ref)\sdcard\horizon.nro", pid=1234, created="12345")
        with patch.object(subprocess, "run", return_value=subprocess.CompletedProcess(
                [], 0, stdout=b'{"pid":1234,"created":"12345"}', stderr=b"")) as powershell:
            for a, b in ((switch, ""), ("", stub), ("[CHAT] " + switch, stub),
                         (switch, "guest " + stub), (switch, stub.rstrip())):
                guest.write_text(a)
                log.write_text(b)
                self.assertFalse(nx_frame_smoke.close_after_exit(guest, log, target))
                powershell.assert_not_called()
            log.write_text(stub)
            self.assertTrue(nx_frame_smoke.close_after_exit(guest, log, target))
            powershell.assert_called_once()
            self.assertEqual(json.loads(powershell.call_args.kwargs["input"]), target)
            self.assertNotIn(target["profile"], str(powershell.call_args.args))
            self.assertEqual(json.loads((evidence / "close.json").read_text())["pid"], 1234)

    def test_watcher_pins_identity_and_preserves_errors(self):
        identity = dict(pid=1234, created="638940123456789010")
        self.enterContext(patch.object(ryujinx, "windows", str))

        def run(command, **kwargs):
            if command[0] != "powershell.exe":
                kwargs["stdout"].write(b"00:05:01.010 |S| {Common} ServiceAm Exit: Stubbed. \r\n")
                kwargs["stdout"].flush()
                guest = ryujinx.game_log(profile)
                guest.parent.mkdir(parents=True)
                if case != "normal":
                    guest.write_text("[Exit] heap safety is unknown; exiting through AM instead of returning to the loader\n")
                self.assertTrue(done.wait(5))
                return subprocess.CompletedProcess(command, int(case == "primary"))
            target = json.loads(kwargs["input"])
            requests.append(target)
            actual = identity
            if case in ("normal", "detection"):
                done.set()
                if case == "detection":
                    return subprocess.CompletedProcess(command, 1, stderr=b"ambiguous process")
            if len(requests) == 2:
                actual = dict(identity, pid=9999)
                done.set()
            return subprocess.CompletedProcess(command, 0, stdout=json.dumps(actual).encode(), stderr=b"")

        def write(path, data):
            if path.name == "close.json" and case != "replaced":
                done.set()
                raise PermissionError("cannot save close evidence")
            return original(path, data)

        original = Path.write_bytes
        self.enterContext(patch.object(Path, "write_bytes", write))
        self.enterContext(patch.object(subprocess, "run", run))
        for case in ("replaced", "write", "primary", "normal", "detection"):
            with self.subTest(case=case):
                done = threading.Event()
                requests = []
                profile = self.root / case
                profile.mkdir()
                args = (self.root / "fake.exe", profile, profile / "ryujinx.log")
                if case == "replaced":
                    with self.assertRaisesRegex(ValueError, "identity"):
                        nx_frame_smoke.launch_smoke(*args)
                    self.assertEqual(len(requests), 2)
                    self.assertEqual(requests[1], dict(requests[0], **identity))
                elif case == "normal":
                    self.assertEqual(nx_frame_smoke.launch_smoke(*args).returncode, 0)
                    self.assertEqual(len(requests), 1)
                    self.assertEqual(json.loads((profile / "identity.json").read_text()), identity)
                elif case == "detection":
                    with self.assertRaisesRegex(ValueError, "ambiguous process"):
                        nx_frame_smoke.launch_smoke(*args)
                    self.assertEqual(len(requests), 1)
                elif case == "write":
                    with self.assertRaisesRegex(PermissionError, "cannot save"):
                        nx_frame_smoke.launch_smoke(*args)
                    self.assertEqual(len(requests), 1)
                else:
                    self.assertEqual(nx_frame_smoke.launch_smoke(*args).returncode, 1)

    def test_offline_evidence_per_attempt(self):
        root = self.root / "bench"
        root.mkdir()
        os.environ["HORIZON_BENCH_ROOT"] = str(root)
        source, run = root / bench.FOLDER, root / "run"
        bench.stage(source, self.frame_binary(), None, self.city, "A", True, runtime=self.runtime,
                    scenario="farm-idle-v1", mode="performance")
        nx_profiles.new(source, run)
        self.enterContext(patch.object(sys, "argv", ["smoke", "run", "--nro", "m", "--resources", "r"]))
        self.enterContext(patch.object(nx_frame_smoke, "check_inputs"))
        self.enterContext(patch.object(ryujinx, "reports", return_value=[]))

        def launch(exe, profile, log):
            calls.append(log.parent.name)
            sd = profile / "sdcard"
            game = ryujinx.game_log(profile)
            game.parent.mkdir(parents=True, exist_ok=True)
            result = emit(run, sd / nx_frame_smoke.STORE, str(len(calls)))
            (sd / "startup-trace.jsonl").write_text("{}\n")
            game.write_text("startup\n")
            log.write_text("started\n")
            if calls[-1] == phase:
                target = {"ryujinx.log": log, "log.txt": game,
                          "latest.log": result / "logs/latest.log"}[name]
                if not message:
                    target.unlink()
                else:
                    target.write_text(message + "\n" + "." * 200000 + "\n" + target.read_text())
                if failed:
                    (profile / "Config.json").write_text("{}")
                    raise ValueError("launch failed")
            return subprocess.CompletedProcess([], 0)

        self.enterContext(patch.object(nx_frame_smoke, "launch_smoke", launch))
        for phase in ("cold", "repeat"):
            for name, message, failed in (
                ("ryujinx.log", "Failed to load config", False),
                ("ryujinx.log", "Checking for updates", False),
                ("log.txt", "Horizon update: DNS lookup failed", False),
                ("log.txt", "Failed to request Minecraft Services public key", False),
                ("log.txt", "Received malformed Minecraft Services public key data", False),
                ("latest.log", "Horizon update: checking", False),
                ("ryujinx.log", "", False),
                ("log.txt", "", False),
                ("latest.log", "", False),
                ("log.txt", "Failed to request Minecraft Services public key", True),
            ):
                with self.subTest(phase=phase, name=name, message=message, failed=failed):
                    calls = []
                    profile = Path(tempfile.mkdtemp(dir=self.root))
                    (profile / "sdcard").mkdir(parents=True)
                    (profile / "Config.json").write_text(json.dumps(ryujinx.OFFLINE))
                    prepared = (profile, run / "bench.json", {}, {}, False, "performance")
                    with patch.object(nx_frame_smoke, "prepare", return_value=prepared), redirect_stdout(io.StringIO()):
                        self.assertNotEqual(nx_frame_smoke.main(), 0)
                    self.assertEqual(calls, ["cold"] if phase == "cold" else ["cold", "repeat"])
                    record = json.loads((profile / phase / "run.json").read_text())
                    self.assertTrue(record["offline_config"]["before"])
                    self.assertIs(record["offline_config"]["after"], not failed)
                    self.assertIn(name, str(record["offline_errors"]))
                    if failed:
                        self.assertEqual(record["error"], "launch failed")
                        self.assertIn("Config.json", str(record["offline_errors"]))

    def test_same_inputs_two_processes(self):
        self.exercise_pair("A", False)

    def test_verified_pair_a(self):
        self.exercise_pair("A", True)

    def test_verified_pair_b(self):
        self.exercise_pair("B", True)

    def test_detailed_pair(self):
        for mode in ("frames", "diagnostics"):
            with self.subTest(mode=mode):
                self.exercise_pair("B", True, mode)

    def exercise_pair(self, variant, verified, mode="performance"):
        detailed = mode != "performance"
        nro = self.frame_binary(evidence=verified, detailed=detailed)
        root = self.root / "bench"
        root.mkdir(exist_ok=True)
        os.environ["HORIZON_BENCH_ROOT"] = str(root)
        source, run = Path(f"source-{mode}"), root / f"run-{mode}"
        member = self.frame_member(evidence=True) if variant == "B" else None
        bench.stage(source, nro, member, self.city, variant, True, runtime=self.runtime,
                    scenario="farm-idle-v1", mode=mode, cpu_epsilon_us=7 if detailed else None)
        nx_profiles.new(root / source, run)
        private = self.root / f"HorizonNX-{mode}"
        template = private / "Ryujinx"
        (template / "bis/system/Contents/registered").mkdir(parents=True)
        (template / "system").mkdir()
        (template / "system/prod.keys").touch()
        flags = dict(enable_discord_integration=True, check_updates_on_start=False, update_checker_type="Off",
                     enable_internet_access=False, multiplayer_mode=0, show_confirm_exit=True, language="en_US")
        (template / "Config.json").write_text(json.dumps(flags))
        before = nx_profiles.inventory(template)
        exe = self.root / "fake.exe"
        exe.touch()
        nro_arg = os.path.relpath(nro) if verified and variant == "A" else str(nro)
        argv = ["smoke", run.name, "--nro", nro_arg, "--resources", str(self.city), "--exe", str(exe)]
        self.enterContext(patch.object(ryujinx, "profile_root", return_value=private, create=True))
        self.enterContext(patch.object(ryujinx, "windows", str))
        self.enterContext(patch.object(sys, "argv", argv))

        def launch(command, *, cwd, env, stdout, stderr, timeout):
            sd = cwd / "sdcard"
            folder = sd / "switch/Horizon-036M-Atlas-Bench-Smoke"
            self.assertEqual(list(map(str, command)), [str(exe), "-r", str(cwd), str(sd / "horizon.nro")])
            self.assertEqual(timeout, 660)
            config = cwd / "Config.json"
            if fault is None:
                for key in ("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"):
                    self.assertEqual(env.get(key), "http://127.0.0.1:1")
                    self.assertIn(key, env["WSLENV"].split(":"))
                self.assertEqual(env["NO_PROXY"], "localhost,127.0.0.1")
                self.assertIn("NO_PROXY", env["WSLENV"].split(":"))
                actual = json.loads(config.read_text())
                self.assertEqual(actual, dict(flags, enable_discord_integration=False, show_confirm_exit=False))
                self.assertIs(type(actual["multiplayer_mode"]), int)
            self.assertFalse((sd / "Horizon/horizon-mods").exists())
            homes = {Path(env[k]) for k in ("HORIZON_HOME", "HORIZON_LAUNCHER_HOME",
                                            "XDG_DATA_HOME", "XDG_CONFIG_HOME")}
            self.assertEqual(len(homes), 4)
            self.assertTrue(all(p.parent == cwd and p.is_dir() for p in homes))
            self.assertEqual((env["HORIZON_NO_AUDIO"], env["HORIZON_LAUNCHER_NO_SELF_UPDATE"]), ("1", "1"))
            calls.append(SimpleNamespace(profile=cwd, nro_sha256=bench.digest(sd / "horizon.nro"), homes=homes))
            stdout.write(b"process started\n")
            log = ryujinx.game_log(cwd)
            log.parent.mkdir(exist_ok=True)
            log.write_text("[Main] init_switch_logging\nHorizon renderer: presenting the first frame\n")
            if fault == "directory" and len(calls) == 2:
                log.unlink()
                log.mkdir()
            (sd / "startup-trace.jsonl").write_text("{}\n")
            if len(calls) == 1:
                self.assertEqual({p.name for p in folder.iterdir()}, {"profile.hzb", "world.hzb"})
                (folder / "play").mkdir()
                (folder / "play/used").touch()
                emit(run, folder, "1", fault if fail_first else None)
                if fail_first and fault == "./env.txt":
                    (sd / fault).write_text("changed")
                if fault == "reset":
                    config.write_text(json.dumps(dict(flags, check_updates_on_start=True)))
                if fault == "invalid":
                    (cwd / "Config.json.123.invalid").touch()
                if fault == "changed":
                    config.write_text(json.dumps(dict(flags, enable_discord_integration=False,
                                                      show_confirm_exit=False, update_checker_type="Prompt")))
            else:
                self.assertTrue((folder / "play/used").exists())
                self.assertTrue(homes.isdisjoint(calls[0].homes))
                if fault == "interrupt":
                    raise KeyboardInterrupt
                if fault == "timeout":
                    (sd / "env.txt").write_text("changed")
                    raise subprocess.TimeoutExpired(command, timeout)
                if fault != "missing":
                    result = emit(run, folder, "2", fault)
                    if fault == "id":
                        result.rename(result.with_name("wrong"))
                    if fault == "extra":
                        (result.parent / "extra").mkdir()
                    if fault == "first":
                        (result.parent / (f"dense_{variant}_" + "1" * 32) / "extra").touch()
                    if fault == "perf":
                        (sd / "perf").mkdir()
                        (sd / "perf/test.hzperf").touch()
                    if fault in ("client", "server"):
                        reports = (result if fault == "client" else folder / "play") / "crash-reports"
                        reports.mkdir()
                        (reports / "crash.txt").touch()
                    if fault and "/" in fault:
                        (sd / fault).write_text("changed")
            return subprocess.CompletedProcess(command, int(len(calls) == 2 and fault == "exit"))

        self.enterContext(patch.object(subprocess, "run", launch))
        fail_first = False
        if detailed:
            check_run = nx_frame_smoke.nx_frame_run.check_run

            def check(result, template):
                report = check_run(result, template)
                if ((fault, len(calls)) in (("report-detail", 1), ("report-detail-repeat", 2))
                        and result.name.endswith("1" * 32)):
                    self.assertTrue(report["valid"], report)
                    del report["balance_errors"]
                return report

            cases = ((False, None), (False, "available"), (False, "mode"), (False, "first"),
                     (False, "no-evidence"), (False, "gpu-missing"), (True, "no-evidence"),
                     (True, "host-detail"), (True, "report-detail"), (False, "report-detail-repeat"),
                     (True, "input-unavailable"))
            with patch.object(nx_frame_smoke.nx_frame_run, "check_run", check):
                for fail_first, fault in cases:
                    calls = []
                    with self.subTest(fault=fault, first=fail_first), redirect_stdout(io.StringIO()) as out:
                        status = nx_frame_smoke.main()
                        output = json.loads(out.getvalue())
                        self.assertEqual(len(calls), 1 if fail_first else 2, output)
                        if fault in (None, "available"):
                            self.assertEqual(status, 0, output)
                            reports = output["results"]
                            self.assertEqual(len({r["capture"] for r in reports}), 2)
                            self.assertTrue(all(r["valid"] and r["evidence_verified"] and r["smoke"] for r in reports))
                            self.assertFalse(any(r["eligible"] or r["balance_errors"] for r in reports))
                            self.assertTrue(all(r["complete"] and r["mode"] == mode for r in reports))
                            self.assertEqual(calls[0].nro_sha256, calls[1].nro_sha256)
                            self.assertEqual(reports[0]["all_frames"]["gpu_statuses"], {"unsupported": 1})
                            self.assertEqual(reports[0]["calibration"]["kind"], "unavailable")
                            if fault == "available":
                                self.assertEqual(reports[1]["all_frames"]["gpu_statuses"], {"ok": 1})
                                self.assertEqual(reports[1]["calibration"]["kind"], "fixed")
                            cold = json.loads((calls[0].profile / "cold/run.json").read_text())
                            repeat = json.loads((calls[0].profile / "repeat/run.json").read_text())
                            self.assertEqual(cold["checks"], reports[:1])
                            self.assertEqual(repeat["checks"], reports)
                        else:
                            self.assertNotEqual(status, 0, output)
                            phase = "cold" if fail_first else "repeat"
                            record = json.loads((calls[0].profile / phase / "run.json").read_text())
                            self.assertIn("error", record)
                            if fault in ("report-detail", "report-detail-repeat"):
                                self.assertNotIn("balance_errors", record["checks"][0])
            passport = nro.parent / "build.json"
            original = passport.read_text()
            passport.write_text(original.replace('"frame_evidence": 1',
                                                 '"frame_evidence": 0, "frame_evidence": 1'))
            calls = []
            with redirect_stdout(io.StringIO()) as out:
                self.assertNotEqual(nx_frame_smoke.main(), 0, out.getvalue())
            self.assertFalse(calls)
            self.assertNotIn("profile", json.loads(out.getvalue()))
            return

        if verified:
            for fail_first, fault in ((False, None), (True, "host"), (True, "hooks"), (True, "window"),
                                      (False, "host"), (False, "hooks"), (False, "window"),
                                      (False, "first"), (True, "./env.txt"), (False, "./env.txt")):
                calls = []
                with self.subTest(fault=fault, first=fail_first), redirect_stdout(io.StringIO()) as out:
                    status = nx_frame_smoke.main()
                    self.assertEqual(len(calls), 1 if fail_first else 2, out.getvalue())
                    phase = "cold" if fail_first else "repeat"
                    record = json.loads((calls[0].profile / phase / "run.json").read_text())
                    if fault:
                        self.assertNotEqual(status, 0)
                        self.assertIn("error", record)
                    else:
                        self.assertEqual(status, 0, out.getvalue())
                        reports = json.loads(out.getvalue())["results"]
                        self.assertEqual(len(reports), 2)
                        self.assertNotEqual(reports[0]["capture"], reports[1]["capture"])
                        self.assertTrue(all(r["valid"] and r["smoke"] and r["evidence_verified"] for r in reports))
                        self.assertFalse(any(r["eligible"] for r in reports))

            # Even a valid smoke report must retain evidence on the repeat's recheck.
            check_run = nx_frame_smoke.nx_frame_run.check_run

            def lose_evidence(result, template):
                report = check_run(result, template)
                if len(calls) == 2 and result.name.endswith("1" * 32):
                    self.assertTrue(report["valid"] and report["smoke"])
                    report["evidence_verified"] = False
                return report

            calls = []
            fault = None
            with patch.object(nx_frame_smoke.nx_frame_run, "check_run", lose_evidence), redirect_stdout(io.StringIO()):
                self.assertNotEqual(nx_frame_smoke.main(), 0)
            self.assertEqual(len(calls), 2)
            repeat = json.loads((calls[0].profile / "repeat/run.json").read_text())
            self.assertEqual([r["evidence_verified"] for r in repeat["checks"]], [False, True])

            passport = nro.parent / "build.json"
            build = json.loads(passport.read_text())
            del build["frame_modes"], build["frame_evidence"]
            passport.write_text(json.dumps(build))
            calls = []
            fault = None
            with redirect_stdout(io.StringIO()) as out:
                self.assertNotEqual(nx_frame_smoke.main(), 0)
            self.assertNotIn("profile", json.loads(out.getvalue()))
            self.assertFalse(calls)
            return

        for fault in ("reset", "invalid", "changed"):
            calls = []
            with self.subTest(fault=fault), redirect_stdout(io.StringIO()) as out:
                status = nx_frame_smoke.main()
                self.assertEqual(len(calls), 1)
                self.assertNotEqual(status, 0)
                self.assertIn("Config.json", json.loads(out.getvalue())["error"])
                self.assertFalse((calls[0].profile / "repeat").exists())

        for fault in (None, "id", "first", "./env.txt", "resources/level.dat",
                      "switch/Horizon-036M-Atlas-Bench-Smoke/world.hzb", "missing", "extra", "exit", "timeout", "interrupt",
                      "perf", "client", "server", "directory", "switch/horizon/panic.txt", "./crash.log", "./abort.log"):
            calls = []
            with self.subTest(fault=fault), redirect_stdout(io.StringIO()) as out:
                status = nx_frame_smoke.main()
                self.assertEqual(len(calls), 2, out.getvalue())
                self.assertEqual(calls[0].profile, calls[1].profile)
                self.assertEqual(calls[0].nro_sha256, calls[1].nro_sha256)
                self.assertEqual(before, nx_profiles.inventory(template))
                for phase in ("cold", "repeat"):
                    evidence = calls[0].profile / phase
                    self.assertIn("process started", (evidence / "ryujinx.log").read_text())
                    for name in ("run.json", "log.txt", "startup-trace.jsonl"):
                        if fault == "directory" and phase == "repeat" and name == "log.txt":
                            continue
                        self.assertTrue((evidence / name).is_file())
                if fault:
                    self.assertNotEqual(status, 0)
                    if fault == "interrupt":
                        self.assertEqual(status, 130)
                        self.assertEqual(json.loads(out.getvalue())["profile"], str(calls[0].profile))
                        self.assertIn("KeyboardInterrupt", (evidence / "run.json").read_text())
                    if fault == "timeout":
                        self.assertIn("timed out", json.loads(out.getvalue())["error"])
                else:
                    self.assertEqual(status, 0, out.getvalue())
                    cold, repeat = (json.loads((calls[0].profile / p / "run.json").read_text())
                                    for p in ("cold", "repeat"))
                    self.assertEqual(cold["resources_sha256"], repeat["resources_sha256"])
                    self.assertEqual(len(cold["results_sha256"]), 1)
                    self.assertLess(cold["results_sha256"].items(), repeat["results_sha256"].items())
                    results = json.loads(out.getvalue())["results"]
                    self.assertNotEqual(results[0]["capture"], results[1]["capture"])
                    self.assertTrue(all(r["smoke"] and r["valid"] for r in results))
                    self.assertFalse(any(r["evidence_verified"] or r["eligible"] for r in results))

        # A self-consistent set of rewritten PC hashes cannot authorize another executable.
        profile = run / bench.FOLDER
        staged = profile / "horizon.nro"
        staged.write_bytes(staged.read_bytes() + b"unexpected")
        meta = json.loads((run / "bench.json").read_bytes())
        meta["sha256"]["horizon.nro"] = bench.digest(staged)
        for folder in (run, profile):
            (folder / "bench.json").write_bytes(nx_profiles.encode(meta))
        (run / "manifest.json").write_bytes(nx_profiles.encode(nx_profiles.inventory(profile)))
        calls = []
        fault = None
        with redirect_stdout(io.StringIO()):
            self.assertNotEqual(nx_frame_smoke.main(), 0)
        self.assertFalse(calls)
