"""Project a single inspected nx-frame-v1 run into JSON, CSV and viewer data."""

import argparse
from collections import Counter, defaultdict
from contextlib import contextmanager
import ctypes
import csv
from dataclasses import dataclass
import json
import os
from pathlib import Path
import re
import sys
import tempfile

import nx_profiles
import nx_frame_clocks as clocks_api

from atlas_bench import launch_files
from nx_frame_evidence import COUNT_FIELDS, MOD_CALL, SERVER_WAIT, external_attempts, u64
from nx_frame_html import render_run
from nx_frame_run import Inspection, inspect_run, summarize
from nx_frame_timing import FrameTiming
from nx_frames import MEASURED, SAMPLE_ERRORS, SNAPSHOT, WRAPPERS, Trace

# Wire values from frame_bench/spans.rs. The gaps are reserved.
PHASES = {
    **dict(enumerate("Frame Render Tick Control Idle".split(), 1)),
    **dict(enumerate(
        "Events HudPrepare ModCall Present MemorySnapshot Packets WorldUpdate Chunks Input TickWork "
        "ServerTick Visibility WorldPrepare Entities Resources Textures Encode FinishEncoder Submit "
        "Acquire QueueWait CompletionWait Limiter EventWait ServerWait Recovery SceneControl Results "
        "Profiler".split(), 10)),
    **dict(enumerate("Scan Save RadarTick DrawBlips AppletMessages FlushLogs WorldEntry ServerPacks".split(), 40)),
}
EVENTS = 10
TRACKS = ("frames", "main", "server", "gpu", "checks")
FLAGS = ("complete", "valid", "evidence_verified", "eligible")
CPU_STATUSES = SAMPLE_ERRORS | {"unavailable", "disabled", "rollback", "overflow",
                                "ok", "clamped_jitter", "out_of_range"}


def phase_columns(prefix, phases):
    names = {p: re.sub(r"(?<!^)([A-Z])", r"_\1", PHASES[p]).lower() for p in sorted(phases)}
    return {p: f"{prefix}_{name}_us" for p, name in names.items()}


OWN = phase_columns("self", MEASURED)
TOTAL = phase_columns("total", MEASURED | WRAPPERS)
COLUMNS = dict(
    run_id="Capture ID", frame_id="Interval ID", start_us="Left boundary", end_us="Right boundary",
    wall_us="Elapsed time", draw="Draw result", ticks="Client tick starts", flags="Exclusion bits",
    **{k: f"Exclusive main time in {PHASES[p]}" for p, k in OWN.items()},
    unattributed_us="Wall time outside measured main segments",
    **{k: f"Inclusive main time in {PHASES[p]} (overlaps children)" for p, k in TOTAL.items()},
    mod_call_starts="Recorded main ModCall starts, excluding continuations",
    thread_cpu_raw_us="CPU delta before clamping", thread_cpu_us="Accepted main thread CPU time",
    off_cpu_us="Wall minus accepted CPU time", cpu_status="CPU delta status",
    delta_ticks="Raw thread counter delta in ticks", gpu_us="GPU duration for this frame ID",
    gpu_status="GPU result status", server_us="Union of server tick intersections",
    server_starts="Server tick starts", coverage_warning="Unattributed time exceeds 5%",
    complete="Complete trace", valid="Passed run checks", evidence_verified="Verified host record",
    eligible="Run eligible for comparison",
)


@dataclass
class Report:
    summary: dict
    rows: list[dict]
    detail: dict


def gap_data(gap):
    return dict(vars(gap), duration_us=gap.duration_us)


def project_frame(timing, trace, summary, invalid_cpu):
    frame = timing.frame
    totals = Counter()
    parts = gaps = starts = None
    if timing.parts is not None:
        parts, starts = [], 0
        gaps = [gap_data(g) for g in timing.gaps]
        for key, part in timing.parts.items():
            span = trace.spans[key]
            if span.lane == "main":
                totals[span.phase] += part.total_us
                starts += span.phase == MOD_CALL and not part.continued
            parts.append(dict(span_id=key, start_us=part.start_us, end_us=part.end_us,
                              self_us=None if span.phase in WRAPPERS else part.self_us,
                              total_us=part.total_us,
                              continued=part.continued, continues=part.continues))
    gpu = trace.gpus.get(frame.id)
    data = dict(parts=parts, gaps=gaps, gpu=vars(gpu) if gpu else None)
    row = {k: getattr(frame, k, None) for k in COLUMNS}
    row.update(run_id=summary["run_id"], frame_id=frame.id, mod_call_starts=starts,
               unattributed_us=timing.unattributed_us, server_us=timing.server_us,
               server_starts=timing.server_starts, coverage_warning=timing.coverage_warning)
    row.update({k: summary[k] for k in FLAGS})
    if parts is not None:
        row.update({k: timing.phase_us.get(p, 0) for p, k in OWN.items()})
        row.update({k: totals[p] for p, k in TOTAL.items()})
    if frame.line in invalid_cpu or frame.cpu_status not in CPU_STATUSES or trace.run is None:
        data["rejected_cpu"] = dict(line=frame.line, thread_cpu_us=frame.thread_cpu_us,
                                    cpu_status=frame.cpu_status if frame.cpu_status in CPU_STATUSES else None)
        row.update(cpu_status="invalid", thread_cpu_us=None, off_cpu_us=None, thread_cpu_raw_us=None)
    if trace.run and trace.run.gpu_scheme == "disabled":
        row["gpu_status"] = "disabled"
    return row, data


def fraction(numerator, denominator):
    return numerator / denominator if denominator else None


def group_data(frames, base):
    wall = sum(f.wall_us for f in frames)
    data = dict(base, count=len(frames), frame_ids=[f.id for f in frames], wall_us=wall,
                coverage=None, missing_gpu_fraction=None, missing_cpu_fraction=None, gpu_success_fraction=None,
                unattributed_fraction=None, coverage_without_events=None, events_self_us=None)
    if frames[0].parts is None:
        return data
    events = sum(f.phase_us.get(EVENTS, 0) for f in frames)
    covered = base["covered_us"]
    residual = wall - covered
    data.update(unattributed_us=residual, unattributed_fraction=fraction(residual, wall),
                coverage=base["coverage"], events_self_us=events,
                coverage_without_events=fraction(covered - events, wall))
    for source in ("cpu", "gpu"):
        ids = defaultdict(list)
        for f in frames:
            ids[getattr(f.frame, source + "_status")].append(f.id)
        data[source + "_status_ids"] = dict(ids)
        data[source + "_statuses"] = {k: len(v) for k, v in ids.items()}
    missing = [f.id for f in frames if f.frame.gpu_status != "ok"]
    data.update(missing_gpu=missing, missing_gpu_fraction=len(missing) / len(frames),
                gpu_success_fraction=(len(frames) - len(missing)) / len(frames),
                missing_cpu_fraction=len(base["missing_cpu"]) / len(frames))
    longest = base["longest_gap"]
    if longest:
        frame = next(f for f in frames if f.id == longest["frame_id"])
        gap = next(g for g in frame.gaps if g.start_us == longest["start_us"])
        data["longest_gap"] = dict(gap_data(gap), frame_id=frame.id)
    return data


def metrics(summary, timing):
    frames = timing.frames
    walls = sorted(f.wall_us for f in frames)
    n = len(walls)
    drawn = sum(f.frame.draw == "drawn" for f in frames)
    ranks = {f"p{p}": (p * n + 99) // 100 for p in (50, 95, 99)}
    summary.update(frames=n, drawn=drawn, duration_us=timing.wall_us,
                   fps=fraction(drawn * 1_000_000, timing.wall_us), ranks=ranks, max_us=walls[-1],
                   p50_us=walls[ranks["p50"] - 1], p95_us=timing.p95_us, p99_us=walls[ranks["p99"] - 1])
    for threshold in (16670, 33330):
        count = sum(w > threshold for w in walls)
        summary[f"above_{threshold}_count"] = count
        summary[f"above_{threshold}_fraction"] = count / n
    if timing.covered_us is not None and "all_frames" not in summary:
        summary.update(summarize(timing, set()))
    long = [f for f in frames if f.wall_us >= timing.p95_us]
    for name, group in (("all_frames", frames), ("long", long)):
        summary[name] = group_data(group, summary.get(name, {}))


def fields(record, keys):
    """Select scalar diagnostics only. Identity alone does not validate host fields."""
    if not isinstance(record, dict):
        return {}
    result = {}
    for key in keys.split():
        if key not in record:
            continue
        value = record[key]
        if (value is None or type(value) is bool or u64(value)
                or isinstance(value, str) and re.fullmatch(r"[a-zA-Z0-9_.+-]+", value)):
            result[key] = value
    return result


def entries(record, key):
    value = record.get(key)
    return value if isinstance(value, list) else []


def composition(record):
    if not isinstance(record, dict):
        return None
    data = fields(record, "runtime_sha256 render_path backend auto radar_mask expected_blips")
    if isinstance(record.get("components"), list):
        data["components"] = [fields(c, "id version execution probes sha256") for c in record["components"]]
    return data


def observed(record):
    if record is None:
        return None
    data = composition(record)
    data.update(fields(record, "input camera activation_us ready_us cpu gpu gpu_support "
                               "gpu_coverage start_us end_us manifest_sha256"))
    if record.get("atlas") is not None:
        data["atlas"] = fields(record["atlas"], "auto radar_mask radar_calls queries min_entities "
                                               "min_blips max_blips visible_peak")
    data["offline"] = fields(record.get("offline"), "single_player updates_blocked services_blocked")
    counts = " ".join(COUNT_FIELDS)
    for key, names, columns in (
        ("hooks", ("tick", "frame", "hud"), "calls replies"),
        ("wait_sources", ("events", "server"), "status pairs"),
        ("lanes", ("main", "server"), counts + " confirmed lost output_peak stack_peak transition_peak"),
    ):
        table = record.get(key)
        if isinstance(table, dict):
            data[key] = {k: fields(table[k], columns) for k in names if k in table}
    names = record.get("hook_names")
    if isinstance(names, dict):
        data["hook_names"] = {k: v for k, v in names.items()
                              if k.isdecimal() and isinstance(v, str) and not re.search(
                                  r"(?<!<)/|\\|[\x00-\x1f\ud800-\udfff]", v)}
    data["sources"] = [fields(s, counts + " phase mod_id hook_id") for s in entries(record, "sources")]
    data["pairs"] = [[fields(pair, "calls replies") for pair in row]
                     for row in entries(record, "pairs") if isinstance(row, list)]
    sampled = [fields(s, "calls replies") for s in entries(record, "sampled")]
    for item in sampled:
        if u64(item.get("calls")) and u64(item.get("replies")):
            item["reply_fraction"] = fraction(item["replies"], item["calls"])
    data["sampled"] = sampled
    return data


def calibration(data):
    result = fields(data, "kind freq_hz epsilon_us thread_ticks_error deprecated_error "
                          "pilot_ok max_busy_excess_us")
    if "pairs" in data:
        result["pairs"] = None
    if data["kind"] == "pilot":
        result["pairs"] = []
        for pair in data["pairs"]:
            item = fields(pair, "kind requested_us wall_us delta_ticks error")
            if isinstance(pair["error"], dict):
                item["error"] = fields(pair["error"], "kind start end")
            result["pairs"].append(item)
        result["sleep_off_cpu_us"] = data["sleep_off_cpu_us"]
    return result


def diagnostic(error):
    # Reader exceptions may include file names, JSON keys or OS error text.
    label, _, reason = error.partition(": ")
    if label in {"result", "template", "bench.json", "route.json", "route.started", "route.done",
                 "logs/frame-host-v1.jsonl", "latest.log", "frames-v1.csv", "parallel profiling file"}:
        if label == "latest.log" and (reason == "DNS request" or reason in external_attempts(reason, emulator=False)):
            return error
        if "No such file" in reason:
            return f"{label}: missing"
        return f"{label}: input error"
    if label == "invalid detailed evidence" and not re.fullmatch("[a-zA-Z0-9 _]+", reason):
        return label
    return error


def input_hashes(meta):
    names = {"horizon.nro", "args.txt", "env.txt", "client.txt", "route.json",
             "bench/options.txt", "bench/horizon-mods.txt", "bench/horizon-wasm-std.wasm"}
    packages = r"bench/horizon-mods/(?:[\w.+-]+\.hmod|\.horizon-mod-data/world_atlas/\w+)"
    return {k: v for k, v in meta.get("sha256", {}).items()
            if (k in names or re.fullmatch(packages, k))
            and isinstance(v, str) and re.fullmatch("[a-fA-F0-9]{64}", v)}


def settings(meta):
    data = fields(meta, "scenario farm route_version probes smoke")
    data["frame_detail"] = meta.get("frame_detail")
    if meta.get("route_version") == 3:
        # validate_manifest checks the exact launch file hashes against the same generator.
        options = launch_files(meta["smoke"], True)["bench/options.txt"]
        data["options"] = dict(line.split(":", 1) for line in options.splitlines())
    return data


def clock_fields(clocks):
    if clocks is None:
        return None
    data = fields(clocks, "capture start_us end_us verified stable throttled evidence_sha256")
    for key in ("source", "device", "console_mode", "cache"):
        value = clocks.get(key)
        if clocks_api.label(value):
            data[key] = value
    reference = clocks_api.public_reference(clocks.get("reference"))
    if reference:
        data["reference"] = reference
    samples = clocks.get("hoc")
    if isinstance(samples, dict):
        details = {key: samples[key] for key in ("samples", "max_gap_ms", "soc_max_millic", "min_avg_mw")
                   if type(samples.get(key)) is int}
        for key in ("real_min_hz", "real_max_hz", "real_sum_hz"):
            values = samples.get(key)
            if isinstance(values, list) and len(values) == 3 and all(type(v) is int for v in values):
                details[key] = values
        data["hoc"] = details
    values = clocks.get("mhz")
    if (isinstance(values, (tuple, list)) and len(values) == 3
            and all(clocks_api.mhz(v) for v in values)):
        data["mhz"] = list(values)
    return data


def snapshot_costs(trace):
    """Count only the outermost ServerWait under each snapshot."""
    waits = Counter()
    for span in trace.spans.values():
        if span.phase != SERVER_WAIT:
            continue
        parent = trace.spans.get(span.parent_id)
        while parent and parent.phase not in (SNAPSHOT, SERVER_WAIT):
            parent = trace.spans.get(parent.parent_id)
        if parent and parent.phase == SNAPSHOT:
            waits[parent.id] += span.end_us - span.start_us
    return [dict(ordinal=c.ordinal, span_id=c.span_id,
                 duration_us=trace.spans[c.span_id].end_us - trace.spans[c.span_id].start_us,
                 server_wait_us=waits.get(c.span_id)) for c in trace.checks
            if c.stage == "snapshot" and c.span_id in trace.spans]


def metadata(run, trace, clocks):
    summary = dict(run.check)
    for key in FLAGS:
        summary.setdefault(key, False)
    summary["errors"] = [diagnostic(error) for error in summary.get("errors", [])]
    if "calibration" in summary:
        summary["calibration"] = calibration(summary["calibration"])
    meta = run.meta or {}
    template = run.template or {}
    capture = summary.get("capture") or ""
    if not re.fullmatch("[A-Za-z0-9_]{1,43}", capture):
        summary["capture"] = None
    summary.update(version=1, format="nx-frame-v1", run_id=summary.get("capture"),
                   units={"_us": "microseconds", "_hz": "Hz", "_fraction": "ratio", "fps": "frames/s"},
                   columns=COLUMNS, clocks=clock_fields(clocks), mode=meta.get("mode"),
                   expected_mode=template.get("mode"),
                   expected=composition(template.get("frame_requirements")),
                   expected_input_sha256=input_hashes(template),
                   expected_world_sha256=fields(template, "world_sha256").get("world_sha256"),
                   expected_build=fields(template.get("build"), "revision sha256"),
                   expected_settings=settings(template),
                   observed=observed(run.evidence),
                   settings=settings(meta),
                   build=fields(meta.get("build"), "revision sha256"),
                   world_sha256=fields(meta, "world_sha256").get("world_sha256"),
                   input_sha256=input_hashes(meta))
    header = trace.run
    if header:
        summary.update(run_id=header.run_id, mode=header.mode, variant=header.variant,
                       start_us=header.start_us, end_us=header.end_us, probes=header.probes,
                       manifest_sha256=header.manifest_sha256, cpu=header.cpu_source,
                       epsilon_us=header.epsilon_us, freq_hz=header.freq_hz, gpu_scheme=header.gpu_scheme,
                       capacities=dict(zip(TRACKS, header.capacities, strict=True)))
    if trace.end:
        summary.update(losses=dict(zip(TRACKS, trace.end.losses, strict=True)),
                       peaks=dict(zip(TRACKS, trace.end.peaks, strict=True)), end_reason=trace.end.reason)
        if header:
            summary["buffer_fill"] = {k: fraction(summary["peaks"][k], cap)
                                      for k, cap in summary["capacities"].items()}
    summary["snapshot_costs"] = snapshot_costs(trace) if trace.complete else []
    summary["snapshots"] = [
        dict(ordinal=c.ordinal, at_us=c.at_us, status=c.status, span_id=c.span_id,
             end_us=trace.spans[c.span_id].end_us if c.span_id in trace.spans else None)
        for c in trace.checks if c.stage == "snapshot"
    ]
    return summary


def build_report(run: Inspection, *, clocks: dict | None = None) -> Report:
    trace = run.trace or Trace()
    summary = metadata(run, trace, clocks)
    detail = dict(phases={str(k): v for k, v in PHASES.items()},
                  spans={str(k): vars(span) for k, span in trace.spans.items()},
                  checks=[{k: v for k, v in vars(c).items() if k != "pose"} for c in trace.checks],
                  frames={})
    if run.timing is not None and trace.complete:
        metrics(summary, run.timing)
        frames = run.timing.frames
    else:
        frames = [FrameTiming(f) for f in sorted(trace.frames, key=lambda f: f.id) if f.end_us >= f.start_us]
    invalid_cpu = {issue.line for issue in trace.issues if issue.code == "cpu_value"}
    rows = []
    for frame in frames:
        row, data = project_frame(frame, trace, summary, invalid_cpu)
        rows.append(row)
        detail["frames"][str(frame.id)] = data
    return Report(summary, rows, detail)


def write_data(report: Report, out: Path) -> None:
    encoded = json.dumps(report.summary, ensure_ascii=False, allow_nan=False, sort_keys=True, indent=2)
    out.mkdir()
    (out / "summary.json").write_text(encoded + "\n", encoding="utf-8")
    with (out / "frames.csv").open("x", encoding="utf-8", newline="") as stream:
        writer = csv.DictWriter(stream, fieldnames=COLUMNS, lineterminator="\n")
        writer.writeheader()
        writer.writerows(report.rows)


@contextmanager
def publish_directory(out: Path, *, inputs=()):
    """Build privately beside the destination, then publish once on Linux."""
    out = out.absolute()
    if not out.name or ".." in out.parts:
        raise ValueError("expected a new directory outside the inputs")
    with nx_profiles.directory(out.parent) as parent:
        # Compare actual directories. Alternate anchors (//tmp), case-insensitive
        # mounts and bind mounts can give the same directory different spellings.
        roots = [p.stat(follow_symlinks=False) for p in inputs]
        for ancestor in out.parents:
            info = ancestor.stat(follow_symlinks=False)
            if any(os.path.samestat(info, root) for root in roots):
                raise ValueError("output must be outside the inputs")
        # Keep the checked directory open through staging and publication.
        # Ordinary rename can replace an empty directory created by another writer.
        base = Path("/proc/self/fd") / str(parent)
        if os.path.lexists(base / out.name):
            raise FileExistsError(out)
        with tempfile.TemporaryDirectory(prefix=".frames-", dir=base) as tmp:
            stage = Path(tmp) / "bundle"
            yield stage
            rename_noreplace = 1  # Linux RENAME_NOREPLACE
            libc = ctypes.CDLL(None, use_errno=True)
            if libc.renameat2(parent, os.fsencode(stage.relative_to(base)),
                              parent, os.fsencode(out.name), rename_noreplace):
                code = ctypes.get_errno()
                raise OSError(code, os.strerror(code), out)


def write_bundle(report: Report, out: Path) -> None:
    write_data(report, out)
    (out / "index.html").write_text(render_run(report), encoding="utf-8")


def main(argv=None):
    parser = argparse.ArgumentParser(description="Build a local report for one Switch frame capture.")
    parser.add_argument("result", type=Path)
    parser.add_argument("--template", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--clocks", nargs=3, metavar=("CPU", "GPU", "RAM"), help="observed MHz")
    parser.add_argument("--clock-source", metavar="NAME", help="source of the observed MHz")
    args = parser.parse_args(argv)
    clocks = None
    if args.clocks is not None or args.clock_source is not None:
        if not args.clocks or not clocks_api.label(args.clock_source):
            parser.error("supply --clocks CPU GPU RAM with --clock-source NAME (a public label)")
        if not all(clocks_api.mhz(v) for v in args.clocks):
            parser.error("expected three positive decimal values in MHz")
        clocks = dict(mhz=args.clocks, source=args.clock_source, verified=False)
    try:
        if any(".." in path.parts for path in (args.result, args.template)):
            raise ValueError("expected direct input paths")
        inputs = (args.result, args.template.parent)
        with publish_directory(args.out, inputs=inputs) as stage:
            run = inspect_run(args.result, args.template)
            if run.template is None or any(e.startswith("result:") for e in run.check["errors"]):
                raise ValueError("unsafe or unreadable result directory or invalid template")
            write_bundle(build_report(run, clocks=clocks), stage)
        return int(not run.check["valid"])
    except (OSError, ValueError) as error:
        print(f"frames-report: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(main())
