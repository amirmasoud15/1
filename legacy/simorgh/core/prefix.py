"""Per-game Wine prefix management: create, tune, apply graphics DLLs.

Each game gets an isolated prefix (the Winlator/Bottles model) so DLL overrides,
registry tweaks and runtimes never leak between games.
"""
from __future__ import annotations

import os
import shutil
from pathlib import Path

from . import runtimes
from .util import run_cmd

# Registry snippet applied to every prefix: native DXVK/VKD3D overrides + Wayland.
REG_TEMPLATE = """WINE REGISTRY Version 2

[Software\\\\Wine\\\\DllOverrides]
"d3d8"="native"
"d3d9"="native"
"d3d10core"="native"
"d3d11"="native"
"dxgi"="native"
"d3d12"="native"
"d3d12core"="native"

[Software\\\\Wine\\\\Drivers]
"Graphics"="wayland,x11"

[Software\\\\Wine\\\\Explorer]
"Desktop"="shell"

[Software\\\\Wine\\\\Explorer\\\\Desktops]
"shell"="1920x1080"
"""


def ensure(prefix: str | Path, wine: str | None = None) -> Path:
    """Create the prefix skeleton. Real initialization happens on first Wine run."""
    p = Path(prefix)
    (p / "drive_c" / "windows" / "system32").mkdir(parents=True, exist_ok=True)
    (p / "drive_c" / "windows" / "syswow64").mkdir(parents=True, exist_ok=True)
    return p


def apply_graphics(prefix: str | Path, game_arch: str, host_arch: str) -> list[str]:
    """Copy DXVK / VKD3D DLLs into the prefix. Returns list of applied kinds."""
    p = Path(prefix)
    applied: list[str] = []
    sys32 = p / "drive_c" / "windows" / "system32"
    wow64 = p / "drive_c" / "windows" / "syswow64"
    sys32.mkdir(parents=True, exist_ok=True)
    wow64.mkdir(parents=True, exist_ok=True)

    dxvk = runtimes.find_graphics("dxvk")
    if dxvk:
        # On ARM64 prefer ARM64EC builds when present, else x64 (runs under FEX).
        order = ["arm64ec", "x64"] if host_arch in ("aarch64", "arm64") else ["x64"]
        src64 = next((dxvk / d for d in order if (dxvk / d).is_dir()), None)
        src32 = dxvk / "x32"
        if src64:
            _copy_dlls(src64, sys32)
        if src32 and game_arch == "x86":
            _copy_dlls(src32, wow64)
        applied.append("dxvk")

    vkd3d = runtimes.find_graphics("vkd3d-proton")
    if vkd3d:
        order = ["arm64ec", "x64"] if host_arch in ("aarch64", "arm64") else ["x64"]
        src64 = next((vkd3d / d for d in order if (vkd3d / d).is_dir()), None)
        src32 = vkd3d / "x86"
        if src64:
            _copy_dlls(src64, sys32, names=("d3d12.dll", "d3d12core.dll"))
        if src32 and game_arch == "x86":
            _copy_dlls(src32, wow64, names=("d3d12.dll", "d3d12core.dll"))
        applied.append("vkd3d-proton")
    return applied


def _copy_dlls(src: Path, dest: Path, names: tuple[str, ...] | None = None) -> None:
    for f in src.iterdir():
        if not f.is_file() or f.suffix.lower() != ".dll":
            continue
        if names and f.name.lower() not in names:
            continue
        try:
            shutil.copy2(f, dest / f.name)
        except OSError:
            pass


def write_registry_tweaks(prefix: str | Path, wayland: bool = True,
                          overrides: str = "") -> Path:
    """Write a .reg file the launcher imports on first run (idempotent)."""
    p = Path(prefix)
    p.mkdir(parents=True, exist_ok=True)
    reg = p / "simorgh-tweaks.reg"
    content = REG_TEMPLATE
    if not wayland:
        content = content.replace('"Graphics"="wayland,x11"', '"Graphics"="x11"')
    reg.write_text(content, encoding="utf-16")
    return reg


def import_registry(prefix: str | Path, wine: str, reg_file: Path) -> bool:
    env = dict(os.environ)
    env["WINEPREFIX"] = str(prefix)
    code, _ = run_cmd([wine, "reg", "import", str(reg_file)], timeout=60)
    return code == 0


def prefix_size_gb(prefix: str | Path) -> float:
    total = 0
    for root, _dirs, files in os.walk(prefix):
        for f in files:
            try:
                total += os.path.getsize(os.path.join(root, f))
            except OSError:
                pass
    return round(total / 1024 / 1024 / 1024, 2)
