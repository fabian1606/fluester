# Flüster

Minimale Diktier-App für macOS (Tauri). Kurzbefehl drücken, sprechen, Text landet an der Cursorposition.
Die Erkennung läuft komplett lokal mit NVIDIA Parakeet TDT 0.6b v3 (ONNX, int8) – mehrsprachig inkl. Deutsch.

- Modus im Menüleisten-Icon umschaltbar: **Toggle** (drücken startet, erneut drücken stoppt) oder **Push-to-talk** (gedrückt halten) · **Esc** bricht ab
- Standard-Kurzbefehl: ⌃⌥ Leertaste. Im Menüleisten-Icon wählbar: Vorgaben, die rechte ⌘-Taste allein oder über „Tastenkombi aufnehmen …“ eine beliebige Kombination (auch eine einzelne ⌘/⌥/⌃/⇧-Taste – links und rechts werden unterschieden – oder fn)
- Unter der Notch erscheint während der Aufnahme ein Kreis mit Mikrofonpegel

## Entwickeln & Bauen

```bash
npm install
npm run model      # lädt das Modell (~640 MB) nach src-tauri/resources/model
npm run dev        # Entwicklungsmodus
npm run build      # erzeugt src-tauri/target/release/bundle/macos/Fluester.app (Modell inklusive)
```

Modell-Check ohne Mikrofon: `cd src-tauri && cargo run --example transcribe_wav -- datei.wav`

## Berechtigungen

- **Mikrofon** – Abfrage bei der ersten Aufnahme
- **Bedienungshilfen** – nötig, um den Text per ⌘V einzufügen. Ohne Freigabe liegt der Text nur in der Zwischenablage.

Das Modell steht unter CC-BY-4.0 (NVIDIA).
