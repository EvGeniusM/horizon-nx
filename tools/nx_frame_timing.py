"""Exclusive wall-time accounting for validated nx-frame-v1 captures."""

from bisect import bisect_right
from collections import defaultdict
from dataclasses import dataclass

from nx_frames import Frame, MEASURED, SERVER_TICK, Trace


@dataclass
class Part:
    key: tuple[str, int, int]
    start_us: int
    end_us: int
    continued: bool
    continues: bool
    self_us: int = 0

    @property
    def total_us(self):
        return self.end_us - self.start_us


@dataclass(frozen=True)
class Gap:
    start_us: int
    end_us: int
    before: int | None
    after: int | None

    @property
    def duration_us(self):
        return self.end_us - self.start_us


@dataclass
class FrameTiming:
    frame: Frame
    parts: dict[int, Part] | None = None
    self_us: dict[int, int] | None = None
    phase_us: dict[int, int] | None = None
    gaps: list[Gap] | None = None
    unattributed_us: int | None = None
    server_us: int | None = None
    server_starts: int | None = None

    @property
    def id(self):
        return self.frame.id

    @property
    def wall_us(self):
        return self.frame.wall_us

    @property
    def coverage_warning(self):
        if self.unattributed_us is None or not self.wall_us:
            return None
        return 20 * self.unattributed_us > self.wall_us


@dataclass
class Quality:
    count: int
    wall_us: int
    covered_us: int | None = None
    cpu_valid: int | None = None
    clamped_jitter: int | None = None
    missing_cpu: list[int] | None = None

    @property
    def coverage(self):
        if self.covered_us is not None and self.wall_us:
            return self.covered_us / self.wall_us
        return None

    @property
    def coverage_ok(self):
        if self.covered_us is not None and self.wall_us:
            return self.covered_us * 20 >= self.wall_us * 19
        return None

    @property
    def cpu_complete(self):
        return None if self.missing_cpu is None else not self.missing_cpu


@dataclass
class Breakdown:
    frames: list[FrameTiming]
    span_count: int
    p95_us: int
    all_frames: Quality
    long: Quality

    @property
    def covered_us(self):
        return self.all_frames.covered_us

    @property
    def wall_us(self):
        return self.all_frames.wall_us

    @property
    def coverage_ok(self):
        return self.all_frames.coverage_ok and self.long.coverage_ok


def split_spans(trace):
    ends = [f.end_us for f in trace.frames]
    parts = [{} for _ in trace.frames]
    for s in trace.spans.values():
        # A boundary equal to the start belongs to the next nonempty frame.
        index = bisect_right(ends, s.start_us)
        total = 0
        while index < len(ends) and trace.frames[index].start_us < s.end_us:
            f = trace.frames[index]
            a, b = max(f.start_us, s.start_us), min(f.end_us, s.end_us)
            if a < b:
                parts[index][s.id] = Part((trace.run.run_id, f.id, s.id), a, b,
                                          a > s.start_us or s.clipped_start,
                                          b < s.end_us or s.clipped_end)
                total += b - a
            index += 1
        if total != s.end_us - s.start_us:
            raise ValueError(f"span {s.id}: parts do not cover the original interval")
    return parts


def exclusive(part, children):
    """Subtract disjoint direct children, already intersected with this frame."""
    cursor = part.start_us
    for child in sorted(children, key=lambda p: p.start_us):
        if child.start_us < cursor or child.end_us > part.end_us:
            raise ValueError("invalid child interval")
        if cursor < child.start_us:
            yield cursor, child.start_us
        cursor = child.end_us
    if cursor < part.end_us:
        yield cursor, part.end_us


def uncovered(frame, segments):
    cursor, previous = frame.start_us, None
    for start, end, phase in sorted(segments):
        if start < cursor or end > frame.end_us:
            raise ValueError("overlapping or out-of-frame exclusive time")
        if start > cursor:
            yield Gap(cursor, start, previous, phase)
        cursor, previous = end, phase
    if cursor < frame.end_us:
        yield Gap(cursor, frame.end_us, previous, None)


def union_us(intervals):
    total = cursor = 0
    for start, end in sorted(intervals):
        if end > cursor:
            total += end - max(start, cursor)
            cursor = end
    return total


def account(frame, parts, spans):
    children = defaultdict(list)
    for key, part in parts.items():
        parent = spans[key].parent_id
        if parent is not None:
            children[parent].append(part)

    segments, ticks = [], []
    own, phases = {}, defaultdict(int)
    starts = 0
    for key, part in parts.items():
        s = spans[key]
        measured = s.lane == "main" and s.phase in MEASURED
        for start, end in exclusive(part, children[key]):
            part.self_us += end - start
            if measured:
                segments.append((start, end, s.phase))
        if measured:
            own[key] = part.self_us
            phases[s.phase] += part.self_us
        elif s.lane == "server" and s.phase == SERVER_TICK:
            ticks.append((part.start_us, part.end_us))
            starts += not part.continued

    # Derive gaps geometrically, then cross-check against the phase totals.
    gaps = list(uncovered(frame, segments))
    residual = sum(g.duration_us for g in gaps)
    if sum(phases.values()) + residual != frame.wall_us:
        raise ValueError(f"frame {frame.id}: wall time mismatch")
    return FrameTiming(frame, parts, own, dict(phases), gaps, residual, union_us(ticks), starts)


def quality(frames, detailed):
    wall = sum(f.wall_us for f in frames)
    if not detailed:
        return Quality(len(frames), wall)
    covered = sum(sum(f.phase_us.values()) for f in frames)
    missing = [f.id for f in frames if f.frame.cpu_status not in {"ok", "clamped_jitter"}]
    jitter = sum(f.frame.cpu_status == "clamped_jitter" for f in frames)
    return Quality(len(frames), wall, covered, len(frames) - len(missing), jitter, missing)


def breakdown(trace: Trace) -> Breakdown:
    if not trace.complete:
        raise ValueError("cannot aggregate an incomplete trace")
    detailed = trace.run.mode != "performance"
    if detailed:
        frames = [account(f, parts, trace.spans)
                  for f, parts in zip(trace.frames, split_spans(trace), strict=True)]
    else:
        frames = [FrameTiming(f) for f in trace.frames]
    rank = (95 * len(frames) + 99) // 100
    p95 = sorted(f.wall_us for f in frames)[rank - 1]
    long = [f for f in frames if f.wall_us >= p95]
    return Breakdown(frames, len(trace.spans), p95, quality(frames, detailed), quality(long, detailed))
