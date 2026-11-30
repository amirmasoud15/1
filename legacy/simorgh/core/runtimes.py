"""Runtime manager: discover, download, install and select execution runtimes.

Managed runtimes live under  <data>/runtimes/<kind>/<version>/
Kinds: proton-ge, dxvk, vkd3d-proton, hangover (ARM64), wine-x86 (manual).

Downloads use the GitHub Releases API. Every install also accepts a local
archive (--from-file) so it works on offline / restricted machines too.
"""
from __future__ import annotations

import hashlib
import json
import os
import re
import shutil
import subprocess
import tarfile
import urllib.request
import zipfile
from pathlib import Path

from .util import cache_dir, data_dir, run_cmd, which

GITHUB_API = "https://api.github.com/repos/{repo}/releases/latest"

SOURCES = {
    "proton-ge": {
        "repo": "GloriousEggroll/proton-ge-custom",
        "pattern": r"GE-Proton.*\.tar\.gz$",
        "kind": "proton",
        "desc": "Proton-GE (Wine + DXVK + VKD3D-Proton + fixes) — best default on x86_64",
    },
    "dxvk": {
        "repo": "doitsujin/dxvk",
        "pattern": r"dxvk-.*\.tar\.gz$",
        "kind": "graphics",
        "desc": "DXVK — Direct3D 8/9/10/11 → Vulkan",
    },
    "vkd3d-proton": {
        "repo": "HansKristian-Work/vkd3d-proton",
        "pattern": r"vkd3d-proton-.*\.tar\.gz$",
        "kind": "graphics",
        "desc": "VKD3D-Proton — Direct3D 12 → Vulkan",
    },
    "hangover": {
        "repo": "AndreRH/hangover",
        "pattern": r"hangover.*arm64\.deb$",
        "kind": "wine",
        "desc": "Hangover — Wine + FEX/Box64 for ARM64 hosts (extracted from .deb)",
    },
}


def runtimes_dir() -> Path:
    return data_dir() / "runtimes"


# ---------------------------------------------------------------- discovery


def _managed(kind: str) -> list[dict]:
    root = runtimes_dir() / kind
    out = []
    if root.is_dir():
        for child in sorted(root.iterdir(), reverse=True):
            if child.is_dir():
                out.append({"kind": kind, "version": child.name, "path": str(child),
                            "managed": True})
    return out


def _wine_is_hangover(wine: str) -> bool:
    code, out = run_cmd([wine, "--version"], timeout=8)
    if code == 0 and "hangover" in out.lower():
        return True
    # look for the emulator DLLs next to the wine installation
    try:
        base = Path(wine).resolve().parent.parent
        for pat in ("libarm64ecfex.dll", "wowbox64.dll", "libwow64fex.dll"):
            if list(base.rglob(pat)):
                return True
    except OSError:
        pass
    return False


def discover() -> dict:
    from . import sysinfo
    info = sysinfo.detect()
    tl = info["tools"]
    result = {
        "proton": [], "wine": [], "graphics": [], "translators": [],
        "umu": tl.get("umu-run"), "host_arch": info["arch"],
    }
    # Proton: managed GE first, then Steam installs
    result["proton"].extend(_managed("proton-ge"))
    for p in info["proton_installs"]:
        result["proton"].append({"kind": "proton-ge", "version": p["name"],
                                 "path": p["path"], "managed": False})
    # Wine
    wine = tl.get("wine") or tl.get("wine64")
    if wine:
        hangover = info["is_arm64"] and _wine_is_hangover(wine)
        result["wine"].append({
            "kind": "hangover" if hangover else "wine",
            "version": _wine_version(wine), "path": wine, "managed": False,
            "hangover": hangover,
        })
    for m in _managed("hangover"):
        w = _find_wine_in(Path(m["path"]))
        if w:
            m["wine"] = str(w)
            m["hangover"] = True
        result["wine"].append(m)
    for m in _managed("wine-x86"):
        w = _find_wine_in(Path(m["path"]))
        if w:
            m["wine"] = str(w)
        result["wine"].append(m)
    # Graphics translators
    for kind in ("dxvk", "vkd3d-proton"):
        result["graphics"].extend(_managed(kind))
    # CPU translators (ARM64)
    for name in ("FEXInterpreter", "FEXBash", "box64", "box86"):
        if tl.get(name):
            result["translators"].append({"name": name, "path": tl[name]})
    return result


def _wine_version(wine: str) -> str:
    code, out = run_cmd([wine, "--version"], timeout=8)
    return out.strip().splitlines()[0] if code == 0 and out.strip() else "unknown"


def _find_wine_in(root: Path) -> Path | None:
    for cand in ("bin/wine", "usr/bin/wine", "opt/hangover/bin/wine",
                 "usr/lib/hangover/bin/wine", "wine"):
        p = root / cand
        if p.is_file():
            return p
    hits = sorted(root.rglob("wine"))
    for h in hits:
        if h.is_file() and os.access(h, os.X_OK):
            return h
    return None


# ---------------------------------------------------------------- selection


def select(game: dict, host: dict | None = None, cfg: dict | None = None) -> dict:
    """Choose the best runtime for a game on this host.

    Returns {kind, path, wine, umu, notes[], env{}} where kind is one of
    proton | wine | hangover | unsupported.
    """
    from . import sysinfo
    host = host or sysinfo.detect()
    cfg = cfg or {}
    disc = discover()
    notes: list[str] = []
    game_arch = game.get("arch", "x64")
    forced = game.get("runtime", "auto")

    def pick_proton():
        if disc["proton"]:
            p = disc["proton"][0]
            return {"kind": "proton", "path": p["path"], "umu": disc["umu"],
                    "notes": [f"Proton: {p['version']}"], "env": {}}
        return None

    def pick_wine():
        if disc["wine"]:
            w = disc["wine"][0]
            wine_bin = w.get("wine") or w["path"]
            kind = "hangover" if w.get("hangover") else "wine"
            return {"kind": kind, "path": wine_bin, "wine": wine_bin, "umu": None,
                    "notes": [f"Wine: {w.get('version', 'unknown')}"], "env": {}}
        return None

    if forced not in ("auto", ""):
        for p in disc["proton"]:
            if forced in (p["version"], p["path"], "proton", "proton-ge"):
                return {"kind": "proton", "path": p["path"], "umu": disc["umu"],
                        "notes": [f"Proton (forced): {p['version']}"], "env": {}}
        for w in disc["wine"]:
            if forced in (w.get("version"), w["path"], "wine", "hangover"):
                wine_bin = w.get("wine") or w["path"]
                return {"kind": "hangover" if w.get("hangover") else "wine",
                        "path": wine_bin, "wine": wine_bin, "umu": None,
                        "notes": [f"Wine (forced): {w.get('version')}"], "env": {}}
        notes.append(f"Requested runtime '{forced}' not found; falling back to auto.")

    if host["is_x86_64"]:
        if game_arch in ("arm64", "arm32"):
            return {"kind": "unsupported", "path": None, "umu": None,
                    "notes": ["Windows ARM binaries need Hangover on x86_64; not available."],
                    "env": {}}
        chosen = pick_proton() or pick_wine()
        if chosen:
            chosen["notes"].extend(notes)
            return chosen
    elif host["is_arm64"]:
        if game_arch == "arm64":
            chosen = pick_wine()
            if chosen:
                chosen["notes"].append("ARM64 game runs natively (no CPU translation).")
                chosen["notes"].extend(notes)
                return chosen
        # x86/x64 games on ARM: Hangover wine (FEX/Box64 inside) is the fast path
        for w in disc["wine"]:
            if w.get("hangover"):
                wine_bin = w.get("wine") or w["path"]
                notes.append("Hangover path: app code emulated by FEX (x64) / Box64 (x86); "
                             "Wine syscalls stay native.")
                return {"kind": "hangover", "path": wine_bin, "wine": wine_bin,
                        "umu": None, "notes": notes, "env": {}}
        # fallback: plain ARM wine cannot run x86 code
        if disc["wine"]:
            return {"kind": "unsupported", "path": None, "umu": None,
                    "notes": ["ARM64 host has Wine but no Hangover/FEX integration. "
                              "Install Hangover (simorgh runtime install hangover) or FEX+Box64."],
                    "env": {}}
    return {"kind": "unsupported", "path": None, "umu": None,
            "notes": ["No usable runtime found. Run: simorgh runtime install proton-ge "
                      "(x86_64) or simorgh runtime install hangover (ARM64)."],
            "env": {}}


# ---------------------------------------------------------------- install


def _gh_latest(repo: str) -> dict:
    req = urllib.request.Request(GITHUB_API.format(repo=repo),
                                 headers={"Accept": "application/vnd.github+json",
                                          "User-Agent": "simorgh-runtime-manager"})
    with urllib.request.urlopen(req, timeout=30) as r:
        return json.load(r)


def _pick_asset(release: dict, pattern: str) -> dict | None:
    rx = re.compile(pattern)
    for a in release.get("assets", []):
        if rx.search(a["name"]):
            return a
    return None


def _download(url: str, dest: Path, progress=None) -> Path:
    dest.parent.mkdir(parents=True, exist_ok=True)
    req = urllib.request.Request(url, headers={"User-Agent": "simorgh-runtime-manager"})
    with urllib.request.urlopen(req, timeout=120) as r, open(dest, "wb") as f:
        total = int(r.headers.get("Content-Length") or 0)
        done = 0
        while True:
            chunk = r.read(1024 * 256)
            if not chunk:
                break
            f.write(chunk)
            done += len(chunk)
            if progress:
                progress(done, total)
    return dest


def _sha256(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def _safe_extract_tar(path: Path, dest: Path) -> None:
    dest.mkdir(parents=True, exist_ok=True)
    dest_resolved = dest.resolve()
    with tarfile.open(path, "r:*") as tf:
        for member in tf.getmembers():
            target = (dest / member.name).resolve()
            try:
                target.relative_to(dest_resolved)
            except ValueError:
                raise ValueError(f"unsafe path in archive: {member.name}")
            if member.issym() or member.islnk():
                link_target = (dest / member.name).parent / member.linkname
                try:
                    link_target.resolve().relative_to(dest_resolved)
                except ValueError:
                    raise ValueError(f"unsafe link in archive: {member.name}")
        tf.extractall(dest)


def _extract_deb(path: Path, dest: Path) -> None:
    """Extract a .deb (ar archive) without dpkg — works on any distro."""
    dest.mkdir(parents=True, exist_ok=True)
    work = cache_dir() / "deb-extract"
    if work.exists():
        shutil.rmtree(work)
    work.mkdir(parents=True)
    subprocess.run(["ar", "x", str(path.resolve())], cwd=work, check=True,
                   capture_output=True, timeout=120)
    data = next((p for p in work.iterdir() if p.name.startswith("data.tar")), None)
    if data is None:
        raise RuntimeError("no data.tar found inside .deb")
    _safe_extract_tar(data, dest)
    shutil.rmtree(work, ignore_errors=True)


def install(kind: str, from_file: str | None = None, progress=None) -> dict:
    """Install a managed runtime. Returns {kind, version, path, asset}."""
    if kind not in SOURCES:
        raise KeyError(f"unknown runtime kind: {kind} (choose from {', '.join(SOURCES)})")
    src = SOURCES[kind]
    if from_file:
        archive = Path(from_file).expanduser()
        if not archive.is_file():
            raise FileNotFoundError(str(archive))
        version = re.sub(r"\.(tar\.gz|tgz|tar\.xz|tar\.zst|deb|zip)$", "", archive.name)
        asset_name = archive.name
        digest = None
    else:
        release = _gh_latest(src["repo"])
        asset = _pick_asset(release, src["pattern"])
        if asset is None:
            raise RuntimeError(f"no matching asset in latest release of {src['repo']}")
        version = release.get("tag_name", "latest").lstrip("v")
        archive = cache_dir() / "downloads" / asset["name"]
        if not archive.exists():
            _download(asset["browser_download_url"], archive, progress)
        digest = asset.get("digest")  # e.g. "sha256:abcd..."
        asset_name = asset["name"]
    if digest and digest.startswith("sha256:"):
        actual = _sha256(archive)
        if actual != digest.split(":", 1)[1]:
            archive.unlink(missing_ok=True)
            raise RuntimeError("SHA256 mismatch — download corrupted, removed.")
    dest = runtimes_dir() / kind / version
    if dest.exists():
        shutil.rmtree(dest)
    dest.mkdir(parents=True)
    if archive.suffix == ".deb":
        _extract_deb(archive, dest)
        if _find_wine_in(dest) is None:
            raise RuntimeError("extracted Hangover package but no wine binary found")
    elif archive.suffix in (".gz", ".tgz", ".xz", ".zst", ".bz2"):
        _safe_extract_tar(archive, dest)
    elif archive.suffix == ".zip":
        with zipfile.ZipFile(archive) as zf:
            for n in zf.namelist():
                target = (dest / n).resolve()
                try:
                    target.relative_to(dest.resolve())
                except ValueError:
                    raise ValueError(f"unsafe path in zip: {n}")
            zf.extractall(dest)
    else:
        raise RuntimeError(f"unsupported archive type: {archive.name}")
    return {"kind": kind, "version": version, "path": str(dest), "asset": asset_name}


def remove(kind: str, version: str) -> bool:
    p = runtimes_dir() / kind / version
    if p.is_dir():
        shutil.rmtree(p)
        return True
    return False


def list_available() -> dict:
    return {k: {"desc": v["desc"], "repo": v["repo"]} for k, v in SOURCES.items()}


# ---------------------------------------------------------------- prefix plumbing


def find_graphics(kind: str) -> Path | None:
    """Newest managed graphics runtime dir (dxvk / vkd3d-proton)."""
    items = _managed(kind)
    if not items:
        return None
    root = Path(items[0]["path"])
    # archives usually contain a single top-level dir
    subs = [d for d in root.iterdir() if d.is_dir()]
    if len(subs) == 1 and not (root / "x64").exists():
        return subs[0]
    return root


def dll_overrides(graphics_kinds: list[str]) -> str:
    names = []
    if "dxvk" in graphics_kinds:
        names += ["d3d8", "d3d9", "d3d10core", "d3d11", "dxgi"]
    if "vkd3d-proton" in graphics_kinds:
        names += ["d3d12", "d3d12core"]
    return ",".join(f"{n}=n" for n in names)
