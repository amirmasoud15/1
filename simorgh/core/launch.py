"""Launch engine: builds the optimal command + environment for a game.

Design borrowed from:
  - Proton/umu      → Proton runtime + Steam Runtime container
  - Hangover        → ARM64: FEX (x64) / Box64 (x86) inside Wine, native syscalls
  - Winlator/Bottles→ isolated per-game prefix + per-game tuning
  - SteamOS         → gamescope, gamemode, MangoHud, NTSYNC
  - Lutris/Heroic   → library + runner management

Everything is computed as a *plan* first (dry-run friendly), then executed.
"""
from __future__ import annotations

import os
import shlex
import subprocess
import time
from pathlib import Path

from . import config as cfgmod
from . import games, prefix, runtimes, sysinfo
from .util import data_dir, now_iso, write_json

PROFILES = {
    "performance": {
        "desc": "Maximum speed: less logging, aggressive translator tuning",
        "desc_fa": "حداکثر سرعت: لاگ کمتر، تنظیمات تهاجمی مترجم",
        "winedebug": "-all",
        "fex_tso": "0",
        "box_strongmem": "0",
        "box_fast": True,
        "dxvk_log": "none",
    },
    "balanced": {
        "desc": "Recommended default: fast but correct",
        "desc_fa": "پیش‌فرض پیشنهادی: سریع ولی صحیح",
        "winedebug": "-all",
        "fex_tso": "1",
        "box_strongmem": "1",
        "box_fast": False,
        "dxvk_log": "none",
    },
    "compatibility": {
        "desc": "Maximum correctness for problematic games",
        "desc_fa": "حداکثر سازگاری برای بازی‌های مشکل‌دار",
        "winedebug": "warn",
        "fex_tso": "1",
        "box_strongmem": "2",
        "box_fast": False,
        "dxvk_log": "warn",
    },
    "battery": {
        "desc": "Lower power: frame cap via gamescope, conservative tuning",
        "desc_fa": "مصرف کمتر: محدودیت فریم با gamescope، تنظیمات محافظه‌کارانه",
        "winedebug": "-all",
        "fex_tso": "1",
        "box_strongmem": "1",
        "box_fast": False,
        "dxvk_log": "none",
    },
    "debug": {
        "desc": "Verbose logging for troubleshooting",
        "desc_fa": "لاگ کامل برای عیب‌یابی",
        "winedebug": "+seh,+loaddll,+timestamp",
        "fex_tso": "1",
        "box_strongmem": "1",
        "box_fast": False,
        "dxvk_log": "debug",
    },
}


def _opt(game: dict, cfg: dict, key: str) -> bool:
    v = game.get(key)
    if v is None:
        return bool(cfg.get("use_" + key, False))
    return bool(v)


def build_plan(game: dict, host: dict | None = None, cfg: dict | None = None) -> dict:
    host = host or sysinfo.detect()
    cfg = cfg or cfgmod.load()
    profile_name = game.get("profile") or cfg.get("default_profile", "balanced")
    profile = PROFILES.get(profile_name, PROFILES["balanced"])
    sel = runtimes.select(game, host, cfg)
    notes = list(sel["notes"])
    env: dict[str, str] = {}
    env_unset: list[str] = []
    command: list[str] = []
    pfx = Path(game["prefix"])
    exe = game["exe"]
    args = shlex.split(game.get("args", ""))
    is_arm = host["is_arm64"]
    use_gamemode = _opt(game, cfg, "gamemode")
    use_mangohud = _opt(game, cfg, "mangohud")
    use_gamescope = _opt(game, cfg, "gamescope")
    vk_ok = host["vulkan"]["available"]

    # ---------------- base environment (all paths)
    env["WINEDEBUG"] = profile["winedebug"]
    if cfg.get("shader_cache", True):
        cache_root = data_dir() / "shader-cache" / game["id"]
        cache_root.mkdir(parents=True, exist_ok=True)
        env["DXVK_STATE_CACHE"] = "1"
        env["DXVK_STATE_CACHE_PATH"] = str(cache_root)
        env["VKD3D_SHADER_CACHE_PATH"] = str(cache_root)
        env["__GL_SHADER_DISK_CACHE"] = "1"
        env["__GL_SHADER_DISK_CACHE_PATH"] = str(cache_root)
    env["DXVK_LOG_LEVEL"] = profile["dxvk_log"]
    env["mesa_glthread"] = "true"
    env["__GL_THREADED_OPTIMIZATIONS"] = "1"
    if use_mangohud and host["tools"].get("mangohud"):
        env["MANGOHUD"] = "1"
    elif use_mangohud:
        notes.append("MangoHud requested but not installed.")

    # ---------------- NTSYNC / synchronization
    if host["ntsync"]["usable"] and cfg.get("prefer_ntsync", True):
        env["PROTON_USE_NTSYNC"] = "1"
        notes.append("NTSYNC enabled (kernel-level NT synchronization).")
    elif tuple(host["kernel_version"]) >= (5, 16):
        env["PROTON_USE_WINEFSYNC"] = "1"

    # ---------------- ARM64 translator tuning (FEX + Box64)
    if is_arm:
        env["FEX_VECTORTSOENABLED"] = profile["fex_tso"]
        env["FEX_MEMCPYSETTSOENABLED"] = profile["fex_tso"]
        env["DOTNET_EnableWriteXorExecute"] = "0"
        env["BOX64_DYNAREC"] = "1"
        env["BOX64_DYNAREC_STRONGMEM"] = profile["box_strongmem"]
        env["BOX64_LOG"] = "0"
        if profile["box_fast"]:
            env["BOX64_DYNAREC_FASTNAN"] = "1"
            env["BOX64_DYNAREC_FASTROUND"] = "1"
            env["BOX64_DYNAREC_CALLRET"] = "1"
        if game.get("arch") == "x64":
            env.setdefault("HODLL64", "libarm64ecfex.dll")
            notes.append("x64 code → FEX (libarm64ecfex.dll); Wine syscalls native.")
        elif game.get("arch") == "x86":
            env.setdefault("HODLL", "wowbox64.dll")
            notes.append("x86 code → WowBox64; Wine syscalls native.")
        if profile_name == "performance":
            notes.append("Performance profile relaxes TSO memory ordering — if a game "
                         "crashes randomly, switch to balanced/compatibility.")

    # ---------------- runtime-specific command
    kind = sel["kind"]
    if kind == "unsupported":
        return {"ok": False, "game": game["id"], "profile": profile_name,
                "command": [], "env": env, "notes": notes,
                "runtime": sel, "prefix": str(pfx)}

    graphics_applied: list[str] = []
    if kind == "proton":
        proton_dir = Path(sel["path"])
        proton_script = proton_dir / "proton"
        env["PROTON_ENABLE_WAYLAND"] = "1" if cfg.get("prefer_wayland", True) else "0"
        if not vk_ok:
            env["PROTON_USE_WINED3D"] = "1"
            notes.append("No Vulkan → falling back to WineD3D (OpenGL).")
        if sel.get("umu"):
            env["PROTONPATH"] = str(proton_dir)
            env["GAMEID"] = game["id"]
            env["STORE"] = "none"
            env["WINEPREFIX"] = str(pfx)
            command = [sel["umu"], exe] + args
            notes.append("Launching via umu-run (Steam Runtime container).")
        else:
            compat_data = pfx / "compatdata"
            env["STEAM_COMPAT_DATA_PATH"] = str(compat_data)
            env["STEAM_COMPAT_CLIENT_INSTALL_PATH"] = str(data_dir() / "steam-compat")
            command = [str(proton_script), "run", exe] + args
            notes.append("Launching via Proton directly (install umu-launcher for the "
                         "recommended Steam Runtime path).")
    else:  # wine / hangover
        wine_bin = sel["wine"]
        prefix.ensure(pfx, wine_bin)
        graphics_applied = prefix.apply_graphics(pfx, game.get("arch", "x64"), host["arch"])
        overrides = runtimes.dll_overrides(graphics_applied)
        if overrides:
            env["WINEDLLOVERRIDES"] = overrides
            notes.append("Graphics: " + ", ".join(graphics_applied) + " (native DLL overrides).")
        if not vk_ok:
            notes.append("No Vulkan detected — DXVK will not work; using WineD3D.")
            env.pop("WINEDLLOVERRIDES", None)
        env["WINEPREFIX"] = str(pfx)
        env["WINEARCH"] = "win64"
        if cfg.get("prefer_wayland", True):
            # Wine prefers X11 when DISPLAY is set; unset it to force the Wayland driver.
            env_unset.append("DISPLAY")
        command = [wine_bin, exe] + args
        if kind == "hangover":
            notes.append("Hangover runtime: only application code is emulated.")

    # ---------------- wrappers: gamescope → gamemode → command
    if use_gamescope and host["tools"].get("gamescope"):
        gs = [host["tools"]["gamescope"]]
        gs_args = list(cfg.get("gamescope_args", []))
        if not gs_args:
            gs += ["-W", "1920", "-H", "1080", "-f"]
            if profile_name == "battery":
                gs += ["-r", "60"]
        else:
            gs += gs_args
        command = gs + ["--"] + command
        notes.append("Wrapped in gamescope.")
    elif use_gamescope:
        notes.append("gamescope requested but not installed.")
    if use_gamemode and host["tools"].get("gamemoderun"):
        command = [host["tools"]["gamemoderun"]] + command
        notes.append("Wrapped in gamemode (CPU/scheduler boost).")
    elif use_gamemode:
        notes.append("gamemode requested but not installed.")

    # user extra env wins
    env.update({str(k): str(v) for k, v in (game.get("env") or {}).items()})

    return {
        "ok": True,
        "game": game["id"],
        "name": game.get("name", game["id"]),
        "profile": profile_name,
        "profile_desc": profile["desc"],
        "runtime_kind": kind,
        "runtime": sel,
        "prefix": str(pfx),
        "command": command,
        "env": env,
        "env_unset": env_unset,
        "notes": notes,
        "graphics_applied": graphics_applied,
        "host_arch": host["arch"],
        "game_arch": game.get("arch"),
        "created": now_iso(),
    }


def launch(game_id: str, dry_run: bool = False) -> dict:
    game = games.get(game_id)
    if game is None:
        raise KeyError(f"game not found: {game_id}")
    plan = build_plan(game)
    log_dir = data_dir() / "logs"
    log_dir.mkdir(parents=True, exist_ok=True)
    stamp = time.strftime("%Y%m%d-%H%M%S")
    plan_path = log_dir / f"{game['id']}-{stamp}.plan.json"
    log_path = log_dir / f"{game['id']}-{stamp}.log"
    write_json(plan_path, plan)
    if dry_run or not plan["ok"]:
        plan["dry_run"] = True
        plan["plan_file"] = str(plan_path)
        return plan
    env = dict(os.environ)
    env.update(plan["env"])
    for key in plan.get("env_unset", []):
        env.pop(key, None)
    # Import registry tweaks once per prefix (Wayland / DLL overrides / desktop).
    if plan["runtime_kind"] in ("wine", "hangover"):
        reg = prefix.write_registry_tweaks(plan["prefix"],
                                           wayland=cfgmod.load().get("prefer_wayland", True))
        marker = Path(plan["prefix"]) / ".simorgh-initialized"
        if not marker.exists():
            prefix.import_registry(plan["prefix"], plan["runtime"]["wine"], reg)
            marker.touch()
    workdir = game.get("workdir") or str(Path(game["exe"]).parent)
    with open(log_path, "w", encoding="utf-8") as log:
        log.write(f"# Simorgh launch {now_iso()}\n# {' '.join(shlex.quote(c) for c in plan['command'])}\n")
        log.flush()
        proc = subprocess.Popen(
            plan["command"], env=env, cwd=workdir,
            stdout=log, stderr=subprocess.STDOUT, start_new_session=True,
        )
    games.touch_played(game["id"])
    plan.update({"dry_run": False, "pid": proc.pid, "log_file": str(log_path),
                 "plan_file": str(plan_path)})
    return plan


def running() -> list[dict]:
    """List Simorgh-launched processes that are still alive (from plan files)."""
    out = []
    log_dir = data_dir() / "logs"
    if not log_dir.is_dir():
        return out
    for plan_file in sorted(log_dir.glob("*.plan.json"), reverse=True)[:200]:
        from .util import read_json
        plan = read_json(plan_file, {})
        pid = plan.get("pid")
        if not pid:
            continue
        try:
            os.kill(pid, 0)
        except OSError:
            continue
        out.append({"game": plan.get("game"), "name": plan.get("name"),
                    "pid": pid, "started": plan.get("created"),
                    "log_file": plan.get("log_file")})
    return out


def tail_log(game_id: str, lines: int = 80) -> str:
    log_dir = data_dir() / "logs"
    candidates = sorted(log_dir.glob(f"{game_id}-*.log"), reverse=True)
    if not candidates:
        return ""
    try:
        content = candidates[0].read_text(encoding="utf-8", errors="replace")
        return "\n".join(content.splitlines()[-lines:])
    except OSError:
        return ""
