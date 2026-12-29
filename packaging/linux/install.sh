#!/usr/bin/env bash
set -euo pipefail
SRC="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
mkdir -p "$HOME/.local/bin" "$HOME/.local/share/applications"
ln -sf "$SRC/purrfectmic-ui" "$HOME/.local/bin/purrfectmic-ui"
ln -sf "$SRC/openkrisp" "$HOME/.local/bin/openkrisp"
rm -f "$HOME/.local/share/applications/openkrisp.desktop"
cat > "$HOME/.local/share/applications/purrfectmic.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=PurrfectMic
Comment=Microfono virtual con IA
Exec=$HOME/.local/bin/purrfectmic-ui
Icon=$SRC/assets/purrfectmic.svg
Terminal=false
Categories=AudioVideo;Audio;
StartupNotify=true
StartupWMClass=purrfectmic
DESKTOP
if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "$HOME/.local/share/applications" >/dev/null 2>&1 || true
fi
echo "PurrfectMic instalado: $HOME/.local/bin/purrfectmic-ui y $HOME/.local/share/applications/purrfectmic.desktop"
echo "Abre la app con: purrfectmic-ui   (o busca PurrfectMic en el menu)"
