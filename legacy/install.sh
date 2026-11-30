#!/usr/bin/env bash
# Simorgh portable installer — works on ANY Linux distro with Python 3.10+.
# No package manager, no root required. Installs into ~/.local.
set -euo pipefail

APP=simorgh
SRC="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PREFIX="${PREFIX:-$HOME/.local}"
LIBDIR="$PREFIX/lib/$APP"
BINDIR="$PREFIX/bin"
APPSDIR="$PREFIX/share/applications"

echo "🦅 Simorgh installer"

# --- check python -----------------------------------------------------------
PY=""
for cand in python3 python3.12 python3.11 python3.10; do
  if command -v "$cand" >/dev/null 2>&1; then
    if "$cand" -c 'import sys; sys.exit(0 if sys.version_info >= (3,10) else 1)'; then
      PY="$cand"; break
    fi
  fi
done
if [ -z "$PY" ]; then
  echo "✖ Python 3.10+ is required. Install it with your distro's package manager." >&2
  exit 1
fi
echo "  python : $($PY --version)"

# --- copy files -------------------------------------------------------------
mkdir -p "$LIBDIR" "$BINDIR" "$APPSDIR"
rm -rf "$LIBDIR/simorgh"
cp -r "$SRC/simorgh" "$LIBDIR/simorgh"
cp "$SRC/bin/simorgh" "$BINDIR/simorgh"
chmod +x "$BINDIR/simorgh"

# --- desktop entry ----------------------------------------------------------
cat > "$APPSDIR/simorgh.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Simorgh
Name[fa]=سیمرغ
Comment=Run Windows games on Linux — clean & fast
Comment[fa]=اجرای بازی‌های ویندوزی روی لینوکس — تمیز و سریع
Exec=$BINDIR/simorgh ui
Icon=applications-games
Terminal=false
Categories=Game;
StartupNotify=true
EOF

# --- initialize (fail loudly if the installed launcher is broken) -----------
"$BINDIR/simorgh" init

echo
echo "✔ Installed to $LIBDIR"
echo "✔ Command : $BINDIR/simorgh"
case ":$PATH:" in
  *":$BINDIR:"*) ;;
  *) echo "⚠ Add $BINDIR to your PATH:  export PATH=\"$BINDIR:\$PATH\"" ;;
esac
echo
echo "Next steps:"
echo "  simorgh doctor                 # check your system"
echo "  simorgh runtime install proton-ge   # x86_64: best default runtime"
echo "  simorgh add \"My Game\" /path/to/game.exe"
echo "  simorgh run my-game"
echo "  simorgh ui                     # web dashboard"
