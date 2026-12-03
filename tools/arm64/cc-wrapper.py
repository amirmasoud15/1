#!/usr/bin/env python3
"""C cross-compiler wrapper for mrustc's C backend -> AArch64 Linux (musl, static).

mrustc passes its flags in an @response-file, so expand those first, then drop
GCC-only flags that clang/zig rejects, and add the musl compatibility shim at
link time.

Set CC_aarch64_linux_gnu=<this file> when invoking mrustc/minicargo with
--target aarch64-unknown-linux-gnu. Requires a Zig toolchain (ZIG env var, or
`zig` on PATH); Zig ships a complete AArch64 cross C compiler + musl sysroot.
"""
import os
import shlex
import sys

DROP = {
    "-Wno-psabi", "-fno-tree-sra", "-latomic",
    "-Wl,--start-group", "-Wl,--end-group", "-Wl,--gc-sections",
    "-Wl,--no-undefined", "-rdynamic",
}
SHIM = os.path.join(os.path.dirname(os.path.abspath(__file__)), "musl_shim.o")


def expand(args):
    out = []
    for a in args:
        if a.startswith("@"):
            with open(a[1:]) as f:
                out.extend(expand(shlex.split(f.read())))
        else:
            out.append(a)
    return out


def zig():
    z = os.environ.get("ZIG")
    if z:
        return z
    return "zig"


def main():
    final = []
    for a in expand(sys.argv[1:]):
        if a in DROP:
            continue
        # musl folds libatomic/librt/libdl/libpthread into libc
        if a.startswith("-l") and a[2:] in ("atomic", "rt", "dl", "pthread"):
            continue
        final.append(a)
    if "-c" not in final and os.path.exists(SHIM):
        final.append(SHIM)
    # -mno-outline-atomics: mrustc cannot parse compiler_builtins' AArch64 asm,
    # so the outlined-atomics helpers are not built; tell clang not to call them.
    cmd = [zig(), "cc", "-target", "aarch64-linux-musl", "-mno-outline-atomics"] + final
    os.execvp(cmd[0], cmd)


if __name__ == "__main__":
    main()
