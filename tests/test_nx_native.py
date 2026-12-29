"""Native selections are pinned to snapshots, independent of the working copy."""
from pathlib import Path
import subprocess
import os
import sys
import tempfile
import unittest

if sys.platform != "linux":
    raise unittest.SkipTest("NX builds require Ubuntu")

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tools"))
try:
    import nx_native
    import nx_build
finally:
    sys.path.pop(0)


class NativeSelection(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.port = self.root / "port.toml"
        self.git("init", "-q")
        (self.root / "Cargo.toml").write_text('[package]\nname="sample"\nversion="1.0.0"\n')
        (self.root / "data").mkdir()
        (self.root / "data/key").write_text("one")
        self.fields = dict(schema=1, id="sample", version="1.0.0", target="switch",
                           base="0.3.8", api="nx-native-v1", requires=["map-host-v1"],
                           register="register", manifest="Cargo.toml", resources=["data"],
                           dependencies=[], conflicts=[])

    def git(self, *args):
        return subprocess.check_output(["git", "-C", self.root, *args], text=True).strip()

    def commit(self, **fields):
        self.port.write_text("".join(f"{key}={value!r}\n" for key, value in (self.fields | fields).items()))
        self.git("add", "port.toml", "data/key", "Cargo.toml")
        self.git("-c", "user.name=NX", "-c", "user.email=nx@example.test", "commit", "-qm", "snapshot")
        return self.git("rev-parse", "HEAD")

    def test_native_selection(self):
        empty = nx_native.resolve("a" * 40, None, None)
        self.assertEqual(empty.owners, ())
        rev = self.commit()
        self.port.write_text("broken")
        (self.root / "data/key").write_text("two")
        selected = nx_native.resolve("a" * 40, self.port, rev)
        self.assertEqual(selected.owners, ("sample",))
        exported = self.root / "snapshot"
        self.assertEqual(selected, nx_native.resolve("a" * 40, self.port, rev, destination=exported))
        selected.verify(exported)
        self.assertEqual((exported / "data/key").read_text(), "one")
        with self.assertRaisesRegex(ValueError, "hash"):
            selected.verify(self.root)

    def test_host_capabilities(self):
        for requires in ([], ["map-host-v1"], ["map-host-v2"], ["native-data-v1"],
                         ["native-data-v1", "map-host-v2"],
                         ["map-host-v2", "native-data-v1"]):
            with self.subTest(requires=requires):
                rev = self.commit(requires=requires)
                selected = nx_native.resolve("a" * 40, self.port, rev)
                self.assertEqual(selected.description["requires"], requires)
        for requires in (["unknown"], ["map-host-v1", "map-host-v2"],
                         ["native-data-v1", "map-host-v1"], ["map-host-v1", "native-data-v1"],
                         ["native-data-v1", "map-host-v2", "map-host-v1"],
                         ["map-host-v1", "map-host-v1"], ["native-data-v1", "native-data-v1"],
                         "map-host-v1", [["map-host-v1"]]):
            with self.subTest(requires=requires):
                rev = self.commit(requires=requires)
                with self.assertRaisesRegex(ValueError, "requires"):
                    nx_native.resolve("a" * 40, self.port, rev)

    def test_snapshot_host_capabilities(self):
        hooks = self.root / "crates/horizon-hooks/Cargo.toml"
        hooks.parent.mkdir(parents=True)
        hooks.write_text('[package]\nname="horizon-hooks"\n')
        for requires in ([], ["map-host-v1"]):
            self.assertEqual(nx_native.host_version(self.root, requires), 1)
        for requires in (["map-host-v2"], ["native-data-v1"], ["map-host-v1", "native-data-v1"]):
            with self.subTest(requires=requires), self.assertRaisesRegex(ValueError, "requires"):
                nx_native.host_version(self.root, requires)
        hooks.write_text("[package.metadata.horizon]\nnative-host=2\n")
        self.assertEqual(nx_native.host_version(self.root, ["map-host-v2", "native-data-v1"]), 2)
        hooks.write_text("[package.metadata.horizon]\nnative-host=3\n")
        with self.assertRaisesRegex(ValueError, "native-host"):
            nx_native.host_version(self.root, [])

    def test_empty_selection_needs_no_host_build(self):
        probe = self.root / "probe"
        nx_native.check_registration(probe, self.root / "missing", nx_native.Selection(None),
                                     self.root / "target")
        self.assertFalse(probe.exists())

    def test_native_rejects_bad_inputs_before_build(self):
        factory_calls = 0
        for key, value in dict(schema=2, target="desktop", base="0.1.0", requires=["unknown"],
                               conflicts=["sample"], dependencies=["other"], manifest="../Cargo.toml",
                               resources=["data", "data/key"], id="a-b", register="fn()").items():
            rev = self.commit(**{key: value})
            with self.subTest(key=key), self.assertRaisesRegex(ValueError, key):
                nx_native.resolve("a" * 40, self.port, rev)
                factory_calls += 1
        self.assertEqual(factory_calls, 0)
        for rev in (None, "HEAD", "0" * 40):
            with self.assertRaisesRegex(ValueError, "rev"):
                nx_native.resolve("a" * 40, self.port, rev)

    def test_external_lock_can_prune_but_not_upgrade(self):
        old = self.root / "switch.lock"
        new = self.root / "entry.lock"
        crate = '[[package]]\nname = "dep"\nversion = "1"\nsource = "registry"\nchecksum = "original"\n'
        old.write_text(crate + crate.replace('"dep"', '"unused"'))
        script = Path(__file__).resolve().parents[1] / "packaging/switch/check-native-lock.sh"
        for change in (crate, crate.replace("original", "changed"), crate.replace('"1"', '"2"')):
            new.write_text(change + '[[package]]\nname = "local"\nversion = "1"\n')
            result = subprocess.run(["sh", script, old, new], capture_output=True)
            self.assertEqual(result.returncode == 0, change == crate)

    def test_only_consecutive_successes_share_source_timestamps(self):
        target = self.root / "target"
        target.mkdir()
        sources = self.root / "data"
        key = sources / "key"
        with nx_build.game_mtimes(sources, target, "a"):
            pass
        key.write_text("one")
        with nx_build.game_mtimes(sources, target, "a"):
            first = key.stat().st_mtime_ns
        os.utime(key, ns=(1, 1))
        with self.assertRaises(RuntimeError), nx_build.game_mtimes(sources, target, "a"):
            self.assertEqual(key.stat().st_mtime_ns, first)
            raise RuntimeError("interrupted")
        os.utime(key, ns=(2, 2))
        after = key.stat().st_mtime_ns
        with nx_build.game_mtimes(sources, target, "a"):
            self.assertEqual(key.stat().st_mtime_ns, after)

    def test_index_excludes_unstaged_edits(self):
        self.commit()
        key = self.root / "data/key"
        key.write_text("indexed")
        self.git("add", "data/key")
        key.write_text("local")
        snapshot = self.root / "snapshot"
        nx_build.snapshot(self.root, None, snapshot)
        self.assertEqual((snapshot / "data/key").read_text(), "indexed")
