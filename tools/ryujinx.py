"""Verify Horizon 0.3.6M and run it from WSL in a dedicated Windows profile."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import tempfile

import lab
from switch_test_profile import write_test_config

BUILD = Path(os.environ.get("HORIZON_NX_BUILD", Path.home() / "horizon-build"))
PACKAGES = Path(os.environ.get("HORIZON_NX_MODS", Path(__file__).resolve().parents[2] / "horizon-mods")) / "packages"
MODS = {
    "appleskin_hzn-0.2.3.hmod": "afcdd7a6ff98f3e1118775299e9391512ffe28bfcbbe322ea458fe2ea36d099e",
    "world_atlas-0.4.1.hmod": "a7972e25096906b3a10bbb2813259f60ca6358a80f4be68522a5b81a0bea2a1e",
    "zoom-3.0.3.hmod": "53935d0af3307bbe8fa5057103a62b13a8cb6a69431b3058f3981b9c1313d348",
}


def check(path, expected):
    with path.open("rb") as f:
        actual = hashlib.file_digest(f, "sha256").hexdigest()
    if actual != expected:
        raise ValueError(f"SHA256 mismatch for {path}")
    return actual


def verify(nro, packages, *, version="0.3.6M", mods=None):
    repositories = {"0.3.6M": "EvGeniusM/horizon-nx", "0.3.6": "JohnUzoka/horizon-nx"}
    if version not in repositories:
        raise ValueError("Unsupported Switch version")
    digest, filename = (nro.parent / "SHA256SUMS").read_text().split()
    if filename != nro.name:
        raise ValueError("Unexpected NRO checksum entry")
    check(nro, digest)
    release = json.loads(nro.with_suffix(".nro.release.json").read_text())
    if (release.get("schema"), release.get("target"), release.get("repository"),
            release.get("version"), release.get("tag")) != (
            2, "switch", repositories[version], version, "v" + version):
        raise ValueError("Wrong Switch release channel or version")
    if not re.fullmatch("[0-9a-f]{40}", release.get("revision", "")):
        raise ValueError("Missing build revision")
    with nro.open("rb") as f:
        f.seek(16)
        magic, _, aset = struct.unpack("<4sII", f.read(12))
        f.seek(aset)
        if magic != b"NRO0" or f.read(4) != b"ASET":
            raise ValueError("Invalid NRO")
        f.seek(aset + 24)
        offset, size = struct.unpack("<QQ", f.read(16))
        f.seek(aset + offset + 0x3060)
        if size != 0x4000 or f.read(16).split(b"\0")[0] != version.encode():
            raise ValueError("Wrong NACP version")
    for name, sha in (MODS if mods is None else mods).items():
        check(packages / name, sha)
    return digest, release


def ensure_client(sd):
    # Without this marker beside the NRO, switch_launch_arguments selects a dedicated server.
    marker = sd / "client.txt"
    if not marker.is_file():
        marker.touch(exist_ok=False)


def stage(profile, nro, packages, resources):
    digest, release = verify(nro, packages)
    sd = profile / "sdcard"
    mods = sd / "Horizon/horizon-mods"
    mods.mkdir(parents=True)
    write_test_config(sd, emulator=True)
    check(Path(shutil.copyfile(nro, sd / "horizon.nro")), digest)
    for name, sha in MODS.items():
        check(Path(shutil.copyfile(packages / name, mods / name)), sha)
    if resources.is_dir():
        shutil.copytree(resources, sd / "resources")
    else:
        print("No prepared resources. Boot test only.")
    (profile / "run.json").write_text(json.dumps(
        dict(release=release, nro=digest, mods=MODS), indent=2) + "\n")


def verify_profile(profile, expected):
    folder = profile / "sdcard/Horizon/horizon-mods"
    recorded = json.loads((profile / "run.json").read_text())
    installed = {f.name for f in folder.iterdir() if f.suffix.lower() == ".hmod"}
    if recorded["mods"] != expected or installed != set(expected):
        raise ValueError("Unexpected packages in the resumed profile")
    for name, checksum in expected.items():
        check(folder / name, checksum)


def game_log(profile):
    return profile / "sdcard/switch/horizon/log.txt"


def reports(profile):
    # The client logs under its home, the dedicated server under --game-dir.
    sd = profile / "sdcard"
    return {path: path.stat().st_mtime_ns for root in (sd, sd / "Horizon")
            for path in (root / "crash-reports").glob("*.txt")}


def check_boot(profile, previous):
    for path, timestamp in reports(profile).items():
        if previous.get(path) != timestamp:
            raise SystemExit(f"Horizon crashed. See {path}")
    path = game_log(profile)
    log = path.read_text(errors="replace") if path.is_file() else ""
    if "[Main] init_switch_logging" not in log:
        raise SystemExit(f"No Horizon startup log. See {profile / 'ryujinx.log'}")
    if "Horizon renderer: presenting the first frame" not in log:
        raise SystemExit(f"Horizon did not reach the first frame. See {path}")
    print(f"Horizon reached the first client frame. See {path}")


def windows(path):
    return subprocess.check_output(["wslpath", "-w", str(path)], text=True).strip()


def profile_root():
    local = subprocess.check_output(["powershell.exe", "-NoProfile", "-Command",
                                     "$env:LOCALAPPDATA"], text=True).strip()
    root = Path(subprocess.check_output(["wslpath", "-u", local], text=True).strip()) / "HorizonNX"
    root.mkdir(exist_ok=True)
    return root


def new_profile(root, *, prefix="036M-", offline=False):
    template = root / "Ryujinx"
    firmware = Path("bis/system/Contents/registered")
    if not (template / firmware).is_dir() or not (template / "system/prod.keys").is_file():
        raise ValueError(f"Configure the private Ryujinx template at {template} first")
    profile = Path(tempfile.mkdtemp(prefix=prefix, dir=root))
    (profile / "system").mkdir()
    (shutil.copyfile if offline else os.link)(template / "system/prod.keys", profile / "system/prod.keys")
    shutil.copytree(template / firmware, profile / firmware)
    shutil.copyfile(template / "Config.json", profile / "Config.json")
    if offline:
        offline_config(profile, prepare=True)
    return profile


# Ryujinx v73 rejects a string multiplayer mode and restores network-enabled defaults.
OFFLINE = dict(enable_discord_integration=False, check_updates_on_start=False,
               update_checker_type="Off", enable_internet_access=False, multiplayer_mode=0,
               show_confirm_exit=False)


def offline_config(profile, *, prepare=False):
    path = profile / "Config.json"
    if any(profile.glob("Config.json.*.invalid")):
        raise ValueError(f"Ryujinx rejected {path}")
    config = json.loads(path.read_text(encoding="utf-8-sig"))
    if not isinstance(config, dict):
        raise ValueError(f"Expected settings object in {path}")
    for key, value in OFFLINE.items():
        if type(config.get(key)) is not type(value):
            raise ValueError(f"Unexpected {key} in {path}")
        if not prepare and config[key] != value:
            raise ValueError(f"Offline setting {key} changed in {path}")
    if prepare:
        config.update(OFFLINE)
        path.write_text(json.dumps(config, indent=2))


def launch(exe, profile, log_path, *, timeout=None):
    env = lab.game_env(
        HORIZON_HOME=tempfile.mkdtemp(dir=profile),
        HORIZON_LAUNCHER_HOME=tempfile.mkdtemp(dir=profile),
        XDG_DATA_HOME=tempfile.mkdtemp(dir=profile),
        XDG_CONFIG_HOME=tempfile.mkdtemp(dir=profile),
    )
    if timeout is not None:
        # Windows programs launched from WSL only inherit explicitly forwarded variables.
        # Fallback for HTTP clients if Ryujinx restores its default settings.
        env.update(dict.fromkeys(("HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY"), "http://127.0.0.1:1"))
        env["NO_PROXY"] = "localhost,127.0.0.1"
        env["WSLENV"] = ("HORIZON_HOME/p:HORIZON_LAUNCHER_HOME/p:XDG_DATA_HOME/p:XDG_CONFIG_HOME/p:"
                         "HORIZON_NO_AUDIO:HORIZON_LAUNCHER_NO_SELF_UPDATE:HORIZON_TEST_LOOPBACK:"
                         "HTTP_PROXY:HTTPS_PROXY:ALL_PROXY:NO_PROXY")
    with log_path.open("ab") as log:
        return subprocess.run(
            [exe, "-r", windows(profile), windows(profile / "sdcard/horizon.nro")],
            cwd=profile, env=env, stdout=log, stderr=subprocess.STDOUT, timeout=timeout)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--verify", action="store_true")
    parser.add_argument("--resume", type=Path, help="Reuse a previous test profile")
    parser.add_argument("--nro", type=Path)
    parser.add_argument("--resources", type=Path, default=BUILD / "resources")
    parser.add_argument("--exe", type=Path, default=Path("/mnt/g/Switch Emulator/Ryujinx.exe"))
    args = parser.parse_args()
    nro = args.nro or max((BUILD / "output").glob("0.3.6M-*/horizon-0.3.6M.nro"),
                          key=lambda p: p.stat().st_mtime_ns, default=None)
    if not nro:
        parser.error("Build 0.3.6M first")
    digest, release = verify(nro, PACKAGES)
    print(nro, digest, release["revision"], f"NACP 0.3.6M + {len(MODS)} packages OK", flush=True)
    if args.verify:
        return
    if not args.exe.is_file():
        parser.error(f"Missing {args.exe}")
    root = profile_root()
    if args.resume:
        profile = args.resume.resolve()
        if profile.parent != root or not profile.name.startswith("036M-"):
            parser.error("Expected a HorizonNX/036M-* test profile")
        if json.loads((profile / "run.json").read_text())["nro"] != digest:
            parser.error("Select the original build with --nro")
        check(profile / "sdcard/horizon.nro", digest)
        verify_profile(profile, MODS)
        ensure_client(profile / "sdcard")
    else:
        try:
            profile = new_profile(root)
        except ValueError as exc:
            parser.error(str(exc))
        stage(profile, nro, PACKAGES, args.resources)
    print("Ryujinx profile:", windows(profile), flush=True)
    previous = reports(profile)
    path = game_log(profile)
    if path.exists():
        path.rename(path.with_name(f"log-{path.stat().st_mtime_ns}.txt"))
    result = launch(args.exe, profile, profile / "ryujinx.log")
    if result.returncode:
        raise SystemExit(f"Ryujinx exited with {result.returncode}. See {profile / 'ryujinx.log'}")
    check_boot(profile, previous)


if __name__ == "__main__":
    main()
