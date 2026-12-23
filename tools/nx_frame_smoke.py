"""Run a verified v3 farm twice in one disposable Ryujinx profile."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import tempfile
import threading

import atlas_bench
import atlas_farm
from nx_frame_evidence import external_attempts
import nx_frame_run
import nx_profiles
import ryujinx

STORE = Path("switch/Horizon-036M-Atlas-Bench-Smoke")
BOOT = ("args.txt", "env.txt", "client.txt", "horizon.nro")
ARCHIVES = ("world.hzb", "profile.hzb")
DETAIL_REPORT_FIELDS = {
    "cpu", "freq_hz", "epsilon_us", "calibration", "cpu_complete",
    "gpu_support", "gpu_coverage", "p95_us", "coverage_ok", "all_frames", "long",
}


def digest(path):
    with nx_profiles.local_file(path) as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def fingerprint(inventory):
    data = json.dumps(inventory, sort_keys=True, separators=(",", ":")).encode()
    return hashlib.sha256(data).hexdigest()


def verify_build(nro: Path, meta: dict) -> None:
    """Check original release inputs and the retitled executable without launching."""
    nro = nro.absolute()
    packages = atlas_farm.common_mods()
    for path in (nro, nro.parent / "SHA256SUMS", *(ryujinx.PACKAGES / name for name in packages)):
        with nx_profiles.local_file(path):
            pass
    nx_frame_run.read_object(nro.with_suffix(".nro.release.json"))
    original, release = ryujinx.verify(nro, ryujinx.PACKAGES, mods=packages)
    if original != meta["original"] or fingerprint(release) != fingerprint(meta["release"]):
        raise ValueError("Wrong original M build")
    with nx_profiles.local_file(nro.parent / "build.json") as stream:
        passport = json.load(stream, object_pairs_hook=atlas_bench.object_fields)
    build = atlas_farm.build_info(passport, meta["variant"], release["revision"], original)
    if json.dumps(build, sort_keys=True) != json.dumps(meta["build"], sort_keys=True):
        raise ValueError("Original M build.json differs from the staged profile")
    mode = meta["mode"]
    if mode not in build.get("frame_modes", ("performance",)):
        raise ValueError("Frame mode unsupported by the original M build")
    expected = hashlib.sha256(atlas_bench.benchmark_nro(nro, release)).hexdigest()
    if expected != meta["sha256"]["horizon.nro"]:
        raise ValueError("Staged NRO does not match the retitled original")


def prepare(args, output):
    root = Path(os.environ["HORIZON_BENCH_ROOT"])
    repo = Path(__file__).resolve().parents[1]
    if (root.is_relative_to(repo) or repo.is_relative_to(root)
            or args.run.is_absolute() or not args.run.parts or ".." in args.run.parts
            or not root.is_absolute() or root.resolve(strict=True) != root
            or root.stat().st_uid != os.getuid()):
        raise ValueError("Expected relative RUN under an owned HORIZON_BENCH_ROOT")
    template = root / args.run / "bench.json"
    meta = nx_frame_run.verified_template(template)
    if not meta["smoke"]:
        raise ValueError("Expected v3 smoke profile")
    verify_build(args.nro, meta)
    mode = meta["mode"]
    if not args.exe.is_file():
        raise ValueError(f"Missing emulator {args.exe}")
    resources = args.resources.absolute()
    private = ryujinx.profile_root()
    if any(p.resolve() != p for p in (private, resources)) or any(
            x.is_relative_to(y) or y.is_relative_to(x)
            for x, y in ((private, resources), (private, root), (root / args.run, resources))):
        raise ValueError("Expected separate private, resource and RUN directories")
    assets = nx_profiles.inventory(resources)
    if not assets["files"]:
        raise ValueError("Empty resources")
    with tempfile.TemporaryDirectory(prefix="frame-", dir=root) as scratch:
        work = Path(scratch).relative_to(root)
        nx_profiles.execute("seed", run=args.run, output=work / "world.hzb")
        nx_profiles.execute("reusable", run=args.run, output=work / "boot")
        boot = Path(scratch) / "boot"
        ryujinx.check(boot / "horizon.nro", meta["sha256"]["horizon.nro"])
        profile = ryujinx.new_profile(private, prefix="frame-", offline=True)
        output["profile"] = str(profile)
        print(f"Copying inputs to {profile}", file=sys.stderr, flush=True)
        sd = profile / "sdcard"
        inputs = {Path(name): meta["sha256"][name] for name in BOOT}
        for name in ARCHIVES:
            source = (boot if name == "profile.hzb" else Path(scratch)) / name
            inputs[STORE / name] = digest(source)
            nx_profiles.transfer(source.parent, sd / STORE, [name])
        nx_profiles.transfer(boot, sd, BOOT)
        nx_profiles.transfer(resources, sd / "resources", [*assets["dirs"], *assets["files"]])
    return profile, template, inputs, assets, "frame_evidence" in meta["build"], mode


def check_inputs(sd, inputs, assets):
    for name, expected in inputs.items():
        if digest(sd / name) != expected:
            raise ValueError(f"Changed input {name}")
    if nx_profiles.inventory(sd / "resources") != assets:
        raise ValueError("Changed resources")
    if (sd / "Horizon/horizon-mods").exists():
        raise ValueError("Unexpected shared mods")
    perf = sd / "perf"
    if perf.exists() and any(name.lower().endswith(".hzperf") for name in nx_profiles.inventory(perf)["files"]):
        raise ValueError("Unexpected shared performance capture")


def captures(folder):
    if not folder.exists():
        return set()
    with nx_profiles.directory(folder) as fd:
        return set(os.listdir(fd))


def check_first(folder, previous):
    for name, expected in previous.items():
        if fingerprint(nx_profiles.inventory(folder / name)) != expected:
            raise ValueError("First result changed")


def check_crashes(sd, result):
    for home in (result, sd / STORE / "play"):
        if any((home / "crash-reports").glob("*.txt")):
            raise ValueError(f"Crash report in {home}")
    for root in (sd, sd / "switch/horizon"):
        for name in ("panic.txt", "crash.log", "abort.log"):
            if (root / name).exists():
                raise ValueError(f"Crash report {root / name}")


# Windows PowerShell receives the three paths as JSON on stdin, never as code.
FIND_WINDOW = r"""
$ErrorActionPreference = 'Stop'
$target = [Console]::In.ReadToEnd() | ConvertFrom-Json
function ExactArgument([string]$value) {
    $escaped = [regex]::Escape($value)
    return '(?:\x22' + $escaped + '\x22|' + $escaped + ')'
}
$pattern = '^\s*(?:\x22[^\x22]+\x22|\S+)\s+(?:\x22-r\x22|-r)\s+' +
           (ExactArgument $target.profile) + '\s+' + (ExactArgument $target.nro) + '\s*$'
$found = @(Get-CimInstance Win32_Process | Where-Object {
    $_.ExecutablePath -ieq $target.exe -and $_.CommandLine -cmatch $pattern
})
if ($found.Count -ne 1) { throw 'Expected exactly one matching emulator' }
$owner = $found[0]
$process = Get-Process -Id $owner.ProcessId
$null = $process.Handle
$current = Get-CimInstance Win32_Process -Filter ('ProcessId=' + $owner.ProcessId)
if ($current.CreationDate -ne $owner.CreationDate -or $process.HasExited -or
    $current.ExecutablePath -ine $target.exe -or $current.CommandLine -cne $owner.CommandLine) {
    throw 'Emulator identity changed'
}
$identity = @{pid=$owner.ProcessId; created=$owner.CreationDate.ToUniversalTime().Ticks.ToString()}
"""

CLOSE_WINDOW = r"""
if ($target.pid -ne $identity.pid -or $target.created -cne $identity.created) {
    throw 'Emulator identity changed since launch'
}
if (-not $process.CloseMainWindow()) { throw 'Window close request rejected' }
"""


def tail(path):
    try:
        with nx_profiles.local_file(path) as stream:
            start = max(0, os.fstat(stream.fileno()).st_size - 65536)
            stream.seek(start)
            if start:
                stream.readline(65536)
            return stream.read(65536)
    except (OSError, ValueError):
        return b""


def window_identity(target, *, close=False):
    script = FIND_WINDOW + (CLOSE_WINDOW if close else "") + "\n$identity | ConvertTo-Json -Compress"
    request = subprocess.run(
        ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", script],
        input=json.dumps(target).encode("ascii"), capture_output=True, timeout=15)
    if request.returncode:
        raise ValueError(f"Emulator identity check or window request failed: {request.stderr.decode(errors='replace')}")
    identity = json.loads(request.stdout)
    if (not isinstance(identity, dict) or type(identity.get("pid")) is not int or identity["pid"] <= 0
            or not isinstance(identity.get("created"), str) or not identity["created"].isdigit()):
        raise ValueError("Invalid emulator identity")
    return dict(pid=identity["pid"], created=identity["created"])


def close_after_exit(guest, log, target):
    # libnx waits for HOS after ISelfController::Exit. Ryujinx only logs the stub.
    switch = re.search(
        rb"(?m)^\[Exit\] (?:workers or native creation/close operations remain; exiting through AM "
        rb"before release hooks or filesystem teardown|clock restore incomplete; exiting through AM "
        rb"with services intact|WARN: heap pages are still locked; exiting through AM now instead of "
        rb"returning an unsafe heap to the loader|heap safety is unknown; exiting through AM instead "
        rb"of returning to the loader|nvdrv: still open, [^\r\n]+and exiting through AM to HOME)\r?\n",
        tail(guest))
    if not switch:
        return False
    stub = re.search(rb"(?m)^\d\d:\d\d:\d\d\.\d{3} \|S\| \{Common\} ServiceAm Exit: Stubbed\.[ \t]*\r?\n", tail(log))
    if not stub:
        return False
    path = log.with_name("close.json")
    record = dict(guest=switch[0].decode(errors="replace").strip(), emulator=stub[0].decode().strip())
    record.update(pid=target["pid"], created=target["created"])
    path.write_bytes(nx_profiles.encode(record))
    try:
        if window_identity(target, close=True) != dict(pid=target["pid"], created=target["created"]):
            raise ValueError("Emulator identity changed since launch")
        record["requested"] = True
    except (OSError, ValueError, subprocess.SubprocessError) as exc:
        record["error"] = str(exc)
        raise
    finally:
        path.write_bytes(nx_profiles.encode(record))
    return True


def launch_smoke(exe, profile, log):
    guest = ryujinx.game_log(profile)
    if guest.exists() or log.exists():
        raise ValueError("Expected fresh smoke logs")
    target = dict(exe=ryujinx.windows(exe), profile=ryujinx.windows(profile),
                  nro=ryujinx.windows(profile / "sdcard/horizon.nro"))
    stop = threading.Event()
    failures = []

    def watch():
        try:
            while not stop.wait(1):
                if "pid" not in target:
                    if not tail(log):
                        continue
                    identity = window_identity(target)
                    target.update(identity)
                    log.with_name("identity.json").write_bytes(nx_profiles.encode(identity))
                if not stop.is_set() and close_after_exit(guest, log, target):
                    return
        except Exception as exc:
            failures.append(exc)

    watcher = threading.Thread(target=watch)
    watcher.start()
    try:
        result = ryujinx.launch(exe, profile, log, timeout=660)
    finally:
        stop.set()
        watcher.join()
    if failures and result.returncode == 0:
        raise failures[0]
    return result


def check_offline_config(profile, record, stage):
    try:
        ryujinx.offline_config(profile)
    except (OSError, ValueError) as exc:
        record["offline_config"][stage] = False
        record["offline_errors"].append(f"{stage}: {exc}")
    else:
        record["offline_config"][stage] = True


def check_offline_logs(evidence, folder, before, errors):
    logs = [evidence / "ryujinx.log", evidence / "log.txt"]
    try:
        new = captures(folder) - before
        if not new:
            errors.append("missing result logs/latest.log")
        logs.extend(folder / name / "logs/latest.log" for name in sorted(new))
    except (OSError, ValueError) as exc:
        errors.append(f"latest.log: {exc}")
    for path in logs:
        try:
            with nx_profiles.local_file(path) as stream:
                text = stream.read().decode("utf-8", errors="replace")
            if not text.strip():
                raise ValueError("empty log")
            for issue in external_attempts(text, emulator=path.name == "ryujinx.log"):
                errors.append(f"{path.name}: {issue}")
        except (OSError, ValueError) as exc:
            errors.append(f"{path.name}: {exc}")


def valid_report(report, mode, require_evidence):
    if not (report["valid"] and report["complete"] and report["smoke"] and not report["eligible"]):
        return False
    if require_evidence and not (report["evidence_verified"] and report["input"] == "neutral"):
        return False
    if mode == "performance":
        return report.get("mode", "performance") == mode
    return (report["evidence_verified"] and report.get("mode") == mode
            and report.get("balance_errors") == [] and report.get("snapshots_ok") == 0
            and DETAIL_REPORT_FIELDS <= report.keys())


def attempt(args, profile, template, inputs, assets, require_evidence, mode, phase, previous):
    sd = profile / "sdcard"
    folder = sd / STORE / "results"
    evidence = profile / phase
    evidence.mkdir()
    log = evidence / "ryujinx.log"
    record = dict(phase=phase, mode=mode, inputs={str(k): v for k, v in inputs.items()}, timeout=660,
                  resources_sha256=fingerprint(assets), results_sha256=previous,
                  offline_config=dict(before=None, after=None), offline_errors=[])
    path = evidence / "run.json"
    try:
        print(f"{phase}: verifying inputs for {profile}", file=sys.stderr, flush=True)
        before = captures(folder)
        record["before"] = sorted(before)
        path.write_bytes(nx_profiles.encode(record))
        if before != previous.keys():
            raise ValueError("Unexpected previous results")
        check_inputs(sd, inputs, assets)
        if previous:
            check_first(folder, previous)
        check_offline_config(profile, record, "before")
        if record["offline_errors"]:
            raise ValueError(record["offline_errors"][0])
        crashes = ryujinx.reports(profile)
        print(f"{phase}: launching Ryujinx", file=sys.stderr, flush=True)
        cleanup = []
        try:
            process = launch_smoke(args.exe.absolute(), profile, log)
            record["exit"] = process.returncode
            if process.returncode:
                raise ValueError(f"Ryujinx exited with {process.returncode}")
        finally:
            # Preserve the process error even if evidence collection fails too.
            # Let Windows release its file handles during the required SD verification.
            check_offline_config(profile, record, "after")
            try:
                check_inputs(sd, inputs, assets)
            except (OSError, ValueError) as exc:
                cleanup.append(str(exc))
            for src in (ryujinx.game_log(profile), sd / "startup-trace.jsonl"):
                try:
                    if not stat.S_ISREG(src.lstat().st_mode):
                        raise ValueError(f"Expected a regular log file: {src}")
                    src.rename(evidence / src.name)
                except (OSError, ValueError) as exc:
                    cleanup.append(str(exc))
            check_offline_logs(evidence, folder, before, record["offline_errors"])
            cleanup.extend(record["offline_errors"])
            if cleanup:
                record["cleanup_errors"] = cleanup
        if cleanup:
            raise ValueError(", ".join(cleanup))
        if crashes != ryujinx.reports(profile):
            raise ValueError("Horizon crash report")
        after = captures(folder)
        if not before < after or len(after - before) != 1:
            raise ValueError("Expected exactly one new result")
        capture, = after - before
        result = folder / capture
        record["result"] = str(result)
        check_first(folder, previous)
        previous[capture] = fingerprint(nx_profiles.inventory(result))
        check_crashes(sd, result)
        reports = [dict(nx_frame_run.check_run(folder / name, template), path=str(folder / name))
                   for name in previous]
        record["checks"] = reports
        if not all(valid_report(report, mode, require_evidence) for report in reports):
            raise ValueError(f"Invalid frame run. See {path}")
        return reports
    except (Exception, KeyboardInterrupt) as exc:
        record["error"] = str(exc) or type(exc).__name__
        raise
    finally:
        try:
            path.write_bytes(nx_profiles.encode(record))
        except OSError as error:
            if "error" not in record:
                raise
            print(error, file=sys.stderr)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("run", type=Path)
    parser.add_argument("--nro", type=Path, required=True)
    parser.add_argument("--resources", type=Path, required=True)
    parser.add_argument("--exe", type=Path, default=Path("/mnt/g/Switch Emulator/Ryujinx.exe"))
    args = parser.parse_args()
    output = {"results": []}
    try:
        prepared = prepare(args, output)
        previous = {}
        for phase in ("cold", "repeat"):
            output["results"] = attempt(args, *prepared, phase, previous)
    except KeyboardInterrupt:
        print(json.dumps(dict(output, error="KeyboardInterrupt"), indent=2))
        return 130
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as exc:
        output["error"] = str(exc)
    print(json.dumps(output, indent=2))
    return int("error" in output)


if __name__ == "__main__":
    raise SystemExit(main())
