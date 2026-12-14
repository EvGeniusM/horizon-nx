"""Prepare the files beside a test NRO. Release packages never use this setup."""
import argparse
from pathlib import Path
import re


def write_test_config(folder: Path, *, emulator: bool = False):
    if emulator:
        # Each Ryujinx test has its own virtual SD, with the NRO at its root.
        args = "--game-dir Horizon --resources resources --name HorizonTest"
        env = ["HORIZON_NO_AUDIO=1", "HORIZON_NX_SKIP_ROMFS=1"]
        perf = "/perf"
    else:
        if not re.fullmatch(r"Horizon-[A-Za-z0-9_-]+", folder.name):
            raise ValueError("Expected a test folder named Horizon-<variant>")
        home = f"/switch/{folder.name}"
        args = "--resources sdmc:/switch/Horizon/resources --game-dir ../Horizon"
        env = [
            f"HORIZON_HOME={home}/run-home",
            f"HORIZON_LAUNCHER_HOME={home}/launcher-home",
            f"XDG_DATA_HOME={home}/xdg-data",
            f"XDG_CONFIG_HOME={home}/xdg-config",
            "HORIZON_LAUNCHER_NO_SELF_UPDATE=1",
            f"HORIZON_STARTUP_TRACE={home}/startup-trace.jsonl",
        ]
        perf = f"{home}/perf"
    # --game-dir changes the working directory before the profiler starts.
    env.append(f"HORIZON_PROFILE={perf}")
    files = {"env.txt": "\n".join(env) + "\n", "args.txt": args + "\n", "client.txt": ""}
    for name in files:
        if (folder / name).exists():
            raise FileExistsError(folder / name)
    (folder / "perf").mkdir(parents=True, exist_ok=True)
    for name, text in files.items():
        with (folder / name).open("x", encoding="utf-8") as out:
            out.write(text)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path, help="Local staging folder named as on SD, e.g. Horizon-036M-Atlas-SP")
    args = parser.parse_args()
    try:
        write_test_config(args.folder)
    except (OSError, ValueError) as error:
        parser.error(str(error))
