# Flüster

Minimale Diktier-App für macOS (Tauri). Kurzbefehl drücken, sprechen, Text landet an der Cursorposition.
Die Erkennung läuft komplett lokal mit NVIDIA Parakeet TDT 0.6b v3 (ONNX, int8) – mehrsprachig inkl. Deutsch.

- **Halten (Push-to-talk):** rechte ⌘-Taste gedrückt halten, loslassen fügt den Text ein
- **Freihändig (Toggle):** bei gehaltener rechter ⌘-Taste die Leertaste drücken – die Aufnahme läuft weiter, bis die rechte ⌘-Taste erneut gedrückt wird
- Maus über die Pille: links ein roter Abbrechen-Knopf, rechts ein Knopf zum Anheften (Aufnahme läuft freihändig weiter)
- Beide Kurzbefehle sind per Klick im Menüleisten-Icon frei belegbar (Einzeltaste – links/rechts unterschieden – oder Tastenkombination) · **Esc** bricht ab
- Unter der Notch erscheint während der Aufnahme eine kleine Pille mit Mikrofonpegel

## Installieren

Ein Befehl im Terminal (Mac mit Apple-Chip, macOS 12+):

```bash
curl -fsSL https://raw.githubusercontent.com/fabian1606/fluester/main/install.sh | bash
```

Lädt die neueste Version (ca. 470 MB inkl. Modell), installiert sie nach `/Applications`, trägt sie in den Autostart ein und startet sie. Derselbe Befehl aktualisiert eine bestehende Installation.

## Entwickeln & Bauen

```bash
npm install
npm run model      # lädt das Modell (~640 MB) nach src-tauri/resources/model
npm run dev        # Entwicklungsmodus
npm run build      # erzeugt src-tauri/target/release/bundle/macos/Fluester.app (Modell inklusive)
```

Neue Version veröffentlichen: `npm run build`, dann `ditto -c -k --keepParent src-tauri/target/release/bundle/macos/Fluester.app Fluester-macos-arm64.zip` und die Zip als Asset an ein GitHub-Release hängen.

Modell-Check ohne Mikrofon: `cd src-tauri && cargo run --example transcribe_wav -- datei.wav`

## Berechtigungen

- **Mikrofon** – Abfrage bei der ersten Aufnahme
- **Bedienungshilfen** – nötig, um den Text per ⌘V einzufügen. Ohne Freigabe liegt der Text nur in der Zwischenablage.

Das Modell steht unter CC-BY-4.0 (NVIDIA).
