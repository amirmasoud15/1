#!/bin/bash
# Reproducible AArch64 cross-build of Simorgh (no ARM64 hardware required).
#
# Toolchain: mrustc (C backend) + Zig (AArch64 cross C compiler + musl sysroot).
#   ZIG=/path/to/zig  MRUSTC=/path/to/mrustc  RUSTSRC=/path/to/rustc-1.74.0-src
#
# Steps: (1) build the musl compat shim, (2) cross-build Rust libstd/libtest for
# aarch64, (3) cross-build the crate and the native benchmark. Run the result with
# tools/arm64_run.py (Unicorn user-mode) or on real ARM64 Linux.
set -e
HERE="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
ZIG="${ZIG:-zig}"
MRUSTC="${MRUSTC:-mrustc}"
MINICARGO="${MINICARGO:-minicargo}"
RUSTSRC="${RUSTSRC:?set RUSTSRC to the rustc-1.74.0-src directory}"
OUT="${OUT:-/tmp/a64-std}"
export MRUSTC_TARGET_VER=1.74
export ZIG
export CC_aarch64_linux_gnu="$HERE/cc-wrapper.py"
TARGET=aarch64-unknown-linux-gnu

echo "== 1. musl compatibility shim =="
"$ZIG" cc -target aarch64-linux-musl -c -O2 "$HERE/musl_shim.c" -o "$HERE/musl_shim.o"

echo "== 2. Rust libstd + libtest for $TARGET =="
mkdir -p "$OUT"
# compiler_builtins' AArch64 modules are inline asm, which mrustc cannot parse.
# They are an optimization only; disable them (and outline-atomics in the wrapper).
CB="$RUSTSRC/vendor/compiler_builtins/src/lib.rs"
if ! grep -q 'cross-build: mrustc cannot parse aarch64 asm' "$CB"; then
  cp "$CB" "$CB.bak"
  python3 - "$CB" <<'PY'
import io, sys
p = sys.argv[1]; s = io.open(p, encoding='utf-8').read()
for mod in ('aarch64', 'aarch64_linux'):
    i = s.index('pub mod %s;' % mod)
    j = s.rindex('#[cfg(', 0, i)
    s = s[:j] + '#[cfg(any())] // cross-build: mrustc cannot parse aarch64 asm\n' + s[i:]
io.open(p, 'w', encoding='utf-8').write(s)
PY
fi
# compiler_builtins' build.rs generates this include!; replicate it for the target.
HOSTDIR="$OUT/host/build_compiler_builtins-0_1_101_H20c"
mkdir -p "$HOSTDIR"
python3 - "$HOSTDIR/outlined_atomics.rs" <<'PY'
import sys
syms = ["cas", "ldadd", "ldclr", "ldeor", "ldset", "swp"]
orderings = [("Relaxed", "relax"), ("Acquire", "acq"), ("Release", "rel"), ("AcqRel", "acq_rel")]
macros = {s: '#[macro_export] macro_rules! foreach_%s { ($macro:path) => {\n' % s for s in syms}
cas16 = '#[macro_export] macro_rules! foreach_cas16 { ($macro:path) => {\n'
for od, os_ in orderings:
    for size in (1, 2, 4, 8):
        for s in syms:
            macros[s] += '$macro!( %s, %d, __aarch64_%s%d_%s );\n' % (od, size, s, size, os_)
    cas16 += '$macro!( %s, __aarch64_cas16_%s );\n' % (od, os_)
buf = ''.join(m + '}; }' for m in list(macros.values()) + [cas16])
open(sys.argv[1], 'w').write(buf)
PY
for lib in std test; do
  "$MINICARGO" --vendor-dir "$RUSTSRC/vendor" \
    --script-overrides "$(dirname "$MRUSTC")/../script-overrides/stable-1.74.0-linux" \
    --output-dir "$OUT" --target "$TARGET" -j 4 "$RUSTSRC/library/$lib"
done

echo "== 3. Simorgh crate + native benchmark =="
cd "$ROOT"
"$MRUSTC" src/lib.rs -o "$OUT/libsimorgh-0_21_0.rlib" --crate-type rlib -O \
  -C panic=unwind -L "$OUT" --target "$TARGET" --edition 2021 --crate-name simorgh
"$MRUSTC" tools/a64_native_bench.rs -o "$OUT/bench_arm64" -O -C panic=unwind \
  -L "$OUT" --extern "simorgh=$OUT/libsimorgh-0_21_0.rlib" --target "$TARGET" --edition 2021

echo "== done: $OUT/bench_arm64 =="
python3 - "$OUT/bench_arm64" <<'PY'
import struct, sys
d = open(sys.argv[1], 'rb').read()
print("ELF64:", d[:4] == b'\x7fELF', " e_machine:", hex(int.from_bytes(d[18:20], 'little')), "(0xb7 = AArch64)")
PY
echo "Run:  python3 tools/arm64_run.py $OUT/bench_arm64"
