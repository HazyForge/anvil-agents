#!/usr/bin/env bash
set -euo pipefail

# Build and install Anvil Agents Desktop (`anvil-desktop`) on Linux / WSLg.
#
# Usage:
#   ./scripts/build-desktop.sh              # Build release binary + install to ~/.local/bin
#   ./scripts/build-desktop.sh --no-install # Build only (leave binary in src-tauri/target/release)

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP_DIR="$REPO_ROOT/apps/anvil-desktop"
BIN_DIR="$HOME/.local/bin"
ICON_DIR="$HOME/.local/share/icons/hicolor/256x256/apps"
APPS_DIR="$HOME/.local/share/applications"

INSTALL=1
for arg in "$@"; do
  case "$arg" in
    --no-install) INSTALL=0 ;;
    -h|--help)
      sed -n '3,9p' "$0"
      exit 0
      ;;
    *)
      echo "Unknown argument: $arg" >&2
      exit 1
      ;;
  esac
done

echo "[1/3] Building Anvil Desktop frontend (React + Vite)..."
(cd "$APP_DIR" && pnpm install --frozen-lockfile --ignore-scripts 2>/dev/null || pnpm install --ignore-scripts)
(cd "$APP_DIR" && pnpm build)

echo "[2/3] Building Anvil Desktop native Linux release binary (Tauri 2)..."
cargo build --release --manifest-path "$APP_DIR/src-tauri/Cargo.toml"

BIN_SRC="$APP_DIR/src-tauri/target/release/anvil-desktop"

if [[ "$INSTALL" -eq 1 ]]; then
  echo "[3/3] Installing binary, icon, and desktop launcher entry..."
  mkdir -p "$BIN_DIR" "$ICON_DIR" "$APPS_DIR"
  install -m 0755 "$BIN_SRC" "$BIN_DIR/anvil-desktop.new"
  mv -f "$BIN_DIR/anvil-desktop.new" "$BIN_DIR/anvil-desktop"
  install -m 0644 "$APP_DIR/src-tauri/icons/128x128@2x.png" "$ICON_DIR/anvil-desktop.png"

  cat > "$APPS_DIR/anvil-desktop.desktop" <<EOF
[Desktop Entry]
Name=Anvil Agents
Comment=Chat-first desktop client for Anvil Agents
Exec=$BIN_DIR/anvil-desktop
Icon=anvil-desktop
Terminal=false
Type=Application
Categories=Development;Utility;
StartupWMClass=anvil-desktop
EOF

  echo ""
  echo "=== ANVIL DESKTOP INSTALLED (Linux) ==="
  echo "  Binary:   $BIN_DIR/anvil-desktop"
  echo "  Launcher: $APPS_DIR/anvil-desktop.desktop"
  echo "  Launch:   anvil-desktop"
else
  echo ""
  echo "=== ANVIL DESKTOP BUILT (Linux) ==="
  echo "  Binary:   $BIN_SRC"
fi
