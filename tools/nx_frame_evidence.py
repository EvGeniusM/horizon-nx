"""Read the host's single record independently of the mod-visible game log."""

from bisect import bisect_right
from collections import Counter, defaultdict
import json
from pathlib import Path
import re

from atlas_bench import object_fields
import nx_profiles
from nx_frames import GPU_MISSING, MEASURED, SERVER_TICK, SNAPSHOT, WRAPPERS, Trace

HOST_LOG = "logs/frame-host-v1.jsonl"


def external_attempts(text: str, *, emulator: bool) -> list[str]:
    """Report stable diagnostics, never copy arbitrary log lines to the report."""
    markers = ("Failed to load config", "Checking for updates") if emulator else (
        "Horizon update:", "Failed to request Minecraft Services public key",
        "Received malformed Minecraft Services public key data",
    )
    lower = text.lower()
    issues = [marker for marker in markers if marker.lower() in lower]
    if re.search(r"dns (?:error|lookup|resolution|failure)|failed to lookup address|"
                 r"no such host|name or service not known|temporary failure in name resolution|"
                 r"could not resolve host", lower):
        issues.append("DNS request")
    return issues


def reject_constant(token):
    raise ValueError(f"invalid JSON number: {token}")


def read_evidence(result: Path) -> dict:
    with nx_profiles.local_file(result / HOST_LOG) as stream:
        raw = stream.read()
    if not raw.endswith(b"\n") or raw.count(b"\n") != 1 or b"\r" in raw:
        raise ValueError("expected one LF-terminated host record")
    record = json.loads(raw.decode("utf-8"), object_pairs_hook=object_fields, parse_constant=reject_constant)
    if not isinstance(record, dict):
        raise ValueError("expected host JSON object")
    return record


def u64(value):
    return type(value) is int and 0 <= value < 2**64


def valid_failure(value):
    return (isinstance(value, dict) and value.keys() == {"stage", "code"}
            and value["stage"] in ("setup", "activation", "warmup", "window", "final", "export")
            and isinstance(value["code"], str) and re.fullmatch(r"[a-z][a-z0-9_]*", value["code"]))


def valid_hooks(hooks, enabled):
    if not isinstance(hooks, dict) or hooks.keys() != {"tick", "frame", "hud"}:
        return False
    for counts in hooks.values():
        if not isinstance(counts, dict) or counts.keys() != {"calls", "replies"}:
            return False
        calls, replies = counts["calls"], counts["replies"]
        if not (u64(calls) and u64(replies) and calls == replies and (calls > 0) == enabled):
            return False
    return True


def valid_atlas(atlas, req):
    if req["auto"] is None:
        return atlas is None
    counters = {"radar_mask", "radar_calls", "queries", "min_blips", "max_blips", "visible_peak"}
    if not isinstance(atlas, dict) or atlas.keys() != counters | {"auto", "min_entities"}:
        return False
    if not all(u64(atlas[k]) for k in counters):
        return False
    if atlas["auto"] is not req["auto"] or atlas["radar_mask"] != req["radar_mask"]:
        return False
    if not all(atlas[k] == req["expected_blips"] for k in ("min_blips", "max_blips", "visible_peak")):
        return False
    entities = atlas["min_entities"]
    if req["radar_mask"] == 0:
        return atlas["queries"] == atlas["radar_calls"] == 0 and entities is None
    return atlas["queries"] > 0 and atlas["radar_calls"] > 0 and u64(entities) and entities >= 100


def mismatches(record, expected):
    # JSON equality keeps nested bool, integer and float values distinct.
    return [f"host mismatch: {key}" for key, value in expected.items()
            if json.dumps(record.get(key), sort_keys=True) != json.dumps(value, sort_keys=True)]


def identity_errors(record, meta, manifest_sha256):
    expected = dict(schema=1, capture=meta["capture"], variant=meta["variant"], mode=meta["mode"],
                    manifest_sha256=manifest_sha256)
    return mismatches(record, expected)


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def error_code(value):
    return u64(value) and value < 2**32


def check_pilot(pairs, frequency):
    require(isinstance(pairs, list) and len(pairs) == 36, "expected 36 calibration pairs")
    excess, sleep = [], []
    usable = True
    for i, pair in enumerate(pairs):
        kind, duration = ("busy", 1000) if i < 32 else ("sleep", 10000)
        require(pair["kind"] == kind and u64(pair["requested_us"]) and pair["requested_us"] == duration
                and u64(pair["wall_us"]), "invalid calibration workload")
        ticks, error, wall = pair["delta_ticks"], pair["error"], pair["wall_us"]
        if error is not None:
            if error != "counter_rollback":
                require(error["kind"] == "read" and any(error[k] is not None for k in ("start", "end"))
                        and all(error[k] is None or error_code(error[k]) for k in ("start", "end")),
                        "invalid calibration read error")
            require(ticks is None, "unexpected failed calibration value")
            usable = False
            if kind == "sleep":
                sleep.append(None)
            continue
        require(u64(ticks), "invalid calibration ticks")
        cpu = ticks * 1_000_000 // frequency
        if kind == "busy":
            excess.append(max(0, cpu - wall))
            usable &= cpu > 0
        else:
            sleep.append(max(0, wall - cpu))
            usable &= wall > cpu
    return dict(pilot_ok=usable, max_busy_excess_us=max(excess, default=None), sleep_off_cpu_us=sleep)


def calibration(data, run, detail):
    current, old = data.get("thread_ticks_error"), data.get("deprecated_error")
    require(all(v is None or error_code(v) for v in (current, old)), "invalid CPU selection errors")
    if run.cpu_source == "unavailable":
        require(data["kind"] == "unavailable" and (current is None) == (old is None)
                and all(data.get(k) is None for k in ("freq_hz", "epsilon_us", "pairs")),
                "unexpected unavailable CPU readings")
        return data
    fixed = detail["cpu_epsilon_us"]
    require(old is None and (current is not None) == (run.cpu_source == "deprecated")
            and run.freq_hz == 19_200_000 and run.epsilon_us == (10 if fixed is None else fixed)
            and not mismatches(data, dict(freq_hz=run.freq_hz, epsilon_us=run.epsilon_us,
                                          kind="pilot" if fixed is None else "fixed")),
            "CPU calibration differs from launch or trace")
    if fixed is None:
        return data | check_pilot(data["pairs"], run.freq_hz)
    require(data.get("pairs") is None, "unexpected pilot measurements")
    return data


COUNT_FIELDS = ("starts", "zero_us", "clipped_start", "rows")


def counts(data, rows, clipped):
    require(all(u64(data[k]) for k in COUNT_FIELDS)
            and data["rows"] == rows and data["clipped_start"] == clipped
            and data["starts"] + clipped == rows + data["zero_us"],
            "inconsistent source counts")


CLIENT_TICK, CONTROL = 3, 4
PACKETS, SUBMIT = 15, 28
QUEUE_WAIT, COMPLETION_WAIT, SERVER_WAIT = 30, 31, 34
REQUEST_PHASE = {QUEUE_WAIT: SUBMIT, COMPLETION_WAIT: SUBMIT, SERVER_WAIT: PACKETS}


def span_links(trace):
    # CSV rows need not be chronological. Resolve links on original spans before splitting.
    ticks = defaultdict(list)
    requests, waits = {}, []
    for span in trace.spans.values():
        if span.phase == (CLIENT_TICK if span.lane == "main" else SERVER_TICK):
            ticks[span.lane].append(span)
        else:
            parent = trace.spans.get(span.parent_id)
            require(span.tick_id == (parent.tick_id if parent else None),
                    f"incorrect inherited tick ID on span {span.id}")

        request = span.request_id
        if request is None:
            continue
        if span.phase in (PACKETS, SUBMIT):
            require(request > 0 and request not in requests, f"invalid or duplicate request ID {request}")
            requests[request] = span
        else:
            require(span.phase in REQUEST_PHASE, f"unexpected request ID on span {span.id}")
            waits.append(span)

    for lane, entries in ticks.items():
        previous = 0
        for tick in sorted(entries, key=lambda s: (s.start_us, s.id)):
            require(tick.tick_id is not None and tick.tick_id > previous,
                    f"missing or unordered {lane} tick ID on span {tick.id}")
            previous = tick.tick_id

    # A queue wait and a later completion wait can refer to the same submission.
    for wait in waits:
        source = requests.get(wait.request_id)
        require(source and source.phase == REQUEST_PHASE[wait.phase] and source.end_us <= wait.start_us,
                f"invalid request link on span {wait.id}")


def lanes(record, trace):
    for index, (name, depth) in enumerate((("main", 64), ("server", 16)), 1):
        lane = record["lanes"][name]
        spans = [s for s in trace.spans.values() if s.lane == name]
        counts(lane, len(spans), sum(s.clipped_start for s in spans))
        require(lane["confirmed"] is True and u64(lane["lost"]) and lane["lost"] == trace.end.losses[index]
                and u64(lane["output_peak"]) and lane["output_peak"] == trace.end.peaks[index]
                and u64(lane["stack_peak"]) and 0 < lane["stack_peak"] <= depth
                and u64(lane["transition_peak"]) and lane["transition_peak"] <= 128,
                f"unconfirmed or inconsistent {name} lane")
        for span in spans:
            parent = span
            for _ in range(lane["stack_peak"]):
                if parent.parent_id is None:
                    break
                parent = trace.spans[parent.parent_id]
            else:
                raise ValueError(f"{name} stack peak below observed depth")
        if name == "server":
            require(any(s.phase == SERVER_TICK for s in spans), "missing server ticks")


def probe_counts(record, calls, pairs, minimum, maximum):
    sampled, actual = record["sampled"], record["pairs"]
    require(isinstance(sampled, list) and isinstance(actual, list) and len(sampled) == len(actual) == 4
            and all(isinstance(row, list) and len(row) == 4 for row in actual),
            "invalid probe tables")
    for i, count in enumerate(calls):
        sample = sampled[i]
        require(u64(sample["calls"]) and u64(sample["replies"]) and sample["replies"] <= sample["calls"]
                and sample["calls"] == count, "invalid sampled call counts")
        for j, pair in enumerate(actual[i]):
            require(u64(pair["replies"]) and u64(pair["calls"])
                    and pair["replies"] == pairs[i, j]
                    and minimum[i, j] <= pair["calls"] <= min(count, maximum[i, j])
                    and bool(pair["calls"]) == bool(pair["replies"]), "invalid probe pair counts")


MOD_CALL = 12
PROBES = range(40, 44)
HOOKS = {"client_tick_post": 0, "render_frame_pre": 1, "render_gui_post": 2}


def probe_owner(span, spans):
    # A nested dispatch starts a new probe stack, even for the same hook.
    phases = set()
    source = span.mod_id, span.hook_id
    while span.phase in PROBES:
        require(span.phase not in phases, "repeated active probe phase")
        phases.add(span.phase)
        span = spans.get(span.parent_id)
        require(span and (span.mod_id, span.hook_id) == source, "invalid probe parent")
    require(span.phase == MOD_CALL, "probe outside dispatch")
    return span.id


def sources(record, trace):
    components = {i: item["id"] for i, item in enumerate(record["components"], 1)}
    names = record["hook_names"]
    require(isinstance(names, dict) and len(names) <= 256
            and all(isinstance(v, str) and v for v in names.values())
            and len(set(names.values())) == len(names), "invalid hook names")
    rows, clipped, ticks = Counter(), Counter(), Counter()
    owners = defaultdict(set)
    ends = [f.end_us for f in trace.frames]
    for span in trace.spans.values():
        if span.lane != "main":
            continue
        key = span.phase, span.mod_id, span.hook_id
        rows[key] += 1
        clipped[key] += span.clipped_start
        if span.phase == CLIENT_TICK and not span.clipped_start:
            ticks[bisect_right(ends, span.start_us)] += 1
        if span.phase in PROBES:
            owner = probe_owner(span, trace.spans)
            if not span.clipped_start:
                owners[key].add(owner)

    table = record["sources"]
    require(isinstance(table, list) and len(table) <= 1024, "invalid source table")
    totals, starts, calls, pairs = Counter(), Counter(), [0] * 4, Counter()
    used, seen = set(), set()
    minimum, maximum = Counter(), Counter()
    dispatches = {(s["mod_id"], s["hook_id"]): s["starts"] for s in table if s["phase"] == MOD_CALL}
    for entry in table:
        phase, mod, hook = key = entry["phase"], entry["mod_id"], entry["hook_id"]
        require(u64(phase) and phase in MEASURED | WRAPPERS and key not in seen,
                "invalid or repeated main source")
        seen.add(key)
        counts(entry, rows[key], clipped[key])
        require(entry["rows"] + entry["zero_us"] > 0, "empty main source")
        totals.update({k: entry[k] for k in COUNT_FIELDS})
        starts[phase] += entry["starts"]
        if phase != MOD_CALL and phase not in PROBES:
            require(mod is None and hook is None, "unexpected component ID")
            continue
        require(u64(mod) and mod in components, "unknown component")
        if hook is not None:
            require(u64(hook) and 1 <= hook <= 256 and str(hook) in names, "unknown hook")
            used.add(str(hook))
        group = HOOKS.get(names.get(str(hook)), 3)
        if phase in PROBES:
            require(components[mod] == "world_atlas" and (mod, hook) in dispatches,
                    "probe without Atlas dispatch")
            # Each positive operation identifies its exact caller. Short
            # operations can reuse one caller or add at most one each.
            bucket = group, phase - 40
            known = len(owners[key])
            pairs[bucket] += entry["starts"]
            minimum[bucket] += max(known, int(entry["zero_us"] > 0))
            maximum[bucket] += min(dispatches[mod, hook], known + entry["zero_us"])
        elif components[mod] == "world_atlas":
            calls[group] += entry["starts"]

    require(used == names.keys() and rows.keys() <= seen
            and all(totals[k] == record["lanes"]["main"][k] for k in COUNT_FIELDS),
            "incomplete source table")
    require(starts[CLIENT_TICK] == sum(f.ticks for f in trace.frames)
            and all(ticks[f.id] <= f.ticks for f in trace.frames), "client tick mismatch")
    for i, name in enumerate(("tick", "frame", "hud")):
        require(record["hooks"][name]["calls"] == calls[i], "hook calls differ from ModCall")
    require(starts[SNAPSHOT] == sum(c.stage == "snapshot" for c in trace.checks),
            "unreported memory snapshot calls")
    probe_counts(record, calls, pairs, minimum, maximum)
    for name, phase in (("events", 33), ("server", SERVER_WAIT)):
        observed = record["wait_sources"][name]
        n = starts[phase]
        if n:
            require(observed["status"] == "measured" and u64(observed["pairs"]) and observed["pairs"] == n,
                    f"invalid {name} wait count")
        else:
            require(observed == {"status": "unobserved"}, f"unexpected {name} wait estimate")


def detailed_evidence(record, meta, trace):
    require(trace and trace.complete and trace.run.mode == meta["mode"], "missing complete detailed trace")
    run = trace.run
    require(record["cpu"] == run.cpu_source and record["gpu"] == run.gpu_scheme
            and record["gpu_coverage"] in ("unknown", "partial", "complete"), "inconsistent timers")
    supported = record["gpu_support"]
    actual = Counter(g.status for g in trace.gpus.values())
    statuses = record["gpu_statuses"]
    require(type(supported) is bool and isinstance(statuses, dict)
            and (supported or record["gpu_coverage"] == "unknown")
            and statuses.keys() <= GPU_MISSING | {"ok"} and all(u64(v) for v in statuses.values())
            and Counter(statuses) == actual and len(trace.gpus) == len(trace.frames)
            and all((f.gpu_status != "unsupported") == supported for f in trace.frames if f.draw == "drawn"),
            "invalid GPU evidence")
    lanes(record, trace)
    span_links(trace)
    sources(record, trace)
    return calibration(record["calibration"], run, meta["frame_detail"])


def snapshots(trace, meta):
    """Match the two planned checks to source spans, before any frame splitting."""
    expected = []
    memory = meta["mode"] == "diagnostics" and not meta["smoke"]
    checks = sorted((c for c in trace.checks if c.stage == "snapshot"), key=lambda c: c.ordinal)
    require(len(checks) == (2 if memory else 0), "unexpected snapshot count")
    recorded = {s.id for s in trace.spans.values() if s.phase == SNAPSHOT}
    require(recorded == {c.span_id for c in checks}, "unexpected memory snapshot spans")
    for ordinal, check in enumerate(checks, 1):
        span = trace.spans[check.span_id]
        parent = trace.spans.get(span.parent_id)
        start = trace.run.start_us + ordinal * 10_000_000
        first_control = min((s.start_us for s in trace.spans.values()
                             if s.lane == "main" and s.phase == CONTROL and s.start_us >= start),
                            default=None)
        require(check.ordinal == ordinal and check.at_us == span.start_us and check.status == "ok"
                and span.phase == SNAPSHOT and not span.clipped_end and parent and parent.phase == CONTROL
                and first_control == parent.start_us <= span.start_us < start + 10_000_000
                and span.start_us < span.end_us, "invalid scheduled memory snapshot")
        expected.append(dict(ordinal=ordinal, at_us=check.at_us, end_us=span.end_us,
                             status="ok", span_id=span.id))
    return expected


def storage_headroom(peak, capacity):
    return 5 * peak <= 4 * capacity


def memory_budget(record, trace, *, smoke):
    """Validate storage separately from the lifetime high water of the process arena."""
    data = record["memory_budget"]
    fields = {"component_bytes", "component_limit_bytes", "recording_bytes", "export_bytes",
              "recording_limit_bytes", "export_limit_bytes", "storage_limit_bytes"}
    require(isinstance(data, dict) and data.keys() == fields | {"heap"}
            and all(u64(data[key]) for key in fields), "invalid storage fields")
    require(trace and trace.run and trace.end, "missing trace limits")
    limit = (1 if trace.run.mode == "performance" else 8) << 20
    size, capacity = data["component_bytes"], data["component_limit_bytes"]
    strings = len(record["runtime_sha256"].encode()) + sum(
        len(c[key].encode()) for c in record["components"]
        for key in ("id", "version", "execution", "sha256"))
    recording = data["recording_bytes"]
    export = data["export_bytes"]
    require(data["storage_limit_bytes"] == limit and strings == size <= capacity
            and 0 < recording - 4 * size < export - 24 * size
            and recording + 4 * (capacity - size) == data["recording_limit_bytes"]
            and export + 24 * (capacity - size) == data["export_limit_bytes"]
            and 0 <= limit - data["export_limit_bytes"] < 24, "invalid storage reserve")

    heap = data["heap"]
    require(isinstance(heap, dict), "invalid arena peak")
    if "unavailable" in heap:
        require(heap.keys() == {"unavailable"} and heap["unavailable"] in
                ("before_unavailable", "after_unavailable", "inconsistent_samples"),
                "invalid arena status")
    else:
        amounts = {"before_peak_bytes", "arena_peak_bytes", "heap_limit_bytes"}
        require(heap.keys() == amounts | {"source", "scope"}
                and heap["source"] == "newlib.__malloc_max_sbrked_mem"
                and heap["scope"] == "process_start_to_host_sources"
                and all(u64(heap[key]) for key in amounts)
                and 0 < heap["before_peak_bytes"] <= heap["arena_peak_bytes"] <= heap["heap_limit_bytes"],
                "invalid arena peak")

    buffers = {}

    def add(key, peak, cap):
        require(u64(peak) and peak <= cap, f"invalid {key} peak")
        buffers[key] = dict(peak=peak, capacity=cap, reserve_ok=storage_headroom(peak, cap))

    caps, peaks = trace.run.capacities, trace.end.peaks
    for i, key in enumerate(("frames", "main", "server", "gpu")):
        if caps[i]:
            add(key, peaks[i], caps[i])
    if trace.run.mode != "performance":
        for key, depth in (("main", 64), ("server", 16)):
            lane = record["lanes"][key]
            add(key + "_stack", lane["stack_peak"], depth)
            add(key + "_transition", lane["transition_peak"], 128)
    expected = 7 if trace.run.mode == "diagnostics" and not smoke else 5
    require(peaks[4] == caps[4] == len(trace.checks) == expected, "incorrect check count")
    return dict(data, heap_verified="unavailable" not in heap, buffers=buffers,
                checks=dict(peak=peaks[4], capacity=caps[4]), losses=list(trace.end.losses),
                reserve_ok=not any(trace.end.losses) and all(v["reserve_ok"] for v in buffers.values()))


def validate_evidence(record: dict, meta: dict, trace: Trace | None, manifest_sha256: str,
                      *, report=None) -> list[str]:
    errors = identity_errors(record, meta, manifest_sha256)
    if "memory_budget" in record:
        try:
            smoke = meta["mode"] == "diagnostics" and meta["smoke"]
            budget = memory_budget(record, trace, smoke=smoke)
            if report is not None:
                report["memory_budget"] = budget
        except (ValueError, KeyError, TypeError, AttributeError) as exc:
            errors.append(f"invalid memory budget: {exc}")
    req = meta["frame_requirements"]
    expected = dict(camera="first_person",
                    offline=dict(single_player=True, updates_blocked=True, services_blocked=True))
    if meta["mode"] == "performance":
        expected.update(cpu="disabled", gpu="disabled", gpu_coverage="unmeasured")
    else:
        try:
            calibration_data = detailed_evidence(record, meta, trace)
            expected["snapshots"] = snapshots(trace, meta)
            if report is not None:
                report.update(calibration=calibration_data, gpu_support=record["gpu_support"],
                              gpu_coverage=record["gpu_coverage"])
                if not mismatches(record, {"snapshots": expected["snapshots"]}):
                    report["snapshots_ok"] = len(expected["snapshots"])
        except (ValueError, KeyError, TypeError, AttributeError) as exc:
            errors.append(f"invalid detailed evidence: {exc}")
    for key in ("components", "runtime_sha256", "render_path", "backend"):
        expected[key] = req[key]
    errors.extend(mismatches(record, expected))
    if record.get("input") not in ("neutral", "unavailable"):
        errors.append("missing or active input")
    if "failure" not in record or record["failure"] is not None:
        errors.append("missing failure field or host reported failure")
    start, end = record.get("start_us"), record.get("end_us")
    if not (u64(start) and u64(end) and trace and trace.run
            and (start, end) == (trace.run.start_us, trace.run.end_us)):
        errors.append("unverified host window boundaries")
    enabled = meta["variant"] != "A"
    if enabled:
        client = min((c.at_us for c in trace.checks if c.stage == "ready" and c.source == "client"),
                     default=None) if trace else None
        activation, ready = record.get("activation_us"), record.get("ready_us")
        if not (u64(activation) and u64(ready) and client is not None
                and activation <= ready <= client <= 120_000_000):
            errors.append("invalid Atlas activation times")
    elif any(record.get(key, False) is not None for key in ("activation_us", "ready_us")):
        errors.append("expected null Atlas activation times")
    if not valid_hooks(record.get("hooks"), enabled):
        errors.append("invalid host hook counts")
    if "atlas" not in record or not valid_atlas(record["atlas"], req):
        errors.append("invalid Atlas radar evidence")
    return errors
