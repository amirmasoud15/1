import tempfile
import unittest
from pathlib import Path
from unittest import mock

from simorgh.core import config, launch, runtimes
from tests.helpers import TempEnv, game_fixture, host_fixture


def sel(kind, path="/opt/proton", wine=None, umu=None):
    return {"kind": kind, "path": path, "wine": wine or path, "umu": umu,
            "notes": [], "env": {}}


class TestLaunch(unittest.TestCase):
    def setUp(self):
        self.env = TempEnv()
        self.env.__enter__()
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)
        self.cfg = dict(config.DEFAULTS)
        self.cfg["use_gamemode"] = False  # tests opt into wrappers explicitly

    def tearDown(self):
        self.tmp.cleanup()
        self.env.__exit__()

    def _plan(self, game, host, selection, cfg=None):
        with mock.patch.object(runtimes, "select", return_value=selection):
            return launch.build_plan(game, host=host, cfg=cfg or self.cfg)

    # ---------------- x86_64 + Proton ----------------
    def test_proton_umu(self):
        g = game_fixture(self.dir)
        h = host_fixture()
        p = self._plan(g, h, sel("proton", umu="/usr/bin/umu-run"))
        self.assertTrue(p["ok"])
        self.assertEqual(p["command"][0], "/usr/bin/umu-run")
        self.assertEqual(p["env"]["PROTONPATH"], "/opt/proton")
        self.assertEqual(p["env"]["GAMEID"], "test-game")
        self.assertEqual(p["env"]["PROTON_USE_NTSYNC"], "1")
        self.assertEqual(p["env"]["WINEPREFIX"], g["prefix"])

    def test_proton_direct(self):
        g = game_fixture(self.dir)
        p = self._plan(g, host_fixture(), sel("proton"))
        self.assertEqual(p["command"][:2], ["/opt/proton/proton", "run"])
        self.assertIn("STEAM_COMPAT_DATA_PATH", p["env"])

    def test_no_vulkan_falls_back_wined3d(self):
        g = game_fixture(self.dir)
        h = host_fixture(vulkan={"available": False, "version": "", "driver": ""})
        p = self._plan(g, h, sel("proton"))
        self.assertEqual(p["env"]["PROTON_USE_WINED3D"], "1")

    # ---------------- x86_64 + Wine ----------------
    def test_wine_basic(self):
        g = game_fixture(self.dir)
        p = self._plan(g, host_fixture(), sel("wine", path="/usr/bin/wine", wine="/usr/bin/wine"))
        self.assertEqual(p["command"], ["/usr/bin/wine", g["exe"]])
        self.assertEqual(p["env"]["WINEPREFIX"], g["prefix"])
        self.assertEqual(p["env"]["WINEARCH"], "win64")
        self.assertIn("DISPLAY", p["env_unset"])  # force Wayland

    def test_wine_dxvk_overrides(self):
        g = game_fixture(self.dir)
        with mock.patch("simorgh.core.prefix.apply_graphics",
                        return_value=["dxvk", "vkd3d-proton"]):
            p = self._plan(g, host_fixture(), sel("wine", wine="/usr/bin/wine"))
        self.assertIn("d3d11=n", p["env"]["WINEDLLOVERRIDES"])
        self.assertIn("d3d12=n", p["env"]["WINEDLLOVERRIDES"])

    # ---------------- ARM64 + Hangover ----------------
    def test_arm64_x64_uses_fex(self):
        g = game_fixture(self.dir, arch="x64")
        h = host_fixture(arch="aarch64")
        p = self._plan(g, h, sel("hangover", wine="/usr/bin/wine"))
        self.assertEqual(p["env"]["HODLL64"], "libarm64ecfex.dll")
        self.assertEqual(p["env"]["FEX_VECTORTSOENABLED"], "1")  # balanced
        self.assertEqual(p["env"]["BOX64_DYNAREC"], "1")

    def test_arm64_x86_uses_box64(self):
        g = game_fixture(self.dir, arch="x86")
        h = host_fixture(arch="aarch64")
        p = self._plan(g, h, sel("hangover", wine="/usr/bin/wine"))
        self.assertEqual(p["env"]["HODLL"], "wowbox64.dll")

    def test_arm64_native_game(self):
        g = game_fixture(self.dir, arch="arm64")
        h = host_fixture(arch="aarch64")
        p = self._plan(g, h, sel("hangover", wine="/usr/bin/wine"))
        self.assertTrue(p["ok"])
        self.assertNotIn("HODLL64", p["env"])

    # ---------------- profiles ----------------
    def test_performance_profile(self):
        g = game_fixture(self.dir, profile="performance")
        h = host_fixture(arch="aarch64")
        p = self._plan(g, h, sel("hangover", wine="/usr/bin/wine"))
        self.assertEqual(p["env"]["FEX_VECTORTSOENABLED"], "0")
        self.assertEqual(p["env"]["BOX64_DYNAREC_STRONGMEM"], "0")
        self.assertEqual(p["env"]["BOX64_DYNAREC_FASTNAN"], "1")
        self.assertEqual(p["env"]["WINEDEBUG"], "-all")

    def test_compatibility_profile(self):
        g = game_fixture(self.dir, profile="compatibility")
        h = host_fixture(arch="aarch64")
        p = self._plan(g, h, sel("hangover", wine="/usr/bin/wine"))
        self.assertEqual(p["env"]["FEX_VECTORTSOENABLED"], "1")
        self.assertEqual(p["env"]["BOX64_DYNAREC_STRONGMEM"], "2")
        self.assertNotIn("BOX64_DYNAREC_FASTNAN", p["env"])

    def test_debug_profile_logging(self):
        g = game_fixture(self.dir, profile="debug")
        p = self._plan(g, host_fixture(), sel("wine", wine="/usr/bin/wine"))
        self.assertIn("+seh", p["env"]["WINEDEBUG"])

    # ---------------- wrappers ----------------
    def test_gamescope_wrapper(self):
        g = game_fixture(self.dir, gamescope=True)
        p = self._plan(g, host_fixture(), sel("wine", wine="/usr/bin/wine"))
        self.assertEqual(p["command"][0], "/usr/bin/gamescope")
        self.assertIn("--", p["command"])

    def test_gamemode_wrapper(self):
        g = game_fixture(self.dir, gamemode=True)
        p = self._plan(g, host_fixture(), sel("wine", wine="/usr/bin/wine"))
        self.assertEqual(p["command"][0], "/usr/bin/gamemoderun")

    def test_both_wrappers_order(self):
        g = game_fixture(self.dir, gamescope=True, gamemode=True)
        p = self._plan(g, host_fixture(), sel("wine", wine="/usr/bin/wine"))
        self.assertEqual(p["command"][0], "/usr/bin/gamemoderun")
        self.assertEqual(p["command"][1], "/usr/bin/gamescope")

    def test_mangohud_env(self):
        g = game_fixture(self.dir, mangohud=True)
        p = self._plan(g, host_fixture(), sel("wine", wine="/usr/bin/wine"))
        self.assertEqual(p["env"]["MANGOHUD"], "1")

    def test_missing_tool_notes(self):
        g = game_fixture(self.dir, gamescope=True)
        h = host_fixture(tools={})
        p = self._plan(g, h, sel("wine", wine="/usr/bin/wine"))
        self.assertTrue(any("gamescope" in n for n in p["notes"]))

    # ---------------- unsupported / overrides ----------------
    def test_unsupported(self):
        g = game_fixture(self.dir)
        p = self._plan(g, host_fixture(), sel("unsupported", path=None))
        self.assertFalse(p["ok"])
        self.assertEqual(p["command"], [])

    def test_user_env_override(self):
        g = game_fixture(self.dir, env={"WINEDEBUG": "+all", "CUSTOM": "1"})
        p = self._plan(g, host_fixture(), sel("wine", wine="/usr/bin/wine"))
        self.assertEqual(p["env"]["WINEDEBUG"], "+all")
        self.assertEqual(p["env"]["CUSTOM"], "1")

    def test_args_split(self):
        g = game_fixture(self.dir, args="-windowed -width 1280")
        p = self._plan(g, host_fixture(), sel("wine", wine="/usr/bin/wine"))
        self.assertEqual(p["command"][-3:], ["-windowed", "-width", "1280"])

    def test_shader_cache_paths(self):
        g = game_fixture(self.dir)
        p = self._plan(g, host_fixture(), sel("wine", wine="/usr/bin/wine"))
        self.assertEqual(p["env"]["DXVK_STATE_CACHE"], "1")
        self.assertIn("test-game", p["env"]["DXVK_STATE_CACHE_PATH"])


if __name__ == "__main__":
    unittest.main()
