"""Ubuntu tools for Horizon NX. Private inputs and build products stay outside Git."""
import argparse
from contextlib import contextmanager
import fcntl
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

import nx_build
import ryujinx

ROOT = Path(__file__).resolve().parents[1]
HOME = Path.home()
GIB = 1024**3


def setting(name, default):
    return Path(os.environ.get(name, default)).expanduser().absolute()


MODS = setting("HORIZON_NX_MODS", ROOT.parent / "horizon-mods")
BUILD = setting("HORIZON_NX_BUILD", HOME / "horizon-build")
CACHE = setting("HORIZON_NX_CACHE", HOME / "build-cache/horizon")
BENCH = setting("HORIZON_BENCH_ROOT", MODS / "bench")
IMAGE = os.environ.get("HX_IMAGE", "bevy-horizon-toolchain:local")
DEKO = setting("HX_DEKO3D_LIB", HOME / "horizon-deko3d-34191a09491e794a086bd3a7fce8637128562b8c/deko3d/lib")
REPOS = {"game": ROOT, "atlas": MODS / "world-atlas", "apple": MODS / "appleskin", "zoom": MODS / "zoom"}
FORKS = {"game": "horizon-nx", "atlas": "world-atlas-nx", "apple": "appleskin-nx", "zoom": "zoom-nx"}
CRATES = {"atlas": REPOS["atlas"], "apple": REPOS["apple"] / "native/appleskin",
          "zoom": REPOS["zoom"] / "native/zoom"}


def repository(name, folder):
    def git(*args):
        return subprocess.check_output(["git", "--no-optional-locks", *args], cwd=folder, text=True,
                                       stderr=subprocess.DEVNULL).rstrip("\n")
    if not folder.is_dir():
        return {"error": f"missing {folder}"}
    try:
        if Path(git("rev-parse", "--show-toplevel")).resolve() != folder.resolve():
            return {"error": f"not a repository root: {folder}"}
        expected = "github.com/EvGeniusM/" + FORKS[name]
        remote = git("remote", "get-url", "origin").removesuffix(".git")
        match = remote in ("https://" + expected, "git@" + expected.replace("/", ":", 1),
                           "ssh://git@" + expected)
        info = dict(root=str(folder.resolve()), branch=git("branch", "--show-current") or "(detached)",
                    revision=git("rev-parse", "HEAD"), changes=git("status", "--short").splitlines(),
                    origin=expected if match else "(unexpected)")
        if not match:
            info["error"] = f"expected origin {expected}"
        return info
    except subprocess.CalledProcessError:
        return {"error": f"check Git root, origin and HEAD in {folder}"}


def budget_gib():
    path = ROOT / ".local/nx-budget-gib"
    try:
        text = path.read_text().strip()
    except FileNotFoundError:
        return 60
    if not re.fullmatch(r"[1-9][0-9]*", text):
        raise ValueError(f"Expected a positive whole number of GiB in {path}")
    return int(text)


def usage(*, native=False):
    # Count nested paths and hard links once.
    limit = budget_gib()
    candidates = [ROOT, CACHE, BUILD, DEKO, HOME / ".cargo", HOME / ".rustup"]
    if not native:
        candidates.extend([*ROOT.parent.glob("horizon-*"), *HOME.glob("horizon-*"), MODS, BENCH])
    paths = {p.resolve() for p in candidates if p.exists()}
    roots = sorted(p for p in paths if not paths.intersection(p.parents))
    sizes = {}
    if roots:
        output = subprocess.check_output(["du", "-s", "-B1", "--", *roots], text=True)
        for row in output.splitlines():
            size, path = row.split("\t", 1)
            sizes[path] = int(size)
    volume = setting("HORIZON_NX_VOLUME", "/mnt/g" if Path("/mnt/g").is_dir() else ROOT)
    return dict(bytes=sizes, budget_gib=limit, warning_gib=limit * 3 / 4,
                used_gib=sum(sizes.values()) / GIB, volume=str(volume),
                free_gib=shutil.disk_usage(volume).free / GIB)


def disk_errors(disk):
    errors = []
    if disk["used_gib"] >= disk["budget_gib"]:
        errors.append(f"{disk['budget_gib']} GiB Horizon budget reached")
    if disk["free_gib"] < 50:
        errors.append("less than 50 GiB free on " + disk["volume"])
    return errors


def status():
    builds = []
    for path in sorted((BUILD / "output").glob("*/*.nro.release.json")):
        try:
            release = json.loads(path.read_text())
            builds.append(dict(nro=str(path).removesuffix(".release.json"), revision=release["revision"],
                               passport=(path.parent / "build.json").is_file()))
        except (ValueError, KeyError, TypeError):
            builds.append({"error": f"invalid {path}"})
    busy = False
    if (CACHE / "lock").exists():
        try:
            with (CACHE / "lock").open("rb") as stream:
                fcntl.flock(stream, fcntl.LOCK_SH | fcntl.LOCK_NB)
        except BlockingIOError:
            busy = True
    return dict(repos={key: repository(key, path) for key, path in REPOS.items()},
                builds=builds, busy=busy, bench=str(BENCH), mod_inputs=local_mod_inputs())


def doctor():
    report = status()
    disk = usage()
    errors = disk_errors(disk)
    for name, repo in report["repos"].items():
        if "error" in repo:
            errors.append(f"{name}: {repo['error']}")
    required = ("cargo", "rustup", "rustc", "rustfmt", "cargo-clippy", "jq", "rsync", "tar", "docker", "pkg-config")
    tools = {name: shutil.which(name) for name in required}
    errors.extend(f"missing tool: {name}" for name in tools if not tools[name])
    if tools["pkg-config"]:
        for name in ("fontconfig", "xkbcommon-x11", "x11-xcb", "wayland-client", "vulkan", "alsa", "libudev"):
            if subprocess.call(["pkg-config", "--exists", name]):
                errors.append(f"missing development library: {name}")
    if tools["rustup"]:
        for version in ("1.100.0", "1.99.1"):
            try:
                tools[version] = subprocess.check_output(["rustup", "run", version, "rustc", "-V"],
                                                         text=True, stderr=subprocess.PIPE).strip()
            except subprocess.CalledProcessError:
                errors.append(f"missing toolchain: {version}")
        targets = subprocess.run(["rustup", "target", "list", "--installed", "--toolchain", "1.99.1"],
                                 capture_output=True, text=True)
        if "wasm32-unknown-unknown" not in targets.stdout.splitlines():
            errors.append("missing wasm32-unknown-unknown for Rust 1.99.1")
    if tools["docker"]:
        try:
            tools["image"] = nx_build.image_id(IMAGE)
        except (subprocess.SubprocessError, OSError):
            errors.append(f"check Docker Desktop WSL integration, daemon and image {IMAGE}")
    errors.extend("missing input: " + p for p in nx_build.missing(nx_build.sources(ROOT, BUILD, DEKO)))
    for path in [*CRATES.values(), MODS / "sdk/crates/horizon-mod-api",
                 CRATES["zoom"] / ".horizon/sdk/api/crates/horizon-mod-api"]:
        if not (path / "Cargo.toml").is_file():
            errors.append(f"missing crate: {path}")
    for name, checksum in ryujinx.MODS.items():
        try:
            ryujinx.check(MODS / "packages" / name, checksum)
        except (ValueError, OSError) as exc:
            errors.append(str(exc))
    report.update(storage=disk, tools=tools, errors=errors)
    return report


def show(report):
    for key, repo in report.get("repos", {}).items():
        if "revision" in repo:
            print(key, repo["branch"], repo["revision"][:12], repo["root"], sep="  ")
            for change in repo["changes"]:
                print("   ", change)
        if "error" in repo:
            print(key, repo["error"])
    if "busy" in report:
        print("Build lock:", "busy" if report["busy"] else "available")
        print("Bench:", report["bench"])
        for name, checksum in report["mod_inputs"]["packages"].items():
            print(name, checksum[:12])
    for item in report.get("builds", []):
        print(item.get("error") or f"{item['revision'][:12]}  {item['nro']}  " +
              ("build.json" if item["passport"] else "legacy"))
    if disk := report.get("storage"):
        for path, size in disk["bytes"].items():
            print(f"{size/GIB:7.2f} GiB  {path}")
        print(f"Budget {disk['used_gib']:.2f}/{disk['budget_gib']} GiB, "
              f"free on {disk['volume']} {disk['free_gib']:.2f} GiB")
        if disk["used_gib"] >= disk["warning_gib"]:
            print(f"Warning: {disk['warning_gib']:g} GiB budget reached")
    for problem in report.get("errors", []):
        print("ERROR", problem)
    if "tools" in report and not report["errors"]:
        print("NX inputs OK")


@contextmanager
def locked(*, native=False):
    CACHE.mkdir(parents=True, exist_ok=True)
    with (CACHE / "lock").open("a") as stream:
        try:
            fcntl.flock(stream, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            raise ValueError("Another Horizon build is active") from None
        disk = usage(native=native)
        if errors := disk_errors(disk):
            raise ValueError(", ".join(errors))
        if disk["used_gib"] >= disk["warning_gib"]:
            print(f"Warning: {disk['used_gib']:.2f}/{disk['budget_gib']} GiB in use", file=sys.stderr)
        yield


def build_reset():
    """Compile the standalone helper without rebuilding or patching the measured game."""
    kit = BUILD / "switch-toolchain/bevy-horizon"
    image = nx_build.image_id(IMAGE)
    out = BUILD / "output"
    out.mkdir(exist_ok=True, parents=True)
    out = Path(tempfile.mkdtemp(prefix="bench-reset-", dir=out))
    target = CACHE / "bench-reset-switch"
    target.mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir=BUILD) as tmp:
        tree = Path(tmp)
        for folder in ("crates/horizon-nx", "packaging/switch/bench-reset"):
            shutil.copytree(ROOT / folder, tree / folder, ignore=shutil.ignore_patterns("target"))
        for path in ("Cargo.toml", "packaging/switch/icon.jpg"):
            shutil.copyfile(ROOT / path, tree / path)
        print(f"Build log: {out / 'build.log'}", flush=True)
        with (out / "build.log").open("x") as log:
            subprocess.run(["docker", "run", "--rm", "--ulimit", "core=0",
                            "-v", f"{tree}:/src/horizon", "-v", f"{kit}:/src/bevy-horizon:ro",
                            "-v", "bh-cargo-registry:/usr/local/cargo/registry", "-v", f"{out}:/out",
                            "-v", f"{target}:/target", "-e", "CARGO_TARGET_DIR=/target",
                            "-w", "/src/horizon/packaging/switch/bench-reset", image, "sh", "build.sh"],
                           stdout=log, stderr=subprocess.STDOUT, check=True)
    nro = out / "bench-reset.nro"
    (out / "SHA256SUMS").write_text(f"{nx_build.digest(nro)}  {nro.name}\n")
    print(nro)
    return 0


def check_reset():
    project = ROOT / "packaging/switch/bench-reset"
    target = CACHE / "bench-reset"
    subprocess.run(["cargo", "build", "--locked", "--target-dir", target], cwd=project, check=True)
    subprocess.run([sys.executable, ROOT / "tools/test_nx_reset.py", target / "debug/bench-reset"],
                   cwd=ROOT, check=True)


def bench(args):
    if args[:1] == ["frames-compare"]:
        return subprocess.call([sys.executable, "-B", ROOT / "tools/nx_frame_compare.py", *args[1:]])
    if args[:1] == ["frames-series"]:
        return subprocess.call([sys.executable, "-B", ROOT / "tools/nx_frame_series.py", *args[1:]])
    if args[:1] == ["frames-report"]:
        return subprocess.call([sys.executable, "-B", ROOT / "tools/nx_frame_report.py", *args[1:]])
    if args[:1] == ["frames-check"]:
        return subprocess.call([sys.executable, "-B", ROOT / "tools/nx_frame_run.py", *args[1:]])
    if args == ["build-reset"]:
        with locked():
            return build_reset()
    os.environ["HORIZON_BENCH_ROOT"] = str(BENCH)
    os.environ["HORIZON_NX_MODS"] = str(MODS)
    if args[:1] == ["ryujinx-smoke"]:
        os.execv(sys.executable, [sys.executable, "-B", ROOT / "tools/nx_frame_smoke.py", *args[1:]])
    tool = "atlas_bench.py"
    if args and args[0] in ("new", "manifest", "verify", "resume", "seed", "request", "reusable"):
        tool = "nx_profiles.py"
    return subprocess.call([sys.executable, ROOT / "tools" / tool, *args])


def cargo_environment(mode):
    target = CACHE / ("host" if mode == "host" else "atlas")
    env = dict(os.environ, CARGO_TARGET_DIR=str(target), CARGO_INCREMENTAL="0")
    if mode == "host":
        # The rsync snapshot has no .git for horizon-mod-host/build.rs.
        env["HORIZON_GAME_BUILD_ID"] = subprocess.check_output(
            ["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    return env


def cargo(mode, args):
    with tempfile.TemporaryDirectory(dir=CACHE, prefix="nx-host-") as work:
        if mode == "host":
            names = subprocess.check_output(["git", "ls-files", "-z", "--cached", "--others",
                                             "--exclude-standard"], cwd=ROOT)
            subprocess.run(["rsync", "-a", "--ignore-missing-args", "--from0", "--files-from=-", "./", work],
                           cwd=ROOT, input=names, check=True)
            folder, toolchain = work, "1.100.0"
        else:
            if "error" in (repo := repository(mode, REPOS[mode])):
                raise ValueError(repo["error"])
            folder, toolchain = CRATES[mode], "1.99.1"
            if mode == "zoom":
                shutil.copytree(folder, work, dirs_exist_ok=True, symlinks=True)
                folder = work
        return subprocess.call(["cargo", "+" + toolchain, *args], cwd=folder, env=cargo_environment(mode))


def failures(text):
    """Compare names, never pass a failed run based on an old error count."""
    tests = re.findall(r"^\s*(?:FAIL|ERROR): \S+ \(([^)]+)\)", text, re.M)
    # Python's pr_ready tests intentionally run failing Rust fixtures. Only
    # read Rust failures outside that block, and only top-level step results.
    outer = re.sub(r"^  Python tests\.\.\.$.*?(?=^  Python tests: (?:pass|fail) \(|\Z)",
                   "", text, flags=re.M | re.S)
    rust = re.findall(r"^ *test (\S+) \.\.\. FAILED$", outer, re.M)
    steps = re.findall(r"^  (\S[^\n]*?): fail \(", outer, re.M)
    return set(tests + rust + steps)


@contextmanager
def verify_target(temporary):
    if not temporary:
        yield
        return
    original = os.environ.get("CARGO_TARGET_DIR")
    with tempfile.TemporaryDirectory(dir=CACHE, prefix="nx-verify-") as target:
        os.environ["CARGO_TARGET_DIR"] = target
        try:
            yield
        finally:
            if original is None:
                del os.environ["CARGO_TARGET_DIR"]
            else:
                os.environ["CARGO_TARGET_DIR"] = original


def verify(base, baseline):
    previous = failures(baseline.read_text()) if baseline else set()
    folder = ROOT / ".local/nx-verify"
    folder.mkdir(exist_ok=True, parents=True)
    with tempfile.NamedTemporaryFile(dir=folder, suffix=".log", delete=False, mode="w+") as log:
        print("Full report:", log.name, flush=True)
        result = subprocess.run([sys.executable, "tools/pr_ready.py", "--base", base, "--verbose"],
                                cwd=ROOT, stdout=log, stderr=subprocess.STDOUT)
        log.seek(0)
        text = log.read()
    print(text[text.rfind("**pr_ready**"):] if "**pr_ready**" in text else text[-2000:])
    if baseline:
        current = failures(text)
        print(json.dumps(dict(new=sorted(current - previous), repeated=sorted(current & previous),
                              absent=sorted(previous - current)), indent=2))
    if "checks do not certify the ending worktree" in text:
        print("Working tree changed during verification", file=sys.stderr)
        return 1
    return result.returncode


def local_mod_inputs():
    # A checkout is not proof of package provenance. Record both observations separately.
    checkouts = {}
    for key in CRATES:
        repo = repository(key, REPOS[key])
        checkouts[key] = dict(revision=repo.get("revision"), dirty=bool(repo.get("changes")),
                              expected_origin="error" not in repo)
    sdk = {"shared": MODS / "sdk", "zoom": CRATES["zoom"] / ".horizon/sdk/api"}
    return dict(checkouts=checkouts,
                sdk={key: nx_build.digest(path / "Cargo.lock") for key, path in sdk.items()
                     if (path / "Cargo.lock").is_file()},
                packages={name: nx_build.digest(MODS / "packages" / name) for name in ryujinx.MODS
                          if (MODS / "packages" / name).is_file()})


def main():
    os.umask(0o077)
    deps = ROOT / ".local/nx-infra/deps/usr"
    lib = deps / "lib/x86_64-linux-gnu"
    if (deps / "bin/jq").is_file() and not shutil.which("jq"):
        os.environ["PATH"] = str(deps / "bin") + os.pathsep + os.environ["PATH"]
    if lib.is_dir():
        for key, paths in (("LD_LIBRARY_PATH", [lib]), ("LIBRARY_PATH", [lib]),
                           ("PKG_CONFIG_PATH", [lib / "pkgconfig", deps / "share/pkgconfig"])):
            os.environ[key] = os.pathsep.join([*map(str, paths), *filter(None, [os.environ.get(key)])])
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    for name in ("status", "storage", "doctor"):
        commands.add_parser(name).add_argument("--json", action="store_true")
    for name in ("prepare", "build"):
        cmd = commands.add_parser(name)
        cmd.add_argument("--rev")
        cmd.add_argument("--native", action="store_true", help="generate an isolated native BASE entry")
        cmd.add_argument("--port", type=Path, action="append", help="external port descriptor")
        cmd.add_argument("--port-rev", action="append", help="full source commit of the selected port")
        if name == "prepare":
            cmd.add_argument("--check-staged", action="store_true", help="link indexed sources without packaging")
        cmd.add_argument("--variant", choices=("M", "BASE"), default="M")
    for name in ("check", "verify"):
        cmd = commands.add_parser(name)
        cmd.add_argument("--base", required=name == "verify")
        if name == "verify":
            cmd.add_argument("--temporary", action="store_true", help="discard the isolated Cargo target after verification")
            cmd.add_argument("--baseline", type=Path, help="previous verbose pr_ready log")
    for name in ("bench", "host", *CRATES):
        cmd = commands.add_parser(name, help="forward arguments to the benchmark tools or Cargo")
        cmd.add_argument("args", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    action = args.action
    if action in ("status", "storage", "doctor"):
        report = {"storage": usage()} if action == "storage" else (doctor() if action == "doctor" else status())
        if args.json:
            print(json.dumps(report, indent=2))
        else:
            show(report)
        return int(bool(report.get("errors")))
    if action == "bench":
        return bench(args.args)
    if action in ("prepare", "build"):
        staged = getattr(args, "check_staged", False)
        if args.native:
            if args.variant != "BASE":
                parser.error("--native requires --variant BASE")
            if len(args.port or []) > 1 or len(args.port_rev or []) > 1:
                parser.error("only one --port and --port-rev supported")
            if staged and (args.rev is not None or args.port_rev):
                parser.error("--check-staged excludes --rev and --port-rev")
            if not staged and bool(args.port) != bool(args.port_rev):
                parser.error("use --port with --port-rev")
            with locked(native=True):
                nx_build.native_package(ROOT, BUILD, CACHE, DEKO, IMAGE, args.rev or "HEAD",
                                        action == "build", args.port[0] if args.port else None,
                                        args.port_rev[0] if args.port_rev else None, staged)
            return 0
        if staged or args.port or args.port_rev:
            parser.error("external ports and --check-staged require --native")
    with locked():
        if action in ("prepare", "build"):
            nx_build.package(ROOT, BUILD, CACHE, DEKO, IMAGE, args.rev or "HEAD", args.variant, action == "build", local_mod_inputs())
            return 0
        if action in CRATES or action == "host":
            return cargo(action, args.args)
        os.environ.setdefault("CARGO_TARGET_DIR", str(CACHE / "host"))
        os.environ.setdefault("CARGO_INCREMENTAL", "0")
        os.environ.setdefault("CARGO_BUILD_JOBS", "3")
        check_reset()
        if action == "verify":
            with verify_target(args.temporary):
                return verify(args.base, args.baseline)
        subprocess.run([sys.executable, "-m", "unittest", "discover", "-s", "tests", "-p", "test_nx_*.py"],
                       cwd=ROOT, check=True)
        if args.base:
            return subprocess.call([sys.executable, "tools/check_changed.py", "--base", args.base], cwd=ROOT)
        return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (OSError, ValueError, subprocess.SubprocessError) as error:
        sys.exit(f"NX: {error}")
