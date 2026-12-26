# OpenLaser

Lasershow-Steuerung, DJ-Mix und Timecode-Player in Rust für macOS, Windows und Linux.

**Stand:** Formen zeichnen und auf mehreren Lasern zeigen, Songs mit Beatgrid, Cues und Stems bearbeiten, Mixe mit Übergängen bauen, per MIDI-Noten und MIDI-Timecode steuern, 3D-Ansicht, Show-Modus und Zugang für KI-Assistenten sind da. Es fehlen Treiber für echte Hardware, bis dahin sind die Laser simuliert. Siehe [Roadmap](docs/ROADMAP.md).

Mit installiertem [Rust](https://rustup.rs) startet das Programm so:

```sh
cargo run --release -p app-ui
```

### Mac-App

Nach jeder Änderung am Programm entsteht automatisch eine fertige App für Apple Silicon und Intel: [OpenLaser-Mac.zip](https://github.com/WRDoll770/OpenLaser/releases/download/mac/OpenLaser-Mac.zip). Sie ist nicht bei Apple beglaubigt. Beim ersten Öffnen deshalb die Warnung schließen und unter **Systemeinstellungen > Datenschutz & Sicherheit** auf **Dennoch öffnen** klicken.

Selbst bauen: `scripts/build-mac-app.sh` legt `target/mac/OpenLaser.app` an.

### Windows-App

Ebenso entsteht eine Version für Windows 10 und 11 (64 Bit): [OpenLaser-Windows.zip](https://github.com/WRDoll770/OpenLaser/releases/download/windows/OpenLaser-Windows.zip). Zip entpacken und `OpenLaser.exe` starten, eine Installation ist nicht nötig. Das Programm ist nicht signiert. Beim ersten Start meldet Windows deshalb „Der Computer wurde durch Windows geschützt“: auf **Weitere Informationen** und dann auf **Trotzdem ausführen** klicken.

### Linux

Unter Linux mit X11 wird zusätzlich `libxkbcommon-x11` gebraucht (Ubuntu: `libxkbcommon-x11-0`), zum Bauen die ALSA-Header (Ubuntu: `libasound2-dev`).

Die Library `library.sqlite` liegt hier:

| System | Ordner |
|---|---|
| macOS | `~/Library/Application Support/OpenLaser` |
| Windows | `%APPDATA%\OpenLaser\data` |
| Linux | `~/.local/share/openlaser` |

Mit der Umgebungsvariable `OPENLASER_LIBRARY` lässt sich eine andere Datei wählen.

### Sperre mit Login

Unter **Sperre** legst du Benutzername und Passwort fest. Danach fragt OpenLaser nach jedem Start danach, und mit **Sperre > Jetzt sperren** lässt es sich jederzeit sperren. Eine laufende Show geht weiter, Blackout geht immer. Unter **Benutzer und Sticks** kommen weitere Benutzer, USB-Sticks zum Anmelden und 2FA dazu. Ein eingerichteter Stick meldet beim Einstecken von selbst an, beim Ausstecken fragt OpenLaser, ob es sperren soll. Passwort vergessen: mit einem eingerichteten Stick oder dem Wiederherstellungscode neu setzen.

Für die Entwicklung:

```sh
cargo test
cargo run -p laser-engine --example simulate -- out/simulation.svg
```

`simulate` spielt eine kurze Demo auf zwei simulierten Interfaces und zeichnet als Bild, was sie projizieren würden.

- [Architektur](ARCHITECTURE.md)
- [Setup-Anweisung für Worker](SETUP-ANWEISUNG.md)
- [Richtlinien für Worker](CONTRIBUTING_WORKERS.md)
- [Roadmap](docs/ROADMAP.md)

## Sicherheit

Die Software dimmt stehende Strahlen und hält Sperrzonen dunkel. Das ersetzt keinen Not-Aus, kein Interlock und keine Scan-Fail-Überwachung im Projektor.
