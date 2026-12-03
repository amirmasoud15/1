import tempfile
import unittest
from pathlib import Path

from simorgh.core import pe
from tests.helpers import PE_ARM32, PE_ARM64, PE_X64, PE_X86


class TestPE(unittest.TestCase):
    def _inspect(self, data: bytes) -> dict:
        with tempfile.TemporaryDirectory() as d:
            p = Path(d) / "t.exe"
            p.write_bytes(data)
            return pe.inspect(p)

    def test_x86(self):
        r = self._inspect(PE_X86)
        self.assertTrue(r["valid"])
        self.assertEqual(r["arch"], "x86")
        self.assertEqual(r["bits"], 32)

    def test_x64(self):
        r = self._inspect(PE_X64)
        self.assertTrue(r["valid"])
        self.assertEqual(r["arch"], "x64")
        self.assertEqual(r["bits"], 64)

    def test_arm64(self):
        r = self._inspect(PE_ARM64)
        self.assertEqual(r["arch"], "arm64")
        self.assertEqual(r["bits"], 64)

    def test_arm32(self):
        r = self._inspect(PE_ARM32)
        self.assertEqual(r["arch"], "arm32")

    def test_subsystem(self):
        r = self._inspect(PE_X64)
        self.assertEqual(r["subsystem"], 2)  # GUI

    def test_not_pe(self):
        r = self._inspect(b"this is not an exe")
        self.assertFalse(r["valid"])
        self.assertIn("MZ", r["error"])

    def test_truncated(self):
        r = self._inspect(PE_X64[:40])
        self.assertFalse(r["valid"])

    def test_describe(self):
        self.assertIn("x64", pe.describe("x64"))
        self.assertIn("ARM64EC", pe.describe("x64", arm64ec=True))


if __name__ == "__main__":
    unittest.main()
