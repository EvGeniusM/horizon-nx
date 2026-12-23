"""Embed a verified report in a single offline document."""

from html import escape
import json
import re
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


SERIES = {
    "atlas": ("Влияние Atlas", "P − A", "Добавление Atlas с пробами"),
    "frames": ("Цена записи", "F − P", "Подробная запись на B"),
    "memory": ("Цена снимков", "D − F", "Два снимка памяти на B"),
}

COMPARISON_HEAD = """<!doctype html>
<html lang="ru">
<meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Horizon NX · Сравнение кадров</title>
<style>
*{box-sizing:border-box}
body{margin:auto;max-width:1380px;padding:20px clamp(14px,3vw,48px) 48px;background:#10161e;color:#f1f5fb;
font:14px/1.5 system-ui,sans-serif;font-variant-numeric:tabular-nums;overflow-wrap:anywhere}
header,h2,.facts{display:flex;align-items:baseline;gap:6px 16px;flex-wrap:wrap}
header{border-bottom:1px solid #364557;padding-bottom:12px}
h1,h2,p{margin:0} h1{font-size:22px;letter-spacing:-.02em}h2{font-size:18px;margin:24px 0 6px}
header span,h2 span{margin-right:auto}a,summary{color:#85bdff;text-underline-offset:3px}
a:focus-visible,summary:focus-visible{outline:2px solid #ffc065;outline-offset:3px}
small,.note{font-weight:400;font-size:13px;color:#b3c2d4}
.note{margin:6px 0}strong{font-size:16px}.ok{color:#68e0c3}.warn{color:#ffc065}
.facts{background:#19232f;padding:10px 14px;gap:4px 24px}
.facts b{font-size:20px;white-space:nowrap}.facts p{flex-basis:100%}
.row{display:grid;grid-template-columns:90px repeat(2,minmax(0,1fr)) minmax(128px,16%) 96px;
align-items:center;gap:6px 16px;padding:9px 14px;border-bottom:1px solid #364557}
.row small,.row a{display:block}.row a,code{font:12px/1.55 ui-monospace,monospace}
.row div:last-child{text-align:right}
.bar{margin:4px 0;background:linear-gradient(90deg,transparent 49.5%,#8c9fb4 49.5% 50.5%,transparent 50.5%)}
.bar i{display:block;height:5px;background:#68e0c3}.bar i.positive{background:#85bdff}
details{margin-top:12px}summary{cursor:pointer;width:fit-content}ul{padding-left:22px}
@media(max-width:820px){.row{grid-template-columns:1fr 1fr;padding:10px 2px}
.row div:first-child{grid-column:span 2}.row div:first-child small{display:inline;margin-left:10px}}
</style>
<header><h1>Сравнение кадров</h1><span class="note">Horizon NX · farm-idle-v1</span>
<a href="pairs.csv">Пары CSV</a><a href="comparison.json">Данные JSON</a></header>
<p class="note">A — без Atlas · P — с Atlas · F — с записью кадров · D — с записью и снимками.
Разность p95 всегда считается справа минус слева. Знак «+» у падения FPS означает замедление.</p>
"""


def number(value, digits=3, *, signed=False):
    if value is None:
        return "—"
    sign = "+" if signed and value > 0 else ""
    return sign + f"{value:.{digits}f}".replace(".", ",").replace("-", "−")


def milliseconds(value, signed=True):
    return "—" if value is None else number(value / 1000, signed=signed) + " мс"


def percent(value):
    if value is None:
        return "—"
    # Preserve the side of the budget threshold even for nearly equal FPS.
    if value != 3 and round(value, 3) == 3:
        return "&gt;3%" if value > 3 else "&lt;3%"
    return number(value, signed=True) + "%"


def run_link(run):
    capture = run.get("capture") or ""
    if run.get("report") and re.fullmatch("dense_[AB]_[0-9a-f]{32}", capture):
        return f'<a href="runs/{capture}/index.html">{capture}</a>'
    return f'<code>{escape(capture or "ID отсутствует")}</code>'


def comparison_run(run):
    if not run:
        return '<div class="note">Нет результата</div>'
    quality = []
    for key, title in (("coverage", "все"), ("long_coverage", "длинные")):
        if run.get(key) is not None:
            quality.append(f"{title} {number(run[key] * 100, 2)}%")
    if run.get("gpu_coverage"):
        quality.append("GPU " + escape(run["gpu_coverage"]))
    return (f'<div><b>{escape(run["name"])}</b> · p95 {milliseconds(run.get("p95_us"), False)}'
            f' · {number(run.get("fps"), 2)} FPS{run_link(run)}'
            f'<small>{" · ".join(quality)}</small></div>')


def pair_row(pair, scale):
    delta = pair["delta_us"]
    graph = ""
    if delta:
        width = 50 * abs(delta) / scale
        left = 50 if delta > 0 else 50 - width
        color = "positive" if delta > 0 else "negative"
        graph = (f'<div class="bar" aria-hidden="true"><i class="{color}" '
                 f'style="margin-left:{left:.3f}%;width:{width:.3f}%"></i></div>')
    return (f'<div class="row"><div>Пара {pair["pair"]}<small>{" → ".join(escape(pair["order"]))}</small></div>'
            + comparison_run(pair["left"]) + comparison_run(pair["right"])
            + f'<div><small>Δ p95</small><strong>{milliseconds(delta)}</strong>{graph}</div>'
              f'<div><small>Падение FPS</small>{percent(pair["loss_pct"])}</div></div>')


def verdict(kind, stats):
    if kind == "atlas":
        direction = {"increase": "Рост p95 во всех парах", "decrease": "Снижение p95 во всех парах",
                     "mixed": "Нет устойчивого направления"}[stats["direction"]]
        effect = "Эффект ≥3 мс воспроизводится" if stats["reproducible"] else "Эффект ≥3 мс не подтверждён"
        return (f'{direction}. {effect}. Рост ≥3 мс в {stats["positive_count"]}/3, '
                f'снижение ≥3 мс в {stats["negative_count"]}/3.')
    if kind == "frames":
        budget = "Бюджет соблюдён" if stats["budget_passed"] else "Бюджет превышен"
        return f"{budget}. Пределы медиан — +1 мс к p95 и 3% падения FPS."
    return "Влияние снимков оценивается отдельно. Лимит записи здесь не применяется."


def comparison_section(group):
    kind = group["kind"]
    title, formula, label = SERIES.get(kind, ("Неизвестная серия", "", ""))
    parts = [f'<section><h2>{title} <span class="note">{formula} · {label}</span>'
             f'<small>{escape(group.get("series_id") or "")}</small></h2>']
    stats = group.get("summary")
    if group["valid"] and group["complete"] and stats:
        warning = ' <span class="warn">· величина нестабильна</span>' if stats["unstable"] else ""
        parts.append(f'<div class="facts"><b>Медиана Δ p95 {milliseconds(stats["median_us"])}</b>'
                     f'<span>От {milliseconds(stats["min_us"])} до {milliseconds(stats["max_us"])}</span>'
                     f'<span>Размах {milliseconds(stats["spread_us"], False)}</span>'
                     f'<span>Медиана падения FPS {percent(stats["median_loss_pct"])}</span>'
                     f'<p>{verdict(kind, stats)}{warning}</p></div>')
    else:
        text = {None: "Не удалось проверить серию", False: "Серия не завершена",
                True: "Данные непригодны"}[group["complete"]]
        parts.append(f'<strong class="warn">{text}. Вывода по трём парам нет.</strong>')
    parts.extend(f'<p class="warn">{escape(error)}</p>' for error in group["errors"])
    scale = max((abs(pair["delta_us"] or 0) for pair in group["pairs"]), default=0)
    parts.extend(pair_row(pair, scale) for pair in group["pairs"])
    if group["excluded"]:
        parts.append(f'<details><summary>Вне зачёта · {len(group["excluded"])}</summary><ul>')
        for item in group["excluded"]:
            reason = "Пилот" if item["reason"] == "pilot" else escape(item["reason"])
            position = f'Позиция {item["position"]} · ' if item.get("position") else ""
            parts.append(f'<li>{position}{run_link(item)} · {reason}</li>')
        parts.append('</ul></details>')
    return "".join(parts) + "</section>"


def render_comparison(data: dict) -> str:
    """Render a portable summary with links to the independently readable run bundles."""
    parts = [COMPARISON_HEAD]
    if data["delivery_complete"]:
        parts.append('<p class="ok">Три серии и квалификация проверены.</p>')
    else:
        parts.append('<p class="warn">Комплект неполный.</p>')
    if data["missing"]:
        parts.append('<p>Нет серий — ' + ", ".join(SERIES[k][0] for k in data["missing"]) + ".</p>")
    for key, label in (("capture_ready", "готовность к записи"), ("cpu_calibrated", "калибровка CPU"),
                       ("memory_verified", "пик и запас памяти")):
        if any(g["qualification"] is not None and not g["qualification"][key] for g in data["series"]):
            parts.append(f'<p class="warn">Требуется проверка — {label}.</p>')
    order = {kind: i for i, kind in enumerate(SERIES)}
    parts.extend(comparison_section(g) for g in sorted(data["series"], key=lambda g: order.get(g["kind"], 3)))
    parts.append('<p class="note">Сводные значения — медианы по трём парам. Шкала полос общая внутри серии. '
                 'Под ссылками указано покрытие разметки по времени всех и длинных кадров.</p></html>')
    return "\n".join(parts)
