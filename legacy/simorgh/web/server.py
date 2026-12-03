"""Simorgh web dashboard — pure stdlib HTTP server + JSON API.

Serves the SPA in simorgh/web/static and a small local API. Designed to run on
any Linux with Python 3.10+; no Flask/Django/node required.
"""
from __future__ import annotations

import json
import threading
import traceback
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlparse

from .. import __version__
from ..core import config as cfgmod
from ..core import games, launch, runtimes, sysinfo
from ..core.util import ensure_dirs

STATIC_DIR = Path(__file__).parent / "static"

_install_state: dict = {"running": False, "kind": "", "message": "", "result": None}
_install_lock = threading.Lock()


def _install_worker(kind: str, from_file: str | None) -> None:
    global _install_state
    try:
        res = runtimes.install(kind, from_file=from_file)
        _install_state = {"running": False, "kind": kind,
                          "message": f"Installed {kind} {res['version']}", "result": res}
    except Exception as e:
        _install_state = {"running": False, "kind": kind,
                          "message": f"Install failed: {e}", "result": None}


class Handler(BaseHTTPRequestHandler):
    server_version = f"Simorgh/{__version__}"

    # ------------------------------------------------------------- helpers
    def _send(self, code: int, body: bytes, ctype: str) -> None:
        self.send_response(code)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body)

    def _json(self, obj, code: int = 200) -> None:
        self._send(code, json.dumps(obj, ensure_ascii=False).encode("utf-8"),
                   "application/json; charset=utf-8")

    def _body(self) -> dict:
        length = int(self.headers.get("Content-Length") or 0)
        if not length:
            return {}
        try:
            return json.loads(self.rfile.read(length).decode("utf-8"))
        except (json.JSONDecodeError, UnicodeDecodeError):
            return {}

    def log_message(self, fmt, *args):  # quieter logs
        pass

    # ------------------------------------------------------------- GET
    def do_GET(self):
        path = urlparse(self.path).path
        try:
            if path == "/" or path == "/index.html":
                return self._send(200, (STATIC_DIR / "index.html").read_bytes(),
                                  "text/html; charset=utf-8")
            if path.startswith("/static/"):
                rel = path[len("/static/"):]
                target = (STATIC_DIR / rel).resolve()
                if not str(target).startswith(str(STATIC_DIR.resolve())) or not target.is_file():
                    return self._json({"error": "not found"}, 404)
                ctype = {
                    ".js": "application/javascript", ".css": "text/css",
                    ".svg": "image/svg+xml", ".png": "image/png",
                }.get(target.suffix, "application/octet-stream")
                return self._send(200, target.read_bytes(), ctype)
            if path == "/api/health":
                return self._json({"ok": True, "version": __version__})
            if path == "/api/system":
                return self._json(sysinfo.doctor())
            if path == "/api/games":
                return self._json(games.all_games())
            if path == "/api/runtimes":
                return self._json(runtimes.discover())
            if path == "/api/runtimes/available":
                return self._json(runtimes.list_available())
            if path == "/api/running":
                return self._json(launch.running())
            if path == "/api/config":
                return self._json(cfgmod.load())
            if path == "/api/profiles":
                return self._json(launch.PROFILES)
            if path == "/api/install-status":
                return self._json(_install_state)
            if path.startswith("/api/games/") and path.endswith("/log"):
                gid = path[len("/api/games/"):-len("/log")]
                return self._json({"log": launch.tail_log(gid)})
            if path.startswith("/api/games/") and path.endswith("/plan"):
                gid = path[len("/api/games/"):-len("/plan")]
                g = games.get(gid)
                if not g:
                    return self._json({"error": "game not found"}, 404)
                return self._json(launch.build_plan(g))
            return self._json({"error": "not found"}, 404)
        except Exception:
            traceback.print_exc()
            return self._json({"error": "internal error"}, 500)

    # ------------------------------------------------------------- POST
    def do_POST(self):
        path = urlparse(self.path).path
        body = self._body()
        try:
            if path == "/api/games":
                g = games.add(body.get("name", ""), body.get("exe", ""),
                              args=body.get("args", ""),
                              profile=body.get("profile", "balanced"),
                              runtime=body.get("runtime", "auto"))
                return self._json(g, 201)
            if path.startswith("/api/games/") and path.endswith("/tune"):
                gid = path[len("/api/games/"):-len("/tune")]
                fields = {k: v for k, v in body.items()
                          if k in ("profile", "runtime", "gamescope", "gamemode",
                                   "mangohud", "args", "env")}
                g = games.update(gid, **fields)
                return self._json(g)
            if path.startswith("/api/games/") and path.endswith("/launch"):
                gid = path[len("/api/games/"):-len("/launch")]
                plan = launch.launch(gid, dry_run=bool(body.get("dry_run")))
                return self._json(plan, 200 if plan["ok"] else 409)
            if path == "/api/runtimes/install":
                global _install_state
                with _install_lock:
                    if _install_state["running"]:
                        return self._json({"error": "another install is running"}, 409)
                    _install_state = {"running": True, "kind": body.get("kind", ""),
                                      "message": "Starting…", "result": None}
                t = threading.Thread(target=_install_worker,
                                     args=(body.get("kind", ""), body.get("from_file")),
                                     daemon=True)
                t.start()
                return self._json({"started": True})
            if path == "/api/config":
                key, value = body.get("key"), body.get("value")
                cfgmod.set_value(key, value)
                return self._json(cfgmod.load())
            return self._json({"error": "not found"}, 404)
        except (KeyError, FileNotFoundError, ValueError) as e:
            return self._json({"error": str(e)}, 400)
        except Exception:
            traceback.print_exc()
            return self._json({"error": "internal error"}, 500)

    # ------------------------------------------------------------- DELETE
    def do_DELETE(self):
        path = urlparse(self.path).path
        if path.startswith("/api/games/"):
            gid = path[len("/api/games/"):]
            ok = games.remove(gid, delete_prefix=False)
            return self._json({"removed": ok}, 200 if ok else 404)
        return self._json({"error": "not found"}, 404)


def serve(host: str = "0.0.0.0", port: int = 8384) -> None:
    ensure_dirs()
    httpd = ThreadingHTTPServer((host, port), Handler)
    print(f"🦅 Simorgh dashboard → http://{host}:{port}")
    print("   Local tool: keep it on a trusted network. Ctrl+C to stop.")
    try:
        httpd.serve_forever()
    except KeyboardInterrupt:
        print("\nbye.")
    finally:
        httpd.server_close()
