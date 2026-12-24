# OpenLaser

Lasershow-Steuerung, DJ-Mix und Timecode-Player in Rust für macOS, Windows und Linux.

**Stand:** Datenmodell und Laser-Engine laufen mit einem simulierten Ausgabegerät. Oberfläche, Audio, MIDI und Treiber für echte Hardware fehlen noch, siehe [Roadmap](docs/ROADMAP.md).

```sh
cargo test
cargo run -p laser-engine --example simulate -- out/simulation.svg
```

Das zweite Kommando spielt eine kurze Demo auf zwei simulierten Interfaces und zeichnet als Bild, was sie projizieren würden.

- [Architektur](ARCHITECTURE.md)
- [Richtlinien für Worker](CONTRIBUTING_WORKERS.md)
- [Roadmap](docs/ROADMAP.md)

## Sicherheit

Die Software dimmt stehende Strahlen und hält Sperrzonen dunkel. Das ersetzt keinen Not-Aus, kein Interlock und keine Scan-Fail-Überwachung im Projektor.
