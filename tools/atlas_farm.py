"""Private Switch SP farm scenarios and checks shared by the Atlas capture tools."""
import math
import re
import statistics

import ryujinx

VERSION = 2
POSITION = (1456.5, 205, 1068.5)
EMPTY = ("BASE", "M0")
ATLAS = ("B", "C")
FRAME_MODES = ("performance", "frames", "diagnostics")


def common_mods():
    return {name: sha for name, sha in ryujinx.MODS.items() if not name.startswith("world_atlas-")}


def frame_capabilities(build):
    if not {"frame_modes", "frame_evidence"}.intersection(build):
        return {}
    if (build.get("frame_modes") not in (["performance"], list(FRAME_MODES)) or type(build.get("frame_evidence")) is not int
            or build["frame_evidence"] != 1 or build.get("capture_log") is not True
            or type(build.get("frame_route_version")) is not int or build["frame_route_version"] != 3):
        raise ValueError("Invalid frame capabilities")
    return {"frame_modes": build["frame_modes"], "frame_evidence": 1}


def build_info(build, variant, revision, original):
    """Only the Switch mod feature may differ between the two controls."""
    if build is None and variant not in EMPTY:
        return None  # Pre-existing A/B/C releases have no build.json.
    features = build.get("features") if isinstance(build, dict) else None
    if (not isinstance(features, list) or not all(isinstance(s, str) for s in features)
            or ("switch-mods" in features) != (variant != "BASE")
            or build.get("revision") != revision or build.get("sha256") != original
            or not isinstance(build.get("inputs"), dict) or not build["inputs"]
            or not all(isinstance(s, str) and re.fullmatch("[0-9a-f]{64}", s)
                       for s in [original, *build["inputs"].values()])):
        raise ValueError(f"{variant} requires a matching build.json")
    keys = ("features", "revision", "sha256", "inputs", "capture_log", "frame_route_version")
    capabilities = frame_capabilities(build)
    if capabilities and (variant == "BASE" or "deko3d" not in features):
        raise ValueError("Frame evidence requires a deko3d M build")
    return {key: build[key] for key in keys if key in build} | capabilities


def camera(steps, ticks, *, city):
    """Absolute look angles at 20 Hz. Keep yaw continuous through the north crossing."""
    for i, tick in enumerate(ticks):
        angle = math.pi * i / (len(ticks) - 1)
        if city:
            yaw = 180 + 180 * (1 - math.cos(angle))
            pitch = 10 + 16 * math.sin(2 * angle)
        else:
            yaw = 180 + 70 * math.sin(2 * angle)
            pitch = 45 + 38 * math.sin(angle) ** 2
        steps.setdefault(str(tick), []).append(f"look {yaw:.3f} {pitch:.3f}")


PLATFORM = (
    "chat /tp @s 1456.5 205 1068.5 180 45",
    "chat /gamerule minecraft:max_entity_cramming 0",
    "chat /fill 1444 199 1056 1468 199 1080 minecraft:glass",
    "chat /fill 1455 200 1067 1457 201 1069 minecraft:glass",
    "chat /fill 1456 200 1068 1456 201 1068 minecraft:air")


def summons(density):
    for i in range(100):
        x, _, z = POSITION
        if density == "sparse":
            x += 2 * (i % 10 - 5)
            z += 2 * (i // 10 - 5)
        yield (
            f"chat /summon minecraft:cow {x} 200 {z} "
            "{NoAI:1b,PersistenceRequired:1b,Invulnerable:1b,Silent:1b}")


def idle_route(capture: str, smoke: bool) -> dict:
    """Each action waits for server acknowledgement before advancing."""
    actions = ["chat /gamemode spectator", *PLATFORM, *summons("dense"), f"chat /profiler mark farm_{capture}"]
    return {"name": "atlas-farm-dense-v3" + ("-smoke" if smoke else ""), "ticks": len(actions) - 1,
            "steps": {str(i): [action] for i, action in enumerate(actions)}}


def schedule(scene, steps, density, version):
    """Raise the platform above the city's radar volume. Constrain the centre cow
    in both layouts so that the same geometry also holds a crowded cell."""
    if version not in (1, VERSION):
        raise ValueError("unknown farm route version")
    if density not in ("dense", "sparse"):
        raise ValueError("unknown farm layout")
    scene("surface1", 10, 10 if version >= 2 else 4, "start", "chat 1")
    scene("cave1", 10, 10 if version >= 2 else 4, "chat 2")
    scene("city", 8, 8 if version >= 2 else 4, "chat /tp @s 1456.5 107 1069.5 180 10")
    if version >= 2:
        camera(steps, scene("city_look", 12, 4), city=True)
    scene("platform", 4, 3, *PLATFORM)
    start = scene("stock", 6, 6).start
    for i, action in enumerate(summons(density)):
        steps[str(start + i + 1)] = [action]
    scene("warmup", 15, 5)
    # Leave margin for the frame between two scene markers at 20 client ticks/s.
    scene("farm", 62, 6)
    if version >= 2:
        camera(steps, scene("farm_look", 12, 4), city=False)
    scene("map", 8, 4, "open")
    scene("pan", 5, 3, "east")
    scene("exit", 4, 2, "close")
    scene("finish", 1, 1)


def validate(scenes, variant, density, log, smoke, errors, version):
    if version >= 2:
        if "Horizon: replay: look " in log:
            errors.add("camera command rejected")
        for name in ("city_look", "farm_look"):
            if not smoke and scenes.get(name, {}).get("active_ms", 0) < 10_000:
                errors.add(f"{name} shorter than 10 active seconds")
    summons = sum("[CHAT] Summoned new Cow" in line for line in log.splitlines())
    if summons != 100:
        errors.add(f"expected 100 successful cow summons, got {summons}")
    farm = scenes.get("farm", {})
    if not smoke and farm.get("active_ms", 0) < 60_000:
        errors.add("farm shorter than 60 active seconds")
    if variant not in ATLAS:
        return
    if math.dist(farm.get("pos", (0, 0, 0)), POSITION) > 1:
        errors.add("farm teleport missed")
    if farm.get("storage", {}).get("blocked_peak") is None:
        errors.add("missing reservation telemetry")
    if not {"scan", "radar.tick", "draw_blips", "atlas_hud", "atlas_frame"} <= farm.get("phases_us", {}).keys():
        errors.add("incomplete farm phases")
    if any(hook["traffic"] is None for hook in farm.get("hooks", {}).values()):
        errors.add("missing host traffic")
    samples = {"farm": farm}
    if version >= 2:
        moving = scenes.get("farm_look", {})
        if math.dist(moving.get("pos", (0, 0, 0)), POSITION) > 1:
            errors.add("farm camera moved off platform")
        samples["farm_look"] = moving
    if variant == "B":
        if any(s.get("radar_calls") or s.get("peak_blips") for s in samples.values()):
            errors.add("radar active in B")
        return
    expected = (1, 100) if density == "dense" else (100,)
    if farm.get("peak_blips") not in expected or any(
            s.get("min_blips") != farm.get("peak_blips") or s.get("peak_blips") != farm.get("peak_blips")
            or s.get("min_entities", 0) < 100 for s in samples.values()):
        errors.add("unstable farm population")
    for name in (*samples, "map"):
        if scenes.get(name, {}).get("radar", {}).get("visible_peak") != farm.get("peak_blips"):
            errors.add(f"{name} missing expected blips")


def paired_delta(a, b):
    """Conservative sign check for three paired repetitions, in the input units."""
    if len(a) != 3 or len(b) != 3:
        return None
    differences = [y - x for x, y in zip(a, b)]
    if min(differences) <= 0 <= max(differences):
        return None
    median = statistics.median(differences)
    return median if max(differences) - min(differences) <= abs(median) else None


def check_controls(runs):
    """Hold the prepared NRO fixed within each channel and all other inputs across channels."""
    by_variant = {r["variant"]: r for r in runs}
    if set(by_variant) != {*EMPTY, "A"}:
        raise ValueError("expected BASE, M0 and A controls")
    base, m0 = by_variant["BASE"], by_variant["M0"]
    reference = build_info(m0.get("build"), "M0", m0["revision"], m0.get("original"))
    packages = {"bench/horizon-mods/" + n: sha for n, sha in common_mods().items()}
    common = m0["common"]
    required = {"args.txt", "env.txt", "client.txt", "horizon.nro", "world",
                "bench/options.txt", "bench/horizon-wasm-std.wasm"}
    if not required <= common.keys():
        raise ValueError("missing common control inputs")
    if any(k.startswith("bench/horizon-mods/") for k in common):
        raise ValueError("expected an empty M0 profile")
    if (base.get("original") == m0["original"] or
            base["common"].get("horizon.nro") == common["horizon.nro"]):
        raise ValueError("BASE and M0 require distinct binaries")
    for run in runs:
        variant = run["variant"]
        expected = base if variant == "BASE" else m0
        build = build_info(run.get("build"), variant, run["revision"], run.get("original"))
        if build and (build["inputs"] != reference["inputs"] or
                      set(build["features"]) | {"switch-mods"} != set(reference["features"])):
            raise ValueError("incompatible build flags or inputs")
        hashes = {**common, "horizon.nro": expected["common"]["horizon.nro"]}
        if variant == "A":
            hashes.update(packages)
        if run.get("original") != expected.get("original") or run["common"] != hashes:
            raise ValueError("incompatible control profiles")


def compare_three(series, variants, member, version):
    """Compute each difference inside a matched repetition, including for noisy samples."""
    scenes = {}
    windows = ("farm", "city", "city_look", "farm_look") if version >= 2 else ("farm", "city")
    for scene in windows:
        samples = {v: series(v, member if v in ATLAS else None, scene) for v in variants}
        result = scenes[scene] = {"frame_p95_ms": {v: statistics.median(x) for v, x in samples.items()}}
        a, b, c = variants
        for start, end in ((a, b), (b, c), (a, c)):
            x, y = samples[start], samples[end]
            pairs = [j - i for i, j in zip(x, y)]
            result[f"{end}-{start}"] = dict(pairs_ms=pairs, median_ms=statistics.median(pairs),
                                             inconclusive=paired_delta(x, y) is None)
    return scenes


def compare(runs, before=None, after=None, *, single=None, controls=False):
    """Match three repetitions of one build, three controls, or two Atlas builds."""
    if any(run.get("route_version") == 3 for run in runs):
        raise ValueError("compare does not support frame route v3")
    if single or controls:
        if before or after or (single and controls):
            raise ValueError("choose a single comparison mode")
        size = 9
    else:
        if not before or not after or before == after:
            raise ValueError("need two distinct Atlas builds")
        size = 15
    if len(runs) != size or len({r["csv"] for r in runs}) != size:
        raise ValueError(f"need {size} distinct captures")
    logs = [run.get("game_log") for run in runs]
    if any(logs) and (not all(logs) or len(set(logs)) != size):
        raise ValueError("missing or reused game log")
    if size == 9 or any("capture" in r for r in runs):
        if not all(r.get("capture") for r in runs) or len({r["capture"] for r in runs}) != size:
            raise ValueError("missing or reused capture identifier")
    first = runs[0]
    density = first["farm"]
    version = first.get("route_version", 1)
    clocks = first.get("clocks")
    if (version not in (1, VERSION) or density not in ("dense", "sparse") or not clocks
            or len(clocks) != 3 or not all(math.isfinite(x) and x > 0 for x in clocks)):
        raise ValueError("expected a known route and measured clocks")
    if controls:
        check_controls(runs)
    indexed = {}
    for run in runs:
        if (not run["complete"] or run.get("errors") or run["smoke"] or run.get("warm") or run.get("pilot") or
                run.get("route_version", 1) != version or run.get("revision") != first.get("revision") or
                run["farm"] != density or run["clocks"] != clocks or
                (not controls and any(run.get(k) != first.get(k) for k in ("common", "original", "build")))):
            raise ValueError("incomplete capture or incompatible measurement profiles")
        v, member = run["variant"], run["member"]
        indexed[run["repeat"], v, member] = run["scenes"]
        if v == "C":
            grouped = member == (single or after)
            count = 1 if density == "dense" and grouped else 100
            if run["scenes"]["farm"]["peak_blips"] != count:
                raise ValueError("wrong number of radar blips for this build")
            pan = run["scenes"].get("pan", {})
            if grouped and (pan.get("radar", {}).get("visible_peak") != 0
                            or pan.get("min_entities", 0) < 100
                            or pan.get("min_blips") != count or pan.get("peak_blips") != count):
                raise ValueError("offscreen culling not confirmed with a populated radar")

    def series(v, member=None, scene="farm"):
        try:
            values = [indexed[i, v, member][scene]["wall_ms"]["p95"] for i in range(1, 4)]
        except KeyError as exc:
            raise ValueError(f"missing matched run {exc}") from exc
        if not all(math.isfinite(x) and x > 0 for x in values):
            raise ValueError("expected positive frame times")
        return values

    def phase_budgets(member):
        budgets = {"atlas_hud": 500, "scan": 500, "atlas_frame": 250}
        phases = {name: statistics.median(indexed[i, "C", member]["farm"]["phases_us"][name]["p95"]
                                          for i in range(1, 4)) for name in budgets}
        return dict(phase_p95_us=phases, phase_targets={k: phases[k] <= v for k, v in budgets.items()})

    if size == 9:
        variants = (*EMPTY, "A") if controls else ("A", "B", "C")
        scenes = compare_three(series, variants, single, version)
        result = dict(farm=density, clocks=clocks, revision=first["revision"], route_version=version,
                      scenes=scenes)
        if single:
            delta = scenes["farm"]["C-A"]
            pairs = delta["pairs_ms"]
            uncertain = delta["inconclusive"] or min(pairs) <= 1.5 < max(pairs)
            result.update(single=single, atlas_target=None if uncertain else delta["median_ms"] <= 1.5,
                          **phase_budgets(single))
        return result

    a, b0, c0 = series("A"), series("B", before), series("C", before)
    b1, c1 = series("B", after), series("C", after)
    baseline = paired_delta(b0, c0)
    old = [c - b for c, b in zip(c0, b0)]
    new = [c - b for c, b in zip(c1, b1)]
    atlas = [c - base for c, base in zip(c1, a)]
    sparse_pct = [100 * (y / x - 1) for x, y in zip(c0, c1)]
    if density == "dense":
        target = None
        if baseline is not None and baseline > 0:
            # Treat a spread across the threshold as inconclusive too.
            if max(new) <= baseline / 2:
                target = True
            elif min(new) > baseline / 2:
                target = False
    else:
        target = statistics.median(sparse_pct) <= 5
    camera_costs = {}
    if version >= 2:
        for scene in ("city_look", "farm_look"):
            control = series("A", scene=scene)
            b = series("B", after, scene)
            c = series("C", after, scene)
            camera_costs[scene] = dict(frame_p95_ms=statistics.median(c),
                                       after_radar_ms=statistics.median(y - x for x, y in zip(b, c)),
                                       atlas_delta_ms=statistics.median(y - x for x, y in zip(control, c)))
    return dict(farm=density, clocks=first["clocks"], before=before, after=after,
                route_version=version, camera=camera_costs,
                before_radar_ms=statistics.median(old), after_radar_ms=statistics.median(new),
                radar_pairs_ms=[old, new], radar_target=target, frame_change_pct=statistics.median(sparse_pct),
                atlas_delta_ms=statistics.median(atlas), atlas_target=statistics.median(atlas) <= 1.5,
                **phase_budgets(after))
