#!/usr/bin/env bash
# Remove the Simorgh program (keeps your games/prefixes unless --purge).
set -euo pipefail
PREFIX="${PREFIX:-$HOME/.local}"
PURGE="${1:-}"

rm -rf "$PREFIX/lib/simorgh"
rm -f "$PREFIX/bin/simorgh"
rm -f "$PREFIX/share/applications/simorgh.desktop"
echo "✔ Simorgh program removed."

if [ "$PURGE" = "--purge" ]; then
  rm -rf "${XDG_DATA_HOME:-$HOME/.local/share}/simorgh"
  rm -rf "${XDG_CONFIG_HOME:-$HOME/.config}/simorgh"
  rm -rf "${XDG_CACHE_HOME:-$HOME/.cache}/simorgh"
  echo "✔ All data, prefixes and config removed."
else
  echo "  Your games/prefixes were kept. To remove everything: ./uninstall.sh --purge"
fi
