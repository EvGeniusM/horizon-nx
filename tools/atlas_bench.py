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
from pathlib import Path
import shutil
import statistics
import struct
import tomllib
import zipfile

import ryujinx

WORLD = "AtlasSpruce263"
FOLDER = "Horizon-036M-Atlas-Bench"
POINTS = {1: (1537.5, 82, 1027.5), 2: (1529.5, -37, 1016.5)}
PHASES = {1: "scan", 2: "save", 3: "radar.tick", 4: "draw_blips"}
MARK = "chat /profiler mark "


def route(short=False, atlas=True):
    """Client ticks. Use wall time from the CSV for measured scene durations."""
    steps = {}
    tick = 0

    def scene(name, seconds, smoke, *actions):
        nonlocal tick
        lines = [MARK + name]
        for action in actions:
            if action.startswith("chat "):
                lines.append(action)
            elif atlas:
                lines.append("chat /atlasbench " + action)
        steps[str(tick)] = lines
        tick += round(20 * (smoke if short else seconds))

    scene("setup", 3, 2, "start", "chat /gamemode spectator")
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


def mod_settings(variant):
    ids = sorted(name.rsplit("-", 1)[0] for name in ryujinx.MODS)
    return "".join(f"mod.{key}:true\n" for key in ids if key != "world_atlas" or variant != "A")


def digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def stage(folder, nro, member, city, variant, smoke, *, runtime=None):
    """Never merge a save or replace a user's game, even on a retry."""
    game = folder / "bench"
    game.mkdir(parents=True, exist_ok=False)
    (folder / "perf").mkdir(exist_ok=False)
    if not smoke and folder.name != FOLDER:
        raise ValueError(f"SD folder must be {FOLDER}")
    if not (city / "level.dat").is_file() or not (city / "dimensions").is_dir():
        raise ValueError("Expected pristine Spruce City with dimensions")
    if runtime is None:
        raise ValueError("The Switch WASM runtime is required")
    ryujinx.check(runtime, "c1d04e08fb402134fb849ae6cb5d5af518c1e5612d715a75b3757c2a5bd3ec5f")
    shutil.copyfile(runtime, game / "horizon-wasm-std.wasm")
    original, release = ryujinx.verify(nro, ryujinx.PACKAGES)
    mods = game / "horizon-mods"
    mods.mkdir()
    for name in ryujinx.MODS:
        src = ryujinx.PACKAGES / name
        if name.startswith("world_atlas-"):
            if variant == "A":
                continue
            src = member
            with zipfile.ZipFile(src) as z:
                manifest = tomllib.loads(z.read("horizon-mod.toml").decode())
                wasm = z.read("mod.wasm")
                if (manifest["id"] != "world_atlas" or b"atlasbench" not in wasm or
                        hashlib.sha512(wasm).hexdigest() != manifest["wasm"]["sha512"]):
                    raise ValueError("Expected the instrumented World Atlas package")
        shutil.copyfile(src, mods / name)
    if variant != "A":
        settings = mods / ".horizon-mod-data" / "world_atlas"
        settings.mkdir(parents=True)
        values = {"layer": "0", "minimap_size": "72", "show_waypoints": "true", "arrow": "true"}
        for kind in ("hostile", "passive", "items", "players"):
            values["radar_" + kind] = str(variant == "C").lower()
        for key, value in values.items():
            (settings / key).write_text(value)
    (game / "horizon-mods.txt").write_text(mod_settings(variant))
    distance = 4 if smoke else 8
    (game / "options.txt").write_text(
        f"renderDistance:{distance}\nsimulationDistance:6\nmaxFps:60\nenableVsync:true\nfov:0.625\n")
    home = "" if smoke else f"/switch/{FOLDER}"
    resources = "resources" if smoke else "sdmc:/switch/Horizon/resources"
    env = {
        "HORIZON_HOME": f"{home}/run-home", "HORIZON_LAUNCHER_HOME": f"{home}/launcher-home",
        "XDG_DATA_HOME": f"{home}/xdg-data", "XDG_CONFIG_HOME": f"{home}/xdg-config",
        "HORIZON_LAUNCHER_NO_SELF_UPDATE": "1", "HORIZON_NO_AUDIO": "1",
        "HORIZON_STARTUP_TRACE": f"{home}/startup-trace.jsonl", "HORIZON_PROFILE": f"{home}/perf",
        "HORIZON_TICK_SCRIPT": f"{home}/route.json", "HORIZON_ATLAS_BENCH": WORLD,
    }
    if smoke:
        env["HORIZON_NX_SKIP_ROMFS"] = "1"
    for key, xyz in POINTS.items():
        env[f"HORIZON_NX_TP_{key}"] = WORLD + " " + " ".join(map(str, xyz))
    args = (f"--game-dir bench --resources {resources} --name AtlasBench --world {WORLD}"
            f" --creative --render-distance {distance} --world-frames 24000 --timeout-seconds 600 --smoke-report {home}/report.json")
    scenario = route(smoke, variant != "A")
    files = {"args.txt": args + "\n", "client.txt": "\n", "route.json": json.dumps(scenario, indent=2),
             "env.txt": "".join(f"{k}={v}\n" for k, v in env.items())}
    for filename, content in files.items():
        with (folder / filename).open("x") as f:
            f.write(content)
    shutil.copytree(city, game / "saves" / WORLD)
    binary = bytearray(nro.read_bytes())
    aset, = struct.unpack_from("<I", binary, 24)
    offset, = struct.unpack_from("<Q", binary, aset + 24)
    for language in range(16):
        start = aset + offset + 0x300 * language
        binary[start:start + 512] = b"Horizon 0.3.6M - Atlas Bench".ljust(512, b"\0")
    with (folder / "horizon.nro").open("xb") as f:
        f.write(binary)
    metadata = {"variant": variant, "release": release, "original": original, "smoke": smoke,
                "sha256": {str(p.relative_to(folder)): digest(p) for p in
                           [folder / "horizon.nro", *mods.glob("*.hmod"), game / "options.txt", game / "horizon-mods.txt",
                            game / "horizon-wasm-std.wasm", *mods.glob(".horizon-mod-data/world_atlas/*"),
                            *(folder / name for name in files)]}}
    with (folder / "bench.json").open("x") as f:
        json.dump(metadata, f, indent=2)


def paired_delta(a, b):
    """Conservative sign check for three paired repetitions, in the input units."""
    if len(a) != 3 or len(b) != 3:
        return None
    differences = [y - x for x, y in zip(a, b)]
    if min(differences) <= 0 <= max(differences):
        return None
    median = statistics.median(differences)
    return median if max(differences) - min(differences) <= abs(median) else None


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
    starts, uploads, state, queue, view = {}, {}, [], [], []
    last_upload = None
    excluded = 0
    for us, event, data in rows:
        if event == "frame":
            wall, cpu, gpu, hud, skip = map(float, data)
            if skip:
                excluded += 1
            else:
                frames.append((wall, cpu, gpu, hud))
        elif event == "hook":
            hook, duration, fuel, memory, status = data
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
            elif p[0] == 7:
                for key, count in zip(("visible", "fill", "sprite", "icons"), p[1:5]):
                    radar[key] += count
            elif p[0] == 8:
                key = ("minimap_cave" if p[7] else "minimap_surface", "preview", "detail")[p[1]]
                last_upload = dict(kind=key, nonempty=bool(p[6]), cave=bool(p[7]), zoom=f32(p[5]))
                if last_upload["nonempty"]:
                    uploads.setdefault(key, (us - rows[0][0]) / 1000)
            elif p[0] == 9:
                radar["entities_seen"] += p[1]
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
              "outcomes": outcomes, "phases_us": {k: stats(v) for k, v in phases.items()},
              "uploads_ms": uploads, "last_upload": last_upload, "storage": storage, "radar": radar,
              "hooks": {key: {"us": stats(t[0] for t in group), "fuel": stats(t[1] for t in group),
                              "peak_bytes": max(t[2] for t in group)} for key, group in hooks.items()}}
    for i, key in enumerate(("wall_ms", "cpu_ms", "gpu_ms", "hud_ms")):
        result[key] = stats(f[i] for f in frames)
    if state:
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
    if events:
        errors.add("Atlas runtime error in game log")
    return events


def analyse(lines, variant="B", log=None, *, warm=False):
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
    expected = [v[0][len(MARK):] for v in route()["steps"].values() if v[0].startswith(MARK)]
    if list(groups) != expected:
        errors.add("missing or reordered scenes")
    capture_errors = errors
    errors = set()
    if not log:
        capture_errors.add("missing companion game log")
    else:
        # A has no guest position samples. Check the same eight destinations in every run.
        prefix = "[CHAT] Teleported AtlasBench to "
        teleports = [line.partition(prefix)[2].strip() for line in log.splitlines() if prefix in line]
        targets = [(1456.5, 107, 1069.5)] + [POINTS[1], POINTS[2]] * 3 + [POINTS[1]]
        if teleports != [", ".join(f"{n:.6f}" for n in point) for point in targets]:
            capture_errors.add("teleport log mismatch")
    faults = runtime_errors(log or "", errors)
    scenes = {}
    for name, rows in groups.items():
        issues = set()
        s = scenes[name] = metrics(rows, issues)
        capture_errors.update(issues)
        if name not in ("setup", "finish"):
            if not s["hud_ms"]:
                capture_errors.add("HUD spans unavailable")
            if s["excluded"]:
                capture_errors.add(f"{name} interrupted")
        if variant == "A":
            if s["hooks"] or "pos" in s:
                errors.add("unexpected Atlas in A")
            continue
        if set(s["outcomes"]) - {"ok"}:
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
            if not upload.get("nonempty") or upload["kind"] != ("minimap_cave" if cave else "minimap_surface"):
                errors.add(f"{name} missing nonempty layer upload")
        if name == "city" and math.dist(s["pos"], (1456.5, 107, 1069.5)) > 1:
            errors.add("city teleport missed")
        full = name in ("map", "reopen", "wide", "near") or name.startswith(("east", "west"))
        if s["open"] != full:
            errors.add(f"{name} wrong screen")
        if full:
            zoom = .125 if name.startswith(("wide", "east", "west")) else 1.
            if s["zoom"] != zoom:
                errors.add(f"{name} wrong zoom")
            if name.startswith(("east", "west")):
                cx = 2561.5 if name.startswith("east") else 1537.5
                if abs(s["center"][0] - cx) > 1:
                    errors.add(f"{name} pan missed")
            elif (s["texture"] != 2 or not s["covers"] or not upload.get("nonempty")
                  or upload["kind"] not in ("preview", "detail") or upload["zoom"] != zoom
                  or upload["cave"] or s["image_cave"]):
                errors.add(f"{name} incomplete texture")
    if variant != "A":
        if any(set(s["outcomes"]) - {"ok"} for s in scenes.values()):
            errors.add("fault or refused hook")
        if {p for s in scenes.values() for p in s["phases_us"]} != set(PHASES.values()):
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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    prepare = commands.add_parser("stage")
    prepare.add_argument("folder", type=Path)
    prepare.add_argument("nro", type=Path)
    prepare.add_argument("member", type=Path)
    prepare.add_argument("city", type=Path)
    prepare.add_argument("--runtime", type=Path, required=True, help="Horizon/horizon-wasm-std.wasm from SD")
    prepare.add_argument("--smoke", action="store_true", help="short route on an isolated emulator SD")
    report = commands.add_parser("report")
    report.add_argument("file", type=Path)
    report.add_argument("--log", type=Path, required=True, help="matching latest.log or rotated .log.gz")
    report.add_argument("--warm", action="store_true", help="repeat entry, require region reads in B and C")
    for sub in (prepare, report):
        sub.add_argument("--variant", default="B", choices="ABC", help="A no Atlas, B no radar, C radar")
    args = parser.parse_args()
    if args.action == "stage":
        stage(args.folder, args.nro, args.member, args.city, args.variant, args.smoke, runtime=args.runtime)
    else:
        with args.file.open() as f:
            result = analyse(f, args.variant, read_log(args.log), warm=args.warm)
        print(json.dumps(result, indent=2, allow_nan=False))
        if not result["complete"]:
            raise SystemExit(1)


if __name__ == "__main__":
    main()
