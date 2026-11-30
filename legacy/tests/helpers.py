"""Shared test helpers: synthetic PE files, temp dirs, host/game fixtures."""
from __future__ import annotations

import os
import struct
import tempfile
from pathlib import Path


def make_pe(machine: int, magic: int, subsystem: int = 2) -> bytes:
    """Build a minimal but structurally valid PE image (headers only)."""
    dos = bytearray(0x80)
    dos[0:2] = b"MZ"
    struct.pack_into("<I", dos, 0x3C, 0x80)
    opt_size = 240
    coff = struct.pack("<HHIIIHH", machine, 0, 0, 0, 0, opt_size, 0x22)
    opt = bytearray(opt_size)
    struct.pack_into("<H", opt, 0, magic)
    struct.pack_into("<H", opt, 68, subsystem)
    return bytes(dos) + b"PE\x00\x00" + coff + bytes(opt)


PE_X86 = make_pe(0x014C, 0x10B)
PE_X64 = make_pe(0x8664, 0x20B)
PE_ARM64 = make_pe(0xAA64, 0x20B)
PE_ARM32 = make_pe(0x01C0, 0x10B)


class TempEnv:
    """Context manager redirecting all Simorgh dirs into a temp folder."""

    def __init__(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="simorgh-test-")
        self.root = Path(self.tmp.name)
        self._old = {}

    def __enter__(self):
        for key, sub in (("SIMORGH_DATA_DIR", "data"),
                         ("SIMORGH_CONFIG_DIR", "config"),
                         ("SIMORGH_CACHE_DIR", "cache")):
            self._old[key] = os.environ.get(key)
            os.environ[key] = str(self.root / sub)
        return self

    def __exit__(self, *exc):
        for key, val in self._old.items():
            if val is None:
                os.environ.pop(key, None)
            else:
                os.environ[key] = val
        self.tmp.cleanup()


def host_fixture(arch="x86_64", **over) -> dict:
    is_arm = arch in ("aarch64", "arm64")
    base = {
        "arch": arch,
        "is_arm64": is_arm,
        "is_x86_64": arch == "x86_64",
        "distro": {"id": "debian", "name": "Debian 13", "version": "13"},
        "kernel": "6.14.0",
        "kernel_version": [6, 14, 0],
        "page_size": 4096,
        "ntsync": {"device": True, "kernel_ok": True, "usable": True},
        "syscall_user_dispatch": True,
        "binfmt": {"mounted": True, "handlers": []},
        "cpu": {"model": "Test CPU", "cores": 8, "flags": [], "has_lse": True,
                "has_crc32": True, "has_fp": True},
        "memory": {"total_gb": 16.0, "available_gb": 10.0},
        "gpus": [{"name": "Test GPU"}],
        "vulkan": {"available": True, "version": "1.3.280", "driver": "RADV"},
        "tools": {"gamemoderun": "/usr/bin/gamemoderun",
                  "gamescope": "/usr/bin/gamescope",
                  "mangohud": "/usr/bin/mangohud"},
        "steam_dirs": [],
        "proton_installs": [],
        "disk_free_gb": 100.0,
        "hostname": "test",
    }
    base.update(over)
    return base


def game_fixture(tmp: Path, arch="x64", profile="balanced", **over) -> dict:
    exe = tmp / "game.exe"
    exe.write_bytes(PE_X64 if arch == "x64" else PE_X86 if arch == "x86" else PE_ARM64)
    base = {
        "id": "test-game",
        "name": "Test Game",
        "exe": str(exe),
        "args": "",
        "workdir": str(tmp),
        "arch": arch,
        "bits": 64 if arch in ("x64", "arm64") else 32,
        "arm64ec": False,
        "profile": profile,
        "runtime": "auto",
        "prefix": str(tmp / "prefix"),
        "env": {},
        "gamescope": None,
        "gamemode": None,
        "mangohud": None,
        "created": "2026-01-01T00:00:00",
        "last_played": None,
        "launch_count": 0,
    }
    base.update(over)
    return base
