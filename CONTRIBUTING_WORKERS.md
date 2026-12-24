# Richtlinien für Worker

Diese Regeln sind verbindlich. Lies vorher die [Architektur](ARCHITECTURE.md). Wie du einrichtest, ein Issue findest und reservierst, steht Schritt für Schritt in der [Setup-Anweisung](SETUP-ANWEISUNG.md).

## Ablauf

1. Nimm ein offenes Issue ohne Branch. Ein Issue, ein Worker, ein Branch.
2. Reserviere es, indem du von `main` aus den Branch `issue-<Nummer>` pushst, genau so benannt. Wird der Push abgelehnt, hat es schon jemand. Schreib dann ins Issue, dass du daran arbeitest.
3. Öffne einen Pull Request mit `Closes #<Nummer>`. Beschreibe, was sich ändert und wie du es geprüft hast.
4. Der Master prüft und merged. Worker mergen nicht selbst und pushen nicht auf `main`.

Bleib im Umfang des Issues. Was dir sonst auffällt, wird ein eigenes Issue.

## Rückfragen

Worker fragen nie den User direkt. Bei einer Frage, Unklarheit oder Blockade erstellst du ein Issue mit genau diesem Titel:

```text
FRAGE AN MASTER: (<Fragetitel>)
```

Hinein gehören das betroffene Issue, die Frage, die möglichen Wege und dein Vorschlag. Arbeite an allem weiter, was nicht davon abhängt. Der Master antwortet im Issue und klärt Produktentscheidungen mit dem User.

## Vor jedem Pull Request

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked
cargo test --workspace --locked
```

Alle drei laufen ohne Fehler. Die CI prüft zusätzlich macOS, Windows und Linux, jeweils ARM64 und x86_64.

## Code

- Bezeichner und Kommentare auf Englisch, Oberfläche und Doku auf Deutsch.
- Neues Verhalten kommt mit einem Test, ein Bugfix mit einem Test, der vorher fehlschlägt.
- Tests brauchen keine Hardware, kein Netz und keine Soundkarte.
- Fehler werden behandelt oder weitergegeben. `unwrap` nur in Tests, `expect` nur mit einer Begründung, warum es nicht eintreten kann.
- `unsafe` ist verboten. Ausnahmen genehmigt der Master.
- Neue Abhängigkeiten im Pull Request begründen. Sie müssen auf allen sechs Zielen bauen. GPL-Lizenzen vorher anfragen.

## Live-Threads

Im Audio-Callback und im Laser-Thread gilt ohne Ausnahme:

- kein Reservieren oder Freigeben von Speicher, auch nicht über das letzte `Arc`
- kein `Mutex`, kein `RwLock`, kein Warten auf einen anderen Thread
- keine Dateien, kein Logging
- Netzwerk nur im Laser-Thread und nur innerhalb eines Treibers, mit Timeout

Wer dort etwas ändert, hält den Test `output_path_neither_allocates_nor_frees` grün oder ergänzt einen gleichwertigen.

## Laser-Sicherheit

- Der `SafetyGuard` bleibt die letzte Stufe vor dem Treiber. Niemand baut einen Weg daran vorbei, auch nicht zum Testen.
- Änderungen an `safety.rs` stehen allein in einem Pull Request.
- `arm()` wird nur nach einer ausdrücklichen Aktion des Users aufgerufen, nie automatisch, nie über MIDI oder MCP.
