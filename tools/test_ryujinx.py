import hashlib
import json
from pathlib import Path
import struct
import tempfile
import unittest
from unittest.mock import patch

import ryujinx
import switch_test_profile


class RyujinxTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.nro = self.root / "game.nro"
        self.data = bytearray(0x4200)
        struct.pack_into("<4sII", self.data, 16, b"NRO0", 0, 0x100)
        self.data[0x100:0x104] = b"ASET"
        struct.pack_into("<QQ", self.data, 0x118, 0x100, 0x4000)
        self.data[0x3260:0x3266] = b"0.3.8M"
        self.write_nro()
        self.release = dict(schema=2, target="switch", repository="EvGeniusM/horizon-nx",
                            version="0.3.8M", tag="v0.3.8M", revision="a" * 40)
        self.manifest = self.nro.with_suffix(".nro.release.json")
        self.manifest.write_text(json.dumps(self.release))
        mods = {name: hashlib.sha256(name.encode()).hexdigest() for name in ryujinx.MODS}
        for name in mods:
            (self.root / name).write_text(name)
        self.enterContext(patch.object(ryujinx, "MODS", mods))
        self.runtime = self.root / "horizon-wasm-std.wasm"
        self.runtime.write_bytes(b"runtime")
        self.enterContext(patch.object(ryujinx, "RUNTIME_SHA256", hashlib.sha256(b"runtime").hexdigest(),
                                       create=True))

    def test_wrong_version_or_tag(self):
        for changes in (dict(version="0.3.7M", tag="v0.3.7M"), dict(tag="v0.3.8")):
            self.manifest.write_text(json.dumps(self.release | changes))
            with self.assertRaisesRegex(ValueError, "version"):
                ryujinx.verify(self.nro, self.root)

    def test_verify_only_checks_runtime_when_requested(self):
        self.runtime.write_bytes(b"bad")
        with patch.object(ryujinx, "PACKAGES", self.root):
            argv = ["ryujinx", "--verify", "--nro", str(self.nro)]
            with patch("sys.argv", argv):
                ryujinx.main()
            with patch("sys.argv", argv + ["--runtime", str(self.runtime)]), self.assertRaisesRegex(ValueError, "SHA256"):
                ryujinx.main()

    def test_offline_launch_isolates_keys_and_resume_checks_config(self):
        template = self.root / "Ryujinx"
        (template / "bis/system/Contents/registered").mkdir(parents=True)
        keys = template / "system/prod.keys"
        keys.parent.mkdir()
        keys.touch()
        settings = ryujinx.OFFLINE | {"enable_internet_access": True}
        (template / "Config.json").write_text(json.dumps(settings))
        argv = ["ryujinx", "--nro", str(self.nro), "--exe", str(self.nro),
                "--resources", str(self.root / "absent")]
        self.enterContext(patch.object(ryujinx, "PACKAGES", self.root))
        self.enterContext(patch.object(ryujinx, "profile_root", return_value=self.root))
        self.enterContext(patch.object(ryujinx, "windows", side_effect=str))
        self.enterContext(patch.object(ryujinx, "check_boot"))
        launch = self.enterContext(patch.object(ryujinx, "launch"))
        launch.return_value.returncode = 0
        with patch("sys.argv", argv):
            ryujinx.main()
        profile = launch.call_args.args[1]
        self.assertFalse((profile / "system/prod.keys").samefile(keys))
        ryujinx.offline_config(profile)
        (profile / "Config.json").write_text(json.dumps(settings))
        with patch("sys.argv", argv + ["--resume", str(profile)]), self.assertRaisesRegex(ValueError, "Offline"):
            ryujinx.main()
        launch.assert_called_once()

    def test_resume_preserves_preferences_and_rejects_modified_runtime(self):
        profile = self.root / "profile"
        runtime = self.runtime.rename(self.root / "custom.wasm")
        ryujinx.stage(profile, self.nro, self.root, self.root / "absent", runtime=runtime)
        game = profile / "sdcard/Horizon"
        settings = game / "horizon-mods.txt"
        self.assertEqual(settings.read_text().splitlines(),
                         ["mod.appleskin_hzn:true", "mod.world_atlas:true", "mod.zoom:true"])
        settings.write_text("mod.zoom:false\n")
        ryujinx.verify_profile(profile, ryujinx.MODS)
        self.assertEqual(settings.read_text(), "mod.zoom:false\n")
        (game / "horizon-wasm-std.wasm").write_bytes(b"bad")
        with self.assertRaisesRegex(ValueError, "SHA256"):
            ryujinx.verify_profile(profile, ryujinx.MODS)

    def write_nro(self):
        self.nro.write_bytes(self.data)
        (self.root / "SHA256SUMS").write_text(hashlib.sha256(self.data).hexdigest() + "  game.nro\n")

    def test_base_control_verifies_its_own_channel_without_packages(self):
        self.data[0x3265] = 0
        self.write_nro()
        self.release.update(repository="JohnUzoka/horizon-nx", version="0.3.8", tag="v0.3.8")
        self.manifest.write_text(json.dumps(self.release))
        _, release = ryujinx.verify(self.nro, self.root / "absent", version="0.3.8", mods={})
        self.assertEqual(release, self.release)
        with self.assertRaisesRegex(ValueError, "channel"):
            ryujinx.verify(self.nro, self.root)
        self.release.update(repository="EvGeniusM/horizon-nx")
        self.manifest.write_text(json.dumps(self.release))
        with self.assertRaisesRegex(ValueError, "channel"):
            ryujinx.verify(self.nro, self.root, version="0.3.8", mods={})

    def test_resuming_rejects_a_modified_or_extra_package(self):
        profile = self.root / "profile"
        ryujinx.stage(profile, self.nro, self.root, self.root / "absent")
        ryujinx.verify_profile(profile, ryujinx.MODS)
        installed = profile / "sdcard/Horizon/horizon-mods"
        extra = installed / "extra.hmod"
        extra.touch()
        with self.assertRaisesRegex(ValueError, "packages"):
            ryujinx.verify_profile(profile, ryujinx.MODS)
        extra.unlink()
        (installed / next(iter(ryujinx.MODS))).write_bytes(b"damaged")
        with self.assertRaisesRegex(ValueError, "SHA256"):
            ryujinx.verify_profile(profile, ryujinx.MODS)

    def test_isolated_sd(self):
        profile = self.root / "profile"
        resources = self.root / "resources"
        resources.mkdir()
        (resources / "sample").touch()
        (self.root / "coords_hud-3.0.0.hmod").touch()
        ryujinx.stage(profile, self.nro, self.root, resources)
        sd = profile / "sdcard"
        self.assertEqual({p.name for p in (sd / "Horizon/horizon-mods").iterdir()},
                         {"appleskin_hzn-0.2.3.hmod", "world_atlas-0.4.1.hmod", "zoom-3.0.3.hmod"})
        self.assertTrue((sd / "resources/sample").exists())
        self.assertTrue((sd / "client.txt").is_file())
        self.assertIn("HORIZON_NX_SKIP_ROMFS=1", (sd / "env.txt").read_text().splitlines())
        self.assertIn("HORIZON_PROFILE=/perf", (sd / "env.txt").read_text().splitlines())
        self.assertTrue((sd / "perf").is_dir())
        self.assertEqual((sd / "horizon.nro").read_bytes(), self.data)
        with self.assertRaises(FileExistsError):
            ryujinx.stage(profile, self.nro, self.root, resources)

    def test_switch_capture_stays_with_the_test_nro(self):
        folder = self.root / "Horizon-036M-Atlas-SP"
        folder.mkdir()
        switch_test_profile.write_test_config(folder)
        env = (folder / "env.txt").read_text().splitlines()
        self.assertIn("HORIZON_PROFILE=/switch/Horizon-036M-Atlas-SP/perf", env)
        self.assertTrue((folder / "perf").is_dir())
        self.assertIn("--game-dir ../Horizon", (folder / "args.txt").read_text())
        self.assertTrue((folder / "client.txt").is_file())
        (folder / "env.txt").write_text("HORIZON_PROFILE=\n")
        with self.assertRaises(FileExistsError):
            switch_test_profile.write_test_config(folder)
        self.assertEqual((folder / "env.txt").read_text(), "HORIZON_PROFILE=\n")

    def test_existing_profile_gets_missing_client_marker_only(self):
        sd = self.root / "sdcard"
        sd.mkdir()
        marker = sd / "client.txt"
        ryujinx.ensure_client(sd)
        self.assertEqual(marker.read_bytes(), b"")
        marker.write_text("existing")
        ryujinx.ensure_client(sd)
        self.assertEqual(marker.read_text(), "existing")

    def test_main_without_client_frame_is_not_a_successful_boot(self):
        log = ryujinx.game_log(self.root)
        log.parent.mkdir(parents=True)
        log.write_text("[Main] init_switch_logging")
        with self.assertRaisesRegex(SystemExit, "first frame"):
            ryujinx.check_boot(self.root, {})

    def test_emulator_exit_without_game_start(self):
        with self.assertRaisesRegex(SystemExit, "No Horizon startup"):
            ryujinx.check_boot(self.root, {})

    def test_only_new_crashes_fail_a_resumed_run(self):
        log = ryujinx.game_log(self.root)
        log.parent.mkdir(parents=True)
        log.write_text("[Main] init_switch_logging\nHorizon renderer: presenting the first frame")
        reports = self.root / "sdcard/Horizon/crash-reports"
        reports.mkdir(parents=True)
        (reports / "old.txt").touch()
        previous = ryujinx.reports(self.root)
        ryujinx.check_boot(self.root, previous)
        (reports / "new.txt").touch()
        with self.assertRaisesRegex(SystemExit, "new.txt"):
            ryujinx.check_boot(self.root, previous)

    def test_client_crash_in_sd_home(self):
        folder = self.root / "sdcard/crash-reports"
        folder.mkdir(parents=True)
        (folder / "crash-client.txt").touch()
        with self.assertRaisesRegex(SystemExit, "crash-client.txt"):
            ryujinx.check_boot(self.root, {})

    def test_old_atlas(self):
        (self.root / "world_atlas-0.4.1.hmod").write_bytes(b"old")
        with self.assertRaisesRegex(ValueError, "world_atlas"):
            ryujinx.verify(self.nro, self.root)

    def test_wrong_channel(self):
        self.release["repository"] = "JohnUzoka/horizon-nx"
        self.manifest.write_text(json.dumps(self.release))
        with self.assertRaisesRegex(ValueError, "channel"):
            ryujinx.verify(self.nro, self.root)

    def test_wrong_nacp(self):
        self.data[0x3264] = ord("5")
        self.write_nro()
        with self.assertRaisesRegex(ValueError, "NACP"):
            ryujinx.verify(self.nro, self.root)

    def test_corrupt_nro(self):
        self.nro.write_bytes(b"bad")
        with self.assertRaisesRegex(ValueError, "SHA256"):
            ryujinx.verify(self.nro, self.root)


if __name__ == "__main__":
    unittest.main()
