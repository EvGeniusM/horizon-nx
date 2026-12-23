"""Reproducible, isolated Switch builds. Nothing in the checkout is overwritten."""
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import tomllib

import atlas_farm
import ryujinx


def digest(path):
    if path.is_file():
        with path.open("rb") as stream:
            return hashlib.file_digest(stream, "sha256").hexdigest()
    if not path.is_dir():
        raise FileNotFoundError(path)
    tree = hashlib.sha256()
    for item in sorted(path.rglob("*")):
        if item.relative_to(path).parts[0] == ".git":
            continue
        if item.is_symlink():
            raise ValueError(f"Unexpected symlink in build inputs: {item}")
        if item.is_file():
            tree.update(item.relative_to(path).as_posix().encode() + b"\0" + bytes.fromhex(digest(item)))
    return tree.hexdigest()


@contextmanager
def archive(repo, revision, cache):
    with tempfile.TemporaryDirectory(dir=cache, prefix="nx-") as work:
        with subprocess.Popen(["git", "archive", "--format=tar", revision], stdout=subprocess.PIPE,
                              cwd=repo) as export:
            # All revisions share /src/horizon inside Docker. Old commit dates
            # would let Cargo reuse newer artifacts from a different revision.
            subprocess.run(["tar", "-mxf", "-", "-C", work], stdin=export.stdout, check=True)
            if export.wait():
                raise ValueError(f"Could not export {revision}")
        yield Path(work)


def variant(repo, channel):
    script = (repo / "packaging/switch/build-m.sh").read_text()
    version = re.search(r"^HORIZON_SWITCH_VERSION=(\S+)$", script, re.M)
    flags = re.search(r"^HX_FEATURES=([a-z0-9,-]+)$", script, re.M)
    if not version or not flags or not version[1].endswith("M"):
        raise ValueError("Cannot determine Switch version and features from build-m.sh")
    features = flags[1].split(",") + ["deko3d"]
    if channel == "BASE":
        features.remove("switch-mods")
        return version[1][:-1], features
    return version[1], features


def sources(repo, build, deko):
    kit = build / "switch-toolchain"
    metadata = tomllib.loads((repo / "Cargo.toml").read_text())["workspace"].get("metadata", {})
    switch = metadata.get("switch", {})  # Older revisions use the original layout.
    if switch.get("vendored"):
        packaging = repo / "packaging/switch"
        cache = Path(os.environ.get("XDG_CACHE_HOME") or Path.home() / ".cache")
        bevy = Path(os.environ.get("HX_BEVY_HORIZON") or cache / "horizon-switch/bevy-horizon")
        return {
            "lock": packaging / "Cargo.switch.lock",
            "patches": repo / "third_party/patches",
            "config": packaging / "horizon-patches.toml",
            "bevy": bevy.resolve(),
            "uam": deko / "libuam.a", "deko3d": deko / "libdeko3d_bh.a",
        }
    return {
        "lock": build / "inputs" / switch.get("lock", "Cargo.switch.lock"),
        "patches": build / "inputs" / switch.get("patches", "switch-patches"),
        "config": kit / "horizon-patches.toml", "bevy": kit / "bevy-horizon",
        "workshop": kit / "workshop", "uam": deko / "libuam.a", "deko3d": deko / "libdeko3d_bh.a",
    }


def missing(inputs):
    required = [inputs["bevy"] / "aarch64-nintendo-horizon.json", inputs["bevy"] / ".cargo/config.toml"]
    required.extend(path for key, path in inputs.items() if key not in {"bevy", "patches", "workshop"})
    errors = [str(p) for p in required if not p.is_file() or not p.stat().st_size]
    for key in ("patches", "workshop"):
        if key in inputs and (not inputs[key].is_dir() or not any(inputs[key].iterdir())):
            errors.append(str(inputs[key]))
    return errors


def image_id(image):
    return subprocess.check_output(["docker", "image", "inspect", "--format", "{{.Id}}", image],
                                   text=True, stderr=subprocess.PIPE, timeout=20).strip()


def capabilities(tree, channel):
    metadata = tomllib.loads((tree / "Cargo.toml").read_text())["workspace"].get("metadata", {})
    switch = metadata.get("switch", {})
    record = {"capture_log": switch.get("capture-log", False)}
    if channel == "M":
        if type(switch.get("frame-route-version")) is int and switch["frame-route-version"] == 3:
            record["frame_route_version"] = 3
        declared = {name.replace("-", "_"): switch[name]
                    for name in ("frame-modes", "frame-evidence") if name in switch}
        record.update(atlas_farm.frame_capabilities(record | declared))
    return record


def package(repo, build, cache, deko, image, revision, channel, compile_nro, mod_inputs):
    rev = subprocess.check_output(["git", "rev-parse", "--verify", "--end-of-options",
                                   revision + "^{commit}"], cwd=repo, text=True).strip()
    print(f"Packaging commit {rev}. Local changes are excluded.", flush=True)
    subprocess.run(["git", "status", "-sb"], cwd=repo, check=True)
    with archive(repo, rev, cache) as tree:
        version, features = variant(tree, channel)
        inputs = sources(tree, build, deko)
        errors = missing(inputs)
        if errors:
            raise ValueError("Missing build inputs: " + ", ".join(errors))
        for name in ("build.sh", "build-m.sh", "pack.sh"):
            subprocess.run(["sh", "-n", tree / "packaging/switch" / name], check=True)
        if "workshop" in inputs:
            shutil.copytree(inputs["patches"], tree / "switch-patches", symlinks=True, copy_function=shutil.copy)
            inputs["patches"] = tree / "switch-patches"
        shutil.copyfile(inputs["lock"], tree / "Cargo.lock")
        inputs["lock"] = tree / "Cargo.lock"
        hashes = {key: digest(path) for key, path in inputs.items()}
        record = dict(revision=rev, version=version, features=features, inputs=hashes)
        record.update(capabilities(tree, channel))
        if not compile_nro:
            print(json.dumps(record, indent=2))
            return
        identifier = image_id(image)
        hashes["image"] = identifier.removeprefix("sha256:")
        output = build / "output"
        output.mkdir(exist_ok=True)
        out = Path(tempfile.mkdtemp(dir=output, prefix=version + "-"))
        nro = out / f"horizon-{version}.nro"
        env = dict(os.environ, HX_BEVY_HORIZON=str(inputs["bevy"]),
                   HX_IMAGE=identifier, HX_DEKO3D_LIB=str(deko), HX_TARGET_DIR=str(build / "target"),
                   HX_JOBS=os.environ.get("HX_JOBS", "3"), HORIZON_GAME_BUILD_ID=rev,
                   HORIZON_SWITCH_VERSION=version, HX_NACP_VERSION=version, HX_FEATURES=",".join(features[:-1]))
        if "workshop" in inputs:
            env["HX_PATCHES"] = str(inputs["config"].parent)
        for name in ("HX_DEKO3D_DIAGNOSTICS", "BEVY_HORIZON_DEKO3D_DEBUG"):
            env.pop(name, None)
        print(f"Build log: {out / 'build.log'}", flush=True)
        with (out / "build.log").open("x") as log:
            subprocess.run(["sh", "packaging/switch/build.sh", "deko3d", nro], env=env, cwd=tree,
                           stdout=log, stderr=subprocess.STDOUT, check=True)
        if any(digest(path) != hashes[key] for key, path in inputs.items()):
            raise ValueError("Switch inputs changed during build")
        checksum = digest(nro)
        (out / "SHA256SUMS").write_text(f"{checksum}  {nro.name}\n")
        _, release = ryujinx.verify(nro, None, version=version, mods={})
        if release["revision"] != rev:
            raise ValueError("Unexpected release revision")
        record.update(sha256=checksum, image=image, observed_mod_inputs=mod_inputs, verified=["release", "NACP", "SHA256SUMS"])
        (out / "build.json").write_text(json.dumps(record, indent=2) + "\n")
        print(nro)
