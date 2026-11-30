"""Host detection: architecture, kernel, memory model, GPU, Vulkan, tools.

This is the foundation of `simorgh doctor` and of the automatic launch tuning.
Everything is best-effort and never raises: a missing tool is a finding, not a crash.
"""
from __future__ import annotations

import os
import platform
import re
import shutil
from pathlib import Path

from .util import data_dir, run_cmd, which

# ---------------------------------------------------------------- helpers


def _read(path: str | Path) -> str:
    try:
        return Path(path).read_text(encoding="utf-8", errors="replace")
    except OSError:
        return ""


def kernel_version() -> tuple[int, ...]:
    rel = platform.release()
    m = re.match(r"(\d+)\.(\d+)(?:\.(\d+))?", rel)
    if not m:
        return (0, 0, 0)
    return tuple(int(g or 0) for g in m.groups())


def page_size() -> int:
    try:
        return os.sysconf("SC_PAGE_SIZE")
    except (ValueError, OSError, AttributeError):
        return 4096


def distro() -> dict:
    info = {}
    for line in _read("/etc/os-release").splitlines():
        if "=" in line:
            k, _, v = line.partition("=")
            info[k] = v.strip().strip('"')
    return {
        "id": info.get("ID", "unknown"),
        "name": info.get("PRETTY_NAME", info.get("NAME", "Linux")),
        "version": info.get("VERSION_ID", ""),
    }


def cpu_info() -> dict:
    text = _read("/proc/cpuinfo")
    model = ""
    flags: set[str] = set()
    for line in text.splitlines():
        if line.startswith("model name") and not model:
            model = line.split(":", 1)[1].strip()
        if line.startswith("Hardware") and not model:
            model = line.split(":", 1)[1].strip()
        if line.startswith(("flags", "Features")):
            flags.update(line.split(":", 1)[1].split())
    if not model:
        model = platform.processor() or platform.machine()
    return {
        "model": model,
        "cores": os.cpu_count() or 1,
        "flags": sorted(flags),
        "has_lse": "lse" in flags or "atomics" in flags,
        "has_crc32": "crc32" in flags,
        "has_fp": ("fp" in flags or "asimd" in flags or "sse" in flags),
    }


def meminfo() -> dict:
    total_kb = 0
    avail_kb = 0
    for line in _read("/proc/meminfo").splitlines():
        if line.startswith("MemTotal:"):
            total_kb = int(line.split()[1])
        elif line.startswith("MemAvailable:"):
            avail_kb = int(line.split()[1])
    return {
        "total_gb": round(total_kb / 1024 / 1024, 1),
        "available_gb": round(avail_kb / 1024 / 1024, 1),
    }


def gpus() -> list[dict]:
    """Best-effort GPU discovery without requiring lspci."""
    out: list[dict] = []
    # 1) lspci if available
    if which("lspci"):
        code, text = run_cmd(["lspci", "-mm"], timeout=6)
        if code == 0:
            for line in text.splitlines():
                if any(k in line for k in ("VGA", "3D", "Display")):
                    parts = [p.strip('"') for p in line.split('"') if p.strip()]
                    out.append({"name": " ".join(parts[2:4]) or line.strip(), "source": "lspci"})
    # 2) sysfs DRM cards
    if not out:
        for card in sorted(Path("/sys/class/drm").glob("card[0-9]")):
            dev = card / "device"
            vendor = _read(dev / "vendor").strip()
            device = _read(dev / "device").strip()
            driver = ""
            try:
                driver = os.path.basename(os.readlink(dev / "driver"))
            except OSError:
                pass
            if vendor or device:
                out.append({
                    "name": f"DRM {card.name} vendor={vendor or '?'} device={device or '?'}",
                    "driver": driver,
                    "source": "sysfs",
                })
    # 3) device-tree (ARM SBCs)
    if not out:
        compat = _read("/proc/device-tree/compatible").replace("\x00", " ").strip()
        if compat:
            out.append({"name": compat, "source": "device-tree"})
    return out


def vulkan() -> dict:
    """Detect Vulkan support: prefer vulkaninfo, fall back to ICD files."""
    result = {"available": False, "version": "", "driver": "", "icds": []}
    if which("vulkaninfo"):
        code, text = run_cmd(["vulkaninfo", "--summary"], timeout=12)
        if code == 0:
            result["available"] = True
            m = re.search(r"apiVersion\s*=\s*([\d.]+)", text)
            if m:
                result["version"] = m.group(1)
            m = re.search(r"driverName\s*=\s*(\S+)", text)
            if m:
                result["driver"] = m.group(1)
            m = re.search(r"deviceName\s*=\s*(.+)", text)
            if m:
                result["device"] = m.group(1).strip()
            return result
    # ICD JSON fallback
    icd_dirs = [
        Path("/usr/share/vulkan/icd.d"),
        Path("/usr/local/share/vulkan/icd.d"),
        Path("/etc/vulkan/icd.d"),
    ]
    for d in icd_dirs:
        if d.is_dir():
            for f in sorted(d.glob("*.json")):
                result["icds"].append(f.name)
    if result["icds"]:
        result["available"] = True
        result["driver"] = ", ".join(result["icds"])
    return result


def binfmt() -> dict:
    base = Path("/proc/sys/fs/binfmt_misc")
    info = {"mounted": base.is_dir(), "handlers": []}
    if info["mounted"]:
        for f in sorted(base.iterdir()):
            if f.name in ("register", "status"):
                continue
            info["handlers"].append(f.name)
    return info


def steam_dirs() -> list[Path]:
    candidates = [
        Path.home() / ".steam" / "steam",
        Path.home() / ".local" / "share" / "Steam",
        Path.home() / ".var" / "app" / "com.valvesoftware.Steam" / ".local" / "share" / "Steam",
        Path("/usr/share/steam"),
    ]
    return [p for p in candidates if p.is_dir()]


def proton_installs() -> list[dict]:
    found: list[dict] = []
    roots = [Path.home() / ".steam" / "root" / "compatibilitytools.d",
             Path.home() / ".local" / "share" / "Steam" / "compatibilitytools.d"]
    for s in steam_dirs():
        roots.append(s / "compatibilitytools.d")
        roots.append(s / "steamapps" / "common")
    seen: set[str] = set()
    for root in roots:
        if not root.is_dir():
            continue
        for child in sorted(root.iterdir()):
            if not child.is_dir():
                continue
            proton = child / "proton"
            if proton.is_file() and str(child) not in seen:
                seen.add(str(child))
                found.append({"name": child.name, "path": str(child)})
    return found


def tools() -> dict:
    names = [
        "wine", "wine64", "wineserver", "umu-run", "gamescope", "gamemoderun",
        "mangohud", "FEXInterpreter", "FEXBash", "box64", "box86", "vulkaninfo",
        "winetricks", "bwrap",
    ]
    return {n: which(n) for n in names}


def disk_free_gb() -> float:
    try:
        usage = shutil.disk_usage(data_dir())
        return round(usage.free / 1024 / 1024 / 1024, 1)
    except OSError:
        return 0.0


# ---------------------------------------------------------------- main entry


def detect() -> dict:
    arch = platform.machine().lower()
    is_arm = arch in ("aarch64", "arm64")
    kv = kernel_version()
    cpu = cpu_info()
    vk = vulkan()
    bf = binfmt()
    tl = tools()
    ntsync_dev = Path("/dev/ntsync").exists()
    return {
        "arch": arch,
        "is_arm64": is_arm,
        "is_x86_64": arch in ("x86_64", "amd64"),
        "distro": distro(),
        "kernel": platform.release(),
        "kernel_version": list(kv),
        "page_size": page_size(),
        "ntsync": {
            "device": ntsync_dev,
            "kernel_ok": kv >= (6, 14),
            "usable": ntsync_dev,
        },
        "syscall_user_dispatch": kv >= (5, 11),
        "binfmt": bf,
        "cpu": cpu,
        "memory": meminfo(),
        "gpus": gpus(),
        "vulkan": vk,
        "tools": tl,
        "steam_dirs": [str(p) for p in steam_dirs()],
        "proton_installs": proton_installs(),
        "disk_free_gb": disk_free_gb(),
        "hostname": platform.node(),
    }


# ---------------------------------------------------------------- doctor


def _finding(fid, severity, title, title_fa, detail="", fix="", fix_fa=""):
    return {
        "id": fid, "severity": severity, "title": title, "title_fa": title_fa,
        "detail": detail, "fix": fix, "fix_fa": fix_fa,
    }


def doctor(info: dict | None = None) -> dict:
    """Produce a health report with actionable, bilingual findings."""
    info = info or detect()
    findings: list[dict] = []
    kv = tuple(info["kernel_version"])
    arch = info["arch"]

    # Architecture
    if info["is_x86_64"]:
        findings.append(_finding("arch", "ok", "x86_64 host — native Windows-game path",
                                 "میزبان x86_64 — مسیر نیتیو بازی‌های ویندوزی",
                                 "Proton/Wine runs natively; no CPU translation needed.",
                                 "", ""))
    elif info["is_arm64"]:
        findings.append(_finding("arch", "info", "ARM64 host — translation layer required",
                                 "میزبان ARM64 — نیاز به لایه ترجمه",
                                 "x86/x64 games need FEX (x64) and/or Box64 (x86).",
                                 "Install FEX-Emu and Box64 (or Hangover).",
                                 "FEX-Emu و Box64 (یا Hangover) را نصب کنید."))
        if not info["cpu"]["has_crc32"] or not info["cpu"]["has_fp"]:
            findings.append(_finding("arm_features", "error", "CPU lacks FEX minimum features",
                                     "پردازنده حداقل ویژگی‌های FEX را ندارد",
                                     "FEX needs FEAT_FP and FEAT_CRC32 (ARMv8.0+).",
                                     "Use newer ARM hardware.", "از سخت‌افزار ARM جدیدتر استفاده کنید."))
        if not info["cpu"]["has_lse"]:
            findings.append(_finding("arm_lse", "warn", "No LSE atomics — slower x86 translation",
                                     "بدون LSE atomics — ترجمه x86 کندتر",
                                     "ARMv8.2+ LSE atomics speed up emulated x86 locks.",
                                     "Prefer ARMv8.2+ hardware for gaming.",
                                     "برای گیمینگ سخت‌افزار ARMv8.2+ ترجیح دارد."))
    else:
        findings.append(_finding("arch", "warn", f"Untested architecture: {arch}",
                                 f"معماری تست‌نشده: {arch}",
                                 "Simorgh targets x86_64 and ARM64.", "", ""))

    # Kernel / NTSYNC
    if info["ntsync"]["usable"]:
        findings.append(_finding("ntsync", "ok", "NTSYNC active — fast NT synchronization",
                                 "NTSYNC فعال — همگام‌سازی سریع NT",
                                 "/dev/ntsync present; Wine/Proton will use it automatically.",
                                 "", ""))
    elif kv >= (6, 14):
        findings.append(_finding("ntsync", "warn", "NTSYNC available but module not loaded",
                                 "NTSYNC موجود ولی ماژول بارگذاری نشده",
                                 "Kernel >= 6.14 supports NTSYNC.",
                                 "Run: sudo modprobe ntsync", "اجرا کنید: sudo modprobe ntsync"))
    else:
        findings.append(_finding("ntsync", "warn", "Kernel too old for NTSYNC",
                                 "کرنل برای NTSYNC قدیمی است",
                                 f"Kernel {info['kernel']} < 6.14; esync/fsync fallback will be used.",
                                 "Upgrade to kernel 6.14+ for best synchronization performance.",
                                 "برای بهترین عملکرد همگام‌سازی به کرنل 6.14+ ارتقا دهید."))

    # Page size (critical on ARM64)
    if info["page_size"] != 4096:
        sev = "error" if info["is_arm64"] else "warn"
        findings.append(_finding("pagesize", sev, f"Host page size is {info['page_size']} (Windows expects 4K)",
                                 f"اندازه صفحه میزبان {info['page_size']} است (ویندوز 4K می‌خواهد)",
                                 "Wine can simulate 4K pages but it is incomplete.",
                                 "Use a 4K-page kernel (CONFIG_ARM64_4K_PAGES=y) or muvm on Apple Silicon.",
                                 "از کرنل با صفحه 4K استفاده کنید یا روی Apple Silicon از muvm بهره ببرید."))
    else:
        findings.append(_finding("pagesize", "ok", "4K pages — matches Windows ABI",
                                 "صفحات 4K — مطابق ABI ویندوز", "", "", ""))

    # Syscall user dispatch
    if info["syscall_user_dispatch"]:
        findings.append(_finding("sud", "ok", "Syscall User Dispatch supported",
                                 "Syscall User Dispatch پشتیبانی می‌شود",
                                 "Wine 11.5+ uses it for direct x86 SYSCALL handling.", "", ""))
    else:
        findings.append(_finding("sud", "warn", "Kernel lacks Syscall User Dispatch",
                                 "کرنل Syscall User Dispatch ندارد",
                                 "Some games that issue direct syscalls may crash.",
                                 "Upgrade to kernel 5.11+.", "به کرنل 5.11+ ارتقا دهید."))

    # Vulkan / GPU
    vk = info["vulkan"]
    if vk["available"]:
        ver = vk.get("version", "")
        ok13 = False
        if ver:
            try:
                ok13 = tuple(int(x) for x in ver.split(".")[:3]) >= (1, 3, 0)
            except ValueError:
                ok13 = False
        if ok13 or not ver:
            findings.append(_finding("vulkan", "ok", "Vulkan available",
                                     "Vulkan در دسترس است",
                                     f"Driver: {vk.get('driver') or vk.get('device') or 'unknown'} {ver}",
                                     "", ""))
        else:
            findings.append(_finding("vulkan", "warn", f"Vulkan {ver} — DXVK wants 1.3+",
                                     f"Vulkan {ver} — DXVK نسخه 1.3+ می‌خواهد",
                                     "Modern DXVK needs Vulkan 1.3 with certain features.",
                                     "Update Mesa / GPU driver.", "Mesa / درایور GPU را به‌روز کنید."))
    else:
        findings.append(_finding("vulkan", "error", "No Vulkan driver detected",
                                 "درایور Vulkan پیدا نشد",
                                 "DXVK/VKD3D need Vulkan; games fall back to WineD3D (slower).",
                                 "Install Mesa Vulkan drivers (mesa-vulkan-drivers / vulkan-radeon / turnip).",
                                 "درایورهای Vulkan Mesa را نصب کنید."))

    # RAM / disk
    if info["memory"]["total_gb"] and info["memory"]["total_gb"] < 8:
        findings.append(_finding("ram", "warn", "Less than 8GB RAM",
                                 "رم کمتر از ۸ گیگابایت",
                                 "Emulation + games need headroom; 16GB recommended.",
                                 "Close background apps or add RAM.", "برنامه‌های پس‌زمینه را ببندید یا رم اضافه کنید."))
    if info["disk_free_gb"] and info["disk_free_gb"] < 10:
        findings.append(_finding("disk", "warn", "Low disk space",
                                 "فضای دیسک کم است",
                                 f"{info['disk_free_gb']}GB free; runtimes + prefixes need space.",
                                 "Free at least 20GB.", "حداقل ۲۰ گیگابایت فضای خالی ایجاد کنید."))

    # Runtime tools
    tl = info["tools"]
    if not tl.get("wine") and not info["proton_installs"] and not which("umu-run"):
        findings.append(_finding("runtime", "error", "No Wine/Proton runtime found",
                                 "هیچ runtime واین/پروتون پیدا نشد",
                                 "Simorgh needs Wine or Proton to run Windows games.",
                                 "Run: simorgh runtime install proton-ge",
                                 "اجرا کنید: simorgh runtime install proton-ge"))
    if info["is_arm64"]:
        if not tl.get("FEXInterpreter") and not tl.get("FEXBash"):
            findings.append(_finding("fex", "warn", "FEX-Emu not installed (x64 translation)",
                                     "FEX-Emu نصب نیست (ترجمه x64)",
                                     "x86-64 Windows games need FEX on ARM64.",
                                     "Install fex-emu from your distro or build from source.",
                                     "fex-emu را از توزیع خود نصب کنید یا از سورس بسازید."))
        if not tl.get("box64"):
            findings.append(_finding("box64", "warn", "Box64 not installed (x86 translation)",
                                     "Box64 نصب نیست (ترجمه x86)",
                                     "32-bit x86 Windows games need Box64/WowBox64 on ARM64.",
                                     "Install box64.", "box64 را نصب کنید."))
        if not any("FEX" in h or "box64" in h.lower() for h in info["binfmt"]["handlers"]):
            findings.append(_finding("binfmt", "info", "binfmt_misc has no FEX/Box64 handler",
                                     "binfmt_misc هندلر FEX/Box64 ندارد",
                                     "Optional: transparent execution of x86 Linux binaries (e.g. Steam).",
                                     "Register FEX/Box64 with binfmt_misc.",
                                     "FEX/Box64 را در binfmt_misc ثبت کنید."))

    # Optional performance tools
    for tool, fid, title, title_fa, fix, fix_fa in [
        ("gamemoderun", "gamemode", "GameMode not installed", "GameMode نصب نیست",
         "Install gamemode for CPU governor / scheduling boost.", "برای بوست CPU/زمان‌بندی gamemode را نصب کنید."),
        ("gamescope", "gamescope", "Gamescope not installed", "Gamescope نصب نیست",
         "Install gamescope for FSR upscaling, frame limiting and HDR.", "برای FSR، محدودیت FPS و HDR gamescope را نصب کنید."),
        ("mangohud", "mangohud", "MangoHud not installed", "MangoHud نصب نیست",
         "Install mangohud for FPS / frametime overlay.", "برای اورلی FPS/frametime mangohud را نصب کنید."),
    ]:
        if not tl.get(tool):
            findings.append(_finding(fid, "info", title, title_fa, "", fix, fix_fa))

    score = 100
    for f in findings:
        if f["severity"] == "error":
            score -= 25
        elif f["severity"] == "warn":
            score -= 8
        elif f["severity"] == "info":
            score -= 2
    score = max(0, score)
    return {"info": info, "findings": findings, "score": score}
