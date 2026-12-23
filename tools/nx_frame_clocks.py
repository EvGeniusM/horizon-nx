"""Offline Switch clock observations and the series preflight CPU policy."""

from decimal import Decimal, localcontext
import re

import nx_frame_hoc as hoc
from nx_frame_evidence import check_pilot
from nx_frame_run import Inspection


def reason(code, field, observed):
    return dict(code=code, field=field, observed=observed)


def label(value):
    return isinstance(value, str) and bool(value.strip()) and bool(re.fullmatch(r"[\w .()+-]+", value))


def mhz(value):
    """Use the original fixed-point spelling, never a float or the CPU tick rate."""
    if isinstance(value, str) and re.fullmatch(r"[0-9]+(?:[.][0-9]+)?", value):
        number = Decimal(value)
        if number > 0:
            return number
    return None


def triple(record, key, errors, prefix=""):
    values = record.get(key)
    if not isinstance(values, list) or len(values) != 3:
        errors.append(reason("expected_triple", prefix + key, values))
        return [None]*3
    return values


def public_reference(reference):
    """Allow only public condition labels and decimal triples into the report."""
    if not isinstance(reference, dict):
        return {}
    result = {key: reference[key] for key in ("device", "console_mode", "cache", "source", "profile", "method", "unit")
              if label(reference.get(key))}
    for key in ("mhz", "step_mhz", "rounding"):
        values = reference.get(key)
        if not isinstance(values, list) or len(values) != 3:
            continue
        if key == "rounding":
            if all(v in ("exact", "nearest") for v in values):
                result[key] = values
        elif all(mhz(v) or (key == "step_mhz" and v is None) for v in values):
            result[key] = values
    return result


def clock_check(reference: dict, observation: dict, run: Inspection, *, samples=None) -> dict:
    """Compare one observation to the frozen reference. The series checks the evidence file."""
    errors = []
    if not isinstance(reference, dict) or not isinstance(observation, dict):
        field, value = ("reference", reference) if not isinstance(reference, dict) else ("observation", observation)
        return dict(verified=False, errors=[reason("expected_object", field, value)])

    for key in ("device", "console_mode", "cache", "source", "profile", "method"):
        value = reference.get(key)
        if not label(value):
            errors.append(reason("invalid_label", "reference." + key, value))
        if key in ("profile", "method") and key not in observation:
            continue
        if observation.get(key) != value:
            errors.append(reason("condition_mismatch", key, observation.get(key)))
    if reference.get("unit") != "MHz":
        errors.append(reason("invalid_unit", "reference.unit", reference.get("unit")))
    if observation.get("unit", "MHz") != "MHz":
        errors.append(reason("invalid_unit", "unit", observation["unit"]))
    header = run.trace.run if run.trace else None
    if not header or run.check.get("valid") is not True or run.check.get("evidence_verified") is not True:
        errors.append(reason("unverified_run", "capture", run.check.get("capture")))
    else:
        for key, expected in (("capture", header.run_id), ("start_us", header.start_us), ("end_us", header.end_us)):
            value = observation.get(key)
            if type(value) is not type(expected) or value != expected:
                errors.append(reason("window_mismatch", key, value))
    for key, expected in (("stable", True), ("throttled", False)):
        if observation.get(key) is not expected:
            errors.append(reason("unstable_clocks", key, observation.get(key)))
    digest = observation.get("evidence_sha256")
    if not isinstance(digest, str) or not re.fullmatch("[0-9a-f]{64}", digest):
        errors.append(reason("invalid_digest", "evidence_sha256", digest))

    targets = triple(reference, "mhz", errors, "reference.")
    steps = triple(reference, "step_mhz", errors, "reference.")
    methods = triple(reference, "rounding", errors, "reference.")
    readings = triple(observation, "mhz", errors)
    for i, (target, step, method, reading) in enumerate(zip(targets, steps, methods, readings)):
        base, actual, quantum = mhz(target), mhz(reading), mhz(step)
        if base is None:
            errors.append(reason("invalid_mhz", f"reference.mhz[{i}]", target))
        if actual is None:
            errors.append(reason("invalid_mhz", f"mhz[{i}]", reading))
        if method not in ("nearest", "exact"):
            errors.append(reason("invalid_rounding", f"reference.rounding[{i}]", method))
        elif (method == "nearest" and quantum is None) or (method == "exact" and step is not None):
            errors.append(reason("invalid_step", f"reference.step_mhz[{i}]", step))
        elif base is not None and actual is not None:
            # Subtraction may require all integer and fractional digits of both operands.
            with localcontext() as ctx:
                ctx.prec = len(target) + len(reading) + len(step or "") + 2
                tolerance = min(quantum / 2, 1) if quantum else 0
                if abs(base - actual) > tolerance:
                    errors.append(reason("outside_tolerance", f"mhz[{i}]", reading))

    public = {key: observation.get(key) for key in (
        "capture", "start_us", "end_us", "device", "console_mode", "cache", "source",
        "mhz", "stable", "throttled", "evidence_sha256")}
    if reference.get("method") == hoc.METHOD:
        if not samples or any(key not in observation for key in ("profile", "method")):
            errors.append(reason("missing_hoc_evidence", "hoc", None))
        else:
            public["hoc"] = samples
    return dict(public, verified=not errors, errors=errors, reference=public_reference(reference))


def calibration_choice(pilots: list[Inspection]) -> dict:
    """Recompute all busy/sleep measurements before choosing one fixed series epsilon."""
    errors, samples = [], []
    if not isinstance(pilots, list) or not pilots:
        errors.append(reason("missing_pilots", "pilots", pilots))
        pilots = []
    for index, pilot in enumerate(pilots):
        prefix = f"pilots[{index}]."
        if not isinstance(pilot, Inspection):
            errors.append(reason("invalid_pilot", prefix + "capture", None))
            continue
        check = pilot.check
        data = check.get("calibration")
        if not isinstance(data, dict):
            errors.append(reason("missing_calibration", prefix + "calibration", data))
            continue
        source, frequency = check.get("cpu"), check.get("freq_hz")
        pairs = data.get("pairs")
        sample = dict(capture=check.get("capture"), cpu=source, freq_hz=frequency, pairs=pairs)
        samples.append(sample)
        for key in ("valid", "evidence_verified"):
            if check.get(key) is not True:
                errors.append(reason("invalid_run", prefix + key, check.get(key)))
        if check.get("mode") not in ("frames", "diagnostics"):
            errors.append(reason("expected_detailed_mode", prefix + "mode", check.get("mode")))
        if data.get("kind") != "pilot":
            errors.append(reason("expected_pilot", prefix + "kind", data.get("kind")))
        if source not in ("thread_ticks", "deprecated") or source != samples[0]["cpu"]:
            errors.append(reason("cpu_source", prefix + "cpu", source))
        if type(frequency) is not int or frequency != 19_200_000:
            errors.append(reason("invalid_frequency", prefix + "freq_hz", frequency))
            continue
        if type(data.get("freq_hz")) is not int or data["freq_hz"] != frequency:
            errors.append(reason("frequency_mismatch", prefix + "calibration.freq_hz", data.get("freq_hz")))
        try:
            sample.update(check_pilot(pairs, frequency))
        except (ValueError, KeyError, TypeError):
            errors.append(reason("invalid_pairs", prefix + "pairs", pairs))
            continue
        if data.get("pilot_ok") is not True:
            errors.append(reason("unusable_pilot", prefix + "calibration.pilot_ok", data.get("pilot_ok")))
        elif not sample["pilot_ok"]:
            errors.append(reason("unusable_pilot", prefix + "pilot_ok", sample["pilot_ok"]))
    maximum = max((s["max_busy_excess_us"] for s in samples if s.get("max_busy_excess_us") is not None),
                  default=None)
    if maximum is not None and maximum > 25:
        errors.append(reason("excess_over_budget", "max_busy_excess_us", maximum))
    return dict(verified=not errors, errors=errors, epsilon_us=None if errors else max(10, maximum),
                max_busy_excess_us=maximum, cpu=samples[0]["cpu"] if samples else None,
                freq_hz=samples[0]["freq_hz"] if samples else None, pilots=samples)


# game/world/world_update.rs prints dynamic weather/time/pose after the first semicolon.
WORLD = re.compile(
    r"render distance (?P<render_distance>[0-9]{1,10}), simulation distance (?P<simulation_distance>[0-9]{1,10}), "
    r"LOD Distance (?P<lod_distance>[0-9]{1,10}) \((?P<lod_used>[0-9]{1,10}) used\), "
    r"Far Detail (?P<far_detail>Full|Reduced), resolution scale (?P<resolution_scale>[0-9]{1,10})%, "
    r"VSync (?P<vsync>on|off), max fps (?P<max_fps>[0-9]{1,10})")


def world_settings(log: str) -> dict:
    errors, settings = [], {}
    for line in log.splitlines() if isinstance(log, str) else ():
        _, marker, tail = line.partition("Horizon: world settings:")
        if not marker:
            continue
        text, separator, _ = tail.strip().partition(";")
        match = WORLD.fullmatch(text)
        if not separator or not match:
            errors.append(reason("invalid_settings", "world_settings", text))
            continue
        current = {k: int(v) if v.isdigit() else v for k, v in match.groupdict().items()}
        if not settings:
            settings = current
        for key, value in current.items():
            if settings[key] != value:
                errors.append(reason("conflicting_settings", key, value))
    if not settings and not errors:
        errors.append(reason("missing_settings", "world_settings", None))
    return dict(verified=not errors, errors=errors, settings=settings)
