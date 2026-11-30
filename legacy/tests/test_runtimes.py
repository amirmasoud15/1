import tarfile
import tempfile
import unittest
from pathlib import Path

from simorgh.core import runtimes
from tests.helpers import TempEnv


def make_dxvk_tar(path: Path) -> Path:
    """Create a synthetic DXVK release archive."""
    with tempfile.TemporaryDirectory() as d:
        root = Path(d) / "dxvk-2.7"
        for sub in ("x64", "x32"):
            (root / sub).mkdir(parents=True)
            for dll in ("d3d9.dll", "d3d11.dll", "dxgi.dll", "d3d10core.dll"):
                (root / sub / dll).write_bytes(b"MZ fake dll")
        with tarfile.open(path, "w:gz") as tf:
            tf.add(root, arcname="dxvk-2.7")
    return path


class TestRuntimes(unittest.TestCase):
    def setUp(self):
        self.env = TempEnv()
        self.env.__enter__()
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)

    def tearDown(self):
        self.tmp.cleanup()
        self.env.__exit__()

    def test_install_from_file(self):
        tar = make_dxvk_tar(self.dir / "dxvk-2.7.tar.gz")
        res = runtimes.install("dxvk", from_file=str(tar))
        self.assertEqual(res["kind"], "dxvk")
        self.assertTrue(Path(res["path"]).is_dir())
        gfx = runtimes.find_graphics("dxvk")
        self.assertIsNotNone(gfx)
        self.assertTrue((gfx / "x64" / "d3d11.dll").is_file())

    def test_install_unknown_kind(self):
        with self.assertRaises(KeyError):
            runtimes.install("nonsense")

    def test_install_missing_file(self):
        with self.assertRaises(FileNotFoundError):
            runtimes.install("dxvk", from_file="/no/such/file.tar.gz")

    def test_remove(self):
        tar = make_dxvk_tar(self.dir / "dxvk-2.7.tar.gz")
        res = runtimes.install("dxvk", from_file=str(tar))
        self.assertTrue(runtimes.remove("dxvk", res["version"]))
        self.assertFalse(runtimes.remove("dxvk", res["version"]))
        self.assertIsNone(runtimes.find_graphics("dxvk"))

    def test_unsafe_tar_rejected(self):
        tar = self.dir / "evil.tar.gz"
        with tarfile.open(tar, "w:gz") as tf:
            info = tarfile.TarInfo("../evil.txt")
            data = b"pwned"
            info.size = len(data)
            import io
            tf.addfile(info, io.BytesIO(data))
        with self.assertRaises(ValueError):
            runtimes.install("dxvk", from_file=str(tar))

    def test_dll_overrides(self):
        s = runtimes.dll_overrides(["dxvk"])
        self.assertIn("d3d9=n", s)
        self.assertIn("dxgi=n", s)
        s2 = runtimes.dll_overrides(["dxvk", "vkd3d-proton"])
        self.assertIn("d3d12=n", s2)

    def test_list_available(self):
        avail = runtimes.list_available()
        for k in ("proton-ge", "dxvk", "vkd3d-proton", "hangover"):
            self.assertIn(k, avail)

    def test_discover_shape(self):
        disc = runtimes.discover()
        for key in ("proton", "wine", "graphics", "translators", "umu", "host_arch"):
            self.assertIn(key, disc)


if __name__ == "__main__":
    unittest.main()
