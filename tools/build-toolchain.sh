#!/bin/bash
# ---------------------------------------------------------------------------
# Simorgh bootstrap toolchain — build mrustc + minicargo + Rust 1.74 std libs
# from source, with ZERO official rustc/rustup (those hosts are TLS-blocked in
# the Arena sandbox). Everything comes from github.com / codeload.github.com.
#
# Usage:   bash tools/build-toolchain.sh
# Result:  /tmp/mrustc/bin/{mrustc,minicargo} + /tmp/mrustc/output-1.74.0/*.rlib
#
# Then build Simorgh:
#   MRUSTC_TARGET_VER=1.74 /tmp/mrustc/bin/minicargo \
#       --output-dir /tmp/simorgh-build -L /tmp/mrustc/output-1.74.0 --panic unwind .
#
# Notes:
#  * zlib shim: node's zlib.h headers + the system libz.so.1 (no libz.so dev
#    symlink is present), exposed via CXXFLAGS_EXTRA / LINKFLAGS_EXTRA.
#  * submodules (stdarch/backtrace) are extracted by COPYING CONTENTS into the
#    library/ dirs — `mv` into a pre-existing dir nests it and breaks LIBS.
#  * every make needs the shim flags; PARLEVEL=1 for LIBS (memory-friendly).
# ---------------------------------------------------------------------------
set -e
export MRUSTC_TARGET_VER=1.74
M=/tmp/mrustc
FLAGS="CXXFLAGS_EXTRA=-I$M/libzshim LINKFLAGS_EXTRA=-L$M/libzshim"

if [ ! -d "$M/.git" ]; then
  echo "=== STAGE clone mrustc ==="
  git clone --depth 1 https://github.com/thepowersgang/mrustc "$M"
fi

echo "=== STAGE shim ==="
mkdir -p "$M/libzshim"
# node ships zlib.h/zconf.h; fall back to any system copy if absent.
for h in zlib.h zconf.h; do
  if [ -f "/usr/local/include/node/$h" ]; then cp "/usr/local/include/node/$h" "$M/libzshim/";
  elif [ -f "/usr/include/$h" ]; then cp "/usr/include/$h" "$M/libzshim/"; fi
done
ZLIB_SO=$(ls /usr/lib/x86_64-linux-gnu/libz.so.1 /lib/x86_64-linux-gnu/libz.so.1 2>/dev/null | head -1)
ln -sf "$ZLIB_SO" "$M/libzshim/libz.so"

echo "=== STAGE mrustc ==="
make -C "$M" $FLAGS PARLEVEL=2 > /tmp/build-mrustc.log 2>&1
echo "mrustc built OK"
make -C "$M/tools/minicargo" $FLAGS PARLEVEL=2 > /tmp/build-minicargo.log 2>&1
echo "minicargo built OK"

echo "=== STAGE rustsrc ==="
if [ ! -d /tmp/rustc-1.74.0-src ]; then
  curl -sSL https://codeload.github.com/rust-lang/rust/tar.gz/refs/tags/1.74.0 -o "$M/rustc-1.74.0-src.tar.gz"
  tar -xzf "$M/rustc-1.74.0-src.tar.gz" -C /tmp
  mv /tmp/rust-1.74.0 /tmp/rustc-1.74.0-src
fi
ln -sfn /tmp/rustc-1.74.0-src "$M/rustc-1.74.0-src"
cd /tmp/rustc-1.74.0-src
patch -p0 --forward < "$M/rustc-1.74.0-src.patch" || echo "patch exit $? (absent LLVM hunks OK)"
touch extracted
cp "$M/rustc-1.74.0-src.patch" dl-version
touch -d 2020-01-01 "$M/rustc-1.74.0-src.tar.gz"
echo "rust src ready"

echo "=== STAGE vendor ==="
V=/tmp/rustc-1.74.0-src/vendor
mkdir -p "$V"
fetch() {
  local name=$1 repo=$2 tag=$3
  if [ -d "$V/$name" ]; then echo "vendor $name present"; return; fi
  curl -sSL "https://codeload.github.com/$repo/tar.gz/refs/tags/$tag" -o /tmp/v.tgz
  local top=$(tar -tzf /tmp/v.tgz | head -1 | cut -d/ -f1)
  tar -xzf /tmp/v.tgz -C "$V"
  mv "$V/$top" "$V/$name"
  echo '{"files":{},"package":null}' > "$V/$name/.cargo-checksum.json"
  echo "vendored $name"
}
fetch cfg-if rust-lang/cfg-if 1.0.0
fetch libc rust-lang/libc 0.2.148
fetch compiler_builtins rust-lang/compiler-builtins compiler_builtins-v0.1.101
fetch hashbrown rust-lang/hashbrown v0.14.0
fetch rustc-demangle rust-lang/rustc-demangle 0.1.23
fetch getopts rust-lang/getopts v0.2.21
fetch unicode-width unicode-rs/unicode-width v0.1.10

echo "=== STAGE submodules (copy contents, do NOT mv into existing dirs) ==="
install_submodule() {
  local url=$1 sha=$2 dest=$3 top=$4
  if [ -e "$dest/.git" ] || [ -f "$dest/Cargo.toml" ] || [ -d "$dest/crates" ]; then
    echo "submodule $dest present"; return
  fi
  curl -sSL "$url" -o /tmp/sub.tgz
  tar -xzf /tmp/sub.tgz -C /tmp
  mkdir -p "$dest"
  cp -a "/tmp/$top/." "$dest/"
  rm -rf "/tmp/$top"
  echo "installed $dest"
}
install_submodule https://codeload.github.com/rust-lang/stdarch/tar.gz/6100854c4b360f84da5ab25e7c75cb2080667ddc \
  6100854 /tmp/rustc-1.74.0-src/library/stdarch stdarch-6100854c4b360f84da5ab25e7c75cb2080667ddc
install_submodule https://codeload.github.com/rust-lang/backtrace-rs/tar.gz/99faef833f890fe89f1a959d89b951954118828b \
  99faef8 /tmp/rustc-1.74.0-src/library/backtrace backtrace-rs-99faef833f890fe89f1a959d89b951954118828b
echo "submodules OK"

echo "=== STAGE LIBS ==="
cd "$M"
make -f minicargo.mk RUSTC_VERSION=1.74.0 PARLEVEL=1 LIBS $FLAGS > /tmp/build-libs.log 2>&1
echo "LIBS built OK"
ls "$M/output-1.74.0/" | head -8
echo "=== TOOLCHAIN DONE ==="
