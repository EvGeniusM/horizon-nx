"""Round-trip the standalone viewer's data through an HTML parser."""

from html.parser import HTMLParser
import json
import sys
import unittest

from nx_frame_fixtures import TOOLS
from test_nx_frame_report import project, read, SAMPLE

sys.path.insert(0, str(TOOLS))
try:
    from nx_frame_html import render_run
finally:
    sys.path.pop(0)


class Payload(HTMLParser):
    def __init__(self, report=None):
        super().__init__()
        self.records = []
        self.images = []
        self.in_payload = False
        if report is not None:
            self.feed(render_run(report))
            self.close()

    def handle_starttag(self, tag, attrs):
        if tag == "script":
            self.in_payload = dict(attrs).get("id") == "frame-data"
        if tag == "img":
            self.images.append(attrs)

    def handle_endtag(self, tag):
        if tag == "script":
            self.in_payload = False

    def handle_data(self, data):
        if self.in_payload:
            self.records.append(json.loads(data))


class Viewer(unittest.TestCase):
    def test_safe_payload(self):
        report = project(read(SAMPLE))
        names = {"9": "</script><img src=x onerror=alert(1)>", "10": 'Хук "ёж" 🌍'}
        report.summary["observed"] = {"hook_names": names}
        ids = [2**63 + 1, 2**63 + 2]
        for key, number in zip(("3", "4"), ids):
            report.detail["spans"][key]["request_id"] = number
        report.rows[0]["delta_ticks"] = ids[0]
        page = Payload(report)
        self.assertEqual(page.images, [])
        data, = page.records
        spans = data["detail"]["spans"]
        self.assertEqual([spans[k]["request_id"] for k in ("3", "4")], list(map(str, ids)))
        self.assertEqual(data["summary"]["observed"]["hook_names"], names)
        self.assertEqual(data["rows"][0]["delta_ticks"], str(ids[0]))

    def test_frame_links(self):
        report = project(read(SAMPLE))
        data, = Payload(report).records
        row = data["rows"][1]
        self.assertEqual(row["frame_id"], "1")
        self.assertEqual(row["delta_ticks"], "231")
        self.assertEqual(row["wall_us"], 10)
        self.assertEqual(data["summary"]["long"]["frame_ids"], ["0", "1"])
        frame = data["detail"]["frames"][row["frame_id"]]
        self.assertEqual(frame["gpu"]["submit_id"], "22")
        call = next(part for part in frame["parts"] if part["span_id"] == "4")
        self.assertTrue(call["continued"])
        span = data["detail"]["spans"][call["span_id"]]
        self.assertEqual((span["parent_id"], span["start_frame_id"]), ("3", "0"))
        self.assertEqual(report.rows[1]["frame_id"], 1)
