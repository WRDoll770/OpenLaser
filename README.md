# OpenLaser

Lasershow-Steuerung, DJ-Mix und Timecode-Player in Rust für macOS, Windows und Linux.

**Stand:** Im Programmfenster lassen sich Formen zeichnen und live auf mehreren simulierten Lasern zeigen. Interfaces und Formen werden automatisch gespeichert. Audio, MIDI und Treiber für echte Hardware fehlen noch, siehe [Roadmap](docs/ROADMAP.md).

Mit installiertem [Rust](https://rustup.rs) startet das Programm so:

```sh
cargo run --release -p app-ui
```

Unter Linux mit X11 wird zusätzlich `libxkbcommon-x11` gebraucht (Ubuntu: `libxkbcommon-x11-0`).

Die Library `library.sqlite` liegt hier:

| System | Ordner |
|---|---|
| macOS | `~/Library/Application Support/OpenLaser` |
| Windows | `%APPDATA%\OpenLaser\data` |
| Linux | `~/.local/share/openlaser` |

Mit der Umgebungsvariable `OPENLASER_LIBRARY` lässt sich eine andere Datei wählen.

Für die Entwicklung:

```sh
cargo test
cargo run -p laser-engine --example simulate -- out/simulation.svg
```

`simulate` spielt eine kurze Demo auf zwei simulierten Interfaces und zeichnet als Bild, was sie projizieren würden.

- [Architektur](ARCHITECTURE.md)
- [Richtlinien für Worker](CONTRIBUTING_WORKERS.md)
- [Roadmap](docs/ROADMAP.md)

## Sicherheit

Die Software dimmt stehende Strahlen und hält Sperrzonen dunkel. Das ersetzt keinen Not-Aus, kein Interlock und keine Scan-Fail-Überwachung im Projektor.
