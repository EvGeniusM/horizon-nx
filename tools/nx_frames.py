"""Read one nx-frame-v1 capture. Keep partial data for inspection, never for totals."""

from collections import defaultdict
from dataclasses import dataclass, field
import math
from pathlib import Path
import re

U64 = 2**64 - 1
WIDTH = {"run": 19, "frame": 10, "span": 14, "gpu": 7, "check": 16, "end": 18}
IDLE = 5
WRAPPERS = {1, 2, 3, 4, IDLE}
MAIN_ONLY = {*range(15, 20), *range(21, 39), *range(40, 48)}
MEASURED = {10, 11, 12, 13, 14} | MAIN_ONLY
SERVER_TICK = 20
SNAPSHOT = 14
SAMPLE_ERRORS = {"read_error", "thread_changed", "source_changed"}
GPU_MISSING = {"unsupported", "busy", "cancelled", "read_error", "invalid_ticks", "pending_at_close"}


@dataclass(frozen=True)
class Issue:
    code: str
    line: int


@dataclass(frozen=True)
class Run:
    run_id: str
    mode: str
    variant: str
    start_us: int
    duration_us: int
    probes: int
    cpu_source: str
    freq_hz: int | None
    epsilon_us: int | None
    gpu_scheme: str
    capacities: tuple[int, ...]
    manifest_sha256: str

    @property
    def end_us(self):
        return self.start_us + self.duration_us


@dataclass
class Frame:
    line: int
    id: int
    start_us: int
    end_us: int
    draw: str
    ticks: int
    flags: int
    thread_cpu_us: int | None
    cpu_status: str
    delta_ticks: int | None
    thread_cpu_raw_us: int | None = None
    off_cpu_us: int | None = None
    gpu_us: int | None = None
    gpu_status: str | None = None

    @property
    def wall_us(self):
        return self.end_us - self.start_us


@dataclass(frozen=True)
class Span:
    line: int
    lane: str
    id: int
    parent_id: int | None
    phase: int
    start_us: int
    end_us: int
    clipped_start: bool
    clipped_end: bool
    start_frame_id: int | None
    tick_id: int | None
    mod_id: int | None
    hook_id: int | None
    request_id: int | None


@dataclass(frozen=True)
class Gpu:
    line: int
    frame_id: int
    submit_id: int | None
    duration_us: int | None
    status: str
    received_in: int | None


@dataclass(frozen=True)
class Check:
    line: int
    stage: str
    at_us: int
    pose: tuple[float, ...] | None
    cramming: int | None
    summoned: int | None
    population: int | None
    flags: int
    source: str
    span_id: int | None
    ordinal: int | None
    status: str


@dataclass(frozen=True)
class End:
    line: int
    run_id: str
    end_us: int
    counts: tuple[int, ...]
    losses: tuple[int, ...]
    peaks: tuple[int, ...]
    reason: str


@dataclass
class Trace:
    run: Run | None = None
    end: End | None = None
    frames: list[Frame] = field(default_factory=list)
    spans: dict[int, Span] = field(default_factory=dict)
    gpus: dict[int, Gpu] = field(default_factory=dict)
    checks: list[Check] = field(default_factory=list)
    issues: list[Issue] = field(default_factory=list)

    @property
    def complete(self):
        return bool(self.run and self.end and self.frames and not self.issues)

    @property
    def comparable(self):
        return (self.complete and self.run.duration_us > 0
                and all(f.draw == "drawn" and not f.flags for f in self.frames)
                and all(c.status == "ok" and not c.flags for c in self.checks))

    def issue(self, code, line):
        self.issues.append(Issue(code, line))


class InvalidRow(ValueError):
    """The exception's argument is a stable issue code, never input text."""


def require(condition, code):
    if not condition:
        raise InvalidRow(code)


def uint(s, bits=64):
    require(0 < len(s) <= 20 and s.isdecimal() and int(s) < 1 << bits, "integer")
    return int(s)


def optional(s, bits=64):
    return uint(s, bits) if s else None


def token(s, allowed, code):
    require(s in allowed, code)
    return s


def parse_run(r):
    require(r[1] == "nx-frame-v1", "version")
    require(re.fullmatch(r"[a-zA-Z0-9_]{1,43}", r[2]), "run_id")
    mode = token(r[3], {"frames", "diagnostics", "performance"}, "mode")
    require(r[4] == "farm-idle-v1", "scenario")
    require(r[5] in {"A", "B", "C"}, "variant")
    require(re.fullmatch(r"[a-fA-F0-9]{64}", r[18]), "manifest")
    freq, epsilon = optional(r[10]), optional(r[11])
    caps = tuple(uint(x) for x in r[13:18])
    if mode == "performance":
        require(r[9:13] == ["disabled", "", "", "disabled"] and not any(caps[1:4]),
                "performance_details")
    else:
        if r[9] == "unavailable":
            require(freq is None and epsilon is None, "cpu_config")
        else:
            require(r[9] in {"thread_ticks", "deprecated"} and freq and epsilon is not None, "cpu_config")
        require(r[12] == "frame_total", "gpu_scheme")
    return Run(r[2], mode, r[5], uint(r[6]), uint(r[7]), uint(r[8], 32), r[9], freq, epsilon,
               r[12], caps, r[18])


def parse_frame(line, r):
    draw = token(r[4], {"drawn", "skipped"}, "draw")
    flags = uint(r[6], 6)
    return Frame(line, uint(r[1], 32), uint(r[2]), uint(r[3]), draw, uint(r[5], 32), flags,
                 optional(r[7]), r[8], optional(r[9]))


def parse_span(line, r):
    lane = token(r[1], {"main", "server"}, "lane")
    phase = token(uint(r[4], 8), WRAPPERS | MEASURED | {SERVER_TICK}, "phase")
    require(phase != SERVER_TICK or lane == "server", "phase_lane")
    require(lane == "main" or (phase != IDLE and phase not in MAIN_ONLY), "phase_lane")
    return Span(line, lane, uint(r[2]), optional(r[3]), phase, uint(r[5]), uint(r[6]),
                bool(uint(r[7], 1)), bool(uint(r[8], 1)), optional(r[9], 32),
                optional(r[10]), optional(r[11], 32), optional(r[12], 32), optional(r[13]))


def parse_gpu(line, r):
    require(r[2] == "frame_total", "gpu_pass")
    duration = optional(r[4])
    status = token(r[5], GPU_MISSING | {"ok"}, "gpu_status")
    require((duration is not None) == (status == "ok"), "gpu_value")
    received = optional(r[6], 32)
    require(status != "pending_at_close" or received is None, "gpu_received")
    return Gpu(line, uint(r[1], 32), optional(r[3]), duration, status, received)


def parse_check(line, r):
    stage = token(r[1], {"ready", "snapshot"}, "check_stage")
    status = token(r[15], {"ok", "failed"}, "check_status")
    flags = uint(r[11], 32)
    if stage == "snapshot":
        require(not any(r[3:11]) and r[12] == "memory" and not flags, "snapshot_fields")
        return Check(line, stage, uint(r[2]), None, None, None, None, flags, r[12],
                     uint(r[13]), uint(r[14], 32), status)
    require(r[12] in {"client", "server"} and not any(r[13:15]), "ready_fields")
    require(all(re.fullmatch(r"-?\d+(?:\.\d+)?", x) for x in r[3:8]), "pose")
    pose = tuple(float(x) for x in r[3:8])
    require(all(map(math.isfinite, pose)), "pose")
    return Check(line, stage, uint(r[2]), pose, *(uint(x, 32) for x in r[8:11]),
                 flags, r[12], None, None, status)


def parse_end(line, r):
    return End(line, r[1], uint(r[2]), tuple(map(uint, r[3:7])), tuple(map(uint, r[7:12])),
               tuple(map(uint, r[12:17])), token(r[17], {"complete", "overflow", "timeout",
                                                         "incomplete"}, "reason"))


def validate_cpu(f, run):
    value, ticks, status = f.thread_cpu_us, f.delta_ticks, f.cpu_status
    if run.cpu_source in {"disabled", "unavailable"}:
        require((status, value, ticks) == (run.cpu_source, None, None), "cpu_value")
        return
    if status in SAMPLE_ERRORS or status == "rollback":
        require(value is None and ticks is None, "cpu_value")
        return
    raw = None if ticks is None else ticks * 1_000_000 // run.freq_hz
    if status == "overflow":
        require(value is None and raw is not None and raw > U64, "cpu_value")
        return
    if status == "ok":
        require(value is not None and value <= f.wall_us and raw in (None, value), "cpu_value")
        raw = value
    else:
        require(raw is not None and f.wall_us < raw <= U64, "cpu_value")
        expected = (("clamped_jitter", f.wall_us) if raw - f.wall_us <= run.epsilon_us
                    else ("out_of_range", None))
        require((status, value) == expected, "cpu_value")
    f.thread_cpu_raw_us = raw
    if value is not None:
        f.off_cpu_us = f.wall_us - value


def validate_cpu_boundaries(trace):
    """Match cpu::pair, which reports the first bad sample, preferring the left."""
    # A failed left sample hides the right one. Otherwise the pair determines
    # the next shared sample exactly. None denotes a valid counter reading.
    any_sample = {None, *SAMPLE_ERRORS}
    possible = any_sample
    previous = None
    for frame in trace.frames:
        status = frame.cpu_status
        if status in SAMPLE_ERRORS and status in possible:
            possible = any_sample
        else:
            if None not in possible:
                trace.issue("cpu_boundary", previous.line)
            # Even rollback and excessive deltas require two readable samples.
            possible = {status} if status in SAMPLE_ERRORS else {None}
        previous = frame


def validate_frames(trace, frames):
    run = trace.run
    cursor = run.start_us
    if not frames:
        trace.issue("missing_frames", 1)
    for expected, f in enumerate(trace.frames):
        if f.id != expected:
            trace.issue("frame_id", f.line)
        if f.start_us != cursor or f.end_us < f.start_us or f.end_us > run.end_us:
            trace.issue("frame_boundary", f.line)
        cursor = f.end_us
        try:
            validate_cpu(f, run)
        except InvalidRow as e:
            trace.issue(str(e), f.line)
        gpu = trace.gpus.get(f.id)
        if gpu:
            f.gpu_us, f.gpu_status = gpu.duration_us, gpu.status
        elif run.mode != "performance":
            trace.issue("missing_gpu", f.line)
    if cursor != run.end_us:
        trace.issue("frame_boundary", trace.frames[-1].line if frames else 1)
    if run.cpu_source in {"thread_ticks", "deprecated"}:
        validate_cpu_boundaries(trace)
    for gpu in trace.gpus.values():
        if gpu.frame_id not in frames:
            trace.issue("gpu_key", gpu.line)
        if gpu.received_in is not None and (gpu.received_in not in frames or gpu.received_in < gpu.frame_id):
            trace.issue("gpu_received", gpu.line)


def validate_tree(trace, frames):
    run, spans = trace.run, trace.spans
    siblings = defaultdict(list)
    for s in spans.values():
        if not run.start_us <= s.start_us < s.end_us <= run.end_us:
            trace.issue("span_bounds", s.line)
        if s.clipped_start and s.start_us != run.start_us:
            trace.issue("clipped_start", s.line)
        if s.clipped_end and s.end_us != run.end_us:
            trace.issue("clipped_end", s.line)
        if s.start_frame_id is not None:
            f = frames.get(s.start_frame_id)
            if s.clipped_start or not f or not f.start_us <= s.start_us < f.end_us:
                trace.issue("start_frame", s.line)
        siblings[s.lane, s.parent_id].append(s)
        if s.parent_id is None:
            continue
        p = spans.get(s.parent_id)
        if not p:
            trace.issue("missing_parent", s.line)
        elif s.lane != p.lane:
            trace.issue("parent_lane", s.line)
        elif (s.start_us < p.start_us or s.end_us > p.end_us
              or s.clipped_start and not p.clipped_start or s.clipped_end and not p.clipped_end):
            trace.issue("outside_parent", s.line)

    # Follow each link at most once, even on a deep or cyclic input.
    done = set()
    for s in spans.values():
        path = set()
        while s and s.id not in done:
            if s.id in path:
                trace.issue("cycle", s.line)
                break
            path.add(s.id)
            s = spans.get(s.parent_id)
        done.update(path)
    for group in siblings.values():
        group.sort(key=lambda s: s.start_us)
        for a, b in zip(group, group[1:]):
            if a.end_us > b.start_us:
                trace.issue("overlap", b.line)


def validate_checks(trace):
    seen, ordinals = set(), set()
    for c in trace.checks:
        if c.stage != "snapshot":
            continue
        if trace.run.mode != "diagnostics":
            trace.issue("snapshot_mode", c.line)
        s = trace.spans.get(c.span_id)
        if not s or s.phase != SNAPSHOT or s.lane != "main" or not s.start_us <= c.at_us <= s.end_us:
            trace.issue("snapshot_span", c.line)
        if c.span_id in seen or c.ordinal in ordinals:
            trace.issue("duplicate_snapshot", c.line)
        seen.add(c.span_id)
        ordinals.add(c.ordinal)
    for s in trace.spans.values():
        if s.phase == SNAPSHOT and s.id not in seen:
            trace.issue("missing_snapshot", s.line)


def validate_footer(trace):
    run, end = trace.run, trace.end
    main = sum(s.lane == "main" for s in trace.spans.values())
    counts = (len(trace.frames), len(trace.spans), len(trace.gpus), len(trace.checks))
    levels = (counts[0], main, counts[1] - main, counts[2], counts[3])
    if any(n > cap for n, cap in zip(levels, run.capacities)):
        trace.issue("capacity", end.line if end else 1)
    if not end:
        return
    if end.run_id != run.run_id:
        trace.issue("run_id", end.line)
    if end.end_us != run.end_us:
        trace.issue("window", end.line)
    if end.counts != counts:
        trace.issue("counts", end.line)
    if end.peaks != levels:
        trace.issue("peaks", end.line)
    if any(end.losses):
        trace.issue("loss", end.line)
    if end.reason != "complete":
        trace.issue(end.reason, end.line)


def insert(index, key, record, code):
    require(key not in index, code)
    index[key] = record


def read_trace(path: Path, *, run_id: str, manifest_sha256: str) -> Trace:
    """Only store actual rows. Wire capacities are claims to check, never allocation sizes."""
    trace = Trace()
    frames = {}
    seen_run = seen_end = False
    line = 0
    with path.open("rb") as stream:
        for line, raw in enumerate(stream, 1):
            try:
                require(raw.isascii() and raw.endswith(b"\n") and b"\r" not in raw, "encoding")
                r = raw[:-1].decode("ascii").split(",")
                kind = token(r[0], WIDTH, "row_type")
                require(len(r) == WIDTH[kind], "fields")
                if kind == "run":
                    require(not seen_run, "duplicate_run")
                    seen_run = True
                    require(line == 1, "run_order")
                    trace.run = parse_run(r)
                    if trace.run.run_id != run_id:
                        trace.issue("run_id", line)
                    if trace.run.manifest_sha256.lower() != manifest_sha256.lower():
                        trace.issue("manifest", line)
                elif kind == "end":
                    require(not seen_end, "duplicate_end")
                    seen_end = True
                    trace.end = parse_end(line, r)
                elif seen_end:
                    trace.issue("end_order", line)
                elif kind == "frame":
                    f = parse_frame(line, r)
                    insert(frames, f.id, f, "duplicate_frame")
                elif kind == "span":
                    s = parse_span(line, r)
                    insert(trace.spans, s.id, s, "duplicate_span")
                elif kind == "gpu":
                    g = parse_gpu(line, r)
                    insert(trace.gpus, g.frame_id, g, "duplicate_gpu")
                else:
                    trace.checks.append(parse_check(line, r))
            except InvalidRow as e:
                trace.issue(str(e), line)

    trace.frames = sorted(frames.values(), key=lambda f: f.id)
    if not seen_end:
        trace.issue("missing_end", line + 1)
    if not seen_run:
        trace.issue("missing_run", 1)
    if trace.run:
        if trace.run.mode == "performance" and (trace.spans or trace.gpus):
            trace.issue("performance_details", 1)
        validate_footer(trace)
        validate_frames(trace, frames)
        validate_tree(trace, frames)
        validate_checks(trace)
    return trace
