#!/usr/bin/env bash
# Remove the Simorgh binary installed by install.sh.
set -euo pipefail
PREFIX="${PREFIX:-$HOME/.local}"
BIN="$PREFIX/bin/simorgh"
if [ -f "$BIN" ]; then
    rm -f "$BIN"
    echo "Removed $BIN"
else
    echo "Nothing to remove at $BIN"
fi
echo "Note: user data (if any) lives in ~/.local/share/simorgh and is left untouched."
