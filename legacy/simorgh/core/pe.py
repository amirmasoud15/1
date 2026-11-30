"""Minimal PE (Windows .exe/.dll) header parser — architecture detection.

Reads only the DOS + COFF headers (a few hundred bytes). No execution, no deps.
Also detects ARM64EC binaries (machine=AMD64 + CHPE load-config flag).
"""
from __future__ import annotations

import struct
from pathlib import Path

MACHINES = {
    0x014C: "x86",
    0x8664: "x64",
    0xAA64: "arm64",
    0x01C0: "arm32",
    0x01C4: "arm32",
    0x0200: "ia64",
}


def inspect(path: str | Path) -> dict:
    """Return {arch, bits, arm64ec, subsystem, description} for a PE file."""
    p = Path(path)
    result = {
        "arch": "unknown", "bits": 0, "arm64ec": False,
        "subsystem": None, "valid": False, "error": "",
    }
    try:
        with open(p, "rb") as f:
            dos = f.read(64)
            if len(dos) < 64 or dos[:2] != b"MZ":
                result["error"] = "not a PE file (missing MZ)"
                return result
            e_lfanew = struct.unpack_from("<I", dos, 0x3C)[0]
            if e_lfanew <= 0 or e_lfanew > 16 * 1024 * 1024:
                result["error"] = "bad e_lfanew"
                return result
            f.seek(e_lfanew)
            sig = f.read(4)
            if sig != b"PE\x00\x00":
                result["error"] = "bad PE signature"
                return result
            coff = f.read(20)
            if len(coff) < 20:
                result["error"] = "truncated COFF header"
                return result
            machine, nsections, _, _, _, opt_size, _chars = struct.unpack("<HHIIIHH", coff)
            result["arch"] = MACHINES.get(machine, f"machine-0x{machine:04x}")
            result["bits"] = 64 if machine in (0x8664, 0xAA64, 0x0200) else 32
            opt_start = f.tell()
            opt = f.read(opt_size)
            if len(opt) >= 2:
                magic = struct.unpack_from("<H", opt, 0)[0]
                if magic == 0x20B:
                    result["bits"] = 64
                elif magic == 0x10B:
                    result["bits"] = 32
            # Subsystem lives at offset 68 in both PE32 and PE32+ optional headers.
            if len(opt) >= 70:
                result["subsystem"] = struct.unpack_from("<H", opt, 68)[0]
            # ARM64EC: AMD64 machine + load config directory with CHPE code ranges.
            if machine == 0x8664 and len(opt) >= 112:
                try:
                    dd_offset = 112 if struct.unpack_from("<H", opt, 0)[0] == 0x20B else 96
                    # data directory[10] = load config
                    lc_rva, lc_size = struct.unpack_from("<II", opt, dd_offset + 10 * 8)
                    if lc_rva and lc_size:
                        result["arm64ec"] = _has_chpe(f, opt_start, nsections, opt, lc_rva)
                except struct.error:
                    pass
            result["valid"] = True
    except OSError as e:
        result["error"] = str(e)
    return result


def _has_chpe(f, opt_start: int, nsections: int, opt: bytes, lc_rva: int) -> bool:
    """Look for the CHPE code-range pointer in the image load config directory."""
    try:
        # Section table follows the optional header; find the section containing lc_rva.
        f.seek(opt_start + len(opt))
        sections = []
        for _ in range(nsections):
            sec = f.read(40)
            if len(sec) < 40:
                return False
            _name, _vsize, vaddr, _rawsize, rawptr = struct.unpack_from("<8sIIII", sec, 0)
            sections.append((vaddr, rawptr))
        file_off = None
        for vaddr, rawptr in sections:
            if vaddr <= lc_rva:
                file_off = rawptr + (lc_rva - vaddr)
        if file_off is None:
            return False
        f.seek(file_off)
        lc = f.read(320)
        if len(lc) < 320:
            return False
        # IMAGE_LOAD_CONFIG_DIRECTORY64: CodeIntegrity flags at 0x5C; the CHPE
        # code-range pointer sits at offset 0x120 in recent SDK definitions.
        chpe_ptr = struct.unpack_from("<Q", lc, 0x120)[0]
        return chpe_ptr != 0
    except (OSError, struct.error):
        return False


def describe(arch: str, arm64ec: bool = False) -> str:
    if arm64ec:
        return "ARM64EC (hybrid ARM64/x64)"
    return {
        "x86": "Windows x86 (32-bit)",
        "x64": "Windows x64 (64-bit)",
        "arm64": "Windows ARM64 (native)",
        "arm32": "Windows ARM32",
    }.get(arch, arch)
