"""Embed a verified report in a single offline document."""

import json
from pathlib import Path
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from nx_frame_report import Report


def browser_data(value, key=""):
    """Keep identifier references consistent, including lists indexed by status."""
    if isinstance(value, dict):
        return {k: browser_data(v, "id" if key.endswith("_status_ids") else k)
                for k, v in value.items()}
    if isinstance(value, list):
        return [browser_data(v, key) for v in value]
    if type(value) is int and (
        key.endswith(("_id", "_ids"))
        or key in {"id", "received_in", "delta_ticks", "coverage_warnings", "missing_cpu",
                   "missing_gpu", "balance_errors"}
        or abs(value) >= 2**53
    ):
        return str(value)
    return value


def render_run(report: "Report") -> str:
    template = Path(__file__).with_name("nx_frame_view.html").read_text(encoding="utf-8")
    payload = browser_data(dict(summary=report.summary, rows=report.rows, detail=report.detail))
    data = json.dumps(payload, ensure_ascii=False, allow_nan=False, separators=(",", ":"))
    return template.replace("<!--FRAME_DATA-->", data.replace("<", r"\u003c"), 1)
