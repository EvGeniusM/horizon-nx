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
    def result(self, variant, smoke, evidence=True, mode='performance', epsilon=None):
        folder = self.root / f"{variant}-{smoke}-{evidence}-{mode}"
        folder.mkdir()
        source, run = folder / bench.FOLDER, folder / "run"
        member = self.frame_member(evidence=evidence) if variant != "A" else None
        bench.stage(source, self.frame_binary(evidence=evidence, detailed=mode != "performance"), member, self.city, variant, smoke,
                    runtime=self.runtime,
                    scenario="farm-idle-v1", mode=mode, cpu_epsilon_us=epsilon)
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

    def capture(self, variant, smoke=False, evidence=True, **kwargs):
        result, template, meta = self.result(variant, smoke, evidence, **kwargs)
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

    def detailed(self, mode="diagnostics", *, smoke=False, epsilon=7):
        result, template, record = self.capture("B", smoke, mode=mode, epsilon=epsilon)
        path = result / "frames-v1.csv"
        checks = [line for line in path.read_text().splitlines() if line.startswith("check,")]
        start, end = record["start_us"], record["end_us"]
        memory = mode == "diagnostics" and not smoke
        snapshot_ids = [7, 9] if memory else []
        count = len(snapshot_ids)
        frame_cpu = "thread_ticks,19200000," + str(epsilon if epsilon is not None else 10)
        frames = [
            f"run,nx-frame-v1,{result.name},{mode},farm-idle-v1,B,{start},{end-start},1,"
            f"{frame_cpu},frame_total,4096,176000,2048,4096,{7 if memory else 5},"
            + record["manifest_sha256"],
            f"frame,0,{start},{end},drawn,1,0,0,ok,",
            "gpu,0,frame_total,,,unsupported,",
            f"span,main,1,,36,{start},{end},0,0,,,,,",
            "span,main,2,1,3,16000001,16000050,0,0,,2,,,",
            "span,main,3,2,12,16000002,16000045,0,0,,2,2,4,",
            "span,main,4,3,40,16000005,16000020,0,0,,2,2,4,",
            "span,main,5,1,12,16000060,16000090,0,0,,,2,5,",
            f"span,server,9223372036854775809,,20,{start},{end},1,1,,1,,,",
        ]
        snapshots = []
        for ordinal, sid in enumerate(snapshot_ids, 1):
            t = start + ordinal * 10_000_000
            frames.extend([f"span,main,{sid-1},1,4,{t},{t+80},0,0,,,,,",
                           f"span,main,{sid},{sid-1},14,{t+10},{t+70},0,0,,,,,"])
            checks.append(f"check,snapshot,{t+10},,,,,,,,,0,memory,{sid},{ordinal},ok")
            snapshots.append(dict(ordinal=ordinal, at_us=t+10, end_us=t+70, span_id=sid, status="ok"))

        def source(phase, rows=1, hook=None, zero=0):
            return dict(phase=phase, rows=rows, starts=rows+zero, clipped_start=0, zero_us=zero,
                        mod_id=None if hook is None else 2, hook_id=hook)

        sources = [source(36), source(3), source(12, hook=4), source(40, 1, 4, 1),
                   source(12, hook=5), source(12, 0, 6, 1)]
        if count:
            sources.extend([source(4, count), source(14, count)])
        n, k = 5 + 2 * count, len(checks)
        footer = f"end,{result.name},{end},1,{n+1},1,{k},0,0,0,0,0,1,{n},1,1,{k},complete"
        path.write_text("\n".join([*frames, *checks, footer, ""]))
        lanes = dict(main=dict(confirmed=True, starts=n+2, rows=n, zero_us=2, clipped_start=0,
                               lost=0, output_peak=n, stack_peak=4, transition_peak=0),
                     server=dict(confirmed=True, starts=0, rows=1, zero_us=0, clipped_start=1,
                                 lost=0, output_peak=1, stack_peak=1, transition_peak=0))
        sampled = [dict(calls=int(i < 3), replies=0) for i in range(4)]
        pairs = [[dict(calls=0, replies=0) for _ in range(4)] for _ in range(4)]
        pairs[0][0] = dict(calls=1, replies=2)
        record.update(mode=mode, cpu="thread_ticks", gpu="frame_total", gpu_coverage="unknown",
                      gpu_support=False, gpu_statuses={"unsupported": 1}, snapshots=snapshots, lanes=lanes,
                      hook_names={"4": "client_tick_post", "5": "render_frame_pre", "6": "render_gui_post"},
                      sources=sources, sampled=sampled, pairs=pairs,
                      wait_sources={k: dict(status="unobserved") for k in ("events", "server")},
                      calibration=dict(kind="fixed", freq_hz=19200000, epsilon_us=epsilon))
        return result, template, record

    def test_detailed_evidence_and_snapshots(self):
        result, template, record = self.detailed()
        path, host = result / "frames-v1.csv", result / "logs/frame-host-v1.jsonl"
        original = path.read_text()

        def check(data, trace=original):
            host.write_text(json.dumps(data) + "\n")
            path.write_text(trace)
            return check_run(result, template)

        report = check(record)
        self.assertTrue(all(report[k] for k in ("complete", "valid", "evidence_verified", "eligible")), report)
        self.assertEqual(report["balance_errors"], [])
        self.assertEqual(report["snapshots_ok"], 2)
        self.assertTrue(report["cpu_complete"] and report["coverage_ok"])
        for group in ("all_frames", "long"):
            self.assertEqual(report[group]["cpu_valid"], 1)
            self.assertEqual(report[group]["gpu_statuses"], {"unsupported": 1})
        host.unlink()
        self.assertFalse(check_run(result, template)["valid"])
        for part in ("span,server", "gpu,", "check,snapshot", "span,main,3,", "end,"):
            partial = check(record, "".join(l for l in original.splitlines(True) if not l.startswith(part)))
            self.assertFalse(partial["valid"] or "all_frames" in partial, partial)
        for before, after in ((",7,1,ok", ",7,3,ok"), ("snapshot,26000010", "snapshot,26000011"),
                              (",3,40,", ",2,40,"), (",2,4,", ",1,4,"), (",1,0,0,ok,", ",2,0,0,ok,"),
                              ("19200000,7", "19200000,8"), ("thread_ticks", "deprecated")):
            with self.subTest(before=before):
                self.assertFalse(check(record, original.replace(before, after, 1))["valid"])
        for keys, value in ((("atlas", "radar_mask"), 15), (("components",), record["components"][1:]),
                            (("lanes", "server", "confirmed"), False), (("snapshots", 0, "span_id"), 8),
                            (("snapshots", 0, "status"), "missed"), (("gpu_support",), True),
                            (("sources", 3, "zero_us"), 0), (("sampled", 0, "calls"), 2),
                            (("pairs", 0, 0, "replies"), 1), (("calibration", "epsilon_us"), 8),
                            (("hook_names", "4"), "unknown"), (("wait_sources", "server", "pairs"), 1)):
            data = json.loads(json.dumps(record))
            child = data
            for key in keys[:-1]:
                child = child[key]
            child[keys[-1]] = value
            with self.subTest(keys=keys):
                self.assertFalse(check(data)["valid"])
        unavailable = dict(record, cpu="unavailable", calibration=dict(
            kind="unavailable", thread_ticks_error=12, deprecated_error=13))
        no_cpu = check(unavailable, original.replace("thread_ticks,19200000,7", "unavailable,,")
                       .replace(",0,ok,", ",,unavailable,", 1))
        self.assertTrue(no_cpu["valid"], no_cpu)
        self.assertFalse(no_cpu["cpu_complete"] or no_cpu["eligible"])
        self.assertEqual(no_cpu["long"]["missing_cpu"], [0])

        with patch("nx_frame_timing.account", side_effect=ValueError("inconsistent time")):
            broken = check(record)
            self.assertFalse(broken["valid"])
            self.assertEqual(broken["frames"], 1)
            self.assertIn("inconsistent time", str(broken["errors"]))
        meta = json.loads(template.read_bytes())
        meta["frame_detail"]["cpu_epsilon_us"] = 8
        template.write_bytes(nx_profiles.encode(meta))
        self.assertFalse(check(record)["valid"])

    def test_tick_ids_follow_lane_time_and_parent(self):
        result, template, record = self.detailed("frames")
        path = result / "frames-v1.csv"
        record["sources"][1].update(starts=2, rows=2)
        record["lanes"]["main"].update(starts=8, rows=6, output_peak=6)
        record["lanes"]["server"].update(starts=1, rows=2, output_peak=2)
        (result / "logs/frame-host-v1.jsonl").write_text(json.dumps(record) + "\n")
        # Later ticks precede earlier ones in the file. Gaps and IDs shared across lanes are valid.
        trace = path.read_text().replace("drawn,1,", "drawn,2,").replace(
            "span,main,2,",
            "span,main,6,1,3,16000100,16000110,0,0,,6,,,\nspan,main,2,").replace(
            "16000000,46000000,1,1,,1,,,", "16000100,46000000,0,1,,6,,,\n"
            "span,server,9223372036854775808,,20,16000000,16000100,1,0,,2,,,").replace(
            ",1,6,1,5,0,0,0,0,0,1,5,1,1,5,", ",1,8,1,5,0,0,0,0,0,1,6,2,1,5,")
        path.write_text(trace)
        self.assertTrue(check_run(result, template)["valid"])
        for prefix, before, wrong in (("16000110,0,0,,", "6", ("", "0", "1", "2")),
                                      ("46000000,0,1,,", "6", ("", "0", "1", "2")),
                                      ("16000020,0,0,,", "2", ("", "6"))):
            for after in wrong:
                with self.subTest(prefix=prefix, tick=after):
                    path.write_text(trace.replace(prefix + before, prefix + after))
                    report = check_run(result, template)
                    self.assertTrue(report["complete"], report)
                    self.assertFalse(report["valid"] or report["evidence_verified"], report)

    def test_waits_link_to_one_prior_request_of_the_right_kind(self):
        result, template, record = self.detailed("frames")
        path = result / "frames-v1.csv"
        # A submission can be waited on twice. A short or out-of-window send leaves no link.
        spans = [
            "span,main,11,1,31,16000150,16000160,0,0,,,,,9",
            "span,main,10,1,30,16000140,16000150,0,0,,,,,9",
            "span,main,9,1,28,16000130,16000140,0,0,,,,,9",
            "span,main,8,1,34,16000120,16000130,0,0,,,,,",
            "span,main,7,1,34,16000110,16000120,0,0,,,,,7",
            "span,main,6,1,15,16000100,16000110,0,0,,,,,7",
            "span,main,12,1,15,16000160,16000170,0,0,,,,,10",
        ]
        for phase, rows in ((15, 2), (34, 2), (28, 1), (30, 1), (31, 1)):
            record["sources"].append(dict(phase=phase, mod_id=None, hook_id=None, starts=rows,
                                          zero_us=0, clipped_start=0, rows=rows))
        record["lanes"]["main"].update(starts=14, rows=12, output_peak=12)
        record["wait_sources"]["server"] = dict(status="measured", pairs=2)
        (result / "logs/frame-host-v1.jsonl").write_text(json.dumps(record) + "\n")
        trace = path.read_text().replace("span,server", "\n".join(spans) + "\nspan,server").replace(
            ",1,6,1,5,0,0,0,0,0,1,5,1,1,5,", ",1,13,1,5,0,0,0,0,0,1,12,1,1,5,")
        path.write_text(trace)
        self.assertTrue(check_run(result, template)["valid"])
        for before, after in ((spans[4], spans[4][:-1] + "1"), (spans[1], spans[1][:-1] + "7"),
                              (spans[0], spans[0][:-1] + "7"), (spans[6], spans[6][:-2] + "7"),
                              (spans[6], spans[6][:-2] + "0"),
                              (",2,2,4,\n", ",2,2,4,8\n"),
                              (",15,16000100,16000110,", ",15,16000170,16000180,")):
            with self.subTest(after=after):
                path.write_text(trace.replace(before, after, 1))
                report = check_run(result, template)
                self.assertTrue(report["complete"], report)
                self.assertFalse(report["valid"] or report["evidence_verified"], report)

    def test_snapshot_uses_first_visible_control_in_slot(self):
        result, template, record = self.detailed()
        path = result / "frames-v1.csv"
        record["lanes"]["main"].update(starts=12, rows=10, output_peak=10)
        next(s for s in record["sources"] if s["phase"] == 4).update(starts=3, rows=3)
        (result / "logs/frame-host-v1.jsonl").write_text(json.dumps(record) + "\n")
        trace = path.read_text().replace(",4,26000000,26000080,", ",4,26000005,26000080,").replace(
            "check,ready,", "span,main,10,1,4,25999999,26000005,0,0,,,,,\ncheck,ready,", 1).replace(
            ",1,10,1,7,0,0,0,0,0,1,9,1,1,7,", ",1,11,1,7,0,0,0,0,0,1,10,1,1,7,")
        path.write_text(trace)
        self.assertTrue(check_run(result, template)["valid"])
        path.write_text(trace.replace("25999999", "26000000"))
        report = check_run(result, template)
        self.assertTrue(report["complete"], report)
        self.assertFalse(report["valid"] or report["evidence_verified"], report)

    def test_unreported_snapshot_calls_and_wrong_slots(self):
        for mode, smoke in (("diagnostics", False), ("diagnostics", True), ("frames", False)):
            result, template, record = self.detailed(mode, smoke=smoke)
            host = result / "logs/frame-host-v1.jsonl"
            path = result / "frames-v1.csv"
            trace = path.read_text()
            if record["snapshots"]:
                # Preserve all links and counters but move control entry just before its due time.
                path.write_text(trace.replace(",4,26000000,26000080,", ",4,25999999,26000080,"))
                host.write_text(json.dumps(record) + "\n")
                self.assertFalse(check_run(result, template)["valid"])
                path.write_text(trace)
                source = next(s for s in record["sources"] if s["phase"] == 14)
            else:
                source = dict(phase=14, mod_id=None, hook_id=None, starts=0, zero_us=0, clipped_start=0, rows=0)
                record["sources"].append(source)
            for key in ("starts", "zero_us"):
                source[key] += 1
                record["lanes"]["main"][key] += 1
            host.write_text(json.dumps(record) + "\n")
            with self.subTest(mode=mode, smoke=smoke):
                self.assertFalse(check_run(result, template)["valid"])

    def test_unsupported_gpu_has_no_observed_coverage(self):
        result, template, record = self.detailed()
        host = result / "logs/frame-host-v1.jsonl"
        for coverage in ("partial", "complete"):
            with self.subTest(coverage=coverage):
                host.write_text(json.dumps(dict(record, gpu_coverage=coverage)) + "\n")
                self.assertFalse(check_run(result, template)["valid"])

    def test_probe_nesting_and_distinct_call_counts(self):
        result, template, record = self.detailed("frames")
        host, path = result / "logs/frame-host-v1.jsonl", result / "frames-v1.csv"
        original = path.read_text()
        # Split one short probe out as a positive span. Two ModCalls are available,
        # but the number with a probe depends on which one owns the new span.
        record["hooks"]["tick"].update(calls=2, replies=2)
        record["sampled"][0]["calls"] = 2
        record["sources"][2].update(starts=2, rows=2)
        record["sources"][3].update(rows=2, zero_us=0)
        record["lanes"]["main"].update(starts=8, rows=7, zero_us=1, output_peak=7, stack_peak=5)
        for parent, begin, calls, valid in ((4, 10, 1, False), (3, 21, 1, True), (3, 21, 2, False),
                                             (6, 32, 1, False), (6, 32, 2, True)):
            with self.subTest(parent=parent, calls=calls):
                record["pairs"][0][0]["calls"] = calls
                host.write_text(json.dumps(record) + "\n")
                spans = ("span,main,6,2,12,16000030,16000044,0,0,,2,2,4,\n"
                         f"span,main,7,{parent},40,160000{begin},160000{begin+4},0,0,,2,2,4,\n")
                trace = original.replace("16000045", "16000029").replace("span,server", spans + "span,server")
                trace = trace.replace(",1,6,1,5,0,0,0,0,0,1,5,1,1,5,", ",1,8,1,5,0,0,0,0,0,1,7,1,1,5,")
                path.write_text(trace)
                report = check_run(result, template)
                self.assertTrue(report["complete"], report)
                self.assertEqual(report["valid"], valid, report)

    def test_long_frames_and_measured_wait(self):
        result, template, record = self.detailed("frames")
        path, host = result / "frames-v1.csv", result / "logs/frame-host-v1.jsonl"
        trace = path.read_text().replace("frame,0,16000000,46000000,drawn,1,0,0,ok,",
                                         "frame,0,16000000,17000000,drawn,1,0,,read_error,\n"
                                         "frame,1,17000000,46000000,drawn,0,0,29000000,clamped_jitter,556800096")
        trace = trace.replace("gpu,0,frame_total,,,unsupported,",
                              "gpu,0,frame_total,,500,ok,1\ngpu,1,frame_total,,,pending_at_close,")
        trace = trace.replace(",36,16000000,46000000,", ",36,16000000,44520000,")
        trace = trace.replace("46000000,1,6,1,5,0,0,0,0,0,1,5,1,1,5,", "46000000,2,6,2,5,0,0,0,0,0,2,5,1,2,5,")
        path.write_text(trace)
        record.update(gpu_support=True, gpu_coverage="partial", gpu_statuses={"ok": 1, "pending_at_close": 1})
        record["sources"].append(dict(phase=34, mod_id=None, hook_id=None,
                                      starts=1, zero_us=1, clipped_start=0, rows=0))
        record["lanes"]["main"].update(starts=8, zero_us=3)
        record["wait_sources"]["server"] = dict(status="measured", pairs=1)
        host.write_text(json.dumps(record) + "\n")
        report = check_run(result, template)
        self.assertTrue(report["valid"] and report["cpu_complete"], report)
        self.assertEqual(report["balance_errors"], [])
        self.assertEqual(report["all_frames"]["missing_cpu"], [0])
        self.assertTrue(report["all_frames"]["coverage_ok"])
        self.assertFalse(report["long"]["coverage_ok"] or report["coverage_ok"])
        self.assertEqual(report["long"]["clamped_jitter"], 1)
        self.assertEqual(report["long"]["coverage_warnings"], [1])
        self.assertEqual(report["long"]["longest_gap"]["duration_us"], 1_480_000)
        self.assertEqual(report["long"]["gpu_statuses"], {"pending_at_close": 1})
        record["wait_sources"]["server"]["pairs"] = 0
        host.write_text(json.dumps(record) + "\n")
        self.assertFalse(check_run(result, template)["valid"])

    def test_detailed_smoke_and_pilot(self):
        for mode in ("frames", "diagnostics"):
            result, template, record = self.detailed(mode, smoke=True, epsilon=None)
            host, path = result / "logs/frame-host-v1.jsonl", result / "frames-v1.csv"
            trace = path.read_text().replace("unsupported", "pending_at_close")
            path.write_text(trace)
            record.update(gpu_support=True, gpu_statuses={"pending_at_close": 1})
            busy = dict(kind="busy", requested_us=1000, wall_us=1000, delta_ticks=19392, error=None)
            sleep = dict(kind="sleep", requested_us=10000, wall_us=10100, delta_ticks=1920, error=None)
            record["calibration"].update(kind="pilot", epsilon_us=10, pairs=[busy]*32 + [sleep]*4)
            for ticks, valid in ((19392, True), (0, False)):
                busy["delta_ticks"] = ticks
                host.write_text(json.dumps(record) + "\n")
                report = check_run(result, template)
                self.assertTrue(report["valid"], report)
                self.assertEqual(report["calibration"]["pilot_ok"], valid)
                self.assertEqual(report["calibration"]["sleep_off_cpu_us"], [10000]*4)
                self.assertEqual(report["calibration"]["max_busy_excess_us"], 10 if valid else 0)
                self.assertFalse(report["eligible"] or report["snapshots_ok"])
            path.write_text(trace.replace(",4096,5,", ",4096,7,"))
            self.assertFalse(check_run(result, template)["valid"])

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
