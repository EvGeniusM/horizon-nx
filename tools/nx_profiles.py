"""Prepare and verify private PC copies. Paths are relative to HORIZON_BENCH_ROOT."""

import argparse
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import shutil
import stat

import atlas_bench
import atlas_farm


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


def local_file(path, mode="rb"):
    with directory(path.parent, create=mode == "xb") as parent:
        def opener(name, flags):
            return os.open(name, flags | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)

        stream = open(path.name, mode, opener=opener)
        if not stat.S_ISREG(os.fstat(stream.fileno()).st_mode):
            stream.close()
            raise ValueError(f"Not a regular file: {path}")
        return stream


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
                with local_file(folder / relative) as stream:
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
    copied = []
    for name in sorted(missing, key=lambda n: (n.lower().endswith(".nro"), n)):
        if name.endswith("/"):
            with directory(target / name, create=True):
                pass
            continue
        if replacements and name in replacements:
            write(target / name, replacements[name])
        else:
            with local_file(source / name) as src, local_file(target / name, "xb") as dst:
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


def new(template, run):
    expected = inventory(template)
    files = expected["files"]
    with local_file(template / "bench.json") as stream:
        meta = json.load(stream)
    prefix = f"bench/saves/{atlas_bench.WORLD}/"
    # Match the Path ordering and JSON encoding used by atlas_bench.stage.
    world = [(p.removeprefix(prefix), files[p]["sha256"])
             for p in sorted(files, key=Path) if p.startswith(prefix)]
    actual = {p: item["sha256"] for p, item in files.items()
              if not p.startswith(prefix) and p != "bench.json"}
    if actual != meta["sha256"] or "horizon.nro" not in actual or prefix + "level.dat" not in files:
        raise ValueError("Template does not match the staged files in bench.json")
    variant, farm = meta["variant"], meta.get("farm")
    if variant not in (*atlas_farm.EMPTY, "A", *atlas_farm.ATLAS) or not isinstance(meta["smoke"], bool):
        raise ValueError("Invalid staged variant or smoke flag")

    def scenario():
        return encode(atlas_bench.route(meta["smoke"], variant in atlas_farm.ATLAS, farm=farm,
                                        capture=meta.get("capture"), route_version=meta.get("route_version", 1)))

    route = scenario()
    if hashlib.sha256(route).hexdigest() != actual["route.json"]:
        raise ValueError("Staged route does not match bench.json")
    if farm:
        if not str(meta["capture"]).startswith(f"{farm}_{variant}_"):
            raise ValueError("Staged capture does not match farm and variant")
        if hashlib.sha256(json.dumps(world).encode()).hexdigest() != meta["world_sha256"]:
            raise ValueError("Template save does not match world_sha256")
        meta["capture"] = atlas_bench.capture_id(farm, variant)
        route = scenario()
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
    if action == "manifest":
        return manifest(**paths)
    return check(**paths)


def main():
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    for action, paths, help_text in (
        ("new", "template run", "clone a staged profile into a fresh run directory"),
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
