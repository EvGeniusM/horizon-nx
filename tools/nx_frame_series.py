"""Freeze and journal paired farm launches on the PC. No device access."""

import argparse
from dataclasses import dataclass, replace
import hashlib
import json
import os
from pathlib import Path
import re
import struct
import tempfile

import atlas_bench as bench
import atlas_farm
import nx_frame_clocks as clocks
import nx_frame_hoc as hoc
from nx_frame_evidence import HOST_LOG
from nx_frame_report import build_report, publish_directory
from nx_frame_run import Inspection, immutable, inspect_run, read_object, verified_template
from nx_frame_smoke import digest, fingerprint, verify_build
import nx_profiles as profiles


PAIRS = {"atlas": "AP", "frames": "PF", "memory": "FD"}
MODES = {"A": "performance", "P": "performance", "F": "frames", "D": "diagnostics"}
ORDER = [["L", "R"], ["R", "L"], ["L", "R"]]
SIDES = {"L": "left", "R": "right"}
REASONS = ("no_result", "ambiguous_ids", "interrupted")
INVALID = (OSError, ValueError, TypeError, KeyError, AttributeError, RecursionError, struct.error, OverflowError)


def require(ok, message):
    if not ok:
        raise ValueError(message)


def encode(value):
    return json.dumps(value, sort_keys=True, allow_nan=False, indent=2).encode()


def local(root, name):
    require(isinstance(name, str) and name and "\\" not in name, "expected local relative path")
    path = Path(name)
    require(path.parts and not path.is_absolute() and ".." not in path.parts, f"unsafe path: {name}")
    return root / path


def relative(root, path):
    name = str(path.absolute().relative_to(root))
    local(root, name)
    return name


def unpack(profile, manifest, world):
    """Check the reusable archive in order, never extracting names supplied by the header."""
    def included(name):
        return name != "horizon.nro" and not name.startswith(profiles.WORLD)

    entries = {name: item for name, item in manifest["files"].items() if included(name)}
    expected = dict(previous="reusable", world_sha256=world, files=entries,
                    dirs=[name for name in manifest["dirs"] if included(name)])
    with profiles.local_file(profile) as stream:
        require(stream.read(8) == b"NXBENCH1", "invalid profile signature")
        size = int.from_bytes(stream.read(4), "little")
        require(0 < size <= 1024**2, "invalid header size")
        checksum, header = stream.read(32), stream.read(size)
        require(len(header) == size and hashlib.sha256(header).digest() == checksum, "invalid profile header")
        actual = json.loads(header.decode("ascii"), object_pairs_hook=bench.object_fields)
        require(encode(actual) == encode(expected), "profile index differs from RUN")
        for name, item in sorted(entries.items()):
            remaining = item["size"]
            sha = hashlib.sha256()
            while remaining:
                block = stream.read(min(remaining, 1024**2))
                require(block, f"truncated {name}")
                remaining -= len(block)
                sha.update(block)
            require(sha.hexdigest() == item["sha256"], f"profile mismatch: {name}")
        require(not stream.read(1), "trailing profile bytes")


def verify_side(root, side, nro, epsilon, world):
    template = local(root, side["template"])
    run = template.parent
    boot = local(root, side["transfer"]) / bench.FOLDER
    manifest = run / "manifest.json"
    hashes = {p.name: digest(p) for p in (template, manifest, run / "route.json")}
    transfer = profiles.inventory(boot)
    meta = verified_template(template)
    checked = bench.validate_manifest(meta)
    name = side["name"]
    mode = MODES[name]
    require(meta["smoke"] is False and meta["variant"] == ("A" if name == "A" else "B")
            and meta["mode"] == mode and meta["world_sha256"] == world, f"{name}: variant/mode/world")
    require(meta["build"].get("frame_modes") == list(atlas_farm.FRAME_MODES)
            and meta["build"].get("frame_evidence") == 1, f"{name}: missing modes or evidence")
    verify_build(nro, meta)
    packages = run / bench.FOLDER / "bench/horizon-mods"
    paths = {key: packages / item for key, item in bench.frame_packages(meta["variant"]).items()}
    require(encode(meta["frame_requirements"]) == encode(bench.frame_requirements(meta, paths)),
            f"{name}: inconsistent package requirements")
    if mode == "performance":
        require("frame_detail" not in meta, f"{name}: unexpected frame_detail")
    else:
        require(encode(meta["frame_detail"]) == encode(bench.frame_detail(mode, epsilon)),
                f"{name}: incorrect frame_detail")
    with tempfile.TemporaryDirectory() as scratch:
        fresh = Path(scratch) / "boot"
        profiles.archive(run, fresh, reusable=True)
        require(transfer == profiles.inventory(fresh), f"{name}: boot files differ from RUN")
    unpack(boot / "profile.hzb", read_object(manifest), world)
    return dict(side, meta=meta, hashes=hashes, boot=transfer,
                profile_sha256=transfer["files"]["profile.hzb"]["sha256"]), checked["common"]


def differences(a, b, prefix=""):
    if isinstance(a, dict) and isinstance(b, dict):
        fields = []
        for key in sorted(a.keys() | b.keys()):
            field = f"{prefix}.{key}" if prefix else key
            if key not in a or key not in b:
                fields.append(field)
            else:
                fields.extend(differences(a[key], b[key], field))
        return fields
    return [] if encode(a) == encode(b) else [prefix]


def compare_inputs(kind, left, right, common):
    a, b = (json.loads(immutable(side["meta"])) for side in (left, right))
    changed = differences(a, b)
    if kind == "atlas":
        # validate_manifest has checked the exact enabled list, Atlas settings, package
        # and common mods. Preserve every other hash, even an unexpected "world" key.
        for meta in (a, b):
            meta.pop("variant")
            meta.pop("probes")
            req = meta["frame_requirements"]
            req["components"] = [c for c in req["components"] if c["id"] != "world_atlas"]
            for key in ("auto", "radar_mask", "expected_blips"):
                del req[key]
            meta["sha256"] = {k: v for k, v in meta["sha256"].items()
                              if k != "bench/horizon-mods.txt" and k != "bench/horizon-mods/" + bench.atlas_filename()
                              and not k.startswith("bench/horizon-mods/.horizon-mod-data/world_atlas/")}
    else:
        for meta in (a, b):
            del meta["mode"]
            meta.pop("frame_detail", None)  # independently verified against the fixed policy
    extra = differences(a, b) + differences(*common, prefix="common")
    require(not extra, "unexpected differences: " + ", ".join(extra))
    return changed


def result_hashes(result):
    inventory = profiles.inventory(result)
    files = inventory["files"]
    return dict(inventory_sha256=fingerprint(inventory),
                trace_sha256=files.get("frames-v1.csv", {}).get("sha256"),
                manifest_sha256=files.get("bench.json", {}).get("sha256"))


PILOT_PATHS = ("template", "transfer", "result", "observation", "report")


def immutable_b(meta):
    data = json.loads(immutable(meta))
    require(data["variant"] == "B", "expected variant B")
    # verify_side has already checked the complete mode-specific policy.
    del data["mode"]
    data.pop("frame_detail", None)
    return data


def pilot_summary(root, paths, side, conditions, previous_ids):
    result = local(root, paths["result"])
    run = inspect_run(result, local(root, paths["template"]))
    check = run.check
    require(check["valid"] and check["complete"] and check["evidence_verified"] and check["input"] == "neutral",
            f"invalid pilot {result.name}: {check['errors']}")
    require(encode(run.template) == encode(side["meta"]), "changed pilot template")
    report = local(root, paths["report"])
    require(encode(read_object(report)) == encode(build_report(run).summary), "pilot report mismatch")
    path = local(root, paths["observation"])
    pending = reservation(root, dict(profile_sha256=side["profile_sha256"]), path.with_name("before.json"))
    require(previous_ids <= ids(pending["before"]), "missing previous pilot IDs")
    entry = {}
    observation = observation_data(root, pending, path, result, entry, previous_ids)
    reference = conditions["clocks"]
    if side["name"] == "F" and observation.get("cache") == "cold":
        reference = dict(reference, cache="cold")
    readings = verify_conditions(root, pending | entry, run, result, observation, reference, conditions["graphics"])

    host = run.evidence
    budget = check.get("memory_budget")
    issues = []
    if not budget:
        issues.append("missing memory_budget")
    elif not budget["reserve_ok"]:
        issues.append("losses or reserve below 20%")
    summary = dict(paths, role="pilot", mode=host["mode"], capture=result.name,
                   template_sha256=side["hashes"]["bench.json"], profile_sha256=side["profile_sha256"],
                   boot_sha256=fingerprint(side["boot"]), report_sha256=digest(report),
                   before_sha256=pending["before_sha256"], observation_sha256=entry["observation_sha256"],
                   evidence_sha256=observation["evidence_sha256"],
                   host_sha256=digest(result / HOST_LOG), cache=observation["cache"],
                   start_us=host["start_us"], end_us=host["end_us"], memory_budget=budget,
                   cpu=host["cpu"], gpu=host["gpu"], gpu_coverage=host["gpu_coverage"],
                   issues=issues, **result_hashes(result))
    if "hoc" in readings:
        summary["hoc"] = readings["hoc"]
    if side["name"] != "P":
        # The reader reconciles rows and zero-duration calls with the lane totals.
        phases = {5, 44, 45, 46, 47}
        sources = [s for s in host["sources"] if s["phase"] in phases]
        if {s["phase"] for s in sources} != phases:
            issues.append("missing Idle source")
        for span in run.trace.spans.values():
            if span.phase not in phases:
                continue
            parent = run.trace.spans.get(span.parent_id)
            if (span.phase == 5 and parent) or (span.phase != 5 and (not parent or parent.phase != 5)):
                issues.append("invalid Idle boundaries")
                break
        if side["name"] == "F" and not check["coverage_ok"]:
            issues.append("frames coverage below 95%")
        summary.update(sources=sources, gpu_support=check["gpu_support"], snapshots=host["snapshots"],
                       freq_hz=check["freq_hz"], epsilon_us=check["epsilon_us"],
                       all_frames=check["all_frames"], long=check["long"])
    return summary, Inspection(check, None), set(observation["after"])


def qualification_inputs(root, cfg, conditions):
    nro = local(root, cfg["nro"])
    items = cfg["pilots"]
    require(isinstance(items, list) and len(items) == 3, "expected B-frames, B-diagnostics, B-performance")
    pilots, detailed = [], []
    common = None
    previous_ids = set()
    for name, item in zip("FDP", items):
        paths = {key: item[key] for key in PILOT_PATHS}
        side, _ = verify_side(root, dict(name=name, template=paths["template"], transfer=paths["transfer"]),
                              nro, None, conditions["world_sha256"])
        data = immutable_b(side["meta"])
        require(common is None or encode(common) == encode(data), "different pilot inputs")
        common = data
        pilot, sample, previous_ids = pilot_summary(root, paths, side, conditions, previous_ids)
        if "hoc" in pilot:
            require(not any(hoc.overlaps(p["hoc"]["window_ms"], pilot["hoc"]["window_ms"]) for p in pilots),
                    "HOC: reused pilot window")
        pilots.append(pilot)
        if name != "P":
            detailed.append(sample)
    choice = clocks.calibration_choice(detailed)
    memory = [p["memory_budget"] for p in pilots]
    return dict(schema=1, nro=relative(root, nro), nro_sha256=digest(nro),
                boot_nro_sha256=common["sha256"]["horizon.nro"], revision=common["build"]["revision"],
                immutable_b=common, conditions=cfg["conditions"], conditions_sha256=digest(local(root, cfg["conditions"])),
                pilots=pilots, capture_ready=not any(p["issues"] for p in pilots),
                memory_verified=all(m and m["heap_verified"] and m["reserve_ok"] for m in memory),
                cpu_calibrated=choice["verified"], calibration_choice=choice)


def qualify(config: Path, dest: Path) -> dict:
    config, dest = config.absolute(), dest.absolute()
    root = config.parent
    require(".." not in config.parts, "unsafe config path")
    relative(root, dest)
    cfg = read_object(config)
    require(type(cfg["version"]) is int and cfg["version"] == 1, "invalid version")
    conditions = read_object(local(root, cfg["conditions"]))
    validate_conditions(conditions)
    qualification = qualification_inputs(root, cfg, conditions)
    inputs = []
    for p in qualification["pilots"]:
        inputs.extend(local(root, p[k]) for k in ("result", "transfer"))
        inputs.extend(local(root, p[k]).parent for k in ("template", "observation", "report"))
    with publish_directory(dest, inputs=inputs) as stage:
        stage.mkdir()
        (stage / "qualification.json").write_bytes(encode(qualification))
        (stage / "calibration.json").write_bytes(encode(qualification["calibration_choice"]))
    return qualification


def validate_conditions(conditions):
    ref = conditions["clocks"]
    graphics = conditions["graphics"]
    require(isinstance(graphics, dict) and graphics.keys() == clocks.WORLD.groupindex.keys()
            and graphics["vsync"] in ("on", "off") and graphics["far_detail"] in ("Full", "Reduced")
            and all(type(value) is int and 0 <= value < 10**10 for key, value in graphics.items()
                    if key not in ("vsync", "far_detail")), "invalid graphics")
    require(all(clocks.label(ref[k]) for k in ("device", "console_mode", "cache", "source", "profile", "method"))
            and ref["unit"] == "MHz" and all(isinstance(ref[k], list) and len(ref[k]) == 3
                                              for k in ("mhz", "step_mhz", "rounding"))
            and all(clocks.mhz(v) and ((method == "exact" and step is None)
                                       or (method == "nearest" and clocks.mhz(step)))
                    for v, method, step in zip(ref["mhz"], ref["rounding"], ref["step_mhz"])),
            "invalid clocks reference")
    if ref["method"].startswith("hoc-csv") or "title_id" in ref or "utc_offset_minutes" in ref:
        hoc.validate(ref)


def make_plan(config):
    root = config.parent
    files = {}

    def record(path):
        files[relative(root, path)] = digest(path)
        return read_object(path)

    cfg = record(config)
    kind = cfg["kind"]
    require(type(cfg["version"]) is int and cfg["version"] == 1 and kind in PAIRS, "invalid version or kind")
    require(re.fullmatch(r"[a-zA-Z0-9._-]+", cfg["series_id"]), "invalid series_id")
    require(cfg["order"] == ORDER and [cfg[k]["name"] for k in SIDES.values()] == list(PAIRS[kind]),
            "invalid order or sides")
    conditions = record(local(root, cfg["conditions"]))
    validate_conditions(conditions)
    qualification = record(local(root, cfg["qualification"]))
    require(qualification["capture_ready"] is True, "qualification requires capture_ready")
    actual = qualification_inputs(root, dict(cfg, pilots=qualification["pilots"]), conditions)
    require(encode(qualification) == encode(actual), "qualification mismatch")
    calibration = epsilon = None
    if kind == "atlas":
        require(cfg["calibration"] is None, "unexpected calibration")
    else:
        calibration = record(local(root, cfg["calibration"]))
        epsilon = calibration["epsilon_us"]
        require(encode(calibration) == encode(qualification["calibration_choice"]), "qualification calibration mismatch")
        require(calibration["verified"] is True and qualification["cpu_calibrated"] is True
                and type(epsilon) is int and 10 <= epsilon <= 25
                and calibration["cpu"] in ("thread_ticks", "deprecated")
                and calibration["freq_hz"] == 19_200_000, "invalid CPU calibration")
    nro = local(root, cfg["nro"])
    for path in (nro, nro.parent / "SHA256SUMS", nro.with_suffix(".nro.release.json"), nro.parent / "build.json"):
        files[relative(root, path)] = digest(path)
    sides, common = {}, []
    for key in SIDES.values():
        sides[key], hashes = verify_side(root, cfg[key], nro, epsilon, conditions["world_sha256"])
        common.append(hashes)
    require(encode(immutable_b(sides["right"]["meta"])) == encode(qualification["immutable_b"]),
            "qualification inputs differ from series")
    changed = compare_inputs(kind, sides["left"], sides["right"], common)
    return dict(cfg, **sides, config=config.name, root=str(root), files=files, differences=changed,
                conditions=conditions, calibration=calibration, qualification=qualification)


def check_destination(root, dest, plan):
    # Check every existing ancestor before creating even the first missing parent.
    # This also protects inputs of another series sharing the same kit.
    protected = {local(root, side["transfer"]) for side in (plan["left"], plan["right"])}
    for parent in dest.parents:
        require(parent not in protected, "destination inside a transfer")
        try:
            with profiles.directory(parent) as fd:
                markers = {"bench.json", "profile.hzb", "plan.sha256"}.intersection(os.listdir(fd))
                require(not markers, f"destination inside a RUN, result, profile or series: {parent}")
        except FileNotFoundError:
            pass
        if parent == root:
            break


def freeze(config: Path, dest: Path) -> dict:
    config, dest = config.absolute(), dest.absolute()
    require(".." not in config.parts, "unsafe config path")
    relative(config.parent, dest)
    plan = make_plan(config)
    check_destination(config.parent, dest, plan)
    raw = encode(plan)
    sha = hashlib.sha256(raw).hexdigest()
    with profiles.directory(dest.parent, create=True) as parent:
        os.mkdir(dest.name, dir_fd=parent)
    profiles.write(dest / "plan.json", raw)
    profiles.write(dest / "plan.sha256", sha.encode())
    with profiles.directory(dest / "journal", create=True):
        pass
    return dict(plan, plan_sha256=sha)


def load_plan(series: Path) -> dict:
    series = series.absolute()
    path = series / "plan.json"
    with profiles.local_file(series / "plan.sha256") as stream:
        sha = digest(path)
        require(stream.read() == sha.encode(), "plan.json SHA-256 mismatch")
    plan = read_object(path)
    require(plan.get("order") == ORDER, "invalid order or sides")
    root = Path(plan["root"])
    require(root in series.parents and ".." not in series.parts, "series outside frozen root")
    for name, checksum in plan["files"].items():
        require(digest(local(root, name)) == checksum, f"changed input: {name}")
    for side in (plan["left"], plan["right"]):
        run = local(root, side["template"]).parent
        for name, checksum in side["hashes"].items():
            require(digest(local(run, name)) == checksum, f"changed {side['name']}/{name}")
        boot = local(root, side["transfer"]) / bench.FOLDER
        require(profiles.inventory(boot) == side["boot"], f"changed transfer: {side['name']}")
    for pilot in plan["qualification"]["pilots"]:
        hashes = result_hashes(local(root, pilot["result"]))
        require(digest(local(root, pilot["template"])) == pilot["template_sha256"]
                and all(pilot[k] == v for k, v in hashes.items()), f"changed pilot: {pilot['capture']}")
    return dict(plan, plan_sha256=sha)


@dataclass(frozen=True)
class Slot:
    series_id: str
    pair: int
    attempt: int
    position: int
    side: str
    template: Path
    result: Path | None
    observation: dict | None
    status: str
    record: dict


def assignment(plan, position, attempt):
    if position > 6:
        return None
    index, member = divmod(position - 1, 2)
    key = SIDES[plan["order"][index][member]]
    side = plan[key]
    return dict(series_id=plan["series_id"], plan_sha256=plan["plan_sha256"], pair=index + 1,
                attempt=attempt, position=position, side=key, name=side["name"],
                mode=side["meta"]["mode"], profile_sha256=side["profile_sha256"])


def ids(values):
    require(isinstance(values, list) and all(isinstance(s, str) and s.strip() and "/" not in s
                                             and "\\" not in s and s not in (".", "..") for s in values)
            and len(set(values)) == len(values), "invalid or duplicate IDs")
    return set(values)


def reservation(root, current, path, reference=None):
    name = relative(root, path)
    data = read_object(path)
    ids(data["ids"])
    if reference and reference["method"] == hoc.METHOD:
        hoc.preflight(reference, data.get("hoc"))
    require(data["profile_sha256"] == current["profile_sha256"], "before profile_sha256 mismatch")
    return dict(current, status="reserved", before=data["ids"], before_path=name, before_sha256=digest(path))


def rejection(root, pending, reason, path):
    name = relative(root, path)
    after = read_object(path)["ids"]
    previous = ids(pending["before"])
    present = ids(after)
    count = len(present - previous)
    require(reason == "interrupted" or previous <= present and
            ((reason == "no_result" and count == 0) or (reason == "ambiguous_ids" and count > 1)),
            "reason inconsistent with ID lists")
    return dict(pending, status="rejected", stage="reject", reason=reason, after=after,
                after_path=name, after_sha256=digest(path))


def observation_data(root, pending, path, result, entry, used):
    entry.update(observation_path=relative(root, path), observation_sha256=digest(path))
    data = read_object(path)
    entry.update(after=data["after"])
    previous, present = ids(pending["before"]), ids(data["after"])
    require(previous <= present and present - previous == {result.name}, "expected one matching new ID")
    require(result.name not in used, "repeated or pilot capture")
    require(result.name == data["capture"], "capture mismatch")
    require(data["profile_sha256"] == pending["profile_sha256"], "observation profile_sha256 mismatch")
    source = local(path.parent, data["evidence"])
    require(digest(source) == data["evidence_sha256"], "observation evidence_sha256 mismatch")
    return data


def remember_result(root, series, result, entry):
    name = relative(root, result)
    require(not result.is_relative_to(series) and not series.is_relative_to(result),
            "result overlaps the series directory")
    require(re.fullmatch(r"dense_[AB]_[0-9a-f]{32}", result.name), "expected a capture directory")
    with profiles.directory(result):
        entry.update(result=name)
    entry.update(result_hashes(result))


def checked_clocks(root, entry, run, result, observation, reference):
    samples = None
    if reference["method"] == hoc.METHOD:
        before = local(root, entry["before_path"])
        require(digest(before) == entry["before_sha256"], "HOC: changed preflight")
        folder = local(root, entry["observation_path"]).parent
        after = read_object(folder / "after.json")
        require(after["ids"] == observation["after"] and after.get("throttled") is observation.get("throttled"),
                "HOC: inconsistent post-run review")
        source = local(folder, observation["evidence"])
        with profiles.local_file(source) as stream:
            raw = stream.read()
        require(hashlib.sha256(raw).hexdigest() == observation["evidence_sha256"], "HOC: changed CSV")
        require(run.trace is not None, "HOC: missing trace")
        samples = hoc.measure(reference, read_object(before).get("hoc"), raw,
                              bench.read_log(result / "logs/latest.log"), run.trace.run)
    return clocks.clock_check(reference, observation, run, samples=samples)


def verify_conditions(root, entry, run, result, observation, reference, graphics):
    readings = checked_clocks(root, entry, run, result, observation, reference)
    require(readings["verified"], f"clock errors: {readings['errors']}")
    settings = clocks.world_settings(bench.read_log(result / "logs/latest.log"))
    require(settings["verified"] and encode(settings["settings"]) == encode(graphics),
            "graphics mismatch")
    return readings


def binding(series, plan, pending, result, path, used):
    root = Path(plan["root"])
    entry = dict(pending, status="rejected", stage="observation", after=None)
    try:
        observation = observation_data(root, pending, path, result, entry, used)
        entry.update(stage="result")
        remember_result(root, series, result, entry)
        require(entry["trace_sha256"] not in used, "repeated or pilot trace")
        side = plan[pending["side"]]
        run = inspect_run(result, local(root, side["template"]))
        check = run.check
        require(check["eligible"], "ineligible: " + ", ".join(check["errors"]))
        require(encode(run.template) == encode(side["meta"]), "changed template")
        if pending["mode"] != "performance":
            require(all(check[key] == plan["calibration"][key] for key in ("cpu", "freq_hz", "epsilon_us")),
                    "calibration mismatch")
        entry.update(stage="conditions")
        conditions = plan["conditions"]
        readings = verify_conditions(root, entry, run, result, observation, conditions["clocks"], conditions["graphics"])
        if "hoc" in readings:
            window = readings["hoc"]["window_ms"]
            hoc.check_window(window, used)
            entry["hoc_window_ms"] = window
        entry.update(status="accepted", stage="verified", capture=result.name)
    except INVALID as exc:
        entry.update(reason=str(exc))
        if entry["stage"] == "observation":
            try:
                remember_result(root, series, result, entry)
            except INVALID:
                pass  # The directory itself may be missing or unsafe.
    return entry


def replay_close(root, pending, data, used):
    position = pending["position"]
    result = observation = None
    for key, value in pending.items():
        if key != "status":
            require(encode(data[key]) == encode(value), f"position {position}: changed {key}")
    if data["stage"] == "reject":
        expected = rejection(root, pending, data["reason"], local(root, data["after_path"]))
        require(encode(data) == encode(expected), f"invalid rejection at position {position}")
    else:
        if "result" in data:
            result = local(root, data["result"])
        if "inventory_sha256" in data:
            for key, value in result_hashes(result).items():
                require(data[key] == value, f"position {position}: changed {key}")
        if "observation_path" in data:
            source = local(root, data["observation_path"])
            require(digest(source) == data["observation_sha256"], f"position {position}: changed observation")
            if data["status"] == "accepted":
                fields = {}
                observation = observation_data(root, pending, source, result, fields, used)
                require(all(data[k] == v for k, v in fields.items()), "observation mismatch")
    return result, observation


def replay(series):
    """Derive the next assignment from the ordered journal, never from capture timestamps."""
    plan = load_plan(series)
    root = Path(plan["root"])
    used = {value for pilot in plan["qualification"]["pilots"]
            for value in (pilot["capture"], pilot["trace_sha256"])}
    reference = plan["conditions"]["clocks"]
    if reference["method"] == hoc.METHOD:
        used.update(tuple(p["hoc"]["window_ms"]) for p in plan["qualification"]["pilots"])
    position = attempt = 1
    pending = None
    slots = []
    journal = series / "journal"
    with profiles.directory(journal) as fd:
        count = len(os.listdir(fd))
    for index in range(count):
        path = journal / f"{index:06d}.json"
        data = read_object(path)
        checksum = data.pop("checksum")
        require(fingerprint(data) == checksum, f"journal checksum mismatch at {index}")
        expected = assignment(plan, position, attempt)
        require(expected is not None, "entry after completed series")
        template = local(root, plan[expected["side"]]["template"])
        result = observation = None
        if pending is None:
            pending = reservation(root, expected, local(root, data["before_path"]), reference)
            require(encode(data) == encode(pending), f"invalid reservation at position {position}")
        else:
            result, observation = replay_close(root, pending, data, used)
            if data["status"] == "accepted":
                require(observation and data["stage"] == "verified" and data["capture"] == result.name
                        and data["trace_sha256"] and data["trace_sha256"] not in used, "invalid accepted launch")
                if reference["method"] == hoc.METHOD:
                    window = data["hoc_window_ms"]
                    hoc.check_window(window, used)
                    used.add(tuple(window))
                if position % 2 == 0:
                    attempt = 1
                position += 1
            else:
                require(data["status"] == "rejected" and data["reason"], "invalid rejection")
                if position % 2 == 0:
                    slots[-2] = replace(slots[-2], status="superseded")
                    position -= 1
                attempt += 1
            # Even an ambiguous or interrupted attempt retires observed IDs permanently.
            used.update(pending["before"])
            if isinstance(data["after"], list):
                used.update(item for item in data["after"] if isinstance(item, str))
            if result:
                used.add(result.name)
            if data.get("trace_sha256"):
                used.add(data["trace_sha256"])
            pending = None
        slot = Slot(data["series_id"], data["pair"], data["attempt"], data["position"], data["side"],
                    template, result, observation, data["status"], data)
        if pending:
            slots.append(slot)
        else:
            slots[-1] = slot
    return plan, slots, assignment(plan, position, attempt), pending, used, count


def load_series(series: Path) -> list[Slot]:
    return replay(series.absolute())[1]


def status(series: Path) -> dict:
    plan, slots, current, pending, _, _ = replay(series.absolute())
    return dict(series_id=plan["series_id"], kind=plan["kind"], plan_sha256=plan["plan_sha256"],
                next=current, complete=current is None, open=pending is not None,
                history=[dict(s.record, status=s.status) for s in slots])


def append(series, count, entry):
    # Publish a fully written file, with an exclusive name even for racing operators.
    with profiles.directory(series / "journal") as fd:
        with tempfile.NamedTemporaryFile(dir=series) as tmp:
            tmp.write(encode(dict(entry, checksum=fingerprint(entry))))
            tmp.flush()
            os.fsync(tmp.fileno())
            os.link(tmp.name, f"{count:06d}.json", dst_dir_fd=fd)
            os.fsync(fd)
    return entry


def reserve(series: Path, before: Path) -> dict:
    series = series.absolute()
    plan, _, current, pending, _, count = replay(series)
    require(current and not pending, "already reserved or complete")
    side = plan[current["side"]]
    template = local(Path(plan["root"]), side["template"])
    require(encode(verified_template(template)) == encode(side["meta"]), "changed RUN")
    entry = reservation(Path(plan["root"]), current, before.absolute(), plan["conditions"]["clocks"])
    return append(series, count, entry)


def reject(series: Path, reason: str, after: Path) -> dict:
    series = series.absolute()
    plan, _, _, pending, _, count = replay(series)
    require(pending, "no open reservation")
    return append(series, count, rejection(Path(plan["root"]), pending, reason, after.absolute()))


def bind(series: Path, result: Path, observation: Path) -> dict:
    series = series.absolute()
    plan, _, _, pending, used, count = replay(series)
    require(pending, "no open reservation")
    return append(series, count, binding(series, plan, pending, result.absolute(), observation.absolute(), used))


def observe_hoc(result, template, conditions, attempt, write):
    """Preview a new observation. Publication also requires separate throttle review."""
    attempt = attempt.absolute()
    conditions = read_object(conditions.absolute())
    validate_conditions(conditions)
    ref = conditions["clocks"]
    hoc.validate(ref)
    before, after = read_object(attempt / "before.json"), read_object(attempt / "after.json")
    if before["hoc"]["clocks"].get("cache") == "cold":
        ref = dict(ref, cache="cold")
    previous, present = ids(before["ids"]), ids(after["ids"])
    require(previous <= present and present - previous == {result.name}, "expected one matching new ID")
    run = inspect_run(result.absolute(), template.absolute())
    require(run.trace and run.check["valid"] and run.check["complete"], "invalid capture")
    profile = before["profile_sha256"]
    require(re.fullmatch("[a-f0-9]{64}", profile), "invalid profile hash")
    evidence = "hoc-context.csv"
    observation = dict(ref, capture=result.name, start_us=run.trace.run.start_us, end_us=run.trace.run.end_us,
                       after=after["ids"], profile_sha256=profile, stable=True, throttled=after.get("throttled"),
                       evidence=evidence, evidence_sha256=digest(attempt / evidence))
    entry = dict(before_path="before.json", before_sha256=digest(attempt / "before.json"),
                 observation_path="observation.json")
    readings = checked_clocks(attempt, entry, run, result.absolute(), observation, ref)
    if write:
        require(readings["verified"], f"clock errors: {readings['errors']}")
        profiles.write(attempt / "observation.json", encode(observation))
    return readings


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    cmd = commands.add_parser("hoc", help="check the new samples in a Lite HOC log")
    cmd.add_argument("result", type=Path, metavar="RESULT")
    cmd.add_argument("--template", type=Path, required=True)
    cmd.add_argument("--conditions", type=Path, required=True)
    cmd.add_argument("--attempt", type=Path, required=True)
    cmd.add_argument("--write", action="store_true", help="create observation.json after throttle review")
    for name in ("qualify", "freeze"):
        cmd = commands.add_parser(name)
        cmd.add_argument("config", type=Path, metavar="CONFIG")
        cmd.add_argument("--out", dest="dest", type=Path, metavar="DIR", required=True)
    for name in ("reserve", "bind", "reject", "status"):
        cmd = commands.add_parser(name)
        cmd.add_argument("series", type=Path, metavar="DIR")
        if name == "reserve":
            cmd.add_argument("--before", type=Path, metavar="IDS_JSON", required=True)
        elif name == "bind":
            cmd.add_argument("result", type=Path, metavar="RESULT")
            cmd.add_argument("--observation", type=Path, metavar="JSON", required=True)
        elif name == "reject":
            cmd.add_argument("--reason", choices=REASONS, required=True)
            cmd.add_argument("--after", type=Path, metavar="IDS_JSON", required=True)
    args = vars(parser.parse_args(argv))
    action = args.pop("action")
    try:
        fn = dict(hoc=observe_hoc, qualify=qualify, freeze=freeze, reserve=reserve,
                  bind=bind, reject=reject, status=status)[action]
        response = fn(**args)
        print(encode(response).decode())
        if action == "qualify":
            return int(not response["capture_ready"])
        return int(action == "bind" and response["status"] != "accepted")
    except INVALID as exc:
        print(json.dumps(dict(error=str(exc))))
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
