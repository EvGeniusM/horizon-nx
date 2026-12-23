"""Compare predeclared Switch frame series using original captures only."""

import argparse
import csv
from fractions import Fraction
from itertools import combinations
from pathlib import Path
import re
from statistics import median
import sys

import nx_frame_html
import nx_frame_series as journal
from nx_frame_report import build_report, publish_directory, write_bundle
from nx_frame_run import inspect_run, read_object


def loss(pair):
    left, right = pair["left"], pair["right"]
    ratio = Fraction(right["frames"] * left["duration_us"], left["frames"] * right["duration_us"])
    return 100 * (1 - ratio)


def delta(pair):
    return pair["right"]["p95_us"] - pair["left"]["p95_us"]


def summarize(kind, pairs):
    """Thresholds apply to the unrounded medians of three independent differences."""
    times = [delta(p) for p in pairs]
    losses = [loss(p) for p in pairs]
    mid, drop = median(times), median(losses)
    spread = max(times) - min(times)
    positive = sum(t >= 3000 for t in times)
    negative = sum(t <= -3000 for t in times)
    return dict(median_us=mid, min_us=min(times), max_us=max(times), spread_us=spread,
                unstable=spread > abs(mid), median_loss_pct=float(drop), min_loss_pct=float(min(losses)),
                max_loss_pct=float(max(losses)), spread_pct=float(max(losses) - min(losses)),
                direction="increase" if min(times) > 0 else "decrease" if max(times) < 0 else "mixed",
                positive_count=positive, negative_count=negative, reproducible=max(positive, negative) == 3,
                budget_passed=(mid <= 1000 and drop <= 3) if kind == "frames" else None)


def public_error(exc):
    # Journal exceptions can include arbitrary paths, evidence text and user-supplied keys.
    text = str(exc)
    if re.fullmatch(r"(?:position [1-6]: changed [a-z0-9_]+|invalid reservation at position [1-6]|"
                    r"journal checksum mismatch at [0-9]+|plan.json SHA-256 mismatch|"
                    r"changed [APFD]/(?:bench|manifest|route)\.json|changed transfer: [APFD]|"
                    r"pilot report mismatch|qualification mismatch|qualification calibration mismatch|"
                    r"qualification inputs differ from series|different pilot inputs|"
                    r"invalid accepted launch|repeated or pilot capture|invalid order or sides)", text):
        return text
    if text.startswith("changed pilot:"):
        return "changed pilot"
    if text.startswith("changed input:"):
        return "changed input"
    return "invalid plan, journal or original inputs"


def exclusion(slot):
    if slot.status == "superseded":
        return "superseded"
    reason = slot.record["reason"]
    if reason in journal.REASONS:
        return reason
    if isinstance(reason, str):
        for prefix in ("clock errors", "graphics mismatch", "calibration mismatch", "ineligible",
                       "repeated or pilot capture", "repeated or pilot trace", "observation evidence_sha256"):
            if reason.startswith(prefix):
                return prefix
    return {"result": "result verification failed", "conditions": "conditions mismatch"}.get(
        slot.record["stage"], "observation mismatch")


class PublicationError(Exception):
    pass


def facts(path, template, runs, *, plan=None, slot=None):
    """Keep only scalar measurements after publishing this one detailed report."""
    capture = path.name
    journal.require(re.fullmatch(r"dense_[AB]_[0-9a-f]{32}", capture), "invalid capture")
    run = inspect_run(path, template)
    readings = None
    issues = []
    if slot is not None:
        conditions = plan["conditions"]
        readings = journal.checked_clocks(Path(plan["root"]), slot.record, run, path,
                                          slot.observation, conditions["clocks"])
        if "hoc" in readings and readings["hoc"]["window_ms"] != slot.record.get("hoc_window_ms"):
            issues.append("HOC window mismatch")
        if not readings["verified"]:
            issues.extend("clocks " + e["field"] for e in readings["errors"])
        settings = journal.clocks.world_settings(journal.bench.read_log(path / "logs/latest.log"))
        if not settings["verified"] or journal.encode(settings["settings"]) != journal.encode(conditions["graphics"]):
            issues.append("graphics")
        if journal.encode(run.template) != journal.encode(plan[slot.side]["meta"]):
            issues.append("template")
        if run.check["trace_sha256"] != slot.record["trace_sha256"]:
            issues.append("trace_sha256")
    report = build_report(run, clocks=readings)
    s = report.summary
    if slot is not None:
        if not s["eligible"]:
            issues.extend(s["errors"] or ["ineligible input, smoke or CPU"])
        if not s.get("frames") or s.get("drawn") != s.get("frames"):
            issues.append("drawn")
        if slot.record["name"] in "FD":
            if any(s.get(k) != plan["calibration"][k] for k in ("cpu", "freq_hz", "epsilon_us")):
                issues.append("CPU calibration")
            if s.get("snapshots_ok") != (2 if slot.record["name"] == "D" else 0):
                issues.append("snapshots")
    published = runs is not None and not (runs / capture).exists()
    if published:
        try:
            write_bundle(report, runs / capture)
        except journal.INVALID as exc:
            # Publication must fail as a unit, even for an optional pilot report.
            raise PublicationError from exc
    values = {k: s.get(k) for k in ("frames", "duration_us", "p95_us", "fps", "trace_sha256", "cpu",
                                    "gpu_scheme", "gpu_support", "gpu_coverage", "snapshots_ok")}
    return dict(values, capture=capture, report=published, coverage=s.get("all_frames", {}).get("coverage"),
                long_coverage=s.get("long", {}).get("coverage")), issues


def rejected(item, runs, result, template, reason, position=None):
    entry = dict(position=position, capture=None, reason=reason, report=False)
    if result:
        try:
            values, _ = facts(result, template, runs)
            entry.update(values)
        except journal.INVALID:
            entry["reason"] += " (unreadable result)"
    item["excluded"].append(entry)


def collect(item, plan, slots, runs):
    errors = item["errors"]
    pairs = {}
    for slot in slots:
        if slot.status != "accepted":
            continue
        order = "".join(plan[journal.SIDES[s]]["name"] for s in plan["order"][slot.pair-1])
        pair = pairs.setdefault(slot.pair, dict(pair=slot.pair, order=order, left=None, right=None,
                                               delta_us=None, loss_pct=None))
        if not slot.record.get("inventory_sha256") or not slot.record.get("manifest_sha256"):
            errors.append(f"position {slot.position}: missing inventory or manifest hash")
            continue
        try:
            values, issues = facts(slot.result, slot.template, runs, plan=plan, slot=slot)
            pair[slot.side] = dict(values, name=slot.record["name"], position=slot.position)
        except journal.INVALID:
            issues = ["unreadable result"]
        errors.extend(f"position {slot.position}: {issue}" for issue in issues)
    for pair in pairs.values():
        if all(pair[side] and pair[side]["fps"] and pair[side]["p95_us"] is not None
               for side in ("left", "right")):
            pair.update(delta_us=delta(pair), loss_pct=float(loss(pair)))
    item["pairs"] = list(pairs.values())


def shared(plan):
    # Compare the same B inputs even for non-adjacent series (atlas vs memory).
    side = plan["right" if plan["kind"] == "atlas" else "left"]
    meta = journal.immutable_b(side["meta"])
    fields = ("capture", "inventory_sha256", "observation_sha256", "before_sha256")
    pilots = {p["mode"]: {key: p[key] for key in fields} for p in plan["qualification"]["pilots"]}
    return dict(nro=plan["files"][str(Path(plan["nro"]))], conditions=plan["conditions"], B=meta,
                qualification=pilots)


def rejected_ids(root, slot):
    record = slot.record
    if record["stage"] == "observation":
        # A failed observation can point at an unrelated, already accepted run.
        return set()
    new = journal.ids(record["after"]) - journal.ids(record["before"])
    if record["stage"] == "reject":
        return new  # replay_close already checked both ID lists.
    # Replay only checks the file hash for rejected binds. Verify the link
    # again, even if opening the result directory failed during binding.
    journal.require(record["stage"] in ("result", "conditions") and len(new) == 1, "invalid rejected bind")
    result = slot.result or Path(next(iter(new)))
    fields = {}
    source = journal.local(root, record["observation_path"])
    journal.observation_data(root, record, source, result, fields, set())
    journal.require(all(record[k] == v for k, v in fields.items()), "observation mismatch")
    return new


def compare_all(paths, runs=None):
    items, plans = [], []
    pilots, launches = {}, {}
    retired = set()
    sources, excluded, windows = [], [], []
    for path in paths:
        path = path.absolute()
        item = dict(kind="unknown", series_id="", complete=None, valid=False, errors=[], pairs=[],
                    excluded=[], summary=None, qualification=None)
        items.append(item)
        try:
            raw = read_object(path / "plan.json")
            with journal.profiles.local_file(path / "plan.sha256") as stream:
                checksum = stream.read()
            if checksum == journal.digest(path / "plan.json").encode() and raw["kind"] in journal.PAIRS:
                item["kind"] = raw["kind"]
            plan, slots, current, _, _, _ = journal.replay(path)
            root = Path(plan["root"])
            journal.require(Path(plan["config"]).name == plan["config"], "unsafe config")
            fresh = journal.make_plan(journal.local(root, plan["config"]))
            sha = plan.pop("plan_sha256")
            journal.require(journal.encode(fresh) == journal.encode(plan), "plan mismatch")
        except journal.INVALID as exc:
            item["errors"].append(public_error(exc))
            continue
        plans.append((item, shared(plan)))
        q = plan["qualification"]
        item.update(series_id=plan["series_id"], plan_sha256=sha, complete=current is None,
                    qualification={k: q[k] for k in ("memory_verified", "cpu_calibrated", "capture_ready")})
        if current:
            item["errors"].append(f"incomplete at position {current['position']}")
        for pilot in q["pilots"]:
            key = pilot["capture"], pilot["trace_sha256"]
            if key not in pilots:
                excluded.append((item, journal.local(root, pilot["result"]),
                                 journal.local(root, pilot["template"]), "pilot", None))
                pilots[key] = pilot["inventory_sha256"]
            elif pilots[key] != pilot["inventory_sha256"]:
                item["errors"].append("different pilot inventory")
        collect(item, plan, slots, runs)
        for slot in slots:
            if slot.status in ("accepted", "superseded") and plan["conditions"]["clocks"]["method"] == journal.hoc.METHOD:
                windows.append((item, slot.position, slot.record["hoc_window_ms"]))
            if slot.status in ("rejected", "superseded"):
                excluded.append((item, slot.result, slot.template, exclusion(slot), slot.position))
            if slot.status == "rejected":
                try:
                    retired.update(rejected_ids(root, slot))
                except journal.INVALID:
                    item["errors"].append(f"position {slot.position}: invalid rejection evidence")
            elif slot.status == "superseded":
                retired.update((slot.result.name, slot.record["trace_sha256"]))
            if slot.status == "accepted":
                for field, value in (("capture", slot.result.name), ("trace", slot.record.get("trace_sha256"))):
                    if value:
                        launches.setdefault((field, value), []).append((item, slot.position))
        for pair in item["pairs"]:
            for side in ("left", "right"):
                run = pair[side]
                if run and run["name"] in "FD":
                    sources.append((item, run, plan["calibration"]))
    # A rejected bind may simply point at an earlier accepted run. Its report
    # must never claim that capture directory before the verified observation.
    for item, result, template, reason, position in excluded:
        rejected(item, runs, result, template, reason, position)
    for (a, left), (b, right) in combinations(plans, 2):
        for field in left:
            if journal.encode(left[field]) != journal.encode(right[field]):
                for target in (a, b):
                    target["errors"].append("different " + field)
    for (a, pos_a, first), (b, pos_b, second) in combinations(windows, 2):
        if journal.hoc.overlaps(first, second):
            for target, pos in ((a, pos_a), (b, pos_b)):
                target["errors"].append(f"position {pos}: repeated HOC window")
    unavailable = retired | {value for key in pilots for value in key}
    for (field, value), entries in launches.items():
        for item, pos in entries:
            if len(entries) > 1 or value in unavailable:
                item["errors"].append(f"position {pos}: repeated or pilot {field}")
    for item, run, calibration in sources:
        if any(other["gpu_scheme"] != run["gpu_scheme"] or other["gpu_support"] != run["gpu_support"]
               or journal.encode(other_cal) != journal.encode(calibration)
               for _, other, other_cal in sources):
            item["errors"].append(f"position {run['position']}: different GPU or CPU sources")
    for item in items:
        item["valid"] = item["complete"] is True and not item["errors"]
        if item["valid"]:
            item["summary"] = summarize(item["kind"], item["pairs"])
    missing = [k for k in journal.PAIRS if not any(s["kind"] == k for s in items)]
    done = not missing and all(s["valid"] and all(s["qualification"].values()) for s in items)
    return dict(series=items, delivery_complete=done, missing=missing)


def compare_series(series: Path) -> dict:
    return compare_all([series])["series"][0]


def write_pairs(data, path):
    fields = ("capture", "name", "frames", "duration_us", "p95_us", "fps", "trace_sha256")
    with path.open("x", encoding="utf-8", newline="") as stream:
        writer = csv.writer(stream, lineterminator="\n")
        writer.writerow(["kind", "pair", "order", *(side + "_" + f for side in ("left", "right")
                                                     for f in fields), "delta_us", "loss_pct", "valid"])
        for item in data["series"]:
            for pair in item["pairs"]:
                writer.writerow([item["kind"], pair["pair"], pair["order"],
                                 *((pair[side] or {}).get(f) for side in ("left", "right") for f in fields),
                                 pair["delta_us"], pair["loss_pct"], item["valid"]])


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("series", nargs="+", type=Path)
    parser.add_argument("--out", type=Path, required=True)
    args = parser.parse_args(argv)
    if len(args.series) > 3 or len(set(args.series)) != len(args.series):
        parser.error("expected one to three distinct series")
    try:
        for path in args.series:
            if ".." in path.parts:
                parser.error("expected direct input paths")
        with publish_directory(args.out, inputs=args.series) as stage:
            for parent in args.out.absolute().parents:
                if any((parent / marker).exists() for marker in ("bench.json", "profile.hzb", "plan.sha256")):
                    parser.error("output overlaps benchmark inputs")
            runs = stage / "runs"
            runs.mkdir(parents=True)
            data = compare_all(args.series, runs)
            kinds = [s["kind"] for s in data["series"] if s["kind"] != "unknown"]
            if len(set(kinds)) != len(kinds):
                parser.error("expected distinct kinds of series")
            write_pairs(data, stage / "pairs.csv")
            (stage / "comparison.json").write_bytes(journal.encode(data) + b"\n")
            (stage / "index.html").write_text(nx_frame_html.render_comparison(data), encoding="utf-8")
    except (OSError, PublicationError):
        print("cannot open inputs or publish a new output directory", file=sys.stderr)
        return 1
    except journal.INVALID as exc:
        print(public_error(exc), file=sys.stderr)
        return 1
    return int(any(not item["valid"] for item in data["series"]))


if __name__ == "__main__":
    raise SystemExit(main())
