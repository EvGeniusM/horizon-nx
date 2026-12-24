"""NX checks use local fixtures, never the developer's packages or console."""
import csv
from html.parser import HTMLParser
import io
import json
from contextlib import redirect_stderr
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

if sys.platform != 'linux':
    raise unittest.SkipTest('NX build commands require Ubuntu')

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "tools"))
try:
    import nx
    import nx_build
    import nx_frame_report
    import nx_frame_html
    from nx_frame_fixtures import FrameFixture
    import test_ryujinx
    import test_atlas_bench
    import test_atlas_farm
finally:
    sys.path.pop(0)


class NxTools(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)

    def cli(self, *args):
        env = dict(os.environ, HORIZON_NX_MODS=str(self.root / "mods"),
                   HORIZON_NX_BUILD=str(self.root / "build"), HORIZON_NX_CACHE=str(self.root / "cache"))
        return subprocess.run([sys.executable, ROOT / "tools/nx.py", *args], env=env, cwd=self.root,
                              text=True, capture_output=True)

    def test_native_cli_rejects_mixed_inputs(self):
        for command in (["build", "--check-staged"], ["prepare", "--check-staged", "--rev", "HEAD"],
                        ["build", "--port", "x", "--port", "y"], ["build", "--port-rev", "a" * 40]):
            result = self.cli(*command, "--variant", "BASE", "--native")
            self.assertEqual(result.returncode, 2, result.stderr)

    def test_empty_native_never_searches_forks(self):
        with mock.patch.object(os, "umask"), mock.patch.object(nx, "CACHE", self.root), \
                mock.patch.object(nx, "local_mod_inputs",
                side_effect=AssertionError), mock.patch.object(Path, "glob", side_effect=AssertionError), \
                mock.patch.object(nx_build, "native_package") as build, \
                mock.patch.object(sys, "argv", ["nx", "build", "--variant", "BASE", "--native"]), \
                mock.patch.object(nx, "ROOT", self.root), mock.patch.object(nx, "HOME", self.root), \
                mock.patch.object(nx, "BUILD", self.root), mock.patch.object(nx, "DEKO", self.root), \
                mock.patch.object(nx.shutil, "disk_usage", return_value=mock.Mock(free=100 * nx.GIB)):
            self.assertEqual(nx.main(), 0)
            build.assert_called_once()

    def test_frame_report_routes_to_dedicated_parser(self):
        help_text = self.cli("bench", "frames-report", "--help")
        self.assertEqual(help_text.returncode, 0, help_text.stderr)
        self.assertIn("--template", help_text.stdout)
        self.assertIn("--out", help_text.stdout)
        self.assertEqual(self.cli("bench", "frames-report").returncode, 2)

    def test_frame_series_routes_each_local_operation(self):
        for command, option in (("freeze", "--out"), ("reserve", "--before"),
                                ("bind", "--observation"), ("reject", "--after"), ("status", "DIR")):
            with self.subTest(command=command):
                help_text = self.cli("bench", "frames-series", command, "--help")
                self.assertEqual(help_text.returncode, 0, help_text.stderr)
                self.assertIn(option, help_text.stdout)
        self.assertEqual(self.cli("bench", "frames-series", "reserve", "missing").returncode, 2)

    def test_frame_compare_cli(self):
        help_text = self.cli("bench", "frames-compare", "--help")
        self.assertEqual(help_text.returncode, 0, help_text.stderr)
        self.assertIn("--out", help_text.stdout)
        self.assertEqual(self.cli("bench", "frames-compare", "--out", "summary").returncode, 2)
        self.assertFalse((self.root / "summary").exists())

    def test_comparison_links_and_unsafe_diagnostics(self):
        class Page(HTMLParser):
            def handle_starttag(self, tag, attrs):
                if tag == "a":
                    links.append(dict(attrs)["href"])
                tags.add(tag)

            def handle_data(self, data):
                parts.append(data)

        links, tags, parts = [], set(), []
        capture = "dense_A_" + "a" * 32
        unsafe = '<img src="https://invalid.local"><script>alert(1)</script>'
        run = dict(capture=capture, name="A", p95_us=30000, fps=30, position=1, report=True)
        pair = dict(pair=1, order="AP", left=run, right=None, delta_us=None, loss_pct=None)
        excluded = dict(capture="../other", position=2, reason=unsafe, report=True)
        group = dict(kind="atlas", series_id="test", complete=False, valid=False, errors=[unsafe],
                     pairs=[pair], summary=None, qualification=None, excluded=[excluded])
        data = dict(series=[group], missing=["frames", "memory"], delivery_complete=False)
        Page().feed(nx_frame_html.render_comparison(data))
        self.assertFalse(tags & {"img", "script", "iframe"})
        self.assertEqual([link for link in links if link.startswith("runs/")],
                         [f"runs/{capture}/index.html"])
        self.assertIn(unsafe, "".join(parts))
        self.assertIn(capture, "".join(parts))

    def test_comparison_distinguishes_invalid_and_interrupted_series(self):
        group = dict(kind="atlas", series_id="", complete=None, valid=False, pairs=[], excluded=[],
                     errors=["position 3: changed inventory_sha256"], qualification=None)
        data = dict(series=[group], missing=["frames", "memory"], delivery_complete=False)
        failed = nx_frame_html.render_comparison(data)
        self.assertIn("Не удалось проверить серию", failed)
        self.assertNotIn("Серия не завершена", failed)
        self.assertNotIn("Требуется проверка", failed)
        group.update(complete=False, errors=["incomplete at position 1"],
                     qualification=dict(capture_ready=True, cpu_calibrated=True, memory_verified=False))
        interrupted = nx_frame_html.render_comparison(data)
        self.assertIn("Серия не завершена", interrupted)
        self.assertIn("пик и запас памяти", interrupted)

    def test_missing_checkout_never_uses_parent_repository(self):
        result = self.cli("status", "--json")
        self.assertEqual(result.returncode, 0, result.stderr)
        report = json.loads(result.stdout)
        self.assertEqual(set(report["repos"]), {"game", "atlas", "apple", "zoom"})
        self.assertEqual(report["repos"]["game"]["root"], str(ROOT))
        self.assertIn("missing", report["repos"]["zoom"]["error"])
        self.assertFalse((self.root / "cache").exists())

    def test_doctor_reports_all_missing_inputs(self):
        with mock.patch.dict(os.environ, HX_BEVY_HORIZON=str(self.root / "bevy"),
                             HX_DEKO3D_LIB=str(self.root / "deko")):
            result = self.cli("doctor", "--json")
        self.assertEqual(result.returncode, 1, result.stderr)
        problems = "\n".join(json.loads(result.stdout)["errors"])
        for missing in ("atlas", "apple", "zoom", "aarch64-nintendo-horizon.json", "libuam.a"):
            self.assertIn(missing, problems)

    def test_stage_rejects_an_output_in_the_game_before_reading_any_inputs(self):
        result = self.cli("bench", "stage", str(ROOT / ".local/forbidden"), "no.nro", "no.city",
                          "--runtime", "absent", "--variant", "A")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("HORIZON_BENCH_ROOT", result.stderr)
        self.assertFalse((ROOT / ".local/forbidden").exists())

    def test_storage_and_build_gate_share_the_project_budget_and_keep_free_space(self):
        with mock.patch.object(nx, "ROOT", self.root):
            (self.root / ".local").mkdir()
            limit = self.root / ".local/nx-budget-gib"
            self.assertEqual(nx.budget_gib(), 60)
            limit.write_text("100\n")
            self.assertEqual(nx.budget_gib(), 100)
            disk = dict(used_gib=99.99, budget_gib=nx.budget_gib(), free_gib=50, volume="test")
            self.assertFalse(nx.disk_errors(disk))
            self.assertIn("100 GiB", nx.disk_errors(dict(disk, used_gib=100))[0])
            self.assertIn("50 GiB", nx.disk_errors(dict(disk, free_gib=49.99))[0])
            for bad in ("", "0", "-1", "100.5"):
                limit.write_text(bad)
                with self.assertRaises(ValueError):
                    nx.budget_gib()

    def test_archive_uses_only_the_selected_commit(self):
        repo = self.root / "repo"
        repo.mkdir()
        def git(*args):
            return subprocess.check_output(["git", "-C", repo, *args], text=True, env=dict(
                os.environ, GIT_COMMITTER_DATE="2020-01-01T00:00:00Z")).strip()
        git("init", "-q")
        (repo / "src").write_text("committed")
        git("add", "src")
        git("-c", "user.name=NX", "-c", "user.email=nx@example.test", "commit", "-qm", "base")
        rev = git("rev-parse", "HEAD")
        # Build caches use mtimes. A restored source must be newer than the
        # cached artifacts even when packaging a previous commit.
        boundary = 1609459200  # January 2021
        (repo / "src").write_text("changed")
        (repo / "extra").touch()
        with nx_build.archive(repo, rev, self.root) as snapshot:
            self.assertEqual((snapshot / "src").read_text(), "committed")
            self.assertFalse((snapshot / "extra").exists())
            self.assertGreater((snapshot / "src").stat().st_mtime, boundary)
        self.assertEqual((repo / "src").read_text(), "changed")
        self.assertFalse(snapshot.exists())

    def test_host_snapshot_has_build_identity_without_git_metadata(self):
        env = nx.cargo_environment("host")
        self.assertEqual(env["HORIZON_GAME_BUILD_ID"], subprocess.check_output(
            ["git", "-C", ROOT, "rev-parse", "HEAD"], text=True).strip())

    def test_packaging_passes_one_target_mount_and_pinned_origins(self):
        target = self.root / "shared target"
        (self.root / "libuam.a").touch()
        output = self.root / "game.nro"
        output.touch()
        docker = self.root / "docker"
        docker.write_text("""#!/bin/sh
printf '%s\\n' "$@" > "$ARGS"
""")
        docker.chmod(0o700)
        trace = self.root / "args"
        env = dict(os.environ, PATH=f"{self.root}:{os.environ['PATH']}", ARGS=str(trace),
                   HX_DEKO3D_LIB=str(self.root), HX_TARGET_DIR=str(target), HORIZON_GAME_BUILD_ID="a" * 40)
        subprocess.run(["sh", ROOT / "packaging/switch/build-m.sh", output], env=env, check=True,
                       stdout=subprocess.PIPE)
        args = trace.read_text().splitlines()
        self.assertIn(f"{target}:/src/horizon/target", args)
        self.assertIn("HORIZON_SWITCH_API=https://api.github.com", args)
        self.assertIn("HORIZON_SWITCH_DOWNLOADS=https://github.com", args)

    def test_native_mounts_only_selected_sources_and_skips_staged_nro(self):
        docker = self.root / "docker"
        docker.write_text("""#!/bin/sh
printf '%s\\n' "$@"
""")
        docker.chmod(0o700)
        (self.root / "libuam.a").touch()
        env = dict(os.environ, PATH=f"{self.root}:{os.environ['PATH']}", HX_ENTRY_DIR=str(self.root),
                   HX_DEKO3D_LIB=str(self.root), HX_TARGET_DIR=str(self.root / "target"),
                   HX_CHECK_STAGED="1", HX_ENTRY_PACKAGE="nx-entry", HX_ENTRY_BIN="nx-entry",
                   HORIZON_GAME_BUILD_ID="staged", HORIZON_SWITCH_VERSION="0.3.8")
        env.pop("HX_PORT_DIR", None)
        for port in (False, True):
            if port:
                env["HX_PORT_DIR"] = str(self.root / "selected")
            output = self.root / "never.nro"
            args = subprocess.check_output(["sh", ROOT / "packaging/switch/build.sh", "deko3d", output],
                                           env=env, text=True).splitlines()
            self.assertIn(f"{ROOT}:/src/horizon:ro", args)
            self.assertIn(f"{self.root}/src:/src/entry/src:ro", args)
            self.assertEqual([arg for arg in args if ":/src/port" in arg],
                             [f"{self.root}/selected:/src/port:ro"] if port else [])
            self.assertFalse(output.exists())

    def test_temporary_verification_discards_only_its_own_target_on_failure(self):
        existing = self.root / "host"
        existing.mkdir()
        (existing / "cached").write_bytes(b"old")
        with mock.patch.object(nx, "CACHE", self.root), mock.patch.dict(
                os.environ, CARGO_TARGET_DIR=str(existing)):
            with self.assertRaisesRegex(ValueError, "failed"):
                with nx.verify_target(temporary=True):
                    target = Path(os.environ["CARGO_TARGET_DIR"])
                    self.assertEqual(target.parent, self.root)
                    self.assertNotEqual(target, existing)
                    (target / "work").touch()
                    raise ValueError("failed")
            self.assertFalse(target.exists())
            self.assertEqual(Path(os.environ["CARGO_TARGET_DIR"]), existing)
            self.assertEqual((existing / "cached").read_bytes(), b"old")

    def test_frame_capabilities(self):
        manifest = self.root / "Cargo.toml"
        header = "[workspace.metadata.switch]\ncapture-log = true\nframe-route-version = 3\n"
        manifest.write_text(header)
        old_build = nx_build.capabilities(self.root, "M")
        self.assertNotIn("frame_evidence", old_build)
        modes = 'frame-modes = ["performance"]\n'
        evidence = "frame-evidence = 1\n"
        manifest.write_text(header + modes + evidence)
        new_build = nx_build.capabilities(self.root, "M")
        self.assertEqual(new_build.get("frame_modes"), ["performance"])
        self.assertEqual(new_build["frame_evidence"], 1)
        self.assertNotIn("frame_modes", nx_build.capabilities(self.root, "BASE"))
        manifest.write_text(header + 'frame-modes = ["performance", "frames", "diagnostics"]\n' + evidence)
        self.assertEqual(nx_build.capabilities(self.root, "M")["frame_modes"],
                         ["performance", "frames", "diagnostics"])
        for bad_header in (header.replace("true", "false"), header.replace("3", "2"), header.replace("3", "3.0")):
            manifest.write_text(bad_header + modes + evidence)
            with self.subTest(header=bad_header), self.assertRaises(ValueError):
                nx_build.capabilities(self.root, "M")
        for invalid in (modes, evidence, modes + "frame-evidence = true", modes + "frame-evidence = 2",
                        evidence + "frame-modes = []", evidence + 'frame-modes = ["frames"]',
                        evidence + 'frame-modes = ["performance", "frames"]',
                        evidence + 'frame-modes = ["performance", "frames", "frames"]',
                        evidence + 'frame-modes = ["performance", "performance"]'):
            manifest.write_text(header + invalid)
            with self.subTest(invalid=invalid), self.assertRaises(ValueError):
                nx_build.capabilities(self.root, "M")

    def test_frame_route_requires_archived_support_and_mods(self):
        manifest = self.root / "Cargo.toml"
        manifest.write_text("[workspace.metadata.switch]\ncapture-log = true\n")
        self.assertEqual(nx_build.capabilities(self.root, "M"), {"capture_log": True})
        manifest.write_text(manifest.read_text() + "frame-route-version = 3\n")
        self.assertEqual(nx_build.capabilities(self.root, "BASE"), {"capture_log": True})
        self.assertEqual(nx_build.capabilities(self.root, "M"),
                         {"capture_log": True, "frame_route_version": 3})

    def test_controls_differ_by_one_feature(self):
        version, features = nx_build.variant(ROOT, "M")
        standard, base = nx_build.variant(ROOT, "BASE")
        self.assertEqual(version, standard + "M")
        self.assertEqual(set(features) ^ set(base), {"switch-mods"})
        self.assertTrue({"nx-allocator-cache", "deko3d"} <= set(base))

    def test_switch_inputs_follow_the_archived_revision(self):
        repo, build = self.root / "repo", self.root / "build"
        repo.mkdir()
        manifest = repo / "Cargo.toml"
        manifest.write_text("[workspace]\n")
        old = nx_build.sources(repo, build, self.root)
        self.assertEqual(old["lock"], build / "inputs/Cargo.switch.lock")
        self.assertEqual(old["patches"], build / "inputs/switch-patches")
        self.assertIn("workshop", old)
        manifest.write_text("[workspace.metadata.switch]\nvendored = true\n")
        new = nx_build.sources(repo, build, self.root)
        self.assertNotIn("workshop", new)
        self.assertEqual(new["lock"], repo / "packaging/switch/Cargo.switch.lock")
        self.assertEqual(new["config"], repo / "packaging/switch/horizon-patches.toml")
        self.assertEqual(new["patches"], repo / "third_party/patches")
        self.assertIn(str(new["lock"]), nx_build.missing(new))

    def test_digest_tracks_patches_independently_of_absolute_path(self):
        for name in ("left", "right"):
            folder = self.root / name
            folder.mkdir()
            (folder / ".input").write_text("original")
        first = nx_build.digest(self.root / "left")
        self.assertEqual(first, nx_build.digest(self.root / "right"))
        (self.root / "left/.input").write_text("updated")
        self.assertNotEqual(first, nx_build.digest(self.root / "left"))


class FrameReportCLI(FrameFixture, unittest.TestCase):
    def report(self, result, template, out):
        with redirect_stderr(io.StringIO()):
            return nx_frame_report.main([str(result), "--template", str(template), "--out", str(out)])

    def test_run_bundle(self):
        from test_nx_frame_html import Payload

        result, template, record = self.detailed()
        host = result / "logs/frame-host-v1.jsonl"
        host.write_text(json.dumps(record) + "\n")
        out = self.root / "report"
        self.assertEqual(self.report(result, template, out), 0)
        self.assertEqual({p.name for p in out.iterdir()}, {"index.html", "summary.json", "frames.csv"})
        summary = json.loads((out / "summary.json").read_bytes())
        with (out / "frames.csv").open() as stream:
            row, = csv.DictReader(stream)
        self.assertEqual((row["run_id"], summary["capture"]), (result.name, result.name))
        page = Payload()
        page.feed((out / "index.html").read_text(encoding="utf-8"))
        page.close()
        data, = page.records
        item, = data["rows"]
        self.assertEqual(item["frame_id"], row["frame_id"])
        self.assertEqual(data["summary"]["capture"], result.name)
        self.assertEqual(item["gpu_status"], row["gpu_status"])
        self.assertEqual(item["wall_us"], int(row["wall_us"]))
        self.assertEqual(int(row["wall_us"]), summary["p95_us"])
        self.assertEqual((row["gpu_status"], row["valid"]), ("unsupported", "True"))
        record.update(failure={"stage": "setup", "code": "input"}, input=None)
        host.write_text(json.dumps(record) + "\n")
        (result / "frames-v1.csv").unlink()
        failure = self.root / "failure"
        self.assertEqual(self.report(result, template, failure), 1)
        diagnosis = json.loads((failure / "summary.json").read_bytes())
        self.assertEqual(diagnosis["failure"], record["failure"])
        self.assertNotIn("fps", diagnosis)
        self.assertEqual(len((failure / "frames.csv").read_text().splitlines()), 1)
        (result / "bench.json").unlink()
        partial = self.root / "partial"
        self.assertEqual(self.report(result, template, partial), 1)
        self.assertEqual(json.loads((partial / "summary.json").read_bytes())["expected_mode"], "diagnostics")

    def test_report_refuses_overwrite(self):
        result, template, record = self.capture("A", smoke=True)
        (result / "logs/frame-host-v1.jsonl").write_text(json.dumps(record) + "\n")
        existing = self.root / "existing"
        existing.mkdir()
        link = self.root / "link"
        link.symlink_to(existing)
        for out in (existing, link, link / "sub", result / "out", template.parent / "out"):
            with self.subTest(out=out):
                self.assertEqual(self.report(result, template, out), 2)
        self.assertFalse(any(existing.iterdir()))
        # Ubuntu resolves //tmp and /tmp to the same directory, pathlib keeps different anchors.
        for parent in (result, template.parent):
            alias = Path("/" + str(parent)) / "alias-out"
            self.assertEqual(self.report(result, template, alias), 2)
            self.assertFalse(alias.exists())
        self.assertEqual(self.report(Path("/" + str(result)), template, result / "other"), 2)
        self.assertFalse((result / "other").exists())
        dest = self.root / "new"
        with mock.patch.object(nx_frame_report, "write_data", side_effect=OSError("interrupted")):
            self.assertEqual(self.report(result, template, dest), 2)
        self.assertFalse(dest.exists())
        with nx_frame_report.publish_directory(dest) as scratch:
            scratch.mkdir()
            (scratch / "own").touch()
        self.assertTrue((dest / "own").is_file())
        raced = self.root / "raced"
        with self.assertRaises(FileExistsError):
            with nx_frame_report.publish_directory(raced) as scratch:
                scratch.mkdir()
                (scratch / "own").touch()
                raced.mkdir()
        self.assertFalse(any(raced.iterdir()))
        (result / "alias").symlink_to(template)
        self.assertEqual(self.report(result, template, self.root / "unsafe"), 2)
        self.assertFalse((self.root / "unsafe").exists())


def load_tests(loader, suite, pattern):
    """Include the isolated Switch tools in both NX checks and normal discovery."""
    for module in (test_ryujinx, test_atlas_bench, test_atlas_farm):
        suite.addTests(loader.loadTestsFromModule(module))
    return suite


class VerificationReports(unittest.TestCase):
    def test_equal_counts_do_not_hide_a_different_failure(self):
        old = "    FAIL: test_known (a.Tests.test_known)\n  Layers: fail (1 s)"
        new = "    ERROR: test_new (a.Tests.test_new)\n  Layers: fail (2 s)"
        self.assertEqual(nx.failures(new) - nx.failures(old), {"a.Tests.test_new"})
        self.assertIn("Layers", nx.failures(new))

    def test_passing_python_fixtures_do_not_count_as_rust_failures(self):
        log = """  Python tests...
    test fixture_deliberately_fails ... FAILED
      launcher tests: fail (0 s)
  Python tests: pass (2 s)
  tests: workspace...
    test actual_failure ... FAILED
  tests: workspace: fail (3 s)
"""
        self.assertEqual(nx.failures(log), {"tests: workspace", "actual_failure"})
