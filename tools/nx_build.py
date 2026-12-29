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
import time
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


def snapshot(repo, revision, dest):
    if revision is None:
        subprocess.run(["git", "checkout-index", "--all", f"--prefix={dest}/"], cwd=repo, check=True)
    else:
        with archive(repo, revision, dest.parent) as tree:
            tree.rename(dest)


@contextmanager
def game_mtimes(tree, target, revision):
    """Reuse Cargo dependencies only across consecutive builds of one commit.

    Fresh exports normally invalidate every path dependency. Keep the time of
    the first export for this revision, never the older commit time. A failed
    build, staged inputs or an intervening user of the target invalidates it.
    """
    stamp = target / ".native-source"
    started = time.time_ns()
    if revision and stamp.is_file():
        prior = json.loads(stamp.read_text())
        if prior["revision"] == revision and not subprocess.check_output(
                ["find", target, "-newer", stamp, "-print", "-quit"]):
            started = prior["mtime"]
            for path in tree.rglob("*"):
                os.utime(path, ns=(started, started), follow_symlinks=False)
            print("Reusing native game dependency timestamps", flush=True)
    stamp.unlink(missing_ok=True)
    yield
    if revision:
        stamp.write_text(json.dumps(dict(revision=revision, mtime=started)))


def native_package(repo, build, cache, deko, image, revision, compile_nro, port, port_rev, staged):
    import nx_native

    rev = None if staged else subprocess.check_output(
        ["git", "rev-parse", "--verify", "--end-of-options", revision + "^{commit}"],
        cwd=repo, text=True).strip()
    roots = [repo.resolve()]
    if port:
        fork, description = nx_native.port_root(port)
        if fork.is_relative_to(repo.resolve()) or repo.resolve().is_relative_to(fork):
            raise ValueError(f"{port}: expected an external port repository")
        roots.append(fork)
    for folder in (build, cache):
        if any(folder.resolve().is_relative_to(root) for root in roots):
            raise ValueError(f"Native build directory must be outside source trees: {folder}")
    with tempfile.TemporaryDirectory(dir=cache, prefix="nx-native-") as work:
        scratch = Path(work)
        tree, adapter, entry = (scratch / key for key in ("horizon", "port", "entry"))
        snapshot(repo, rev, tree)
        version, features = variant(tree, "BASE")
        if version != "0.3.8":
            raise ValueError(f"Unsupported native BASE {version}")
        if not staged:
            selection = nx_native.resolve(rev, port, port_rev, destination=adapter)
        elif port:
            snapshot(fork, None, adapter)
            selection = nx_native.select(None, adapter, description, None, version)
        else:
            selection = nx_native.Selection(None)
        marker = nx_native.generate(entry, tree, selection, features)
        nx_native.check_registration(scratch / "probe", tree, selection, cache / "native-registration")
        selection.verify(adapter)
        inputs = sources(tree, build, deko)
        if errors := missing(inputs):
            raise ValueError("Missing build inputs: " + ", ".join(errors))
        for name in ("build.sh", "check-native-lock.sh", "pack.sh"):
            subprocess.run(["sh", "-n", tree / "packaging/switch" / name], check=True)
        inputs.update(entry=entry, shaders=tree / "crates/horizon-client-render/src/core_shader")
        hashes = {key: digest(path) for key, path in inputs.items()}
        game_tree = None if staged else subprocess.check_output(
            ["git", "rev-parse", rev + "^{tree}"], cwd=repo, text=True).strip()
        record = dict(revision=rev, version=version, features=features, inputs=hashes,
                      game_tree=game_tree, requested=selection.owners, port_revision=port_rev,
                      port=selection.description, port_sha256=selection.source_hash, resources=selection.resources or {})
        if not compile_nro and not staged:
            print(json.dumps(record, indent=2))
            return
        identifier = image_id(image)
        hashes["image"] = identifier.removeprefix("sha256:")
        output = build / ("checks" if staged else "output")
        output.mkdir(parents=True, exist_ok=True)
        pending = build / "checks"
        pending.mkdir(exist_ok=True)
        out = Path(tempfile.mkdtemp(dir=pending, prefix=".native-"))
        # The boot logger derives its SD directory from the NRO filename.
        name = "native-" + (selection.owners[0] if port else "empty")
        nro = out / f"horizon-{version}-{name}.nro"
        env = dict(os.environ, HX_BEVY_HORIZON=str(inputs["bevy"]), HX_IMAGE=identifier,
                   HX_DEKO3D_LIB=str(deko), HX_TARGET_DIR=str(build / "target"),
                   HX_JOBS=os.environ.get("HX_JOBS", "3"), HORIZON_GAME_BUILD_ID=rev or "staged",
                   HORIZON_SWITCH_VERSION=version, HX_NACP_VERSION=version, HX_FEATURES=",".join(features[:-1]),
                   HX_ENTRY_DIR=str(entry), HX_ENTRY_PACKAGE="nx-entry", HX_ENTRY_BIN="nx-entry",
                   HX_CHECK_STAGED=str(int(staged)))
        for key in ("HX_DEKO3D_DIAGNOSTICS", "BEVY_HORIZON_DEKO3D_DEBUG", "HX_PORT_DIR"):
            env.pop(key, None)
        if port:
            env["HX_PORT_DIR"] = str(adapter)
            selection.verify(adapter)
        (tree / "target").mkdir(exist_ok=True)  # Mount point under the read-only source tree.
        print(f"Native build log: {out / 'build.log'}", flush=True)
        with game_mtimes(tree, build / "target", rev), (out / "build.log").open("x") as log:
            subprocess.run(["sh", "packaging/switch/build.sh", "deko3d", nro], env=env, cwd=tree,
                           stdout=log, stderr=subprocess.STDOUT, check=True)
        if any(digest(path) != hashes[key] for key, path in inputs.items()):
            raise ValueError("Switch inputs changed during native build")
        if port:
            selection.verify(adapter)
        graph = (out / "target-graph.txt").read_text()
        if bool("/src/port" in graph) != bool(port) or "nx-entry v" not in graph:
            raise ValueError("Native target graph does not match selection")
        for name in ("Cargo.lock", "target-graph.txt", "toolchain.txt"):
            hashes[name] = digest(out / name)
        if staged:
            print(f"Native ELF verified, requested {selection.owners}, evidence: {out}")
            return
        if re.findall(rb"NX_NATIVE_V1:[a-z0-9_,]*:END", nro.read_bytes()) != [marker]:
            raise ValueError("Native entry missing from NRO")
        for path, expected in record["resources"].items():
            shutil.copytree(adapter / path, out / path)
            if digest(out / path) != expected:
                raise ValueError(f"Native resource hash mismatch: {path}")
        (out / ".native-profile").write_text("horizon-nx-native-v1\n")
        (out / "client.txt").touch(exist_ok=False)
        checksum = digest(nro)
        (out / "SHA256SUMS").write_text(f"{checksum}  {nro.name}\n")
        _, release = ryujinx.verify(nro, None, version=version, mods={})
        if release["revision"] != rev:
            raise ValueError("Unexpected release revision")
        (out / "native-set.json").write_text(json.dumps(record, sort_keys=True, indent=2) + "\n")
        key = digest(out / "native-set.json")
        record.update(sha256=checksum, image=image, native_set_sha256=key, embedded=selection.owners,
                      started=None, verified=["release", "NACP", "SHA256SUMS", "target-graph", "native-entry"])
        (out / "build.json").write_text(json.dumps(record, indent=2) + "\n")
        (out / "build.json.sha256").write_text(f"{digest(out / 'build.json')}  build.json\n")
        final = output / f"{version}-native-{key[:12]}-{out.name.removeprefix('.native-')}"
        out.rename(final)
        print(final / nro.name)
