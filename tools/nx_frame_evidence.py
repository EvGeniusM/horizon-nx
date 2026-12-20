"""Read the host's single record independently of the mod-visible game log."""

import json
from pathlib import Path
import re

import nx_profiles
from nx_frames import Trace

HOST_LOG = "logs/frame-host-v1.jsonl"


def external_attempts(text: str, *, emulator: bool) -> list[str]:
    """Report stable diagnostics, never copy arbitrary log lines to the report."""
    markers = ("Failed to load config", "Checking for updates") if emulator else (
        "Horizon update:", "Failed to request Minecraft Services public key",
        "Received malformed Minecraft Services public key data",
    )
    lower = text.lower()
    issues = [marker for marker in markers if marker.lower() in lower]
    if re.search(r"dns (?:error|lookup|resolution|failure)|failed to lookup address|"
                 r"no such host|name or service not known|temporary failure in name resolution|"
                 r"could not resolve host", lower):
        issues.append("DNS request")
    return issues


def object_fields(pairs):
    fields = dict(pairs)
    if len(fields) != len(pairs):
        raise ValueError("duplicate JSON field")
    return fields


def reject_constant(token):
    raise ValueError(f"invalid JSON number: {token}")


def read_evidence(result: Path) -> dict:
    with nx_profiles.local_file(result / HOST_LOG) as stream:
        raw = stream.read()
    if not raw.endswith(b"\n") or raw.count(b"\n") != 1 or b"\r" in raw:
        raise ValueError("expected one LF-terminated host record")
    record = json.loads(raw.decode("utf-8"), object_pairs_hook=object_fields, parse_constant=reject_constant)
    if not isinstance(record, dict):
        raise ValueError("expected host JSON object")
    return record


def u64(value):
    return type(value) is int and 0 <= value < 2**64


def valid_failure(value):
    return (isinstance(value, dict) and value.keys() == {"stage", "code"}
            and value["stage"] in ("setup", "activation", "warmup", "window", "final", "export")
            and isinstance(value["code"], str) and re.fullmatch(r"[a-z][a-z0-9_]*", value["code"]))


def valid_hooks(hooks, enabled):
    if not isinstance(hooks, dict) or hooks.keys() != {"tick", "frame", "hud"}:
        return False
    for counts in hooks.values():
        if not isinstance(counts, dict) or counts.keys() != {"calls", "replies"}:
            return False
        calls, replies = counts["calls"], counts["replies"]
        if not (u64(calls) and u64(replies) and calls == replies and (calls > 0) == enabled):
            return False
    return True


def valid_atlas(atlas, req):
    if req["auto"] is None:
        return atlas is None
    counters = {"radar_mask", "radar_calls", "queries", "min_blips", "max_blips", "visible_peak"}
    if not isinstance(atlas, dict) or atlas.keys() != counters | {"auto", "min_entities"}:
        return False
    if not all(u64(atlas[k]) for k in counters):
        return False
    if atlas["auto"] is not req["auto"] or atlas["radar_mask"] != req["radar_mask"]:
        return False
    if not all(atlas[k] == req["expected_blips"] for k in ("min_blips", "max_blips", "visible_peak")):
        return False
    entities = atlas["min_entities"]
    if req["radar_mask"] == 0:
        return atlas["queries"] == atlas["radar_calls"] == 0 and entities is None
    return atlas["queries"] > 0 and atlas["radar_calls"] > 0 and u64(entities) and entities >= 100


def mismatches(record, expected):
    # JSON equality keeps nested bool, integer and float values distinct.
    return [f"host mismatch: {key}" for key, value in expected.items()
            if json.dumps(record.get(key), sort_keys=True) != json.dumps(value, sort_keys=True)]


def identity_errors(record, meta, manifest_sha256):
    expected = dict(schema=1, capture=meta["capture"], variant=meta["variant"], mode=meta["mode"],
                    manifest_sha256=manifest_sha256)
    return mismatches(record, expected)


def validate_evidence(record: dict, meta: dict, trace: Trace | None, manifest_sha256: str) -> list[str]:
    errors = identity_errors(record, meta, manifest_sha256)
    req = meta["frame_requirements"]
    expected = dict(camera="first_person", cpu="disabled",
                    gpu="disabled", gpu_coverage="unmeasured",
                    offline=dict(single_player=True, updates_blocked=True, services_blocked=True))
    for key in ("components", "runtime_sha256", "render_path", "backend"):
        expected[key] = req[key]
    errors.extend(mismatches(record, expected))
    if record.get("input") not in ("neutral", "unavailable"):
        errors.append("missing or active input")
    if "failure" not in record or record["failure"] is not None:
        errors.append("missing failure field or host reported failure")
    start, end = record.get("start_us"), record.get("end_us")
    if not (u64(start) and u64(end) and trace and trace.run
            and (start, end) == (trace.run.start_us, trace.run.end_us)):
        errors.append("unverified host window boundaries")
    enabled = meta["variant"] != "A"
    if enabled:
        client = min((c.at_us for c in trace.checks if c.stage == "ready" and c.source == "client"),
                     default=None) if trace else None
        activation, ready = record.get("activation_us"), record.get("ready_us")
        if not (u64(activation) and u64(ready) and client is not None
                and activation <= ready <= client <= 120_000_000):
            errors.append("invalid Atlas activation times")
    elif any(record.get(key, False) is not None for key in ("activation_us", "ready_us")):
        errors.append("expected null Atlas activation times")
    if not valid_hooks(record.get("hooks"), enabled):
        errors.append("invalid host hook counts")
    if "atlas" not in record or not valid_atlas(record["atlas"], req):
        errors.append("invalid Atlas radar evidence")
    return errors
