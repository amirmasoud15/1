import tempfile
import unittest
from pathlib import Path

from simorgh.core import games
from tests.helpers import PE_X64, PE_X86, TempEnv


class TestGames(unittest.TestCase):
    def setUp(self):
        self.env = TempEnv()
        self.env.__enter__()
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)
        self.exe = self.dir / "game.exe"
        self.exe.write_bytes(PE_X64)

    def tearDown(self):
        self.tmp.cleanup()
        self.env.__exit__()

    def test_add_detects_arch(self):
        g = games.add("My Game", str(self.exe))
        self.assertEqual(g["arch"], "x64")
        self.assertEqual(g["id"], "my-game")
        self.assertTrue(g["prefix"].endswith("my-game"))

    def test_add_x86(self):
        self.exe.write_bytes(PE_X86)
        g = games.add("Old Game", str(self.exe))
        self.assertEqual(g["arch"], "x86")
        self.assertEqual(g["bits"], 32)

    def test_duplicate_ids(self):
        games.add("Same", str(self.exe))
        g2 = games.add("Same", str(self.exe))
        self.assertEqual(g2["id"], "same-2")

    def test_list_get_update_remove(self):
        g = games.add("Game", str(self.exe))
        self.assertEqual(len(games.all_games()), 1)
        self.assertIsNotNone(games.get("game"))
        self.assertIsNotNone(games.get("Game"))
        games.update("game", profile="performance")
        self.assertEqual(games.get("game")["profile"], "performance")
        self.assertTrue(games.remove("game"))
        self.assertEqual(len(games.all_games()), 0)
        self.assertFalse(games.remove("game"))

    def test_add_missing_file(self):
        with self.assertRaises(FileNotFoundError):
            games.add("X", "/nonexistent/game.exe")

    def test_add_invalid_pe(self):
        bad = self.dir / "bad.exe"
        bad.write_bytes(b"not a pe")
        with self.assertRaises(ValueError):
            games.add("Bad", str(bad))

    def test_touch_played(self):
        games.add("Game", str(self.exe))
        games.touch_played("game")
        g = games.get("game")
        self.assertEqual(g["launch_count"], 1)
        self.assertIsNotNone(g["last_played"])


if __name__ == "__main__":
    unittest.main()
