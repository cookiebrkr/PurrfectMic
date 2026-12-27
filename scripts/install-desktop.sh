#!/usr/bin/env bash
# Instala el lanzador purrfectmic-ui y la entrada de menu de escritorio.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
mkdir -p "$HOME/.local/bin" "$HOME/.local/share/applications"
ln -sf "$ROOT/scripts/purrfectmic-ui" "$HOME/.local/bin/purrfectmic-ui"
# Alias de compatibilidad con el nombre anterior.
ln -sf "$ROOT/scripts/openkrisp-ui" "$HOME/.local/bin/openkrisp-ui"
# Retirar la entrada antigua para no duplicar la app en el menu.
rm -f "$HOME/.local/share/applications/openkrisp.desktop"
cat > "$HOME/.local/share/applications/purrfectmic.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=PurrfectMic
Comment=Microfono virtual con IA
Exec=$HOME/.local/bin/purrfectmic-ui
Icon=$ROOT/assets/purrfectmic.svg
Terminal=false
Categories=AudioVideo;Audio;
StartupNotify=true
StartupWMClass=purrfectmic
EOF
if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "$HOME/.local/share/applications" >/dev/null 2>&1 || true
fi
echo "Instalado: $HOME/.local/bin/purrfectmic-ui y $HOME/.local/share/applications/purrfectmic.desktop"
