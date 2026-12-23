"""One build, hand-ordered paired trials and restartable PC launch records."""

import json
import sys
import unittest

from nx_frame_fixtures import FrameFixture, TOOLS, bench, memory_evidence, nx_profiles

sys.path.insert(0, str(TOOLS))
try:
    import nx_frame_series as series
    from nx_frame_report import build_report
    from nx_frame_run import inspect_run
finally:
    sys.path.pop(0)


def write(path, obj):
    path.write_text(json.dumps(obj) + "\n")
    return path


class SeriesFixture(FrameFixture):
    orders = dict(atlas="APPAAP", frames="PFFPPF", memory="FDDFFD")

    def stage_reference(self, label, epsilon=None):
        folder = self.root / label
        folder.mkdir()
        source = folder / bench.FOLDER
        mode = {"F": "frames", "D": "diagnostics"}.get(label[-1], "performance")
        bench.stage(source, self.nro, None if label == "A" else self.member, self.city,
                    "A" if label == "A" else "B", False, runtime=self.runtime,
                    scenario="farm-idle-v1", mode=mode, cpu_epsilon_us=epsilon)
        nx_profiles.new(source, folder / "run")
        nx_profiles.archive(folder / "run", folder / "transfer" / bench.FOLDER, reusable=True)

    def setUp(self):
        super().setUp()
        self.ids = []
        self.nro = self.frame_binary(evidence=True, detailed=True)
        self.member = self.frame_member(evidence=True)
        for label in ("A", "P", "F", "D", "pilotF", "pilotD"):
            self.stage_reference(label, 10 if label in ("F", "D") else None)
        world = json.loads((self.root / "P/run/bench.json").read_bytes())["world_sha256"]
        self.clocks = dict(device="Lite", console_mode="handheld", cache="warm", source="fixture",
                           profile="high", method="local", unit="MHz", mhz=["1020", "460.8", "1331"],
                           step_mhz=[None]*3, rounding=["exact"]*3)
        graphics = dict(render_distance=8, simulation_distance=6, lod_distance=0, lod_used=0,
                        far_detail="Full", resolution_scale=100, vsync="on", max_fps=60)
        write(self.root / "conditions.json", dict(world_sha256=world, clocks=self.clocks, graphics=graphics))
        pilots = []
        for label in ("pilotF", "pilotD", "P"):
            _, result, observation = self.launch(label)
            template = self.root / label / "run/bench.json"
            report = self.root / label / "report/summary.json"
            report.parent.mkdir()
            write(report, build_report(inspect_run(result, template)).summary)
            pilots.append(dict(template=str(template.relative_to(self.root)), transfer=f"{label}/transfer",
                               result=str(result.relative_to(self.root)), report=str(report.relative_to(self.root)),
                               observation=str(observation.relative_to(self.root))))
        self.pilots = write(self.root / "pilots.json", dict(
            version=1, pilots=pilots, nro=str(self.nro.relative_to(self.root)), conditions="conditions.json"))
        self.qualification = series.qualify(self.pilots, self.root / "ready")
        self.assertTrue(self.qualification["capture_ready"])
        self.assertTrue(self.qualification["cpu_calibrated"])

    def result(self, variant, smoke, evidence=True, mode="performance", epsilon=None):
        capture = f"dense_{variant}_{len(self.ids)+1:032x}"
        return self.capture_files(self.root / "data", self.root / self.label / "run/bench.json", capture)

    def launch(self, label):
        self.label = label
        if label in ("A", "P"):
            result, _, record = self.capture("A" if label == "A" else "B")
        else:
            result, _, record = self.detailed("frames" if label.endswith("F") else "diagnostics",
                                              epsilon=None if label.startswith("pilot") else 10)
            if label.startswith("pilot"):
                busy = dict(kind="busy", requested_us=1000, wall_us=1000, delta_ticks=19200, error=None)
                sleep = dict(kind="sleep", requested_us=10000, wall_us=10000, delta_ticks=0, error=None)
                record["calibration"].update(kind="pilot", epsilon_us=10, pairs=[busy]*32 + [sleep]*4)
            # All four measured calls ran, three finished in the same microsecond.
            path = result / "frames-v1.csv"
            rows = path.read_text().splitlines()
            rows[3] = rows[3].replace(",46000000,", ",45999900,")
            rows[4:4] = ["span,main,10,,5,45999900,46000000,0,0,,,,,",
                         "span,main,11,10,45,45999900,45999980,0,0,,,,,"]
            footer = rows[-1].split(",")
            for i in (4, 13):
                footer[i] = str(int(footer[i]) + 2)
            rows[-1] = ",".join(footer)
            path.write_text("\n".join(rows) + "\n")
            for phase in (5, 44, 45, 46, 47):
                count = int(phase in (5, 45))
                record["sources"].append(dict(phase=phase, rows=count, starts=1, zero_us=1-count,
                                              clipped_start=0, mod_id=None, hook_id=None))
            lane = record["lanes"]["main"]
            lane.update(starts=lane["starts"]+5, rows=lane["rows"]+2, zero_us=5, output_peak=lane["rows"]+2)
        record["memory_budget"] = memory_evidence(record, dict(unavailable="before_unavailable"))
        write(result / "logs/frame-host-v1.jsonl", record)
        with (result / "logs/latest.log").open("a") as stream:
            stream.write("Horizon: world settings: render distance 8, simulation distance 6, LOD Distance 0 "
                         "(0 used), Far Detail Full, resolution scale 100%, VSync on, max fps 60; fixture\n")
        folder = self.root / "observations" / result.name
        folder.mkdir(parents=True)
        profile = bench.digest(self.root / label / "transfer" / bench.FOLDER / "profile.hzb")
        before = write(folder / "before.json", dict(ids=self.ids, profile_sha256=profile))
        self.ids.append(result.name)
        sample = folder / "sample.txt"
        sample.write_text(result.name)
        observation = dict(self.clocks, capture=result.name, after=self.ids[::-1], profile_sha256=profile,
                           start_us=16000000, end_us=46000000, evidence=sample.name,
                           evidence_sha256=bench.digest(sample), stable=True, throttled=False)
        return before, result, write(folder / "observation.json", observation)

    def config(self, kind):
        def side(name):
            return dict(name=name, template=f"{name}/run/bench.json", transfer=f"{name}/transfer")

        left, right = self.orders[kind][:2]
        return write(self.root / f"{kind}.json", dict(
            version=1, series_id=f"test-{kind}", kind=kind, nro=str(self.nro.relative_to(self.root)),
            left=side(left), right=side(right), order=[["L", "R"], ["R", "L"], ["L", "R"]],
            conditions="conditions.json", calibration=None if kind == "atlas" else "ready/calibration.json",
            qualification="ready/qualification.json"))

    def trial(self, kind, count=6, *, config=None):
        dest = self.root / "series" / kind
        series.freeze(config or self.config(kind), dest)
        for label in self.orders[kind][:count]:
            before, result, observation = self.launch(label)
            series.reserve(dest, before)
            entry = series.bind(dest, result, observation)
            self.assertEqual(entry["status"], "accepted", entry)
        return dest


class FrameSeries(SeriesFixture, unittest.TestCase):
    def test_freeze_one_factor(self):
        captures = set()
        for kind, order in self.orders.items():
            dest = self.trial(kind)
            self.assertTrue(series.status(dest)["complete"])
            slots = series.load_series(dest)
            self.assertEqual([s.position for s in slots], list(range(1, 7)))
            self.assertEqual("".join(s.template.parents[1].name for s in slots), order)
            captures.update(s.result.name for s in slots)
            self.assertTrue(series.load_plan(dest)["differences"])
        self.assertEqual(len(captures), 18)

    def test_reject_bad_inputs(self):
        config = self.config("atlas")
        base = json.loads(config.read_bytes())
        dest = self.root / "bad"
        for change in (dict(right=dict(base["right"], template="F/run/bench.json")),
                       dict(order=[["L", "R"]]*3), dict(conditions="../conditions.json")):
            with self.subTest(change=change), self.assertRaises(ValueError):
                series.freeze(write(config, base | change), dest)
        write(config, base)
        boot = self.root / "P/transfer" / bench.FOLDER
        for path in (self.nro, boot / "horizon.nro", boot / "profile.hzb",
                     self.root / next(iter(bench.atlas_farm.common_mods()))):
            original = path.read_bytes()
            path.write_bytes(original + b"!")
            with self.subTest(path=path), self.assertRaises(ValueError):
                series.freeze(config, dest)
            path.write_bytes(original)
        self.assertFalse(dest.exists())

    def test_invalid_conditions_fail_before_freeze(self):
        path = self.root / "conditions.json"
        base = json.loads(path.read_bytes())
        dest = self.root / "bad"
        for change in (dict(graphics={"render_distance": 8}),
                       dict(graphics=dict(base["graphics"], vsync=True)),
                       dict(graphics=dict(base["graphics"], lod_used=False)),
                       dict(clocks=dict(self.clocks, mhz="123")),
                       dict(clocks=dict(self.clocks, rounding=["exact", "exact", None]))):
            write(path, base | change)
            with self.subTest(change=change), self.assertRaises(ValueError):
                series.freeze(self.config("atlas"), dest)
            self.assertFalse(dest.exists())

    def test_differing_templates(self):
        self.stage_reference("alternateD", 11)
        path = self.config("memory")
        config = json.loads(path.read_bytes())
        config["right"].update(template="alternateD/run/bench.json", transfer="alternateD/transfer")
        with self.assertRaisesRegex(ValueError, "frame_detail"):
            series.freeze(write(path, config), self.root / "bad")
        for kind, label, key, value in (("atlas", "P", "radar_mask", 15),
                                         ("atlas", "P", "components", [{}]*4),
                                         ("atlas", "P", "world_sha256", "0"*64)):
            path = self.root / label / "run/bench.json"
            original = path.read_bytes()
            data = json.loads(original)
            target = data if key == "world_sha256" else data.get("frame_detail", data["frame_requirements"])
            target[key] = value
            write(path, data)
            with self.subTest(key=key), self.assertRaises(ValueError):
                series.freeze(self.config(kind), self.root / "bad")
            path.write_bytes(original)

    def test_bind_once(self):
        dest = self.trial("atlas", 0)
        before, result, observation = self.launch("A")
        series.reserve(dest, before)
        self.assertTrue(series.status(dest)["open"])
        with self.assertRaises(ValueError):
            series.reserve(dest, before)
        self.assertEqual(series.bind(dest, result, observation)["status"], "accepted")
        with self.assertRaises(ValueError):
            series.bind(dest, result, observation)
        before, result, observation = self.launch("P")
        series.reserve(dest, before)
        (result / "frames-v1.csv").unlink()
        failure = series.bind(dest, result, observation)
        self.assertEqual(failure["status"], "rejected")
        self.assertIsNone(failure["trace_sha256"])
        self.assertEqual([slot.status for slot in series.load_series(dest)], ["superseded", "rejected"])
        self.assertEqual(series.status(dest)["next"]["attempt"], 2)
        for code, new in (("no_result", []), ("ambiguous_ids", ["x", "y"]), ("interrupted", [])):
            before, _, _ = self.launch("A")
            series.reserve(dest, before)
            after = write(before.with_name("after.json"), dict(ids=self.ids[:-1]+new))
            self.assertEqual(series.reject(dest, code, after)["reason"], code)
        self.assertEqual(series.status(dest)["next"]["position"], 1)
        with self.assertRaises(ValueError):
            series.reject(dest, "no_result", after)

    def test_observation_and_order(self):
        dest = self.trial("atlas", 0)
        for fault in ("wrong_side", "duplicate", "evidence", "missing_clock", "pilot"):
            before, result, observation = self.launch("P" if fault == "wrong_side" else "A")
            data = json.loads(observation.read_bytes())
            if fault == "wrong_side":
                profile = bench.digest(self.root / "A/transfer" / bench.FOLDER / "profile.hzb")
                write(before, dict(ids=self.ids[:-1], profile_sha256=profile))
                data.update(profile_sha256=profile)
            if fault == "duplicate":
                data["after"].append(result.name)
            if fault == "evidence":
                data["evidence"] = "../sample.txt"
            if fault == "missing_clock":
                del data["mhz"]
            if fault == "pilot":
                result = self.root / "data" / self.ids[2]
                data.update(capture=result.name, after=[result.name])
                write(before, dict(ids=[], profile_sha256=data["profile_sha256"]))
            series.reserve(dest, before)
            entry = series.bind(dest, result, write(observation, data))
            self.assertEqual(entry["status"], "rejected", fault)

    def test_previous_ids_never_become_new(self):
        for kind, reason in (("atlas", "no_result"), ("frames", "ambiguous_ids")):
            dest = self.trial(kind, 0)
            label = self.orders[kind][0]
            before, result, observation = self.launch(label)
            initial = json.loads(before.read_bytes())
            older = dict(initial, ids=[result.name] if reason == "no_result" else [])
            path = write(before.with_name("older.json"), older)
            series.reserve(dest, path)
            after = [result.name] if reason == "no_result" else [result.name, "other"]
            series.reject(dest, reason, write(before.with_name("older-after.json"), dict(ids=after)))
            series.reserve(dest, before)
            entry = series.bind(dest, result, observation)
            self.assertEqual(entry["status"], "rejected")
            self.assertIn("repeated", entry["reason"])
            self.assertEqual(series.status(dest)["next"]["attempt"], 3)

    def test_replay_rechecks_sources(self):
        dest = self.trial("atlas", 1)
        slot = series.load_series(dest)[0]
        observation = self.root / slot.record["observation_path"]
        for path in (observation, observation.with_name("sample.txt"), observation.with_name("before.json"),
                     slot.result / "bench.json", self.root / "atlas.json"):
            original = path.read_bytes()
            path.write_bytes(original + b" ")
            with self.subTest(path=path), self.assertRaises(ValueError):
                series.status(dest)
            path.write_bytes(original)
        before, _, _ = self.launch("P")
        before.write_text('{"ids":[], ' + before.read_text()[1:])
        with self.assertRaises(ValueError):
            series.reserve(dest, before)
        self.assertFalse(series.status(dest)["open"])

    def test_bad_result_path_does_not_lock_series(self):
        capture = "dense_A_" + "f"*32
        parent = self.root / capture
        dest = parent / ("dense_A_" + "e"*32)
        series.freeze(self.config("atlas"), dest)
        nested = dest / capture
        nested.mkdir()
        alias = self.root / "alias"
        alias.symlink_to(parent, target_is_directory=True)
        for attempt, bad in enumerate((dest, dest / "journal", parent, nested,
                                       self.root / "data", alias / dest.name), 1):
            before, _, observation = self.launch("A")
            series.reserve(dest, before)
            rejected = series.bind(dest, bad, observation)
            self.assertEqual(rejected["status"], "rejected")
            state = series.status(dest)
            self.assertFalse(state["open"])
            self.assertEqual(state["next"]["attempt"], attempt + 1)
            self.assertNotIn("result", rejected)
            self.assertNotIn("inventory_sha256", rejected)
            self.assertEqual(rejected["after"], self.ids[::-1])
            self.assertEqual(rejected["observation_sha256"], bench.digest(observation))
        before, result, observation = self.launch("A")
        series.reserve(dest, before)
        self.assertEqual(series.bind(dest, result, observation)["status"], "accepted")

    def test_freeze_cannot_modify_inputs_or_journal(self):
        dest = self.trial("atlas", 0)
        config = self.root / "atlas.json"
        pilot = self.root / "data" / self.ids[0]
        alias = self.root / "alias"
        alias.symlink_to(pilot, target_is_directory=True)
        for folder in (dest / "journal", self.root / "A/transfer" / bench.FOLDER,
                       self.root / "P/run" / bench.FOLDER, self.root / "pilotF/run", pilot, alias):
            with self.subTest(folder=folder):
                with self.assertRaises((ValueError, OSError)):
                    series.freeze(config, folder / "extra/subdir")
                self.assertFalse((folder / "extra").exists())
                self.assertFalse(series.status(dest)["open"])

    def test_status_checks_order_even_before_first_launch(self):
        folder = self.trial("atlas", 0)
        plan = folder / "plan.json"
        write(plan, json.loads(plan.read_bytes()) | {"order": []})
        (folder / "plan.sha256").write_text(bench.digest(plan))
        with self.assertRaisesRegex(ValueError, "order"):
            series.status(folder)
        self.assertEqual(list((folder / "journal").iterdir()), [])

    def test_raw_hashes(self):
        dest = self.trial("atlas", 2)
        before, _, _ = self.launch("P")
        for path in (self.root / "P/run/bench.json", self.root / "P/run/manifest.json",
                     dest / "plan.json", self.root / "ready/qualification.json"):
            original = path.read_bytes()
            path.write_bytes(original+b" ")
            with self.subTest(path=path), self.assertRaises(ValueError):
                series.reserve(dest, before)
            path.write_bytes(original)
        path = series.load_series(dest)[0].result / "logs/latest.log"
        path.write_text(path.read_text()+"\n")
        with self.assertRaises(ValueError):
            series.load_series(dest)
