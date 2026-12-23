"""Verify the appended part of one offline HOC 2.1.0 log for a Lite USB trial."""

import bisect
import csv
from decimal import Decimal
import hashlib
import io
import re


METHOD = "hoc-csv-v1"
DRIVER = ("cpu_hz", "gpu_hz", "mem_hz")
SENSOR = ("cpu_real_hz", "gpu_real_hz", "mem_real_hz")
COLUMNS = {"timestamp", "app_tid", "profile", "soc_milliC", "avg_mw", *DRIVER, *SENSOR}
DAY_MS = 86_400_000


def require(ok, message):
    if not ok:
        raise ValueError(f"HOC: {message}")


def validate(reference):
    offset = reference.get("utc_offset_minutes")
    require(reference["method"] == METHOD and reference["console_mode"] == "handheld_charging_usb"
            and reference["rounding"] == ["exact"]*3 and reference["step_mhz"] == [None]*3
            and type(offset) is int and -720 <= offset <= 840
            and re.fullmatch("[0-9a-fA-F]{16}", reference.get("title_id", "")),
            "expected Lite USB, exact clocks, Title ID and UTC offset")


def preflight(reference, before):
    require(isinstance(before, dict) and before.get("clocks") == reference
            and type(before.get("bytes")) is int and before["bytes"] > 0
            and isinstance(before.get("sha256"), str) and re.fullmatch("[0-9a-f]{64}", before["sha256"]),
            "missing or changed preflight")


def overlaps(a, b):
    return a[0] <= b[1] and b[0] <= a[1]


def check_window(window, used):
    require(isinstance(window, list) and len(window) == 2 and all(type(t) is int for t in window)
            and 0 < window[0] < window[1], "invalid sample window")
    require(not any(overlaps(window, w) for w in used if isinstance(w, tuple)), "reused window")


def number(value):
    require(re.fullmatch(r"-?[0-9]{1,16}", value), "invalid integer")
    return int(value)


def appended(raw, before):
    # The device keeps logging across launches. Never search old rows for a fit.
    size = before.get("bytes")
    require(type(size) is int and 0 < size < len(raw) and raw[size-1] == 10 and raw.endswith(b"\n")
            and hashlib.sha256(raw[:size]).hexdigest() == before.get("sha256"), "invalid CSV prefix or tail")
    header = raw[:raw.index(b"\n")]
    last = raw.rfind(b"\n", 0, size - 1) + 1
    names = header.decode("utf-8-sig").rstrip("\r").split(",")
    require(COLUMNS <= set(names) and len(names) == len(set(names)), "missing or duplicate column")
    previous = 0
    if last:
        fields = raw[last:size].decode("utf-8").rstrip("\r\n").split(",")
        require(len(fields) == len(names), "incomplete preflight sample")
        previous = number(fields[names.index("timestamp")])
    times, rows = [], []
    try:
        for fields in csv.reader(io.StringIO(raw[size:].decode("utf-8")), strict=True):
            require(len(fields) == len(names), "incomplete sample")
            row = dict(zip(names, fields))
            stamp = number(row["timestamp"])
            require(stamp > previous, "non-monotonic timestamps")
            previous = stamp
            times.append(stamp)
            rows.append(row)
    except csv.Error as exc:
        raise ValueError("HOC: malformed CSV") from exc
    return times, rows


def window(log, header, reference, times, rows):
    stamps = re.findall(r"^\[(\d\d:\d\d:\d\d)\] \[Render thread/INFO\]: Horizon: Atlas Bench capture "
                        + re.escape(header.run_id) + r"\r?$", log, re.M)
    require(len(stamps) == 1, "missing or ambiguous capture time")
    h, m, s = map(int, stamps[0].split(":"))
    require(h < 24 and m < 60 and s < 60, "invalid capture time")
    title = reference["title_id"].lower()
    hits = [i for i, row in enumerate(rows) if row["app_tid"].lower() == title]
    require(hits, "missing Title ID")
    # latest.log has no date. Resolve its local second within this session,
    # including a launch that straddles midnight. Reject ambiguous days.
    tod = ((h * 60 + m - reference["utc_offset_minutes"]) * 60 + s) * 1000
    start, stop = times[hits[0]], times[hits[-1]]
    origin = start + (tod - start) % DAY_MS
    require(origin <= stop < origin + DAY_MS, "capture time outside session or ambiguous")
    # Timestamp rounded down to seconds, plus one second of margin on each side.
    left = bisect.bisect_right(times, origin + header.start_us // 1000 - 1000) - 1
    right = bisect.bisect_left(times, origin + (header.end_us + 999) // 1000 + 2000)
    require(hits[0] <= left < right <= hits[-1], "uncovered measurement boundary")
    # Applets can briefly report the title before the actual game starts.
    first = bisect.bisect_right(times, origin) - 1
    require(all(row["app_tid"].lower() == title for row in rows[first:right+1]), "Title ID changed")
    return left, right


def measure(reference, before, raw, log, header):
    validate(reference)
    preflight(reference, before)
    times, rows = appended(raw, before)
    left, right = window(log, header, reference, times, rows)
    gap = max(times[i] - times[i-1] for i in range(left+1, right+1))
    require(gap <= 500, "sample gap above 500 ms")
    targets = [Decimal(v) for v in reference["mhz"]]
    real, temperatures, power = [], [], []
    for row in rows[left:right+1]:
        require(row["profile"] == reference["console_mode"], "profile changed")
        driver = [number(row[k]) for k in DRIVER]
        require(all(v > 0 and Decimal(v).scaleb(-6) == t for v, t in zip(driver, targets)), "driver rate changed")
        cpu, gpu, mem = (number(row[k]) for k in SENSOR)
        require(min(cpu, gpu, mem) > 0 and abs(cpu - driver[0]) * 100 <= driver[0]
                and gpu == driver[1] and abs(mem - driver[2]) <= 1_000_000, "sensor outside guard band")
        real.append((cpu, gpu, mem))
        temperatures.append(number(row["soc_milliC"]))
        power.append(number(row["avg_mw"]))
    require(0 < min(temperatures) and max(temperatures) < 70_000 and min(power) >= -6400,
            "missing SoC temperature or thermal/power guard triggered")
    # A bounded fluctuation must not hide a persistent shift of the sensor.
    n = len(real)
    sums = [sum(column) for column in zip(*real)]
    require(abs(sums[0] - n * driver[0]) <= n * 1_000_000, "mean CPU drift above 1 MHz")
    return dict(samples=n, max_gap_ms=gap, window_ms=[times[left], times[right]],
                real_min_hz=list(map(min, zip(*real))),
                real_max_hz=list(map(max, zip(*real))), real_sum_hz=sums,
                soc_max_millic=max(temperatures), min_avg_mw=min(power))
