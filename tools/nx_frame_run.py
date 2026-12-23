"""Verify one local farm frame result against the PC launch inputs."""

import argparse
from collections import Counter
from dataclasses import dataclass
import json
import math
import re
from pathlib import Path

import atlas_bench as bench
import nx_profiles
from nx_frame_evidence import (
    HOST_LOG, external_attempts, identity_errors, object_fields, read_evidence, valid_failure, validate_evidence,
)
from nx_frame_timing import Breakdown, breakdown
from nx_frames import Trace, read_trace


def read_object(path):
    with nx_profiles.local_file(path) as stream:
        data = json.load(stream, object_pairs_hook=object_fields)
    if not isinstance(data, dict):
        raise ValueError("expected JSON object")
    return data


def verified_template(template):
    root = template.parent
    profile = root / bench.FOLDER
    if template.name != "bench.json" or read_object(template).get("route_version") != 3:
        raise ValueError("expected RUN/bench.json for route v3")
    inventory = nx_profiles.inventory(profile)
    if inventory != read_object(root / "manifest.json"):
        raise ValueError("profile differs from manifest.json")
    meta, _ = nx_profiles.verified_inputs(root, inventory["files"], profile=profile)
    json.dumps(meta, allow_nan=False)
    return meta


def verified_result(manifest):
    meta = read_object(manifest)
    if meta.get("route_version") != 3:
        raise ValueError("expected route v3")
    bench.validate_manifest(meta)
    return meta


def immutable(meta):
    # Both original route hashes must already have been independently checked.
    fields = dict(meta, sha256=dict(meta["sha256"]))
    del fields["capture"], fields["sha256"]["route.json"]
    return json.dumps(fields, sort_keys=True, allow_nan=False)


def check_ready(trace, warmup, errors):
    client, server = [], []
    for c in trace.checks:
        if c.stage != "ready":
            if trace.run.mode == "performance":
                errors.add("unexpected non-ready check")
            continue
        (client if c.source == "client" else server).append(c.at_us)
        x, y, z, yaw, pitch = c.pose
        if (math.dist((x, y, z), (1456.5, 205, 1068.5)) > 1
                or abs(math.remainder(yaw - 180, 360)) > 0.5
                or abs(math.remainder(pitch - 45, 360)) > 0.5):
            errors.add(f"ready pose mismatch at line {c.line}")
        if (c.cramming, c.summoned, c.population, c.status, c.flags) != (0, 100, 100, "ok", 0):
            errors.add(f"invalid ready state at line {c.line}")
    if len(server) != 2 or len(client) != 3:
        errors.add("expected two server and three client ready checks")
        return
    setup, exit_us = sorted(server)
    ready, pre, post = sorted(client)
    run = trace.run
    if not setup <= ready < pre <= run.start_us < run.end_us <= post <= exit_us:
        errors.add("ready checks out of order or outside their window")
    if ready > 120_000_000 or pre - ready < warmup:
        errors.add("ready timeout or insufficient warmup")
    if exit_us > 600_000_000:
        errors.add("run timeout")
    if exit_us - run.end_us > 10_000_000:
        errors.add("final server timeout")


def check_window(trace, meta, errors):
    run = trace.run
    if (run.mode, run.variant, run.probes) != (meta["mode"], meta["variant"], meta["probes"]):
        errors.add("trace mode, variant or probes differ from bench.json")
    memory = meta["mode"] == "diagnostics" and not meta["smoke"]
    capacities = ((4096, 0, 0, 0, 5) if meta["mode"] == "performance"
                  else (4096, 176_000, 2048, 4096, 7 if memory else 5))
    if run.capacities != capacities:
        errors.add("unexpected frame capacities")
    if sum(f.wall_us for f in trace.frames) != run.duration_us:
        errors.add("frame times do not cover the recorded duration")
    deadline = run.start_us + (6_000_000 if meta["smoke"] else 30_000_000)
    if not trace.frames or not trace.frames[-1].start_us < deadline <= run.end_us:
        errors.add("window did not close at the first boundary reaching the deadline")
    check_ready(trace, 5_000_000 if meta["smoke"] else 15_000_000, errors)


def summarize(timing, errors):
    def group(quality, frames):
        longest = max(((gap.duration_us, frame.id, gap.start_us)
                       for frame in frames for gap in frame.gaps), default=None)
        return dict(count=quality.count, wall_us=quality.wall_us, covered_us=quality.covered_us,
                    coverage=quality.coverage, coverage_ok=quality.coverage_ok,
                    cpu_complete=quality.cpu_complete, cpu_valid=quality.cpu_valid,
                    clamped_jitter=quality.clamped_jitter, missing_cpu=quality.missing_cpu,
                    coverage_warnings=[f.id for f in frames if f.coverage_warning],
                    longest_gap=None if longest is None else dict(duration_us=longest[0], frame_id=longest[1],
                                                                  start_us=longest[2]),
                    gpu_statuses=dict(Counter(f.frame.gpu_status for f in frames)))

    balance = [f.id for f in timing.frames if sum(f.self_us.values()) + f.unattributed_us != f.wall_us]
    if balance:
        errors.add("exclusive time balance mismatch")
    return dict(p95_us=timing.p95_us, balance_errors=balance, cpu_complete=timing.long.cpu_complete,
                coverage_ok=timing.coverage_ok, all_frames=group(timing.all_frames, timing.frames),
                long=group(timing.long, [f for f in timing.frames if f.wall_us >= timing.p95_us]))


@dataclass(frozen=True)
class Inspection:
    """One validation pass. Evidence belongs to this capture, even on setup failure."""

    check: dict
    template: dict | None
    meta: dict | None = None
    evidence: dict | None = None
    trace: Trace | None = None
    timing: Breakdown | None = None


def inspect_run(result: Path, template: Path) -> Inspection:
    result = result.absolute()
    errors = set()
    report = dict(capture=result.name, variant=None, smoke=None, frames=0, duration_us=None,
                  trace_sha256=None, complete=False, evidence_verified=False, eligible=False,
                  input=None, failure=None, warnings=[])

    # Inspect independent evidence even if the game exited before writing a file.
    def inspect(label, action):
        try:
            return action()
        except (OSError, ValueError, TypeError, KeyError, AttributeError, RecursionError) as exc:
            errors.add(f"{label}: {exc}")

    expected = inspect("template", lambda: verified_template(template.absolute()))
    manifest = result / "bench.json"
    if expected:
        report.update(variant=expected["variant"], smoke=expected["smoke"])

    # Reject symlinks and special files before passing paths to ordinary readers.
    inventory = inspect("result", lambda: nx_profiles.inventory(result))
    if inventory is None:
        return Inspection(dict(report, valid=False, errors=sorted(errors)), expected)
    files = inventory["files"]
    for path in files:
        if path != "frames-v1.csv" and path.lower().endswith((".hzperf", ".csv", "cpu-profile.txt")):
            errors.add(f"parallel profiling file: {path}")

    matches = False
    meta = inspect("bench.json", lambda: verified_result(manifest))
    if meta:
        report.update(variant=meta["variant"], smoke=meta["smoke"])
        if result.name != meta["capture"]:
            errors.add("capture differs from result directory")
        if expected:
            if expected["capture"] == meta["capture"]:
                errors.add("reused template capture")
            matches = immutable(expected) == inspect("bench.json", lambda: immutable(meta))
            if not matches:
                errors.add("result inputs differ from template")
        if inspect("route.json", lambda: (result / "route.json").read_bytes()) != nx_profiles.scenario(meta):
            errors.add("route.json differs from expected capture route")
        name = bench.route_for_manifest(meta)["name"]
        if inspect("route.done", lambda: (result / "route.done").read_bytes()) != name.encode():
            errors.add("route.done must contain the exact route name")
    if inspect("route.started", lambda: (result / "route.started").read_bytes()) != b"":
        errors.add("expected an empty route.started")

    log = inspect("latest.log", lambda: bench.read_log(result / "logs/latest.log"))
    if log is not None:
        marker = "Horizon: Atlas Bench capture "
        ids = [line.partition(marker)[2].strip() for line in log.splitlines() if marker in line]
        if ids != [result.name]:
            errors.add("expected exactly one matching capture in latest.log")
        bench.runtime_errors(log, errors)
        # HOST_LOG puts a colon immediately after the module ID.
        if re.search(r"wasm (?:depth )?refusal:|wasm mod \S+(?<!:) "
                     r"(?:refused:|export [0-9]+:|stopped its group)", log):
            errors.add("Wasm refusal or stopped mod group in latest.log")

    csv = result / "frames-v1.csv"
    report["trace_sha256"] = files.get(csv.name, {}).get("sha256")
    digest = inspect("bench.json", lambda: bench.digest(manifest))
    capture = meta["capture"] if meta else result.name
    trace = inspect(csv.name, lambda: read_trace(csv, run_id=capture, manifest_sha256=digest or ""))
    timing = None
    if trace:
        report.update(frames=len(trace.frames), complete=trace.complete)
        errors.update(f"{csv.name}:{i.line}: {i.code}" for i in trace.issues)
        if not trace.complete:
            errors.add("incomplete frame trace")
        elif not trace.comparable:
            errors.add("skipped draw, flagged frame or failed check")
        if trace.run:
            report.update(duration_us=trace.run.duration_us, variant=trace.run.variant)
            if meta:
                check_window(trace, meta, errors)
            if trace.run.mode != "performance":
                report.update(mode=trace.run.mode, snapshots_ok=0, cpu=trace.run.cpu_source,
                              epsilon_us=trace.run.epsilon_us, freq_hz=trace.run.freq_hz)
            if trace.complete:
                timing = inspect("breakdown", lambda: breakdown(trace))
                if timing and trace.run.mode != "performance":
                    report.update(summarize(timing, errors))

    evidence = None
    if expected and "frame_evidence" in expected["build"]:
        if log is not None:
            errors.update(f"latest.log: {issue}" for issue in external_attempts(log, emulator=False))
        record = inspect(HOST_LOG, lambda: read_evidence(result))
        if (record is not None and matches and digest and result.name == meta["capture"]
                and result.name != expected["capture"]):
            # A failure can precede the CSV. Attribute it only to its own run.
            identity = inspect(HOST_LOG, lambda: identity_errors(record, meta, digest))
            if identity:
                errors.update(identity)
            elif identity is not None:
                evidence = record
                if record.get("input") in ("neutral", "active", "unavailable"):
                    report["input"] = record["input"]
                if report["input"] == "unavailable":
                    report["warnings"].append("input unavailable; route diagnostics only")
                if valid_failure(record.get("failure")):
                    report["failure"] = record["failure"]
                issues = inspect(HOST_LOG, lambda: validate_evidence(record, meta, trace, digest, report=report))
                if issues is not None:
                    errors.update(issues)
                    report["evidence_verified"] = not issues
        if not report["evidence_verified"]:
            errors.add("host evidence not verified")
    elif HOST_LOG in files:
        errors.add("host evidence requires a matching template")

    report["eligible"] = (not errors and report["evidence_verified"] and not report["smoke"]
                          and report["input"] == "neutral"
                          and (meta["mode"] == "performance"
                               or report["calibration"]["kind"] == "fixed" and report["cpu_complete"]))
    report.update(valid=not errors, errors=sorted(errors))
    return Inspection(report, expected, meta, evidence, trace, timing)


def check_run(result: Path, template: Path) -> dict:
    return inspect_run(result, template).check


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("result", type=Path)
    parser.add_argument("--template", required=True, type=Path)
    args = parser.parse_args()
    report = check_run(args.result, args.template)
    print(json.dumps(report, indent=2))
    return int(not report["valid"])


if __name__ == "__main__":
    raise SystemExit(main())
