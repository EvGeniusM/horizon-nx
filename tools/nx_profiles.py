"""Prepare and verify private PC copies. Paths are relative to HORIZON_BENCH_ROOT."""

import argparse
from contextlib import contextmanager
import hashlib
from itertools import groupby
import json
import os
from pathlib import Path
import re
import shutil
import stat

import atlas_bench
import atlas_farm


WORLD = f"bench/saves/{atlas_bench.WORLD}/"
VARIANTS = (*atlas_farm.EMPTY, "A", *atlas_farm.ATLAS)


# Resolve every component via a directory descriptor, including on writes after
# verification. A symlink inserted between the two passes must never be followed.
@contextmanager
def directory(path, create=False):
    flags = os.O_DIRECTORY | os.O_NOFOLLOW
    fd = os.open(path.anchor, flags)
    try:
        for part in path.parts[1:]:
            try:
                child = os.open(part, flags, dir_fd=fd)
            except FileNotFoundError:
                if not create:
                    raise
                os.mkdir(part, dir_fd=fd)
                child = os.open(part, flags, dir_fd=fd)
            os.close(fd)
            fd = child
        yield fd
    finally:
        os.close(fd)


def file_at(parent, path, mode="rb"):
    def opener(name, flags):
        return os.open(name, flags | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)

    stream = open(path.name, mode, opener=opener)
    if not stat.S_ISREG(os.fstat(stream.fileno()).st_mode):
        stream.close()
        raise ValueError(f"Not a regular file: {path}")
    return stream


def local_file(path, mode="rb"):
    with directory(path.parent, create=mode == "xb") as parent:
        return file_at(parent, path, mode)


def write(path, data):
    with local_file(path, "xb") as stream:
        stream.write(data)


def encode(data):
    return json.dumps(data, indent=2).encode()


def inventory(folder):
    files, dirs = {}, []

    def fail(error):
        raise error

    with directory(folder) as root:
        for base, children, names, fd in os.fwalk(".", dir_fd=root, onerror=fail):
            for name in children:
                if not stat.S_ISDIR(os.stat(name, dir_fd=fd, follow_symlinks=False).st_mode):
                    raise ValueError(f"Unsafe directory: {base}/{name}")
                dirs.append(str(Path(base) / name) + "/")
            for name in names:
                relative = str(Path(base) / name)
                with file_at(fd, folder / relative) as stream:
                    files[relative] = {"size": os.fstat(stream.fileno()).st_size,
                                       "sha256": hashlib.file_digest(stream, "sha256").hexdigest()}
    return {"files": dict(sorted(files.items())), "dirs": sorted(dirs)}


def differences(expected, actual):
    left, right = expected["files"], actual["files"]
    want = set(left) | set(expected["dirs"])
    have = set(right) | set(actual["dirs"])
    return {"missing": sorted(want - have), "extra": sorted(have - want),
            "changed": sorted(name for name in left.keys() & right.keys() if left[name] != right[name])}


def transfer(source, target, missing, replacements=None):
    def destination(name):
        path = target / name
        return path if name.endswith("/") else path.parent

    copied = []
    ordered = sorted(missing, key=lambda n: (n.lower().endswith(".nro"), n))
    # Reuse the open directory only for consecutive entries, keeping NROs last.
    for folder, entries in groupby(ordered, destination):
        with directory(folder, create=True) as parent:
            for name in entries:
                if name.endswith("/"):
                    continue
                if replacements and name in replacements:
                    with file_at(parent, target / name, "xb") as dst:
                        dst.write(replacements[name])
                else:
                    with local_file(source / name) as src, file_at(parent, target / name, "xb") as dst:
                        shutil.copyfileobj(src, dst)
                copied.append(name)
    return copied


def manifest(source, output):
    data = inventory(source)
    write(output, encode(data))
    return 0, {"manifest": str(output), "files": len(data["files"])}


def check(manifest, copy, source=None):
    with local_file(manifest) as stream:
        expected = json.load(stream)
    files, dirs = expected["files"], expected["dirs"]
    if (not isinstance(files, dict) or any(name.endswith("/") for name in files)
            or not isinstance(dirs, list) or not all(isinstance(d, str) and d.endswith("/") for d in dirs)):
        raise ValueError("Invalid manifest entries")
    if source:
        # Never pass unchecked manifest entries to the filesystem.
        actual = inventory(source)
        if expected != actual:
            return 1, {"source": differences(expected, actual)}
    diff = differences(expected, inventory(copy))
    if not source or diff["changed"] or diff["extra"]:
        return int(any(diff.values())), diff
    copied = transfer(source, copy, diff["missing"])
    diff = differences(expected, inventory(copy))
    return int(any(diff.values())), {**diff, "copied": copied}


def scenario(meta):
    return encode(atlas_bench.route_for_manifest(meta))


def verified_inputs(source, files, *, profile=None):
    """Match staged inputs or the archived bench and route against a profile inventory."""
    with local_file(source / "bench.json") as stream:
        data = stream.read()
    if hashlib.sha256(data).hexdigest() != files["bench.json"]["sha256"]:
        raise ValueError("Archived bench.json differs from the profile")
    meta = json.loads(data, object_pairs_hook=atlas_bench.object_fields)
    # Match the Path ordering and JSON encoding used by atlas_bench.stage.
    world = [(p.removeprefix(WORLD), files[p]["sha256"])
             for p in sorted(files, key=Path) if p.startswith(WORLD)]
    actual = {p: item["sha256"] for p, item in files.items()
              if not p.startswith(WORLD) and p != "bench.json"}
    if actual != meta["sha256"] or "horizon.nro" not in actual or WORLD + "level.dat" not in files:
        raise ValueError("Template does not match the staged files in bench.json")
    variant, farm = meta["variant"], meta.get("farm")
    if variant not in VARIANTS or not isinstance(meta["smoke"], bool):
        raise ValueError("Invalid staged variant or smoke flag")

    build = meta.get("build")
    if (meta.get("route_version") != 3 and isinstance(build, dict)
            and {"frame_modes", "frame_evidence"}.intersection(build)):
        atlas_farm.build_info(build, variant, meta["release"]["revision"], meta["original"])
    if meta.get("route_version") == 3:
        farm_capture(meta)
        if variant in atlas_farm.ATLAS:
            path = (profile or source) / "bench/horizon-mods" / atlas_bench.atlas_filename()
            with local_file(path) as member:
                atlas_bench.check_member(member)
        if "frame_requirements" in meta:
            packages = atlas_bench.frame_packages(variant)
            for item in meta["frame_requirements"]["components"]:
                mod = item["id"]
                with local_file((profile or source) / "bench/horizon-mods" / packages[mod]) as stream:
                    if atlas_bench.frame_version(stream, mod) != item["version"]:
                        raise ValueError(f"Unexpected package version for {mod}")
    route = scenario(meta)
    with local_file(source / "route.json") as stream:
        if stream.read(len(route) + 1) != route or hashlib.sha256(route).hexdigest() != actual["route.json"]:
            raise ValueError("Staged route does not match bench.json")
    if farm:
        if not str(meta["capture"]).startswith(f"{farm}_{variant}_"):
            raise ValueError("Staged capture does not match farm and variant")
        if hashlib.sha256(json.dumps(world).encode()).hexdigest() != meta["world_sha256"]:
            raise ValueError("Template save does not match world_sha256")
    return meta, route


def new(template, run):
    expected = inventory(template)
    files = expected["files"]
    meta, route = verified_inputs(template, files)
    variant, farm = meta["variant"], meta.get("farm")
    if farm:
        capture = atlas_bench.capture_id(farm, variant)
        if meta.get("route_version") == 3 and capture == meta["capture"]:
            raise ValueError("Frame route v3 requires a fresh capture identifier")
        meta["capture"] = capture
        route = scenario(meta)
        meta["sha256"]["route.json"] = hashlib.sha256(route).hexdigest()

    with directory(run.parent, create=True) as parent:
        os.mkdir(run.name, dir_fd=parent)
    profile = run / atlas_bench.FOLDER
    inputs = {"bench.json": encode(meta), "route.json": route}
    for name, data in inputs.items():
        write(run / name, data)
        files[name] = {"size": len(data), "sha256": hashlib.sha256(data).hexdigest()}
    transfer(template, profile, [*expected["dirs"], *files], inputs)
    if inventory(profile) != expected:
        raise ValueError("Fresh profile differs from the verified inputs")
    write(run / "manifest.json", encode(expected))
    return 0, {"profile": str(profile), "variant": variant, "capture": meta.get("capture")}


def farm_capture(meta):
    if meta.get("route_version") == 3:
        return atlas_bench.validate_manifest(meta)["capture"]
    if {"scenario", "mode", "probes", "frame_requirements", "frame_detail"}.intersection(meta):
        raise ValueError("Frame fields require route v3")
    farm, variant, capture = meta["farm"], meta["variant"], meta["capture"]
    if (farm not in ("dense", "sparse") or variant not in VARIANTS
            or meta.get("smoke") is not False or meta.get("route_version") != 2):
        raise ValueError("Expected a non-smoke dense or sparse farm v2 run")
    # capture_id truncates the UUID for sparse_BASE to fit the recorder.
    prefix = f"{farm}_{variant}_"
    length = min(32, 43 - len(prefix))
    if not isinstance(capture, str) or not re.fullmatch(prefix + f"[0-9a-f]{{{length}}}", capture):
        raise ValueError("Invalid farm capture identifier")
    return capture


def verify_switch_paths(files, dirs):
    required = {"bench.json", "route.json", "args.txt", "env.txt", "client.txt", "horizon.nro",
                "bench/options.txt", "bench/horizon-mods.txt", "bench/horizon-wasm-std.wasm"}
    folders = {"bench/", "bench/saves/", "bench/horizon-mods/", "perf/"}
    if not required.issubset(files) or not folders.issubset(dirs):
        raise ValueError("Incomplete Switch benchmark profile")
    seen = set()
    for name in [*files, *dirs]:
        if name not in required and name not in folders and not name.startswith((WORLD, "bench/horizon-mods/")):
            raise ValueError(f"Unexpected benchmark entry: {name}")
        # A file and a directory with names differing only in case collide on the SD card.
        path = name.removesuffix("/")
        if len(path) > 512 or path.lower() in seen or any(
                part.endswith(".") or not re.fullmatch(r"[a-zA-Z0-9._+-]+", part)
                for part in path.split("/")):
            raise ValueError(f"Ambiguous or unsupported Switch path: {name}")
        seen.add(path.lower())


def write_verified_file(profile, name, entry, target):
    digest = hashlib.sha256()
    with local_file(profile / name) as source:
        while block := source.read(1024 * 1024):
            digest.update(block)
            target.write(block)
    if digest.hexdigest() != entry["sha256"]:
        raise ValueError(f"File changed while packing: {name}")


def archive(run, output, previous=None, *, reusable=False):
    profile = run / atlas_bench.FOLDER
    with local_file(run / "manifest.json") as stream:
        expected = json.load(stream)
    actual = inventory(profile)
    if actual != expected:
        raise ValueError("Profile differs from its original manifest.json")
    files, dirs = actual["files"], actual["dirs"]
    meta, _ = verified_inputs(run, files, profile=profile)
    capture = farm_capture(meta)
    verify_switch_paths(files, dirs)

    prior = "reusable" if reusable else None
    if previous is not None:
        with local_file(previous / "bench.json") as stream:
            old = json.load(stream)
        if 3 in (meta.get("route_version"), old.get("route_version")):
            raise ValueError("Frame route v3 requires a reusable profile")
        prior = farm_capture(old)
        if prior == capture or old["world_sha256"] != meta["world_sha256"]:
            raise ValueError("Expected a different previous capture of the same world")

    def include(name):
        return name != "horizon.nro" and name.startswith(WORLD) == (prior is None)

    entries = {name: item for name, item in files.items() if include(name)}
    index = {"world_sha256": meta["world_sha256"], "previous": prior,
             "files": entries, "dirs": [name for name in dirs if include(name)]}
    header = json.dumps(index, separators=(",", ":")).encode("ascii")
    if len(header) > 1024 * 1024:
        raise ValueError("Benchmark archive header exceeds 1 MiB")
    if reusable:
        with directory(output.parent, create=True) as parent:
            os.mkdir(output.name, dir_fd=parent)
    archive_path = output / "profile.hzb" if reusable else output
    with local_file(archive_path, "xb") as target:
        target.write(b"NXBENCH1" + len(header).to_bytes(4, "little") + hashlib.sha256(header).digest())
        target.write(header)
        for name in sorted(entries):
            write_verified_file(profile, name, entries[name], target)
    if reusable:
        # Keep the executable last so a partial copy cannot be launched.
        for name in ("args.txt", "env.txt", "client.txt", "horizon.nro"):
            with local_file(output / name, "xb") as target:
                write_verified_file(profile, name, files[name], target)
    return 0, {"archive": str(archive_path), "files": len(entries), "world_sha256": meta["world_sha256"],
               "capture": capture, "previous": prior}


def execute(action, **paths):
    root = Path(os.environ["HORIZON_BENCH_ROOT"])
    repo = Path(__file__).resolve().parents[1]
    if (not root.is_absolute() or root.resolve(strict=True) != root or not root.is_dir()
            or root.is_relative_to(repo) or repo.is_relative_to(root)):
        raise ValueError("HORIZON_BENCH_ROOT must be a private directory outside the checkout")
    for key, path in paths.items():
        if path.is_absolute() or not path.parts or ".." in path.parts:
            raise ValueError(f"Expected a relative path under HORIZON_BENCH_ROOT: {path}")
        paths[key] = root / path
    for key, path in paths.items():
        if any(path.is_relative_to(other) for name, other in paths.items() if key != name):
            raise ValueError("Inputs and outputs must not overlap")
    if action == "new":
        return new(**paths)
    if action in ("seed", "request", "reusable"):
        return archive(**paths, reusable=action == "reusable")
    if action == "manifest":
        return manifest(**paths)
    return check(**paths)


def main():
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    for action, paths, help_text in (
        ("new", "template run", "clone a staged profile into a fresh run directory"),
        ("seed", "run output", "pack a pristine farm world for Switch"),
        ("reusable", "run output", "prepare a reusable Switch benchmark launcher directory"),
        ("request", "run previous output", "pack the next farm profile for Switch"),
        ("manifest", "source output", "save a complete inventory outside the source"),
        ("verify", "manifest copy", "compare a local copy with a saved inventory"),
        ("resume", "manifest source copy", "fill missing files in a partial local copy"),
    ):
        command = commands.add_parser(action, help=help_text)
        for name in paths.split():
            command.add_argument(name, type=Path)
    args = vars(parser.parse_args())
    action = args.pop("action")
    try:
        status, result = execute(action, **args)
    except (OSError, ValueError, KeyError, TypeError) as error:
        parser.error(str(error))
    print(json.dumps(result, indent=2))
    return status


if __name__ == "__main__":
    raise SystemExit(main())
