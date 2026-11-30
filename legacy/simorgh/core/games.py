"""Game library: add/list/update/remove games, each with its own prefix & profile."""
from __future__ import annotations

from pathlib import Path

from . import pe
from .util import data_dir, now_iso, read_json, slugify, write_json


def library_path() -> Path:
    return data_dir() / "library.json"


def _load() -> dict:
    lib = read_json(library_path(), {"games": []})
    if not isinstance(lib, dict) or not isinstance(lib.get("games"), list):
        lib = {"games": []}
    return lib


def _save(lib: dict) -> None:
    write_json(library_path(), lib)


def all_games() -> list[dict]:
    return _load()["games"]


def get(game_id: str) -> dict | None:
    for g in all_games():
        if g["id"] == game_id or g.get("name", "").lower() == game_id.lower():
            return g
    return None


def add(name: str, exe: str, args: str = "", profile: str = "balanced",
        runtime: str = "auto", workdir: str = "") -> dict:
    exe_path = Path(exe).expanduser()
    if not exe_path.is_file():
        raise FileNotFoundError(f"executable not found: {exe}")
    info = pe.inspect(exe_path)
    if not info["valid"]:
        raise ValueError(f"not a valid Windows PE executable: {exe} ({info['error']})")
    lib = _load()
    base_id = slugify(name)
    game_id = base_id
    n = 2
    while any(g["id"] == game_id for g in lib["games"]):
        game_id = f"{base_id}-{n}"
        n += 1
    game = {
        "id": game_id,
        "name": name,
        "exe": str(exe_path.resolve()),
        "args": args,
        "workdir": workdir or str(exe_path.resolve().parent),
        "arch": info["arch"],
        "bits": info["bits"],
        "arm64ec": info["arm64ec"],
        "profile": profile,
        "runtime": runtime,
        "prefix": str(data_dir() / "prefixes" / game_id),
        "env": {},
        "gamescope": None,      # None = follow global config
        "gamemode": None,
        "mangohud": None,
        "created": now_iso(),
        "last_played": None,
        "launch_count": 0,
    }
    lib["games"].append(game)
    _save(lib)
    return game


def update(game_id: str, **fields) -> dict:
    lib = _load()
    for g in lib["games"]:
        if g["id"] == game_id:
            allowed = {"name", "exe", "args", "workdir", "profile", "runtime",
                       "env", "gamescope", "gamemode", "mangohud"}
            for k, v in fields.items():
                if k in allowed:
                    g[k] = v
            _save(lib)
            return g
    raise KeyError(f"game not found: {game_id}")


def remove(game_id: str, delete_prefix: bool = False) -> bool:
    lib = _load()
    before = len(lib["games"])
    target = None
    for g in lib["games"]:
        if g["id"] == game_id:
            target = g
            break
    if target is None:
        return False
    lib["games"] = [g for g in lib["games"] if g["id"] != game_id]
    _save(lib)
    if delete_prefix and target.get("prefix"):
        import shutil
        shutil.rmtree(target["prefix"], ignore_errors=True)
    return True


def touch_played(game_id: str) -> None:
    lib = _load()
    for g in lib["games"]:
        if g["id"] == game_id:
            g["last_played"] = now_iso()
            g["launch_count"] = int(g.get("launch_count", 0)) + 1
    _save(lib)
