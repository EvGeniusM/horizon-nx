"""Private Switch SP farm scenarios and checks shared by the Atlas capture tools."""
import math
import statistics

VERSION = 2
POSITION = (1456.5, 205, 1068.5)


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
    scene("platform", 4, 3, "chat /tp @s 1456.5 205 1068.5 180 45",
          "chat /gamerule minecraft:max_entity_cramming 0",
          "chat /fill 1444 199 1056 1468 199 1080 minecraft:glass",
          "chat /fill 1455 200 1067 1457 201 1069 minecraft:glass",
          "chat /fill 1456 200 1068 1456 201 1068 minecraft:air")
    start = scene("stock", 6, 6).start
    for i in range(100):
        x, _, z = POSITION
        if density == "sparse":
            x += 2 * (i % 10 - 5)
            z += 2 * (i // 10 - 5)
        steps[str(start + i + 1)] = [
            f"chat /summon minecraft:cow {x} 200 {z} "
            "{NoAI:1b,PersistenceRequired:1b,Invulnerable:1b,Silent:1b}"]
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
    if variant == "A":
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


def compare(runs, before, after):
    """Match one no-mod control and two B/C pairs for each repetition."""
    if len(runs) != 15 or len({r["csv"] for r in runs}) != 15 or not before or not after or before == after:
        raise ValueError("need 15 distinct captures and two distinct Atlas builds")
    first = runs[0]
    density = first["farm"]
    version = first.get("route_version", 1)
    if version not in (1, VERSION) or not first.get("clocks"):
        raise ValueError("expected a known route and measured clocks")
    indexed = {}
    for run in runs:
        if (not run["complete"] or run["smoke"] or run.get("warm") or run.get("pilot") or
                run.get("route_version", 1) != version or
                any(run[k] != first[k] for k in ("farm", "common", "clocks"))):
            raise ValueError("incomplete capture or incompatible measurement profiles")
        v, member = run["variant"], run["member"]
        indexed[run["repeat"], v, member] = run["scenes"]
        if v == "C":
            count = 1 if density == "dense" and member == after else 100
            if run["scenes"]["farm"]["peak_blips"] != count:
                raise ValueError("wrong number of radar blips for this build")
            pan = run["scenes"].get("pan", {})
            if member == after and (pan.get("radar", {}).get("visible_peak") != 0
                                    or pan.get("min_entities", 0) < 100
                                    or pan.get("min_blips") != count or pan.get("peak_blips") != count):
                raise ValueError("offscreen culling not confirmed with a populated radar")

    def series(v, member=None, scene="farm"):
        try:
            return [indexed[i, v, member][scene]["wall_ms"]["p95"] for i in range(1, 4)]
        except KeyError as exc:
            raise ValueError(f"missing matched run {exc}") from exc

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
    budgets = {"atlas_hud": 500, "scan": 500, "atlas_frame": 250}
    phases = {name: statistics.median(indexed[i, "C", after]["farm"]["phases_us"][name]["p95"]
                                      for i in range(1, 4)) for name in budgets}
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
                phase_p95_us=phases, phase_targets={k: phases[k] <= v for k, v in budgets.items()})
