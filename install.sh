#!/usr/bin/env bash
# Simorgh installer — builds the single Rust binary and installs it.
# Simorgh has ZERO external crate dependencies: once Rust is installed, the
# build is fully offline (nothing is downloaded from crates.io).
set -euo pipefail

PREFIX="${PREFIX:-$HOME/.local}"
BIN_DIR="$PREFIX/bin"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

echo "==> Simorgh installer (Rust, no Wine)"

# 1. Locate cargo/rustc.
if ! command -v cargo >/dev/null 2>&1; then
    cat >&2 <<'MSG'
error: cargo (Rust) was not found.

Simorgh is written in Rust and needs the Rust toolchain to build. Install it
once (any distro), then re-run this script:

    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
    source "$HOME/.cargo/env"

Or use your distro's package, e.g.:
    Debian/Ubuntu:  sudo apt install cargo rustc
    Fedora:         sudo dnf install cargo rustc
    Arch:           sudo pacman -S rust

No other dependencies are required — Simorgh uses only the Rust standard
library, so the build itself is fully offline.
MSG
    exit 1
fi

echo "==> Using $(cargo --version)"

# 2. Build the release binary (offline: no crates to fetch).
cd "$SCRIPT_DIR"
echo "==> Building (cargo build --release)…"
cargo build --release --offline 2>/dev/null || cargo build --release

# 3. Install.
mkdir -p "$BIN_DIR"
install -m 0755 "$SCRIPT_DIR/target/release/simorgh" "$BIN_DIR/simorgh"
echo "==> Installed: $BIN_DIR/simorgh"

# 4. Verify with the built-in self-tests.
echo "==> Running self-tests…"
"$BIN_DIR/simorgh" selftest

cat <<MSG

Done. Make sure '$BIN_DIR' is on your PATH, then try:
    simorgh doctor
    simorgh info path/to/program.exe
    simorgh run  path/to/program.exe --echo

Note: Simorgh is a from-scratch interpreter core. It runs x64 Windows PE
programs that use the implemented Win32 API subset. Full Windows parity
(GUI, DirectX, the complete NT syscall surface) is a large ongoing effort —
see README.md for the honest scope and roadmap.
MSG
