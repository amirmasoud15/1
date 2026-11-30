import unittest
from unittest import mock

from simorgh.core import sysinfo
from tests.helpers import host_fixture


def findings_by_id(report):
    return {f["id"]: f for f in report["findings"]}


class TestDoctor(unittest.TestCase):
    def setUp(self):
        # make tool detection deterministic
        self.patcher = mock.patch.object(sysinfo, "which", return_value=None)
        self.patcher.start()

    def tearDown(self):
        self.patcher.stop()

    def test_healthy_x86(self):
        r = sysinfo.doctor(host_fixture())
        f = findings_by_id(r)
        self.assertEqual(f["arch"]["severity"], "ok")
        self.assertEqual(f["ntsync"]["severity"], "ok")
        self.assertEqual(f["pagesize"]["severity"], "ok")
        self.assertEqual(f["vulkan"]["severity"], "ok")
        self.assertEqual(f["sud"]["severity"], "ok")
        self.assertGreaterEqual(r["score"], 50)

    def test_arm64_findings(self):
        r = sysinfo.doctor(host_fixture(arch="aarch64"))
        f = findings_by_id(r)
        self.assertEqual(f["arch"]["severity"], "info")
        self.assertEqual(f["fex"]["severity"], "warn")
        self.assertEqual(f["box64"]["severity"], "warn")

    def test_arm64_no_lse(self):
        h = host_fixture(arch="aarch64")
        h["cpu"]["has_lse"] = False
        f = findings_by_id(sysinfo.doctor(h))
        self.assertEqual(f["arm_lse"]["severity"], "warn")

    def test_16k_pages_on_arm_is_error(self):
        h = host_fixture(arch="aarch64", page_size=16384)
        f = findings_by_id(sysinfo.doctor(h))
        self.assertEqual(f["pagesize"]["severity"], "error")

    def test_old_kernel(self):
        h = host_fixture(kernel="6.1.100", kernel_version=[6, 1, 100],
                         ntsync={"device": False, "kernel_ok": False, "usable": False})
        f = findings_by_id(sysinfo.doctor(h))
        self.assertEqual(f["ntsync"]["severity"], "warn")
        self.assertEqual(f["sud"]["severity"], "ok")  # 6.1 >= 5.11

    def test_ntsync_module_not_loaded(self):
        h = host_fixture(ntsync={"device": False, "kernel_ok": True, "usable": False})
        f = findings_by_id(sysinfo.doctor(h))
        self.assertEqual(f["ntsync"]["severity"], "warn")
        self.assertIn("modprobe", f["ntsync"]["fix"])

    def test_no_vulkan(self):
        h = host_fixture(vulkan={"available": False, "version": "", "driver": ""})
        f = findings_by_id(sysinfo.doctor(h))
        self.assertEqual(f["vulkan"]["severity"], "error")

    def test_old_vulkan(self):
        h = host_fixture(vulkan={"available": True, "version": "1.2.100", "driver": "x"})
        f = findings_by_id(sysinfo.doctor(h))
        self.assertEqual(f["vulkan"]["severity"], "warn")

    def test_no_runtime(self):
        f = findings_by_id(sysinfo.doctor(host_fixture()))
        self.assertEqual(f["runtime"]["severity"], "error")

    def test_low_ram(self):
        h = host_fixture(memory={"total_gb": 4.0, "available_gb": 1.0})
        f = findings_by_id(sysinfo.doctor(h))
        self.assertEqual(f["ram"]["severity"], "warn")

    def test_bilingual_fields(self):
        r = sysinfo.doctor(host_fixture())
        for f in r["findings"]:
            self.assertTrue(f["title"])
            self.assertTrue(f["title_fa"])

    def test_detect_runs(self):
        info = sysinfo.detect()
        self.assertIn("arch", info)
        self.assertIn("kernel_version", info)
        self.assertIsInstance(info["page_size"], int)


if __name__ == "__main__":
    unittest.main()
