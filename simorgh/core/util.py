"""Small shared helpers: paths, JSON IO, command execution, logging."""
from __future__ import annotations

import json
import os
import shutil
import subprocess
import time
from pathlib import Path
from typing import Any


def home() -> Path:
    return Path(os.environ.get("SIMORGH_HOME") or Path.home())


def data_dir() -> Path:
    base = os.environ.get("SIMORGH_DATA_DIR")
    if base:
        return Path(base)
    xdg = os.environ.get("XDG_DATA_HOME")
    root = Path(xdg) if xdg else home() / ".local" / "share"
    return root / "simorgh"


def config_dir() -> Path:
    base = os.environ.get("SIMORGH_CONFIG_DIR")
    if base:
        return Path(base)
    xdg = os.environ.get("XDG_CONFIG_HOME")
    root = Path(xdg) if xdg else home() / ".config"
    return root / "simorgh"


def cache_dir() -> Path:
    base = os.environ.get("SIMORGH_CACHE_DIR")
    if base:
        return Path(base)
    xdg = os.environ.get("XDG_CACHE_HOME")
    root = Path(xdg) if xdg else home() / ".cache"
    return root / "simorgh"


def ensure_dirs() -> dict[str, Path]:
    dirs = {
        "data": data_dir(),
        "config": config_dir(),
        "cache": cache_dir(),
        "runtimes": data_dir() / "runtimes",
        "prefixes": data_dir() / "prefixes",
        "logs": data_dir() / "logs",
        "downloads": cache_dir() / "downloads",
    }
    for p in dirs.values():
        p.mkdir(parents=True, exist_ok=True)
    return dirs


def read_json(path: Path, default: Any = None) -> Any:
    try:
        with open(path, encoding="utf-8") as f:
            return json.load(f)
    except (FileNotFoundError, json.JSONDecodeError):
        return default


def write_json(path: Path, value: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(path.suffix + ".tmp")
    with open(tmp, "w", encoding="utf-8") as f:
        json.dump(value, f, ensure_ascii=False, indent=2)
        f.write("\n")
    os.replace(tmp, path)


def which(name: str) -> str | None:
    return shutil.which(name)


def run_cmd(cmd: list[str], timeout: float = 8.0) -> tuple[int, str]:
    """Run a command, return (returncode, combined output). Never raises."""
    try:
        p = subprocess.run(
            cmd,
            capture_output=True,
            text=True,
            timeout=timeout,
            errors="replace",
        )
        return p.returncode, (p.stdout or "") + (p.stderr or "")
    except FileNotFoundError:
        return 127, ""
    except subprocess.TimeoutExpired:
        return 124, ""
    except OSError:
        return 126, ""


def human_size(n: float) -> str:
    for unit in ("B", "KB", "MB", "GB", "TB"):
        if n < 1024 or unit == "TB":
            return f"{n:.1f}{unit}" if unit != "B" else f"{int(n)}B"
        n /= 1024
    return f"{n:.1f}TB"


def now_iso() -> str:
    return time.strftime("%Y-%m-%dT%H:%M:%S", time.localtime())


def slugify(name: str) -> str:
    keep = []
    for ch in name.strip().lower():
        if ch.isalnum():
            keep.append(ch)
        elif ch in " -_.":
            keep.append("-")
    slug = "".join(keep).strip("-")
    while "--" in slug:
        slug = slug.replace("--", "-")
    return slug or "game"
