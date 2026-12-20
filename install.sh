#!/bin/bash
# Flüster installieren oder aktualisieren:
#   curl -fsSL https://raw.githubusercontent.com/fabian1606/fluester/main/install.sh | bash
#
# Lädt die neueste Version von GitHub, legt sie nach /Applications
# (oder ~/Applications, falls dort keine Schreibrechte bestehen),
# trägt sie in den Autostart ein und startet sie.
set -euo pipefail

REPO="fabian1606/fluester"
ASSET="Fluester-macos-arm64.zip"
URL="https://github.com/$REPO/releases/latest/download/$ASSET"
APP_NAME="Fluester.app"

info() { printf '\033[1m==>\033[0m %s\n' "$*"; }
fail() { printf '\033[31mFehler:\033[0m %s\n' "$*" >&2; exit 1; }

[ "$(uname -s)" = "Darwin" ] || fail "Flüster läuft nur auf macOS."
[ "$(uname -m)" = "arm64" ] || fail "Flüster braucht einen Mac mit Apple-Chip (M1 oder neuer)."
major="$(sw_vers -productVersion | cut -d. -f1)"
[ "$major" -ge 12 ] || fail "Flüster braucht macOS 12 oder neuer."

if [ -w /Applications ]; then
  DEST_DIR="/Applications"
else
  DEST_DIR="$HOME/Applications"
  mkdir -p "$DEST_DIR"
fi
DEST="$DEST_DIR/$APP_NAME"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

info "Lade Flüster herunter (ca. 470 MB, enthält das Sprachmodell) …"
curl -fL --retry 3 --progress-bar -o "$tmp/$ASSET" "$URL" \
  || fail "Download fehlgeschlagen: $URL"

info "Entpacke …"
ditto -x -k "$tmp/$ASSET" "$tmp/unpacked"
[ -d "$tmp/unpacked/$APP_NAME" ] || fail "Im Archiv fehlt $APP_NAME."
codesign --verify --deep --strict "$tmp/unpacked/$APP_NAME" 2>/dev/null \
  || fail "Die Signatur der heruntergeladenen App ist ungültig."

if pgrep -x fluester >/dev/null; then
  info "Beende laufendes Flüster …"
  pkill -x fluester || true
  sleep 1
fi

info "Installiere nach $DEST …"
rm -rf "$DEST"
ditto "$tmp/unpacked/$APP_NAME" "$DEST"
# Per curl geladen gibt es keine Quarantäne-Markierung; sicherheitshalber entfernen.
xattr -dr com.apple.quarantine "$DEST" 2>/dev/null || true

info "Trage Flüster in den Autostart ein …"
osascript >/dev/null 2>&1 <<EOF || echo "   (Autostart konnte nicht gesetzt werden – geht auch manuell unter Systemeinstellungen › Allgemein › Anmeldeobjekte)"
tell application "System Events"
  if not (exists login item "Fluester") then
    make login item at end with properties {path:"$DEST", hidden:false}
  end if
end tell
EOF

info "Starte Flüster …"
open "$DEST"

cat <<'EOF'

Fertig! Flüster läuft jetzt (Symbol in der Menüleiste).

Beim ersten Start fragt macOS nach zwei Freigaben:
  • Mikrofon – bei der ersten Aufnahme
  • Bedienungshilfen – damit der Text automatisch eingefügt wird
    (Systemeinstellungen › Datenschutz & Sicherheit › Bedienungshilfen › Fluester einschalten)

Bedienung:
  • Rechte ⌘-Taste halten, sprechen, loslassen → Text wird eingefügt
  • Rechte ⌘ halten + Leertaste → freihändige Aufnahme, rechte ⌘ beendet sie
  • Esc bricht ab
EOF
