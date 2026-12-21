"""Stage a private Spruce City Switch benchmark, or verify a local Atlas CSV.

The instrumented mod is a separate SDK build with the benchmark feature. Keep
the original city and SD profiles outside the checkout. See --help for usage.
"""
import argparse
from collections import Counter, defaultdict
import csv
import gzip
import hashlib
import json
import math
import os
import re
from pathlib import Path
import shutil
import struct
import tomllib
import uuid
import zipfile

import atlas_farm
from atlas_farm import paired_delta as paired_delta
import lab
import ryujinx

WORLD = "AtlasSpruce263"
RUNTIME_SHA256 = "c1d04e08fb402134fb849ae6cb5d5af518c1e5612d715a75b3757c2a5bd3ec5f"
FOLDER = "Horizon-036M-Atlas-Bench"
POINTS = {1: (1537.5, 82, 1027.5), 2: (1529.5, -37, 1016.5)}
PHASES = {1: "scan", 2: "save", 3: "radar.tick", 4: "draw_blips"}
MARK = "chat /profiler mark "
# Only archived profiles included Coordinates HUD. Keep its hash in "common"
# so compare() rejects attempts to mix those captures with the current set.
LEGACY_COORDS = "bench/horizon-mods/coords_hud-3.0.0.hmod"
LEGACY_COORDS_SHA256 = "9ea6c123f2cbb1f461c884d8dcc50dc9efd50bb885844b7ea3bd19a705384055"


def route(short=False, atlas=True, *, farm=None, capture=None, route_version=atlas_farm.VERSION):
    """Client ticks. Use wall time from the CSV for measured scene durations."""
    steps = {}
    tick = 0

    def scene(name, seconds, smoke, *actions):
        nonlocal tick
        if name == "farm" and capture:
            name += "_" + capture
        lines = [MARK + name]
        for action in actions:
            if action.startswith("chat "):
                lines.append(action)
            elif atlas:
                lines.append("chat /atlasbench " + action)
        start = tick
        steps[str(tick)] = lines
        tick += round(20 * (smoke if short else seconds))

        return range(start, tick)

    # Cold Ryujinx can queue teleports for 30 s after the client enters.
    # Preserve the shorter hardware setup and all archived route hashes.
    setup_smoke = 32 if farm and route_version >= 2 else 2
    scene("setup", 3, setup_smoke, "start", "chat /gamemode spectator")
    if farm:
        atlas_farm.schedule(scene, steps, farm, route_version)
        steps[str(tick)] = ["quit"]
        name = f"atlas-farm-{farm}-v{route_version}" + ("-smoke" if short else "")
        return {"name": name, "ticks": tick, "steps": steps}
    # At 60 fps the long route could overflow 240k events. Keep the 10s layer
    # windows and 90s drain, reducing time spent stationary on the same view.
    scene("city", 8, 6, "start", "chat /tp @s 1456.5 107 1069.5 180 10")
    scene("map", 12, 5, "open")
    for i in range(1, 4):
        scene(f"surface{i}", 10, 3, *(["close"] if i == 1 else []), "chat 1")
        scene(f"cave{i}", 10, 3, "chat 2")
    scene("return", 10, 3, "chat 1")
    scene("reopen", 5, 4, "open")
    scene("wide", 5, 4, "wide")
    for i in range(1, 11):
        scene(f"east{i}", .5, .5, "east")
        scene(f"west{i}", .5, .5, "west")
    scene("near", 6, 5, "near")
    scene("idle", 90, 10, "close")
    scene("finish", 1, 1)
    steps[str(tick)] = ["quit"]
    return {"name": "atlas-sp-v1-smoke" if short else "atlas-sp-v2", "ticks": tick, "steps": steps}


def capture_id(farm, variant):
    # The Rust recorder accepts at most 48 ASCII bytes including the "farm_" prefix.
    return f"{farm}_{variant}_{uuid.uuid4().hex}"[:43]


def release_version(variant):
    return "0.3.6" if variant == "BASE" else "0.3.6M"


def mod_settings(variant, *, legacy_coords=False):
    if variant in atlas_farm.EMPTY:
        return ""
    ids = {name.rsplit("-", 1)[0] for name in ryujinx.MODS}
    if legacy_coords:
        ids.add("coords_hud")
    if variant == "A":
        ids.remove("world_atlas")
    return "".join(f"mod.{key}:true\n" for key in sorted(ids))


def digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def profile_folder(folder):
    """Enforce the private root here, after argparse has identified the destination."""
    repo = Path(__file__).resolve().parents[1]
    if "HORIZON_BENCH_ROOT" in os.environ:
        root = Path(os.environ["HORIZON_BENCH_ROOT"])
        folder = root / folder
        if (not root.is_absolute() or root.resolve() != root or root.is_relative_to(repo)
                or repo.is_relative_to(root) or root not in folder.parents or folder.resolve() != folder):
            raise ValueError("Choose a fresh profile under an external HORIZON_BENCH_ROOT")
        folder.mkdir(parents=True, mode=0o700, exist_ok=False)
    elif folder.resolve().is_relative_to(repo):
        raise ValueError("Keep benchmark profiles outside the game checkout")
    return folder


def object_fields(pairs):
    fields = dict(pairs)
    if len(fields) != len(pairs):
        raise ValueError("duplicate JSON field")
    return fields


def frame_detail(mode, epsilon):
    if epsilon is not None and (type(epsilon) is not int or not 0 <= epsilon < 2**64):
        raise ValueError("Expected an unsigned 64-bit CPU tolerance")
    memory = mode == "diagnostics"
    return dict(cpu_epsilon_us=epsilon, gpu="frame_total", diagnostics=["memory"] if memory else [],
                memory_period_us=10_000_000 if memory else None)


def route_for_manifest(meta: dict) -> dict:
    variant, smoke = meta["variant"], meta["smoke"]
    farm, capture = meta.get("farm"), meta.get("capture")
    version = meta.get("route_version", 1)
    if version == 3:
        build = meta.get("build") or {}
        if (type(version) is not int or farm != "dense" or variant not in ("A", *atlas_farm.ATLAS)
                or meta.get("scenario") != "farm-idle-v1" or meta.get("mode") not in atlas_farm.FRAME_MODES
                or type(smoke) is not bool or type(meta.get("probes")) is not int
                or meta["probes"] != int(variant in atlas_farm.ATLAS)
                or not isinstance(capture, str) or not re.fullmatch(f"dense_{variant}_[0-9a-f]{{32}}", capture)):
            raise ValueError("Invalid farm-idle-v1 profile")
        if (not isinstance(build, dict) or type(build.get("frame_route_version")) is not int
                or build["frame_route_version"] != 3 or build.get("capture_log") is not True):
            raise ValueError("Frame route v3 requires a matching build.json with capture logging")
        modes = atlas_farm.frame_capabilities(build).get("frame_modes", ["performance"])
        if meta["mode"] not in modes:
            raise ValueError("Frame mode unsupported by this build")
        if meta["mode"] == "performance":
            if "frame_detail" in meta:
                raise ValueError("Unexpected frame_detail")
        else:
            detail = meta.get("frame_detail")
            if (not isinstance(detail, dict)
                    or detail != frame_detail(meta["mode"], detail.get("cpu_epsilon_us"))
                    or type(detail["memory_period_us"]) not in (int, type(None))):
                raise ValueError("Unexpected frame_detail")
        return atlas_farm.idle_route(capture, smoke)
    if {"scenario", "mode", "probes", "frame_requirements", "frame_detail"}.intersection(meta):
        raise ValueError("Frame fields require route v3")
    return route(smoke, variant in atlas_farm.ATLAS, farm=farm, capture=capture, route_version=version)


def atlas_filename():
    return next(n for n in ryujinx.MODS if n.startswith("world_atlas-"))


def check_member(member):
    try:
        with zipfile.ZipFile(member) as z:
            manifest = tomllib.loads(z.read("horizon-mod.toml").decode())
            wasm = z.read("mod.wasm")
    except (zipfile.BadZipFile, KeyError) as error:
        raise ValueError("Invalid World Atlas package") from error
    info = manifest.get("wasm")
    if (manifest.get("id") != "world_atlas" or b"atlasbench" not in wasm
            or not isinstance(info, dict) or hashlib.sha512(wasm).hexdigest() != info.get("sha512")):
        raise ValueError("Expected the instrumented World Atlas package")


def frame_packages(variant):
    names = list(atlas_farm.common_mods())
    if variant in atlas_farm.ATLAS:
        names.append(atlas_filename())
    packages = {name.split("-")[0]: name for name in names}
    expected = {"appleskin_hzn", "zoom"} | ({"world_atlas"} if variant in atlas_farm.ATLAS else set())
    if set(packages) != expected or len(packages) != len(names):
        raise ValueError("Unexpected frame package IDs")
    return packages


def frame_version(stream, mod):
    try:
        with zipfile.ZipFile(stream) as z:
            if z.namelist().count("horizon-mod.toml") != 1:
                raise ValueError("Expected one package manifest")
            manifest = tomllib.loads(z.read("horizon-mod.toml").decode())
    except zipfile.BadZipFile as error:
        raise ValueError(f"Invalid frame package for {mod}") from error
    version = manifest.get("version")
    if manifest.get("id") != mod or not isinstance(version, str) or not version.strip():
        raise ValueError(f"Invalid frame package identity for {mod}")
    return version


def frame_layout(variant, components):
    atlas = variant in atlas_farm.ATLAS
    return dict(components=components, runtime_sha256=RUNTIME_SHA256, render_path="wgpu", backend="deko3d",
                auto=True if atlas else None, radar_mask={"A": None, "B": 0, "C": 15}[variant],
                expected_blips={"A": None, "B": 0, "C": 1}[variant])


def frame_requirements(meta: dict, packages: dict[str, Path]) -> dict:
    if packages.keys() != frame_packages(meta["variant"]).keys():
        raise ValueError("Unexpected frame package set")
    components = []
    for mod, path in sorted(packages.items()):
        with path.open("rb") as stream:
            version = frame_version(stream, mod)
            stream.seek(0)
            sha = hashlib.file_digest(stream, "sha256").hexdigest()
        components.append(dict(id=mod, version=version, execution="wasm", sha256=sha, probes=mod == "world_atlas"))
    return frame_layout(meta["variant"], components)


def validate_requirements(meta, build):
    if "frame_evidence" not in build:
        if "frame_requirements" in meta:
            raise ValueError("Unexpected frame requirements")
        return
    req = meta.get("frame_requirements")
    components = req.get("components") if isinstance(req, dict) else None
    packages = frame_packages(meta["variant"])
    if not isinstance(components, list) or len(components) != len(packages):
        raise ValueError("Invalid frame component count")
    for item, (mod, name) in zip(components, sorted(packages.items())):
        version = item.get("version") if isinstance(item, dict) else None
        sha = meta["sha256"].get("bench/horizon-mods/" + name)
        if (not isinstance(version, str) or not version.strip() or not isinstance(sha, str)
                or not re.fullmatch("[0-9a-f]{64}", sha) or item.get("probes") is not (mod == "world_atlas")
                or item != dict(id=mod, version=version, execution="wasm", sha256=sha, probes=mod == "world_atlas")):
            raise ValueError(f"Invalid frame component for {mod}")
    # JSON comparison distinguishes booleans, integers and floats.
    if json.dumps(req, sort_keys=True) != json.dumps(frame_layout(meta["variant"], components), sort_keys=True):
        raise ValueError("Invalid frame requirements")


def launch_files(smoke, idle):
    distance = 4 if smoke else 8
    options = f"renderDistance:{distance}\nsimulationDistance:6\nmaxFps:60\nenableVsync:true\nfov:0.625\n"
    if not smoke:
        options += (
            "horizonSwitchCpuHigh:true\n"
            "horizonSwitchGpuHigh:true\n"
            "horizonSwitchMemoryHigh:true\n"
        )
    home = "" if smoke else f"/switch/{FOLDER}"
    resources = "resources" if smoke else "sdmc:/switch/Horizon/resources"
    env = lab.game_env({
        "HORIZON_HOME": f"{home}/run-home", "HORIZON_LAUNCHER_HOME": f"{home}/launcher-home",
        "XDG_DATA_HOME": f"{home}/xdg-data", "XDG_CONFIG_HOME": f"{home}/xdg-config",
        "HORIZON_STARTUP_TRACE": f"{home}/startup-trace.jsonl", "HORIZON_PROFILE": f"{home}/perf",
        "HORIZON_TICK_SCRIPT": f"{home}/route.json", "HORIZON_ATLAS_BENCH": WORLD,
    })
    if smoke:
        env["HORIZON_NX_SKIP_ROMFS"] = "1"
        if idle:
            env["HORIZON_NX_FRAME_SMOKE"] = "1"
    for key, xyz in POINTS.items():
        env[f"HORIZON_NX_TP_{key}"] = WORLD + " " + " ".join(map(str, xyz))
    args = (f"--game-dir bench --resources {resources} --name AtlasBench --world {WORLD}"
            f" --creative --render-distance {distance} --world-frames 24000 --timeout-seconds 600 --smoke-report {home}/report.json")
    return {"bench/options.txt": options, "args.txt": args + "\n", "client.txt": "\n",
            "env.txt": "".join(f"{k}={v}\n" for k, v in env.items())}


def create_profile(folder):
    folder = profile_folder(folder)
    game = folder / "bench"
    game.mkdir(parents=True, exist_ok=False)
    (folder / "perf").mkdir(exist_ok=False)
    return folder, game


def benchmark_nro(nro, release):
    """Retitle all sixteen localized NACP entries without changing the program."""
    binary = bytearray(nro.read_bytes())
    aset, = struct.unpack_from("<I", binary, 24)
    offset, = struct.unpack_from("<Q", binary, aset + 24)
    title = f"Horizon {release['version']} - Atlas Bench".encode()
    for language in range(16):
        start = aset + offset + 0x300 * language
        binary[start:start + 512] = title.ljust(512, b"\0")
    return binary


def stage(folder, nro, member, city, variant, smoke, *, runtime=None, farm=None, scenario=None, mode=None,
          cpu_epsilon_us=None):
    """Never merge a save or replace a user's game, even on a retry."""
    idle = scenario is not None or mode is not None
    if cpu_epsilon_us is not None and mode not in ("frames", "diagnostics"):
        raise ValueError("--cpu-epsilon-us requires a detailed frame mode")
    if idle:
        if (scenario != "farm-idle-v1" or mode not in atlas_farm.FRAME_MODES or farm not in (None, "dense")
                or variant not in ("A", *atlas_farm.ATLAS) or (variant == "A" and member is not None)):
            raise ValueError("Expected farm-idle-v1 with dense A/B/C and Atlas only for B/C")
        farm = "dense"
    else:
        folder, game = create_profile(folder)
    if not smoke and folder.name != FOLDER:
        raise ValueError(f"SD folder must be {FOLDER}")
    if not (city / "level.dat").is_file() or not (city / "dimensions").is_dir():
        raise ValueError("Expected pristine Spruce City with dimensions")
    if runtime is None:
        raise ValueError("The Switch WASM runtime is required")
    ryujinx.check(runtime, RUNTIME_SHA256)
    packages = {} if variant in atlas_farm.EMPTY else atlas_farm.common_mods()
    original, release = ryujinx.verify(nro, ryujinx.PACKAGES, version=release_version(variant), mods=packages)
    passport = nro.parent / "build.json"
    build = None
    if passport.is_file():
        build = json.loads(passport.read_text(), object_pairs_hook=object_fields if idle else None)
    build = atlas_farm.build_info(build, variant, release["revision"], original)
    if variant in atlas_farm.ATLAS:
        if member is None:
            raise ValueError(f"{variant} requires an instrumented World Atlas package")
        check_member(member)
    metadata = dict(variant=variant, release=release, original=original, smoke=smoke)
    if build:
        metadata["build"] = build
    if farm:
        metadata.update(farm=farm, capture=capture_id(farm, variant), route_version=atlas_farm.VERSION)
    if idle:
        metadata.update(scenario=scenario, mode=mode, route_version=3, probes=int(variant in atlas_farm.ATLAS))
        if mode != "performance":
            metadata["frame_detail"] = frame_detail(mode, cpu_epsilon_us)
    script = route_for_manifest(metadata)

    if idle:
        if "frame_evidence" in build:
            paths = {mod: member if mod == "world_atlas" else ryujinx.PACKAGES / name
                     for mod, name in frame_packages(variant).items()}
            metadata["frame_requirements"] = frame_requirements(metadata, paths)
        folder, game = create_profile(folder)
    shutil.copyfile(runtime, game / "horizon-wasm-std.wasm")
    mods = game / "horizon-mods"
    mods.mkdir()
    for name in packages:
        shutil.copyfile(ryujinx.PACKAGES / name, mods / name)
    if variant in atlas_farm.ATLAS:
        name = atlas_filename()
        shutil.copyfile(member, mods / name)
        settings = mods / ".horizon-mod-data" / "world_atlas"
        settings.mkdir(parents=True)
        values = {"layer": "0", "minimap_size": "72", "show_waypoints": "true", "arrow": "true"}
        for kind in ("hostile", "passive", "items", "players"):
            values["radar_" + kind] = str(variant == "C").lower()
        for key, value in values.items():
            (settings / key).write_text(value)
    (game / "horizon-mods.txt").write_text(mod_settings(variant))
    files = launch_files(smoke, idle)
    files["route.json"] = json.dumps(script, indent=2)
    for filename, content in files.items():
        with (folder / filename).open("x") as f:
            f.write(content)
    shutil.copytree(city, game / "saves" / WORLD)
    with (folder / "horizon.nro").open("xb") as f:
        f.write(benchmark_nro(nro, release))
    inputs = [folder / "horizon.nro", *mods.glob("*.hmod"), game / "horizon-mods.txt",
              game / "horizon-wasm-std.wasm", *mods.glob(".horizon-mod-data/world_atlas/*"),
              *(folder / name for name in files)]
    metadata["sha256"] = {str(p.relative_to(folder)): digest(p) for p in inputs}
    if farm:
        world = game / "saves" / WORLD
        files = [(str(p.relative_to(world)), digest(p)) for p in sorted(world.rglob("*")) if p.is_file()]
        metadata["world_sha256"] = hashlib.sha256(json.dumps(files).encode()).hexdigest()
    with (folder / "bench.json").open("x") as f:
        json.dump(metadata, f, indent=2)


def stats(samples):
    values = sorted(x for x in samples if x >= 0 and math.isfinite(x))
    if not values:
        return None
    return {"n": len(values), "max": values[-1], **{
        f"p{p}": values[math.ceil(len(values) * p / 100) - 1] for p in (50, 95, 99)}}


def f32(word):
    return struct.unpack("<f", struct.pack("<I", word))[0]


def metrics(rows, errors):
    frames, hooks, phases = [], defaultdict(list), defaultdict(list)
    outcomes, storage, radar = Counter(), Counter(), Counter()
    traffic, failed_hooks = defaultdict(Counter), defaultdict(Counter)
    hook_outcomes = defaultdict(Counter)
    starts, uploads, state, queue, view = {}, {}, [], [], []
    last_upload = None
    callback = None
    candidates = []
    excluded = 0
    for us, event, data in rows:
        if event == "frame":
            wall, cpu, gpu, hud, skip = map(float, data)
            if skip:
                excluded += 1
            else:
                frames.append((wall, cpu, gpu, hud))
        elif event == "hook":
            hook, duration, fuel, memory, status, *detail = data
            if callback:
                phases[callback].append(int(duration))
                callback = None
            if status not in {"ok", "refused", "fault", "fuel"}:
                errors.add("unknown hook outcome")
            hook_outcomes[hook][status] += 1
            if detail:
                calls, incoming, outgoing, origin = map(int, detail)
                traffic[hook].update(calls=calls, in_bytes=incoming, out_bytes=outgoing)
                if status != "ok":
                    failed_hooks[hook][str(origin)] += 1
            hooks[hook].append((int(duration), int(fuel), int(memory)))
            outcomes[status] += 1
        elif event == "probe":
            p = list(map(int, data))
            if len(p) != 12:
                raise ValueError("invalid probe size")
            if p[0] == 1:
                if p[1] in starts:
                    errors.add("unpaired phase")
                starts[p[1]] = us
            elif p[0] == 2:
                if p[1] not in starts:
                    errors.add("unpaired phase")
                else:
                    phases[PHASES[p[1]]].append(us - starts.pop(p[1]))
            elif p[0] == 3:
                state.append((us, p))
            elif p[0] == 4:
                queue.append((us, p))
            elif p[0] == 5:
                op = "write" if p[1] == 2 else "read"
                storage[op + "_attempts"] += 1
                storage[op + "_errors"] += 1 - p[3]
                storage[op + "_bytes"] += p[2] * p[3]
                if op == "write":
                    storage["retries"] += p[4]
                    storage["stale_snapshots"] += p[3] * (1 - p[8])
            elif p[0] == 6:
                view.append(p)
                callback = "atlas_frame"
            elif p[0] == 7:
                callback = "atlas_hud"
                radar["visible_peak"] = max(radar["visible_peak"], p[1])
                for key, count in zip(("visible", "fill", "sprite", "icons"), p[1:5]):
                    radar[key] += count
            elif p[0] == 8:
                key = ("minimap_cave" if p[7] else "minimap_surface", "preview", "detail")[p[1]]
                last_upload = dict(kind=key, nonempty=bool(p[6]), cave=bool(p[7]), zoom=f32(p[5]))
                if last_upload["nonempty"]:
                    uploads.setdefault(key, (us - rows[0][0]) / 1000)
            elif p[0] == 9:
                radar["entities_seen"] += p[1]
                candidates.append(p[1])
            elif p[0] == 10:
                for key, value in zip(("resident", "slot_wait_ms", "blocked", "decoding", "encoding"), p[1:6]):
                    storage[key + "_peak"] = max(storage[key + "_peak"], value)
                    storage[key + "_end"] = value
        else:
            raise ValueError(f"unknown event {event}")
    if starts:
        errors.add("unpaired phase")
    wall = [f[0] for f in frames]
    if not wall or min(wall) <= 0:
        errors.add("missing or invalid active frames")
    result = {"frames": len(wall), "excluded": excluded,
              "fps": 1000 * len(wall) / sum(wall) if sum(wall) > 0 else None,
              "over_16_pct": 100 * sum(x > 16.67 for x in wall) / max(1, len(wall)),
              "over_33_pct": 100 * sum(x > 33.33 for x in wall) / max(1, len(wall)),
              "duration_ms": (rows[-1][0] - rows[0][0]) / 1000,
              "stops": outcomes["fault"] + outcomes["fuel"],
              "outcomes": outcomes, "phases_us": {k: stats(v) for k, v in phases.items()},
              "uploads_ms": uploads, "last_upload": last_upload, "storage": storage, "radar": radar,
              "hooks": {key: {"us": stats(t[0] for t in group), "fuel": stats(t[1] for t in group),
                              "peak_bytes": max(t[2] for t in group), "outcomes": hook_outcomes[key],
                              "traffic": traffic.get(key), "failure_hooks": failed_hooks.get(key, {})} for key, group in hooks.items()}}
    for i, key in enumerate(("wall_ms", "cpu_ms", "gpu_ms", "hud_ms")):
        result[key] = stats(f[i] for f in frames)
    result["active_ms"] = sum(wall)
    if candidates:
        result["min_entities"] = min(candidates)
    if state:
        result["min_blips"] = min(p[11] for _, p in state)
        last = state[-1][1]
        result.update(pos=list(map(f32, last[1:4])), cave=bool(last[4]), auto=bool(last[6]),
                      radar_mask=last[7], band=last[5] - (1 << 32) if last[5] >= 2**31 else last[5],
                      scan_calls_end=last[8:10], radar_calls=sum(p[10] for _, p in state),
                      peak_blips=max(p[11] for _, p in state))
    if view:
        v = view[-1]
        result.update(open=bool(v[1]), zoom=f32(v[2]), center=list(map(f32, v[3:5])),
                      texture=v[5], image_cave=bool(v[7]), covers=bool(v[8]))
    if queue:
        for i, key in enumerate(("dirty", "waiting", "retrying", "broken", "warning",
                                 "surface_loaded", "cave_loaded", "surface_chunks", "cave_chunks",
                                 "retired", "legend_dirty"), 1):
            storage[key + "_peak"] = max(p[i] for _, p in queue)
            storage[key + "_end"] = queue[-1][1][i]
        storage["chunks_end"] = queue[-1][1][8:10]
    return result


def read_log(path):
    """Horizon archives latest.log at the next launch, including a warm rerun."""
    opener = gzip.open if path.suffix == ".gz" else open
    with opener(path, "rt", encoding="utf-8", errors="replace") as stream:
        return stream.read()


def runtime_errors(log, errors):
    """Nested failures can stop the group even if its outer hook returned OK."""
    events = Counter()
    for line in log.splitlines():
        if "libworld_atlas.so" not in line:
            continue
        if "stopped its group" in line:
            events["fuel" if "fuel exhausted" in line else "fault"] += 1
        elif "wasm refusal:" in line:
            events["refused"] += 1
    if events["fuel"] or events["fault"]:
        errors.add("Atlas runtime error in game log")
    return events


def analyse(lines, variant="B", log=None, *, warm=False, farm=None, smoke=False, capture=None,
            route_version=atlas_farm.VERSION):
    """The footer and observed positions matter. A script .done file proves neither."""
    reader = csv.reader(lines)
    if next(reader, None) != ["us", "scene", "event", "values"]:
        raise ValueError("unexpected capture schema")
    errors, groups = set(), defaultdict(list)
    end, previous, last_time = None, None, -1
    busy_since, busy_max = None, 0
    for timestamp, scene, event, *data in reader:
        us = int(timestamp)
        if us < last_time or end is not None:
            errors.add("events out of order")
        last_time = us
        if event == "end":
            end = scene
            if int(data[0]):
                errors.add("dropped events")
            continue
        if scene != previous and scene in groups:
            errors.add("repeated scene")
        previous = scene
        if event == "probe" and data[0] == "4":
            if int(data[1]) or int(data[2]):
                if busy_since is None:
                    busy_since = us
                busy_max = max(busy_max, us - busy_since)
            else:
                busy_since = None
        groups[scene].append((us, event, data))
    if end is None:
        errors.add("missing footer")
    elif end != "finish":
        errors.add("aborted route")
    scenario = route(smoke, variant in atlas_farm.ATLAS, farm=farm, capture=capture, route_version=route_version)
    expected = [v[0][len(MARK):] for v in scenario["steps"].values() if v[0].startswith(MARK)]
    if list(groups) != expected:
        errors.add("missing or reordered scenes")
    capture_errors = errors
    errors = set()
    if not log:
        capture_errors.add("missing companion game log")
    else:
        # Controls have no guest position samples. Check the destinations in every run.
        prefix = "[CHAT] Teleported AtlasBench to "
        teleports = [line.partition(prefix)[2].strip() for line in log.splitlines() if prefix in line]
        targets = [(1456.5, 107, 1069.5)] + [POINTS[1], POINTS[2]] * 3 + [POINTS[1]]
        if farm:
            targets = [POINTS[1], POINTS[2], targets[0], atlas_farm.POSITION]
        if teleports != [", ".join(f"{n:.6f}" for n in point) for point in targets]:
            capture_errors.add("teleport log mismatch")
    faults = runtime_errors(log or "", errors)
    scenes = {}
    for name, rows in groups.items():
        if capture and name == "farm_" + capture:
            name = "farm"
        issues = set()
        s = scenes[name] = metrics(rows, issues)
        capture_errors.update(issues)
        if name not in ("setup", "finish"):
            if not s["hud_ms"]:
                capture_errors.add("HUD spans unavailable")
            if s["excluded"]:
                capture_errors.add(f"{name} interrupted")
        if variant not in atlas_farm.ATLAS:
            if s["hooks"] or any(event == "probe" for _, event, _ in rows):
                errors.add(f"unexpected Atlas in {variant}")
            continue
        if s["stops"]:
            errors.add(f"{name} hook failure")
        st = s["storage"]
        if any(st[k] for k in ("broken_peak", "retrying_peak", "read_errors", "write_errors")):
            errors.add(f"{name} storage error")
        if name == "idle" and any(st[k + "_end"] for k in ("dirty", "waiting", "retrying", "retired", "legend_dirty")):
            errors.add("idle backlog")
        if name == "finish":
            continue
        if not s["hooks"] or "pos" not in s or "open" not in s or "dirty_end" not in st:
            capture_errors.add(f"{name} missing Atlas telemetry")
            continue
        if s["radar_mask"] != (15 if variant == "C" else 0) or not s["auto"]:
            errors.add(f"{name} settings mismatch")
        if name == "setup":
            continue
        upload = s["last_upload"] or {}
        if name.startswith(("surface", "cave")) or name in ("return", "idle"):
            cave = name.startswith("cave")
            if math.dist(s["pos"], POINTS[2 if cave else 1]) > 1:
                errors.add(f"{name} teleport missed")
            if s["cave"] != cave or s["image_cave"] != cave or s["texture"] != 1:
                errors.add(f"{name} wrong layer")
            if cave and s["band"] != -3:
                errors.add(f"{name} wrong cave band")
            if not farm and (not upload.get("nonempty") or upload["kind"] != ("minimap_cave" if cave else "minimap_surface")):
                errors.add(f"{name} missing nonempty layer upload")
        if name in ("city", "city_look") and math.dist(s["pos"], (1456.5, 107, 1069.5)) > 1:
            errors.add(f"{name} teleport missed")
        full = name in ("pan", "map", "reopen", "wide", "near") or name.startswith(("east", "west"))
        if s["open"] != full:
            errors.add(f"{name} wrong screen")
        if full:
            zoom = .125 if name.startswith(("wide", "east", "west")) else 1.
            if s["zoom"] != zoom:
                errors.add(f"{name} wrong zoom")
            if farm:
                cx = atlas_farm.POSITION[0] + (1024 if name == "pan" else 0)
                if abs(s["center"][0] - cx) > 1:
                    errors.add(f"{name} pan missed")
            elif name.startswith(("east", "west")):
                cx = 2561.5 if name.startswith("east") else 1537.5
                if abs(s["center"][0] - cx) > 1:
                    errors.add(f"{name} pan missed")
            elif (s["texture"] != 2 or not s["covers"] or not upload.get("nonempty")
                  or upload["kind"] not in ("preview", "detail") or upload["zoom"] != zoom
                  or upload["cave"] or s["image_cave"]):
                errors.add(f"{name} incomplete texture")
    if farm:
        atlas_farm.validate(scenes, variant, farm, log or "", smoke, errors, route_version)
    elif variant in atlas_farm.ATLAS:
        if not set(PHASES.values()) <= {p for s in scenes.values() for p in s["phases_us"]}:
            capture_errors.add("missing phase")
        if not any("minimap_surface" in s["uploads_ms"] for s in scenes.values()):
            errors.add("no nonempty minimap")
        if not {"preview", "detail"} <= set(scenes.get("map", {}).get("uploads_ms", {})):
            errors.add("missing map preview or detail")
        stores = [s["storage"] for s in scenes.values()]
        if warm and not any(st["read_bytes"] for st in stores):
            errors.add("no successful region reads")
        if not warm or any(st["dirty_peak"] or st["write_attempts"] for st in stores):
            if not any(st["write_bytes"] for st in stores):
                errors.add("no successful region writes")
        if not any(s["storage"].get("chunks_end", [0, 0])[1] for s in scenes.values()):
            errors.add("no cave chunks scanned")
    warnings = [name for name, s in scenes.items() if s["storage"]["warning_peak"]]
    if warnings:
        errors.add("storage warning")
    return {"storage_warnings": warnings, "captured": not capture_errors, "complete": not (capture_errors or errors),
            "capture_errors": sorted(capture_errors), "errors": sorted(capture_errors | errors),
            "runtime_errors": faults, "variant": variant, "warm": warm,
            "longest_continuous_backlog_ms": busy_max / 1000, "scenes": scenes}


def validate_manifest(meta):
    """Check all variant-specific inputs before comparing the remaining hashes."""
    scenario = route_for_manifest(meta)
    farm, variant = meta["farm"], meta["variant"]
    release = meta["release"]
    if release["version"] != release_version(variant):
        raise ValueError("wrong release version")
    build = atlas_farm.build_info(meta.get("build"), variant, release["revision"], meta["original"])
    hashes = meta["sha256"].copy()
    capture = meta["capture"]
    if not capture.startswith(f"{farm}_{variant}_"):
        raise ValueError("wrong capture identifier")
    route_version = meta.get("route_version", 1)
    route_hash = hashlib.sha256(json.dumps(scenario, indent=2).encode()).hexdigest()
    if hashes.pop("route.json") != route_hash:
        raise ValueError("unexpected route")
    legacy_coords = LEGACY_COORDS in hashes
    if route_version == 3:
        validate_requirements(meta, build)
        if legacy_coords:
            raise ValueError("Coordinates HUD is unsupported in v3")
        for path, content in launch_files(meta["smoke"], True).items():
            if hashes.get(path) != hashlib.sha256(content.encode()).hexdigest():
                raise ValueError(f"Unexpected v3 launch settings in {path}")
    if legacy_coords and hashes[LEGACY_COORDS] != LEGACY_COORDS_SHA256:
        raise ValueError("unexpected Coordinates HUD package")
    enabled = mod_settings(variant, legacy_coords=legacy_coords)
    settings = hashlib.sha256(enabled.encode()).hexdigest()
    if hashes.pop("bench/horizon-mods.txt") != settings:
        raise ValueError("wrong enabled mods")
    member = None
    if variant in atlas_farm.ATLAS:
        name = atlas_filename()
        member = hashes.pop("bench/horizon-mods/" + name)
        for key in ("hostile", "passive", "items", "players"):
            path = "bench/horizon-mods/.horizon-mod-data/world_atlas/radar_" + key
            if hashes.pop(path) != hashlib.sha256(str(variant == "C").lower().encode()).hexdigest():
                raise ValueError("unexpected radar settings")
        for key, value in [("layer", "0"), ("minimap_size", "72"), ("show_waypoints", "true"), ("arrow", "true")]:
            path = "bench/horizon-mods/.horizon-mod-data/world_atlas/" + key
            if hashes.pop(path) != hashlib.sha256(value.encode()).hexdigest():
                raise ValueError("unexpected Atlas settings")
    packages = {} if variant in atlas_farm.EMPTY else {
        "bench/horizon-mods/" + n: sha for n, sha in atlas_farm.common_mods().items()}
    if legacy_coords and variant not in atlas_farm.EMPTY:
        packages[LEGACY_COORDS] = LEGACY_COORDS_SHA256
    if {k: v for k, v in hashes.items() if k.startswith("bench/horizon-mods/")} != packages:
        raise ValueError(f"unexpected packages for {variant}")
    if hashes.get("bench/horizon-wasm-std.wasm") != RUNTIME_SHA256:
        raise ValueError("unexpected Switch WASM runtime")
    hashes["world"] = meta["world_sha256"]
    return dict(common=hashes, member=member, build=build, original=meta["original"],
                revision=release["revision"], capture=capture, route_version=route_version)


def farm_report(args, meta):
    """Bind the capture to the staged hashes and the measured Lite clock profile."""
    if args.warm or not args.bench:
        raise ValueError("farm runs require a fresh profile and its --bench bench.json")
    smoke = meta["smoke"]
    if (meta["farm"], meta["variant"]) != (args.farm, args.variant):
        raise ValueError("wrong staged scene or variant")
    if args.pilot and (args.repeat or smoke):
        raise ValueError("--pilot is for unpaired Lite captures only")
    if not smoke and not args.pilot and (not args.repeat or not args.clocks
                                         or not all(math.isfinite(x) and x > 0 for x in args.clocks)):
        raise ValueError("supply --repeat 1..3 and --clocks CPU GPU RAM in MHz")
    profile = validate_manifest(meta)
    game_log = read_log(args.log)
    marker = "Horizon: Atlas Bench capture "
    captures = [line.partition(marker)[2].strip() for line in game_log.splitlines() if marker in line]
    if (captures or (profile["build"] and profile["build"].get("capture_log"))) and captures != [profile["capture"]]:
        raise ValueError("game log capture does not match the staged profile")
    with args.file.open() as f:
        result = analyse(f, args.variant, game_log, farm=args.farm, smoke=smoke,
                         capture=profile["capture"], route_version=profile["route_version"])
    result.update(farm=args.farm, repeat=args.repeat, clocks=args.clocks, smoke=smoke, pilot=args.pilot,
                  csv=digest(args.file), game_log=hashlib.sha256(game_log.encode()).hexdigest(), **profile)
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    prepare = commands.add_parser("stage")
    prepare.add_argument("folder", type=Path)
    prepare.add_argument("nro", type=Path)
    prepare.add_argument("member", type=Path, nargs="?", help="instrumented World Atlas for B and C")
    prepare.add_argument("city", type=Path)
    prepare.add_argument("--runtime", type=Path, required=True, help="Horizon/horizon-wasm-std.wasm from SD")
    prepare.add_argument("--scenario", choices=("farm-idle-v1",))
    prepare.add_argument("--mode", choices=atlas_farm.FRAME_MODES)
    prepare.add_argument("--cpu-epsilon-us", type=int, help="fixed CPU tolerance, omit for calibration pilot")
    prepare.add_argument("--smoke", action="store_true", help="short route on an isolated emulator SD")
    report = commands.add_parser("report")
    report.add_argument("file", type=Path)
    report.add_argument("--log", type=Path, required=True, help="matching latest.log or rotated .log.gz")
    report.add_argument("--warm", action="store_true", help="repeat entry, require region reads in B and C")
    report.add_argument("--bench", type=Path, help="farm staging manifest")
    report.add_argument("--pilot", action="store_true", help="unpaired Lite farm report, clocks optional")
    report.add_argument("--repeat", type=int, choices=(1, 2, 3))
    report.add_argument("--clocks", type=float, nargs=3, metavar=("CPU", "GPU", "RAM"), help="Lite MHz")
    compare = commands.add_parser("compare", help="compare 9 matched farm reports, or 15 for before/after")
    compare.add_argument("reports", type=Path, nargs="+")
    mode = compare.add_mutually_exclusive_group(required=True)
    mode.add_argument("--single", metavar="SHA256", help="A/B/C for one grouped Atlas build")
    mode.add_argument("--controls", action="store_true", help="BASE/M0/A with the same game revision")
    mode.add_argument("--before", metavar="SHA256", help="ungrouped member SHA256, requires --after")
    compare.add_argument("--after", metavar="SHA256", help="grouped member SHA256")
    for sub in (prepare, report):
        sub.add_argument("--farm", choices=("dense", "sparse"), help="isolated farm with 100 cows")
        sub.add_argument("--variant", default="B", choices=(*atlas_farm.EMPTY, "A", *atlas_farm.ATLAS),
                         help="BASE no switch-mods, M0 empty M, A no Atlas, B no radar, C radar")
    args = parser.parse_args()
    if args.action == "report" and args.pilot and not args.farm:
        report.error("--pilot requires --farm")
    if args.action == "compare":
        if bool(args.before) != bool(args.after):
            compare.error("--before and --after must be used together")
        try:
            runs = [json.loads(p.read_text()) for p in args.reports]
            result = atlas_farm.compare(runs, args.before, args.after, single=args.single, controls=args.controls)
        except (ValueError, KeyError, TypeError) as exc:
            compare.error(str(exc))
        print(json.dumps(result, indent=2, allow_nan=False))
    elif args.action == "stage":
        if args.variant in atlas_farm.ATLAS and not args.member:
            prepare.error(f"{args.variant} requires the instrumented World Atlas package")
        try:
            stage(args.folder, args.nro, args.member, args.city, args.variant, args.smoke,
                  runtime=args.runtime, farm=args.farm, scenario=args.scenario, mode=args.mode,
                  cpu_epsilon_us=args.cpu_epsilon_us)
        except (OSError, ValueError, KeyError, zipfile.BadZipFile) as exc:
            prepare.error(str(exc))
    else:
        meta = json.loads(args.bench.read_text()) if args.bench else {}
        if meta.get("route_version") == 3:
            report.error("report does not support frame route v3")
        if args.farm:
            result = farm_report(args, meta)
        else:
            with args.file.open() as f:
                result = analyse(f, args.variant, read_log(args.log), warm=args.warm)
        print(json.dumps(result, indent=2, allow_nan=False))
        if not result["complete"]:
            raise SystemExit(1)


if __name__ == "__main__":
    main()
