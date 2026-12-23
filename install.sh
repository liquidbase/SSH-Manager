#!/bin/sh
# Installiert den SSH-Manager für den aktuellen Benutzer, samt Startmenü-Eintrag.
set -eu
cd "$(dirname "$0")"
id=local.ssh_manager.SshManager
root="${CARGO_INSTALL_ROOT:-${CARGO_HOME:-$HOME/.cargo}}"
share="${XDG_DATA_HOME:-$HOME/.local/share}"

cargo install --locked --force --path . --root "$root"

install -Dm644 "data/$id.png" "$share/icons/hicolor/512x512/apps/$id.png"
mkdir -p "$share/applications"
# Voller Pfad, denn das Startmenü kennt ~/.cargo/bin oft nicht.
while IFS= read -r line; do
    case $line in
        Exec=*) printf 'Exec="%s/bin/ssh-manager"\n' "$root" ;;
        *) printf '%s\n' "$line" ;;
    esac
done < "data/$id.desktop" > "$share/applications/$id.desktop"

# Menü und Symbole sofort auffrischen, soweit die Werkzeuge vorhanden sind.
touch "$share/icons/hicolor"
if command -v update-desktop-database >/dev/null; then
    update-desktop-database -q "$share/applications" || true
fi
if command -v kbuildsycoca6 >/dev/null; then
    kbuildsycoca6 >/dev/null 2>&1 || true
fi
echo "Fertig: „SSH-Manager“ steht jetzt im Startmenü."
