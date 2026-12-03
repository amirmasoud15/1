import unittest

from simorgh.core import config
from tests.helpers import TempEnv


class TestConfig(unittest.TestCase):
    def setUp(self):
        self.env = TempEnv()
        self.env.__enter__()

    def tearDown(self):
        self.env.__exit__()

    def test_defaults(self):
        cfg = config.load()
        self.assertEqual(cfg["default_profile"], "balanced")
        self.assertTrue(cfg["use_gamemode"])
        self.assertFalse(cfg["use_mangohud"])

    def test_set_bool_coercion(self):
        config.set_value("use_mangohud", "true")
        self.assertTrue(config.load()["use_mangohud"])
        config.set_value("use_mangohud", "off")
        self.assertFalse(config.load()["use_mangohud"])

    def test_set_int_coercion(self):
        config.set_value("ui_port", "9000")
        self.assertEqual(config.load()["ui_port"], 9000)

    def test_unknown_key(self):
        with self.assertRaises(KeyError):
            config.set_value("nope", 1)

    def test_persistence(self):
        config.set_value("default_profile", "performance")
        self.assertEqual(config.load()["default_profile"], "performance")


if __name__ == "__main__":
    unittest.main()
