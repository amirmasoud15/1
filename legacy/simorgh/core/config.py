"""Global Simorgh configuration (JSON, user-editable)."""
from __future__ import annotations

from .util import config_dir, read_json, write_json

DEFAULTS = {
    "language": "fa",
    "default_profile": "balanced",
    "default_runtime": "auto",
    "use_gamemode": True,
    "use_mangohud": False,
    "use_gamescope": False,
    "gamescope_args": [],
    "prefer_ntsync": True,
    "prefer_wayland": True,
    "shader_cache": True,
    "sandbox": False,
    "ui_port": 8384,
    "auto_update_check": False,
}


def path():
    return config_dir() / "config.json"


def load() -> dict:
    cfg = dict(DEFAULTS)
    stored = read_json(path(), {})
    if isinstance(stored, dict):
        cfg.update({k: v for k, v in stored.items() if k in DEFAULTS})
    return cfg


def save(cfg: dict) -> None:
    clean = {k: v for k, v in cfg.items() if k in DEFAULTS}
    write_json(path(), clean)


def set_value(key: str, value) -> dict:
    if key not in DEFAULTS:
        raise KeyError(f"unknown config key: {key}")
    cfg = load()
    # coerce booleans coming from CLI strings
    if isinstance(DEFAULTS[key], bool) and isinstance(value, str):
        value = value.lower() in ("1", "true", "yes", "on")
    elif isinstance(DEFAULTS[key], int) and isinstance(value, str):
        value = int(value)
    cfg[key] = value
    save(cfg)
    return cfg
