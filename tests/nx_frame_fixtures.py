"""Synthetic staged profiles, captures and host records for frame tooling."""

import json
from pathlib import Path
import sys
import unittest

if sys.platform != "linux":
    raise unittest.SkipTest("NX profiles require Linux directory descriptors")

TOOLS = Path(__file__).resolve().parents[1] / "tools"
sys.path.insert(0, str(TOOLS))
try:
    import atlas_bench as bench
    import nx_profiles
    from test_atlas_bench import ControlFixture
finally:
    sys.path.pop(0)


def memory_evidence(record, heap):
    """Model the collector's string allowance, with synthetic fixed storage."""
    size = 64 + sum(len(c[key].encode()) for c in record["components"]
                    for key in ("id", "version", "execution", "sha256"))
    limit = (1 if record["mode"] == "performance" else 8) << 20
    recording = limit // 2
    export = recording + limit // 3
    capacity = (limit - export) // 24
    return dict(component_bytes=size, component_limit_bytes=capacity, storage_limit_bytes=limit,
                recording_bytes=recording + 4 * size, recording_limit_bytes=recording + 4 * capacity,
                export_bytes=export + 24 * size, export_limit_bytes=export + 24 * capacity, heap=heap)


class FrameFixture(ControlFixture):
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
        return self.capture_files(folder, template, f"dense_{variant}_" + "b" * 32)

    @staticmethod
    def capture_files(folder, template, capture):
        meta = json.loads(template.read_bytes())
        meta["capture"] = capture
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
