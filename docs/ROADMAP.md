# Roadmap

Alle vier Phasen sind umgesetzt. Was noch offen ist, steht in den [GitHub-Issues](https://github.com/WRDoll770/OpenLaser/issues).

## Phase 1: Core-Model und Laser

- [x] Workspace, Datenmodell, Commands mit Undo/Redo, Tempo-Map
- [x] Laser-Engine mit mehreren Interfaces, Sync-Offset, Safety-Guard und simuliertem Gerät
- [x] Library in SQLite
- [x] App-Fenster mit Vorschau, Interface-Einstellungen, Scharf und Blackout
- [x] Reihenfolge der Pfade
- [x] Farbverzögerung
- [x] Freihand-Zeichnen mit Glättung

**Fertig, wenn** man in der App eine Form zeichnet, speichert und auf zwei simulierten Interfaces sieht.

## Phase 2: Audio, automatische Show und Analyse

- [x] Audio-Player mit Preload
- [x] Show-Steuerung: Laden, Preload, Play, Pause, zurück zum Anfang
- [x] MIDI-Noten als Eingang
- [x] Tempo-Map aus dem ganzen Song, Beatgrid von Hand korrigieren
- [x] Timeline für Laser-Cues
- [x] Song-Export und -Import

**Fertig, wenn** eine Show aus mehreren Songs allein über MIDI-Noten durchläuft und die Laser dazu passen.

## Phase 3: Stems und Mixes

- [x] Stem-Separation offline über ONNX, Multi-Threading abschaltbar
- [x] Stem-Spuren mit Mute, Solo, Lautstärke und Filter
- [x] Automation der Stem-Spuren: Kurven für Lautstärke und Filter
- [x] Mixes als neue Songs, vorgerendert
- [x] Library geteilt in Songs und Mixe, Mixe als Teile anderer Mixe
- [x] Cue-Vererbung vom Song in ausgewählte Mixes
- [x] Backup der ganzen Library

## Phase 4: Übergänge, Timecode und MCP

- [x] Automatische, editierbare Übergänge nach Aufbau, Tonart und Tempo-Map
- [x] Übergänge mit Stems: erst wechseln die Drums, dann Melodie und Bass, zuletzt der Gesang
- [x] MTC-Eingang mit Drift-Korrektur, MTC-Ausgang (Thru oder selbst erzeugt), MIDI-Noten als Ausgang
- [x] MCP-Server, abschaltbar

## Unabhängig von den Phasen: Treiber

Das eigene Interface ist noch nicht gebaut. Die Treiber-Schnittstelle steht, echte Treiber folgen mit der Hardware. Vor dem ersten Einsatz mit echtem Laser gehören ein Test des Safety-Guards am Gerät und ein Hardware-Not-Aus dazu.
