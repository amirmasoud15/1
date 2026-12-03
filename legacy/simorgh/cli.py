"""Simorgh command-line interface.

Usage examples:
  simorgh doctor
  simorgh add "My Game" /path/to/game.exe
  simorgh run my-game --dry-run
  simorgh runtime install proton-ge
  simorgh ui --port 8384
"""
from __future__ import annotations

import argparse
import json
import sys

from . import __version__
from .core import config as cfgmod
from .core import games, launch, prefix, runtimes, sysinfo
from .core.util import ensure_dirs, human_size

# ANSI colors (disabled when not a TTY or NO_COLOR is set)
_USE_COLOR = sys.stdout.isatty() and "NO_COLOR" not in __import__("os").environ


def _c(code: str, text: str) -> str:
    return f"\033[{code}m{text}\033[0m" if _USE_COLOR else text


def ok(t): return _c("32", t)
def warn(t): return _c("33", t)
def err(t): return _c("31", t)
def dim(t): return _c("2", t)
def bold(t): return _c("1", t)


def _print_json(obj) -> None:
    print(json.dumps(obj, ensure_ascii=False, indent=2))


# ---------------------------------------------------------------- commands


def cmd_init(args) -> int:
    dirs = ensure_dirs()
    cfgmod.save(cfgmod.load())
    print(ok("Simorgh initialized."))
    for k, v in dirs.items():
        print(f"  {k:10s} {v}")
    return 0


def cmd_doctor(args) -> int:
    report = sysinfo.doctor()
    if args.json:
        _print_json(report)
        return 0
    info = report["info"]
    print(bold("🦅 Simorgh Doctor — گزارش سلامت سیستم"))
    print(dim("─" * 60))
    print(f"  Host      : {info['hostname']} ({info['arch']})")
    print(f"  Distro    : {info['distro']['name']}")
    print(f"  Kernel    : {info['kernel']}")
    print(f"  Page size : {info['page_size']}")
    print(f"  CPU       : {info['cpu']['model']} ({info['cpu']['cores']} cores)")
    print(f"  RAM       : {info['memory']['total_gb']}GB")
    gpu = info["gpus"][0]["name"] if info["gpus"] else "unknown"
    print(f"  GPU       : {gpu}")
    vk = info["vulkan"]
    print(f"  Vulkan    : {'yes ' + vk.get('version', '') if vk['available'] else 'no'}")
    print(f"  NTSYNC    : {'active' if info['ntsync']['usable'] else 'inactive'}")
    print(dim("─" * 60))
    icons = {"ok": ok("✔"), "warn": warn("⚠"), "error": err("✖"), "info": dim("•")}
    for f in report["findings"]:
        print(f"  {icons[f['severity']]} {f['title_fa']}")
        if f["fix_fa"]:
            print(dim(f"      ↳ {f['fix_fa']}"))
    print(dim("─" * 60))
    score = report["score"]
    color = ok if score >= 80 else warn if score >= 50 else err
    print(f"  Score: {color(str(score) + '/100')}")
    return 0 if score >= 50 else 1


def cmd_add(args) -> int:
    ensure_dirs()
    try:
        g = games.add(args.name, args.exe, args=args.args, profile=args.profile,
                      runtime=args.runtime, workdir=args.workdir)
    except (FileNotFoundError, ValueError) as e:
        print(err(str(e)))
        return 1
    print(ok(f"Added: {g['name']} [{g['id']}]"))
    print(f"  arch    : {g['arch']}{' (ARM64EC)' if g['arm64ec'] else ''}")
    print(f"  profile : {g['profile']}")
    print(f"  prefix  : {g['prefix']}")
    return 0


def cmd_list(args) -> int:
    items = games.all_games()
    if args.json:
        _print_json(items)
        return 0
    if not items:
        print(dim("Library is empty. Add a game: simorgh add \"Name\" /path/game.exe"))
        return 0
    print(bold(f"{'ID':20s} {'NAME':24s} {'ARCH':8s} {'PROFILE':14s} RUNTIME"))
    for g in items:
        print(f"{g['id']:20s} {g['name'][:24]:24s} {g['arch']:8s} {g['profile']:14s} {g['runtime']}")
    return 0


def cmd_info(args) -> int:
    g = games.get(args.game)
    if not g:
        print(err(f"game not found: {args.game}"))
        return 1
    if args.json:
        _print_json(g)
        return 0
    for k, v in g.items():
        print(f"  {k:14s}: {v}")
    return 0


def cmd_remove(args) -> int:
    if games.remove(args.game, delete_prefix=args.delete_prefix):
        print(ok(f"Removed {args.game}"))
        return 0
    print(err(f"game not found: {args.game}"))
    return 1


def cmd_tune(args) -> int:
    fields = {}
    if args.profile:
        if args.profile not in launch.PROFILES:
            print(err(f"unknown profile: {args.profile} (choose: {', '.join(launch.PROFILES)})"))
            return 1
        fields["profile"] = args.profile
    if args.runtime:
        fields["runtime"] = args.runtime
    for flag in ("gamescope", "gamemode", "mangohud"):
        val = getattr(args, flag)
        if val is not None:
            fields[flag] = val
    if not fields:
        print(err("nothing to change; use --profile/--runtime/--gamescope/--gamemode/--mangohud"))
        return 1
    try:
        g = games.update(args.game, **fields)
    except KeyError as e:
        print(err(str(e)))
        return 1
    print(ok(f"Updated {g['id']}: {fields}"))
    return 0


def cmd_run(args) -> int:
    ensure_dirs()
    try:
        plan = launch.launch(args.game, dry_run=args.dry_run)
    except KeyError as e:
        print(err(str(e)))
        return 1
    if args.json:
        _print_json(plan)
        return 0 if plan["ok"] else 1
    if not plan["ok"]:
        print(err("Cannot launch:"))
        for n in plan["notes"]:
            print(f"  • {n}")
        return 1
    print(bold(f"🦅 {plan['name']} — {plan['profile']}"))
    print(f"  runtime : {plan['runtime_kind']}")
    print(f"  prefix  : {plan['prefix']}")
    print(f"  command : {' '.join(plan['command'])}")
    for n in plan["notes"]:
        print(dim(f"  • {n}"))
    if plan.get("dry_run"):
        print(warn("  (dry-run: nothing was executed)"))
        print(dim(f"  plan saved: {plan['plan_file']}"))
    else:
        print(ok(f"  launched pid={plan['pid']}"))
        print(dim(f"  log: {plan['log_file']}"))
    return 0


def cmd_runtime(args) -> int:
    ensure_dirs()
    if args.action == "list":
        disc = runtimes.discover()
        if args.json:
            _print_json(disc)
            return 0
        print(bold("Runtimes:"))
        for p in disc["proton"]:
            print(f"  proton  {p['version']:24s} {p['path']} {'(managed)' if p['managed'] else ''}")
        for w in disc["wine"]:
            tag = "hangover" if w.get("hangover") else "wine"
            print(f"  {tag:7s} {w.get('version', '?'):24s} {w.get('wine', w['path'])}")
        for g in disc["graphics"]:
            print(f"  {g['kind']:7s} {g['version']:24s} {g['path']}")
        for t in disc["translators"]:
            print(f"  cpu     {t['name']:24s} {t['path']}")
        if disc["umu"]:
            print(f"  umu     {disc['umu']}")
        if not any([disc["proton"], disc["wine"], disc["graphics"], disc["translators"]]):
            print(dim("  (none found — try: simorgh runtime install proton-ge)"))
        return 0
    if args.action == "available":
        for k, v in runtimes.list_available().items():
            print(f"  {k:14s} {v['desc']}")
            print(dim(f"                 {v['repo']}"))
        return 0
    if args.action == "install":
        if not args.kind:
            print(err("usage: simorgh runtime install <kind> [--from-file PATH]"))
            return 1

        def progress(done, total):
            if total:
                pct = done * 100 // total
                print(f"\r  downloading… {pct}% ({human_size(done)}/{human_size(total)})",
                      end="", flush=True)

        try:
            res = runtimes.install(args.kind, from_file=args.from_file,
                                   progress=progress if sys.stdout.isatty() else None)
        except Exception as e:  # network/extract errors are expected & reported
            print(err(f"\ninstall failed: {e}"))
            print(dim("Tip: download the archive manually and use --from-file PATH"))
            return 1
        print(ok(f"\nInstalled {res['kind']} {res['version']} → {res['path']}"))
        return 0
    if args.action == "remove":
        if not args.kind or not args.version:
            print(err("usage: simorgh runtime remove <kind> <version>"))
            return 1
        if runtimes.remove(args.kind, args.version):
            print(ok(f"Removed {args.kind} {args.version}"))
            return 0
        print(err("not found"))
        return 1
    return 1


def cmd_config(args) -> int:
    if args.action == "list":
        _print_json(cfgmod.load())
        return 0
    if args.action == "get":
        cfg = cfgmod.load()
        if args.key not in cfg:
            print(err(f"unknown key: {args.key}"))
            return 1
        print(cfg[args.key])
        return 0
    if args.action == "set":
        try:
            cfgmod.set_value(args.key, args.value)
        except (KeyError, ValueError) as e:
            print(err(str(e)))
            return 1
        print(ok(f"{args.key} = {args.value}"))
        return 0
    return 1


def cmd_cache(args) -> int:
    from .core.util import cache_dir, data_dir
    root = data_dir() / "shader-cache"
    if args.action == "info":
        total = 0
        if root.is_dir():
            for p in root.rglob("*"):
                if p.is_file():
                    total += p.stat().st_size
        print(f"Shader cache: {human_size(total)} at {root}")
        return 0
    if args.action == "clean":
        import shutil
        if root.is_dir():
            shutil.rmtree(root)
        print(ok("Shader cache cleaned."))
        return 0
    return 1


def cmd_running(args) -> int:
    items = launch.running()
    if args.json:
        _print_json(items)
        return 0
    if not items:
        print(dim("No Simorgh-launched games running."))
        return 0
    for it in items:
        print(f"  {it['name']} pid={it['pid']} started={it['started']}")
    return 0


def cmd_logs(args) -> int:
    print(launch.tail_log(args.game, lines=args.lines))
    return 0


def cmd_ui(args) -> int:
    from .web.server import serve
    ensure_dirs()
    serve(host=args.host, port=args.port)
    return 0


def cmd_version(args) -> int:
    print(f"Simorgh {__version__}")
    return 0


# ---------------------------------------------------------------- parser


def build_parser() -> argparse.ArgumentParser:
    p = argparse.ArgumentParser(
        prog="simorgh",
        description="Simorgh — one clean, fast Windows-game runtime for every Linux (x86_64 & ARM64).",
    )
    p.add_argument("--version", action="version", version=f"Simorgh {__version__}")
    sub = p.add_subparsers(dest="cmd", required=True)

    sub.add_parser("init", help="create data/config dirs").set_defaults(func=cmd_init)

    sp = sub.add_parser("doctor", help="system health report")
    sp.add_argument("--json", action="store_true")
    sp.set_defaults(func=cmd_doctor)

    sp = sub.add_parser("add", help="add a Windows game to the library")
    sp.add_argument("name")
    sp.add_argument("exe")
    sp.add_argument("--args", default="", help="arguments passed to the game")
    sp.add_argument("--profile", default="balanced", choices=list(launch.PROFILES))
    sp.add_argument("--runtime", default="auto")
    sp.add_argument("--workdir", default="")
    sp.set_defaults(func=cmd_add)

    sp = sub.add_parser("list", help="list games")
    sp.add_argument("--json", action="store_true")
    sp.set_defaults(func=cmd_list)

    sp = sub.add_parser("info", help="show game details")
    sp.add_argument("game")
    sp.add_argument("--json", action="store_true")
    sp.set_defaults(func=cmd_info)

    sp = sub.add_parser("remove", help="remove a game")
    sp.add_argument("game")
    sp.add_argument("--delete-prefix", action="store_true")
    sp.set_defaults(func=cmd_remove)

    sp = sub.add_parser("tune", help="change a game's profile / options")
    sp.add_argument("game")
    sp.add_argument("--profile", choices=list(launch.PROFILES))
    sp.add_argument("--runtime")
    for flag in ("gamescope", "gamemode", "mangohud"):
        sp.add_argument(f"--{flag}", type=lambda v: v.lower() in ("1", "true", "yes", "on"),
                        default=None, metavar="BOOL")
    sp.set_defaults(func=cmd_tune)

    sp = sub.add_parser("run", help="launch a game")
    sp.add_argument("game")
    sp.add_argument("--dry-run", action="store_true", help="print the plan without executing")
    sp.add_argument("--json", action="store_true")
    sp.set_defaults(func=cmd_run)

    sp = sub.add_parser("runtime", help="manage runtimes")
    sp.add_argument("action", choices=["list", "available", "install", "remove"])
    sp.add_argument("kind", nargs="?")
    sp.add_argument("version", nargs="?")
    sp.add_argument("--from-file", help="install from a local archive")
    sp.add_argument("--json", action="store_true")
    sp.set_defaults(func=cmd_runtime)

    sp = sub.add_parser("config", help="view/edit global config")
    sp.add_argument("action", choices=["list", "get", "set"])
    sp.add_argument("key", nargs="?")
    sp.add_argument("value", nargs="?")
    sp.set_defaults(func=cmd_config)

    sp = sub.add_parser("cache", help="shader cache management")
    sp.add_argument("action", choices=["info", "clean"])
    sp.set_defaults(func=cmd_cache)

    sp = sub.add_parser("running", help="list running games")
    sp.add_argument("--json", action="store_true")
    sp.set_defaults(func=cmd_running)

    sp = sub.add_parser("logs", help="show the latest log of a game")
    sp.add_argument("game")
    sp.add_argument("--lines", type=int, default=80)
    sp.set_defaults(func=cmd_logs)

    sp = sub.add_parser("ui", help="start the web dashboard")
    sp.add_argument("--host", default="0.0.0.0")
    sp.add_argument("--port", type=int, default=8384)
    sp.set_defaults(func=cmd_ui)

    sub.add_parser("version", help="print version").set_defaults(func=cmd_version)
    return p


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        return args.func(args)
    except KeyboardInterrupt:
        print()
        return 130


if __name__ == "__main__":
    raise SystemExit(main())
