# Architektur

Grundlage ist das Projekt-Briefing. Wo E es später geändert hat, gilt die spätere Aussage. Diese Stellen sind mit **(geändert)** markiert.

## Grundregeln

1. **Live und offline sind getrennt.** Audio- und Laser-Ausgabe reservieren keinen Speicher, sperren nichts und warten auf nichts. Analyse, Stems und Rendern laufen in eigenen Threads mit niedriger Priorität.
2. **Änderungen am Projekt laufen über `Command`.** Oberfläche und MCP-Server benutzen denselben Weg, dadurch funktionieren Undo und Redo überall.
3. **Kein Punkt erreicht einen Laser ohne Safety-Guard.** Der Compiler erzwingt das (siehe unten).
4. **Cues stehen in Beats, nie in Millisekunden.** Wird das Beatgrid korrigiert, bleiben sie an ihrer Stelle in der Musik, außer der User schaltet das ab.

## Crates

| Crate | Aufgabe | Hängt ab von | Stand |
|---|---|---|---|
| `core-model` | Datenmodell, Tempo-Map, Commands, Undo/Redo. Kein I/O, keine Threads. | – | vorhanden |
| `laser-engine` | Effekte, Point-Optimizer, Safety-Guard, Treiber-Schnittstelle, ein Ausgabe-Thread pro Interface | `core-model` | vorhanden |
| `storage` | SQLite-Library, Autosave, Export und Import | `core-model` | vorhanden |
| `app-ui` | Oberfläche (`eframe`/`egui`), verdrahtet alle Teile, enthält `main` | alle | vorhanden |
| `audio-engine` | Wiedergabe über `cpal`, Decoding mit `symphonia`, Preload, Songposition für die Laser | `core-model` | vorhanden |
| `show-control` | Führt `ShowAction` aus: Laden, Preload, Play, Pause, zurück zum Anfang, gehaltene Formen | `core-model` | vorhanden |
| `midi-sync` | Noten und MTC, rein und raus (`midir`) | `core-model` | vorhanden |
| `analysis-offline` | Tempo-Map, Übergänge | `core-model` | vorhanden |
| `stem-separation` | Trennt Songs in Drums, Bass, Gesang und Rest, siehe [`docs/stem-model.md`](docs/stem-model.md) | keine | vorhanden |
| `mcp-server` | Zugang für KI-Assistenten (MCP über stdio), abschaltbar | `core-model` | vorhanden |

Crates werden angelegt, sobald ihr Arbeitspaket beginnt. `show-control` kommt gegenüber dem Briefing dazu, damit der automatische Show-Ablauf ohne Audio- und MIDI-Hardware testbar ist. Außer `app-ui` kennt kein Crate ein anderes als `core-model`.

## Threads und Kanäle

```text
 Oberfläche ─┐
 MCP-Server ─┴─ Command (mpsc) ──> Projekt-Thread: History ──> Autosave (storage)
                                        │ Show-Snapshot (Arc)
 MIDI-Eingang ── ShowAction ──> show-control ──> Audio-Thread (cpal-Callback)
                                        │              │ Position
                                        ▼              ▼
                                   LaserEngine <── Transport
                                    │     │     │   (eine rtrb-Queue pro Interface)
                                    ▼     ▼     ▼
                                Thread  Thread  Thread
                                Laser 1 Laser 2 Laser n ──> Treiber
```

- **Warteschlangen in Live-Threads:** `rtrb`, lock-frei, feste Größe.
- **Speicherfreigabe:** Die Steuerseite behält eine Referenz auf alles, was sie an einen Live-Thread gibt, und gibt es erst frei, wenn der Thread es losgelassen hat. Ein Test zählt Speicheroperationen im Laser-Pfad und verlangt null.
- **Show-Thread** in `app-ui`: hält Player, `LaserEngine` und `show-control` am Laufen, auch bei minimiertem Fenster. Er teilt sie sich mit der Oberfläche über einen Mutex, den beide nur kurz halten. Soundkarten- und Laser-Threads fassen ihn nie an.
- **Verborgenes Fenster** (minimiert, Bildschirm gesperrt): eframe ruft dann nur noch `App::logic` auf, nicht `App::ui`. Alles, was weiterlaufen muss (KI-Zugang, Importe, Analysen, Speichern), hängt deshalb an `logic`. Auf dem Mac verhindert `awake.rs` außerdem, dass das System die App drosselt oder der Mac wegen Untätigkeit einschläft. Unter Linux hält es bei systemd-logind eine Sperre gegen den Ruhezustand. Solange die App läuft, lehnt logind deshalb auch „Bereitschaft“ im Menü ab oder fragt nach dem Passwort. Ohne logind läuft die App ohne diese Sperre. Unter Windows meldet es sich über `keepawake` als Programm an, das den Computer braucht (`powercfg /requests` zeigt es unter `SYSTEM`). Der Bildschirm darf überall weiter ausgehen.
- **Blackout** ist ein atomares Flag. Es wirkt auch bei voller Warteschlange und verwirft beim Gerät, was noch gepuffert ist. Solange ein Dateidialog offen ist, hat er die Tastatur. Auf dem Mac und unter Windows fragt der Show-Thread deshalb die Esc-Taste selbst ab. Sie zählt nur, wenn OpenLaser das aktive Programm ist. Unter Linux wirkt in dieser Zeit nur der Knopf.

## Zeit

Alle Teile benutzen dieselbe monotone Uhr (`LaserEngine::epoch`). Die Songposition ist eine Funktion dieser Uhr: `Transport` sagt „zu Zeit X war Position Y hörbar, Tempo Z“. Führend ist die Audio-Hardware, bei externem Sync der MTC. Eine neue Verankerung schickt der führende Teil bei Play, Pause, Sprung und Drift-Korrektur.

### Audio-Player

- Ein Decoder-Thread pro Wiedergabe füllt einen Ringpuffer (5 s), der Callback der Soundkarte liest nur daraus. Die ersten 3 s jedes geladenen Songs bleiben im Speicher. Deshalb starten vorgeladene Songs und Sprünge an den Anfang sofort, auch bei langsamer Festplatte.
- Der Callback meldet zu jedem Block, welcher Sample wann hörbar wird. Ein Filter gleicht die ungenauen Zeitstempel und das Weglaufen der Soundkarten-Uhr aus. Eine neue Verankerung bekommen die Laser erst ab 0,3 ms Abweichung.
- Fehlt die Soundkarte, bleibt der Song stehen, die Cues sind dunkel, und jede Sekunde wird die Standardkarte neu geöffnet. Danach läuft er an derselben Stelle weiter.
- Bei AAC in MP4 bleibt der Vorlauf des Encoders (meist 23 bis 48 ms) am Songanfang stehen. Er ist immer gleich lang und stört Cues deshalb nicht.
- `AudioPlayer::poll` läuft alle 5 ms im Show-Thread.

### MIDI-Timecode

- **Eingang:** Den Zeitstempel bekommt jede Nachricht sofort im MIDI-Callback. `Follower` legt eine Gerade durch die letzten 4 s, damit einzelne verspätete Nachrichten nicht stören. Jeder Song kann einen Timecode-Start haben; daraus folgt, welcher Song läuft und an welcher Stelle. `AudioPlayer::follow` gleicht kleine Abweichungen mit bis zu 0,5 % Tempo aus und springt erst ab 100 ms. Die Laser folgen wie immer dem hörbaren Ton.
- Bleibt der Timecode 150 ms aus, pausiert der Song. Bei mehreren Quellen zählt die erste, bis sie eine Sekunde still ist.
- **Ausgang:** Ein eigener Thread sendet Timecode (die Stelle im Song oder den eingehenden unverändert) und die Noten der Cues. Er schaut jede Millisekunde nach. Pause, Sprung und gelöschte Cues beenden klingende Noten.
- Die Ein- und Ausgänge der App selbst werden nie als Geräte benutzt, sonst liefe alles im Kreis.

### KI-Zugang (MCP)

- Der Assistent startet `openlaser --mcp`. Dieses Hilfsprogramm hat kein Fenster, spricht MCP über stdin und stdout (`rmcp`, alte und neue Protokollversionen) und reicht jeden Aufruf an die laufende App weiter.
- Die App lauscht nur, wenn der Zugang eingeschaltet ist, und nur auf `127.0.0.1`. Port und ein zufälliges Kennwort stehen in einer Datei neben der Library, die nur der eigene Benutzer lesen kann. Webseiten und andere Benutzer kommen so nicht heran.
- `plan` macht aus einem Aufruf einen `Step`. Änderungen laufen als `Command` durch die `History`, Undo geht also immer. Live gezeigte Formen gehen nach höchstens 30 s von selbst aus, das überwacht der Show-Thread.
- **Audiodateien:** `find_audio_files` sucht nur auf diesem Computer und nennt nur Dateien, die sich importieren lassen. Die Suche läuft in einem eigenen Thread, weil langsame Platten oder eine Rückfrage von macOS sonst das Fenster anhalten würden. Heruntergeladen wird nichts.
- **Mixe:** `create_mix` und `edit_mix` ergeben ein `Arrangement`. `mix_orders.rs` wartet, bis alle Songs analysiert sind, ergänzt offene Schnitte und Übergänge wie der Mix-Editor und rechnet den Mix im Hintergrund. `get_progress` zeigt den Stand und was fehlgeschlagen ist.
- **Beatgrid:** `edit_beat_grid` ändert einen Abschnitt wie die Leiste „Song bearbeiten“: neue Eins, Eins, Tempo, Taktart, Raster genau auf eine Zeit. `set_beat_grid` ersetzt das ganze Raster als Liste aus Beat und Zeit, auch für Tempo, das nach und nach steigt.
- **Szenen:** Der Assistent legt Interfaces an (immer simuliert), stellt Laser auf, dreht sie oder richtet sie auf einen Punkt, mit `place_lasers` viele in einem Undo-Schritt. Treiber, Sicherheitseinstellungen und Sperrzonen kann er nicht ändern. Gibt es Sperrzonen im Raum, darf er Laser nur bewegen, solange nicht scharf geschaltet ist. `view_scene` gibt ihm die 3D-Ansicht als PNG zurück, auch mit frei gewählter Kamera, damit er sein Ergebnis mit einem Foto vergleichen kann. Formen, die er dafür angibt (`looks`), rechnet `still_frame` samt Safety-Guard aus, ohne dass etwas an ein Gerät geht. `raster.rs` zeichnet das Bild in einem eigenen Thread ohne Grafikkarte, also auch bei minimiertem Fenster.
- Es gibt kein Werkzeug zum Scharfschalten. Ein Backup kann den Zugang nicht einschalten.

### Bedienungshilfen

egui meldet Bildschirmlesern und Programmen, die das Fenster bedienen, auch Elemente, die aus einer Liste herausgescrollt sind, und zwar an ihrer verdeckten Stelle. Ein Klick auf die Leiste „Song bearbeiten“ konnte so eine Form treffen und zeigen. `accessibility.rs` kürzt deshalb jedes Element auf das, was zu sehen ist. Mausklicks waren nie betroffen.

### Sync-Offset pro Interface

`sync_offset_ms` reicht von -500 bis +500. Positiv heißt, dieser Laser kommt später. Der Thread zeichnet einfach den Showzeitpunkt `jetzt - offset`. Bei Cues geht das in beide Richtungen, weil die Zukunft bekannt ist. Live-Eingaben lassen sich nur verzögern: Ein negativer Offset wirkt dort nicht.

Neue Cues beginnen an der nächsten Bildgrenze, das sind bei einfachen Bildern 10 ms, bei sehr vollen mehr. Live-Eingaben kommen zusätzlich bis zu 30 ms später, so weit wird vorgepuffert.

## Laser-Engine

```text
Szene → Effekte → Geometrie-Korrektur → PointOptimizer → SafetyGuard → LaserDevice
```

- **Mehrere Interfaces:** Jedes hat einen eigenen Thread, eigene Einstellungen und einen eigenen Treiber. Fällt eines aus, laufen die anderen weiter, und das ausgefallene verbindet sich selbst neu. Cues und Live-Formen wählen über `Targets`, wo sie laufen.
- **PointOptimizer:** Gleichmäßige Punktabstände, kurze dunkle Wege zwischen Pfaden (immer der nächstgelegene zuerst, offene auch rückwärts), Verweilen an Ecken. Volle Bilder bekommen gröbere Abstände, aber nie über dem Galvo-Limit. Was außerhalb des Felds liegt, ist dunkel und wird nicht an den Rand gequetscht.
- **SafetyGuard:** prüft jedes Bild nach dem Optimizer.
  - Ungültige Zahlen oder zu große Sprünge: Das ganze Bild wird dunkel.
  - Zonen begrenzen die Helligkeit, auch für Linien, die eine Zone nur zwischen zwei Punkten kreuzen.
  - `BlockedArea` ist ein Raster aus 256 × 256 Feldern, das unabhängig von den Zonen der Einstellungen ganz dunkel bleibt. Die Prüfung dauert immer gleich lang, egal aus wie vielen Zonen es entstanden ist.
  - Kein Fleck bekommt mehr als `max_spot_exposure` der Bilddauer an Licht. Das dimmt stehende Strahlen.
  - Der Dimmer der Show wirkt erst nach diesen Grenzen und macht nur dunkler. Davor bliebe ein stehender Strahl bei 50 % gleich hell, weil ihn die Grenze ohnehin kürzt.
- **Farbverzögerung:** Galvos sind träger als Laserdioden. Der Guard prüft jede Farbe dort, wo sie erscheinen soll, und verzögert sie erst danach. Zonen gelten zusätzlich am angesteuerten Ort, falls die Verzögerung falsch eingestellt ist.
- **`SafeFrame`** kann nur der Guard erzeugen, und Treiber nehmen nichts anderes an.
- **Start im Dunkeln:** Licht gibt es erst nach `arm()`. Pause schaltet die Song-Cues dunkel, damit kein Strahl stehen bleibt.

### Vorschau

Die Oberfläche zeigt genau die Bilder, die den Safety-Guard verlassen haben. Bei Blackout bekommt der Laser schwarze Bilder, und die Oberfläche zeigt abgedunkelt, was beim Scharfschalten käme. Das rechnet ein zweiter Guard aus, dessen Bilder nie zum Gerät gehen. Der Laser-Thread reicht sie in vier festen Puffern weiter, die im Kreis laufen. Kommt die Oberfläche nicht nach, werden Bilder ausgelassen, der Laser wartet nie.

### 3D-Ansicht

- `PlacedLaser` beschreibt, wo ein Laser steht: Position in Metern, Ausrichtung, Watt, Ablenkwinkel und das Interface, an dem er hängt. Mehrere Laser an einem Interface zeigen dasselbe. Wird das Interface entfernt, bleibt der Laser stehen und ist dunkel.
- `app-ui/src/space.rs` zeichnet daraus die Strahlen, mit denselben Bildern wie die flache Vorschau, also nach dem Safety-Guard. Ruhende Spiegel ergeben helle Strahlen, schnelle Bewegungen dünne Flächen. Die Watt bestimmen nur, wie hell ein Laser neben den anderen aussieht.
- Mehrere ausgewählte Laser ändern sich gemeinsam um denselben Betrag und behalten so ihre Unterschiede. Am Ende eines Bereichs hält die ganze Gruppe an.
- Die Kamera kreist um einen Punkt. Am Boden bleibt sie stehen und neigt sich dort weiter nach oben, bis fast senkrecht in den Himmel.
- „Beschriftungen“ blendet alles Geschriebene im Bild aus. Nur der Hinweis auf den Blackout bleibt immer stehen.
- Die Ausgabe ändert sich dadurch nur, wenn es Sperrzonen im Raum gibt. Die Ansicht ist keine Berechnung von Schutzabständen.
- Koordinaten aus Sicht des Publikums: x nach rechts, y nach oben, z zum Publikum hin. Rechts im Bild des Lasers ist deshalb links für das Publikum.

### Sperrzonen

- **Im Bild eines Interfaces** (`SafetyZone`): Umriss und Helligkeit, gelten nur für dieses Interface. Sie lassen sich in der Vorschau zeichnen (`zone_drawing.rs`).
- **Im Raum** (`RoomZone`): Quader mit Sicherheitsabstand. `Project::blocked_area` rechnet für jeden Laser aus, in welche Richtungen ein Strahl den Quader träfe, auch weit dahinter, und trägt das in das Raster (`BlockedArea`) seines Interfaces ein. Hängen mehrere Laser daran, gilt alles zusammen. Steht ein Laser selbst in einer Zone, bleibt sein Interface ganz dunkel.
- `Session` rechnet neu, sobald sich Laser oder Zonen ändern. Kommt das bei einem Interface nicht an, werden alle Laser dunkel, bis es klappt.
- Der Schalter „Sperrzonen“ gilt für Vorschau und 3D-Ansicht zusammen. Er ändert nur das Bild, nicht den Schutz. Beim Zeichnen von Zonen sind sie immer zu sehen.
- Library und Backup mit Raumzonen haben eine neue Version, damit kein älteres Programm sie übergeht.
- **Grenzen:** Die Zonen stimmen nur so genau, wie Platz, Winkel und Ablenkwinkel der Laser eingetragen sind. Der Ablenkwinkel gilt für beide Achsen, und links und rechts im angesteuerten Bild müssen auch am Projektor links und rechts sein. Reflexionen und die Aufweitung des Strahls sind nicht berücksichtigt. Ein Interface ohne Laser im Raum kennt keine Raumzonen. Vor dem ersten Einsatz mit echter Hardware muss jede Zone nachgemessen werden. Eine Laserschutz-Abnahme ersetzt das nicht.

### Treiber

Hardware gibt es noch keine, mehrere Treiber sollen folgen. Ein neuer Treiber besteht aus:

1. `LaserDevice`: `connect`, `send`, `stop`, maximale Punktrate
2. `LaserDriver`: feste `id` und `open(options)`
3. einem Aufruf von `DriverRegistry::register`

Im Projekt steht pro Interface nur `driver.id` mit freien Optionen wie `address`. Als erster ist der Treiber für das eigene Interface geplant, Treiber für fertige Adapter wie Helios oder Ether Dream nicht.

## Oberfläche

`session.rs` enthält den Zustand ohne Zeichnen: Nach jeder Änderung, auch nach Undo, gleicht es die Laser-Engine mit dem Projekt ab. `ui.rs` zeichnet nur. Ein Regler wirkt beim Ziehen sofort auf den Laser, wird aber erst beim Loslassen ein `Command` und damit ein einzelner Undo-Schritt.

Ab zwei Interfaces hat die Timeline eine Spur „Alle Laser“ und je eine pro Interface. Das ist nur eine Ansicht von `Targets`: Ein Cue für zwei Laser steht in beiden Spuren. „Alle Laser“ gilt auch für Interfaces, die später dazukommen.

**Dimmer** (`dimmer_lanes.rs`): Mit „Dimmer“ zeigt die Timeline unter den Cues jedes Interfaces eine Kurve für dessen Helligkeit (`Song::dimmers`, Punkte in Beats). Sie gilt für alles, was das Interface zeigt, auch für Live-Formen. Bei Pause gilt weiter der Wert an der Abspielposition, damit eine Live-Form nicht plötzlich hell wird. In Mixen kommen die Kurven der Songs mit: Im Übergang gilt bis zur Mitte der alte Song, danach der neue. Eine Kurve, die im Mix selbst geändert wurde, bleibt beim Neurechnen und wandert mit der Musik.

**Show-Modus** (`show_mode.rs`): Nur Laden, Vorladen, Play/Pause, „Zum Anfang“, Lautstärke, Blackout und Scharfschalten. Gesperrt wird in `Session` (`try_run`, Undo, Interface-Entwürfe), nicht nur in der Oberfläche; auch der KI-Zugang kann dann nur lesen und dunkel schalten. Fertige Importe, Mixe und Analysen warten, bis der Modus endet. MIDI und Timecode laufen in eigenen Threads und merken davon nichts. Zum Verlassen muss die Maustaste 1,5 s gehalten werden. In der Zeitleiste ist der Cursor immer zu sehen: Er steht in der Mitte, oder er läuft bis zum Rand und beginnt dann wieder links.

**Sperre** (`login.rs`, `lock.rs`, `sticks.rs`, `second_factor.rs`): Gibt es einen Login, ist die App nach jedem Start gesperrt und lässt sich jederzeit sperren.

- Gesperrt gehen nur Blackout und Anmelden, auch für den KI-Zugang; er bekommt dann nicht einmal Auskunft. Musik, Laser, MIDI, Timecode und Arbeiten im Hintergrund laufen weiter. Scharf schalten geht erst wieder nach dem Anmelden. Solange ein Song läuft oder die Laser scharf sind, lässt sich das Fenster gesperrt nicht schließen. Beenden über das Betriebssystem verhindert das nicht.
- Mehrere Benutzer, alle mit denselben Rechten. Angemeldet wird mit Passwort, auf Wunsch zusätzlich mit einem Code vom Handy (TOTP), oder mit einem Stick. Der Stick braucht weder Passwort noch Handy.
- Ein eingerichteter Stick meldet seinen Benutzer an, sobald er steckt, auch beim Start. Nur wer von Hand sperrt, bleibt gesperrt: Sticks, die dann noch stecken, melden erst nach dem Aus- und Einstecken wieder von selbst an, vorher per Klick.
- Wird der Stick gezogen, mit dem man sich angemeldet hat, fragt ein kleines Fenster, ob abgemeldet werden soll. Es hält nichts an. Ohne Antwort bleibt man angemeldet, nach „Nein“ kommt die Frage bis zur nächsten Anmeldung nicht wieder. Steckt der Stick wieder, verschwindet sie. Gesucht wird jede Sekunde in einem eigenen Thread; als gezogen gilt ein Stick erst, wenn er zweimal in Folge fehlt.
- Passwort vergessen: Jeder eingerichtete Stick und der Wiederherstellungscode setzen jedes Passwort neu. Der Code ist danach verbraucht, es gibt einen neuen. Ein als verloren gemeldeter Stick bleibt für immer ungültig.
- Auf den Stick kommt nur eine Datei mit einem zufälligen Schlüssel. Wer sie kopiert, hat einen zweiten Stick.
- Ab dem dritten Fehler in Folge kostet jeder weitere Wartezeit, 30 s bis 5 min. Sie beginnt nach einem Neustart von vorn. Passwort und Code zählen getrennt.
- Gespeichert sind Argon2-Hashes, nur das Geheimnis für den Handy-Code liegt lesbar in der Library, weil daraus gerechnet wird. Der Login hat eine eigene Tabelle außerhalb des Projekts: Undo und Backup fassen ihn nicht an.
- Die Sperre schützt das Bedienen, nicht die Dateien. Wer am Computer selbst Zugriff auf die Library hat, kann sie austauschen oder mit einem Datenbankprogramm ändern. Sind Passwörter, Sticks und Code alle weg, hilft nur eine neue Library mit einem eingespielten Backup.

Leertaste und Esc schalten dunkel und werden vor allen Bedienelementen ausgewertet. So kann die Leertaste nie „Scharf schalten“ auslösen.

## Datenmodell

- **`Shape`:** Vektoren im Bereich -1 bis 1, bei jeder Quelle gleich geprüft.
- **Gezeichnete Striche:** `StrokeSmoothing` entfernt Zittern, erhält Ecken, rundet Kurven und schließt fast geschlossene Linien. Ein Klick wird ein einzelner Strahl.
- **`Song`:** `analysis` ist ein Zustand, die Stems erkennt das Programm an ihren Dateien. **(geändert)** Nichts davon sperrt die Wiedergabe: Ohne Analyse ist der Song reiner Player, Cues brauchen eine Tempo-Map.
- **`TempoMap`:** Warp-Marker (Beat und Zeit) plus Taktwechsel. Ein Beat ist immer eine Viertelnote.
- **Stems im Player:** Drums, Bass und Gesang liegen als FLAC-Dateien neben dem Original, der Rest ist die Differenz. So klingt ein unveränderter Song genau wie das Original. Der Decoder liest alle vier Spuren im Gleichlauf, gemischt wird erst im Audio-Callback, damit Regler sofort wirken. Kurven für Lautstärke und Filter (`StemCurve`) zählen in Beats und wirken zusätzlich zu den Reglern; der Callback wertet sie alle 32 Samples an der Stelle im Song aus. In Mixen klingen die Songs mit denselben Einstellungen und Kurven. Ein fertig gerechneter Mix ändert sich erst, wenn er neu gerechnet wird. Fehlen die Dateien, spielt der Song normal.
- **Stems erzeugen:** Nur auf Wunsch, ein Song nach dem anderen im Hintergrund (`app-ui/src/separation.rs`). Die Dateien liegen neben der Library unter `Stems/<Id> <Audiodatei>`, das Modell unter `Modelle`. Ob ein Song Stems hat, zeigt allein der Ordner, ein neu gerechneter Mix hat also keine mehr. Export und Backup enthalten sie nicht, weil sie sich jederzeit neu erzeugen lassen. Läuft der Song gerade, wird er nach der Trennung nicht unterbrochen.
- **Tempo-Erkennung:** Liest immer den ganzen Song und liefert möglichst wenige Abschnitte mit festem Tempo, dazu Taktart und die erste „Eins“. Findet sie keinen durchgehenden Takt, meldet sie das, statt zu raten. Halbes oder doppeltes Tempo und eine falsche „Eins“ sind nie ganz auszuschließen, deshalb lässt sich das Raster von Hand korrigieren. Neue Songs werden nach dem Import nacheinander in einem Hintergrund-Thread gelesen, der geladene Song kommt zuerst dran. Das Ergebnis ist kein Undo-Schritt und überschreibt nie ein vorhandenes Raster. Bei jeder Änderung am Raster bleiben Cues an ihrer Stelle in der Musik (`Song::with_grid`), außer „Cues bleiben an der Musik“ ist ausgeschaltet.
- **Neue Eins:** Jeder Taktwechsel beginnt einen Abschnitt, auch mitten in einem Takt. Tempo, Takt und Verschieben gelten für den Abschnitt an der Abspielposition. Davor ändert sich nichts, spätere Abschnitte behalten ihre Zeiten (`sections.rs`). Passt das Ende nicht auf einen Schlag, wird der letzte Schlag davor kürzer oder länger.
- **Mix:** ein `Song` mit eigener `SongId`, dazu das Rezept (`Mix`): Ausschnitt je Song in Beats und Länge des Übergangs. Dadurch gelten Laden, Preload und Cues ohne Sonderfälle. **(geändert)** Mixe werden immer vorab gerendert (`audio_engine::render_mix`), damit live nur eine Datei läuft. Die Taktwechsel der Songs gelten auch im Mix (`Mix::tempo_map`): Im Übergang zählt bis zur Mitte der alte Song, danach der neue ab seinem nächsten Taktstrich. Was im fertigen Mix von Hand am Raster geändert wurde, übersteht das Neurechnen (`mix_edits.rs`): `Song::mix_grid` hält das gerechnete Raster fest, der Unterschied zu `tempo_map` ist Handarbeit. Eine neue Eins und eigene Cues bleiben an ihrer Stelle im Song. Wird die Stelle nicht mehr gespielt oder zählt dort schon der nächste Song, fällt die Eins weg, der Cue behält seine Zeit im Mix.
  - Im Mix-Editor klingt ein Mix schon vor dem Rechnen: `MixReader` mischt die Songs beim Abspielen im Decoder-Thread, mit demselben Code wie die fertige Datei. Seine Cues laufen dabei schon mit.
  - Jeder Song behält sein Tempo oder bekommt mit `MixPart::speed` ein anderes. Im Übergang gleitet es von einem zum anderen.
  - Die Tonart bleibt dabei gleich (`Mix::keep_key`, sonst wie bei einer Schallplatte). `stretch.rs` trennt den Klang dafür in Töne und Schläge: Töne werden aus Spektren neu zusammengesetzt, Schläge als Ganzes verschoben, damit sie nicht verschmieren. Mit eigenem Tempo kommt genau das Original heraus. Gemessen an fünf Aufnahmen bei 0,68- bis 1,37-fachem Tempo weicht der Klang ungefähr so weit vom Original ab wie bei Rubber Band. Das Rechnen läuft etwa 25-mal schneller als die Musik. Der Bass wechselt in der Mitte des Übergangs.
  - Schneiden (`mix_cuts.rs`): Ein geteilter Song sind zwei `MixPart` desselben Songs mit `overlap_beats` 0. Schließen sie im Song aneinander an, läuft beim Mischen dieselbe Stimme weiter, die Naht ist also nicht zu hören. Kopieren, Einfügen und Duplizieren setzen weitere `MixPart` ein.
  - Stücke über einem Song (`MixLayer`): Ein Ausschnitt eines anderen Songs, auch nur einzelne Stems davon, klingt zusätzlich zum Song darunter. Er hängt an dessen Beats und wandert deshalb mit. Er folgt dem Tempo des Mixes, `pace` sind seine Beats je Beat des Mixes. Mit 2 zählt ein Song mit 180 BPM wie einer mit 90. Taktraster, Übergänge und Cues des Mixes richten sich nur nach den Songs, nicht nach diesen Stücken.
  - Automatische Übergänge (`analysis_offline::structure`): Je Takt wird verglichen, wie laut Bass und Rest sind und was davon zwischen den Schlägen bleibt. So zeigen sich Intro und Outro, auch wenn die Drums dort schon voll spielen. Der neue Song ist genau dann in Fahrt, wenn der alte aufhört. Passen die Tonarten nicht, sind es höchstens 8 Takte. Gezählt wird in den Takten jedes Abschnitts. Lässt eine neue Eins oder ein Taktwechsel die Taktstriche beider Songs auseinanderlaufen, wird der Übergang so kurz, dass er noch auf Taktstrichen beider beginnt und endet. Das Ergebnis sind gewöhnliche Schnitte im Mix-Editor, die sich von Hand ändern lassen.
  - Übergänge mit Stems (`MixPart::by_stems`): Jeder Stem hat sein eigenes Zeitfenster im Übergang und wird darin gleich laut überblendet. `Mix::stem_fades` liefert die Kurven, gemischt wird mit demselben `Mixer` wie im Player. Ein Song ohne Stems wird im selben Übergang normal ein- oder ausgeblendet.
  - Übernommene Cues merken sich Song und Cue, aus denen sie stammen. So lassen sich spätere Änderungen in ausgewählte Mixe übertragen, Cues aus dem Mix selbst bleiben unberührt. Wer einen übernommenen Cue im Mix ändert oder löscht, behält das beim Neurechnen (`CueOrigin::edited`, `Song::removed_cues`); erst „Cues in Mixe übernehmen“ holt wieder den Stand aus dem Song.
  - Ein Mix kann aus anderen Mixen bestehen, auch als darübergelegtes Stück. Verwendet wird deren fertige Datei. Wird der innere Mix neu gerechnet, folgt der äußere erst, wenn auch er neu gerechnet wird. Einen Mix, der sich selbst enthält, lehnt `Project` ab. Berechnete Cues behalten beim Neurechnen ihre ID, damit äußere Mixe sie wiedererkennen.
  - Jedes Rendern schreibt eine neue Datei, damit Undo zurückkann. Unbenutzte werden beim nächsten Start gelöscht.
- **Songs und Mixe:** Die Library ist in zwei Bereiche geteilt (`Project::shelf_of`). Ein Song mit Rezept steht bei den Mixen. Ein einzelnes Stück, etwa derselbe Song in anderem Tempo, bleibt im Bereich seines Songs. Fertige Mixe, die als Datei importiert wurden, lassen sich von Hand verschieben (`Song::shelf`). Ältere Versionen vergessen beim Speichern nur diese Zuordnung, deshalb hat die Library dafür keine neue Version.
- **`MidiBinding`:** höchstens eine Aktion pro Kanal und Note.
- Verwendete Formen und Songs lassen sich nicht löschen, damit keine Show ins Leere läuft.

### Speicherung

SQLite mit einer Tabelle je Art (`songs`, `shapes`, `interfaces`, `lasers`, `room_zones`, `midi_bindings`, dazu `login`): `id`, ein paar Suchspalten und das Objekt als JSON. Audio und Stems bleiben Dateien. Jede Änderung wird sofort im Hintergrund gespeichert, nur die Unterschiede und in einer Transaktion. Nach einem Absturz gilt der alte oder der neue Stand, nie eine Mischung. Beim Laden läuft alles durch dieselben Prüfungen wie eine Bearbeitung.

Eine beschädigte, fremde oder zu neue Datei wird nicht angefasst: Das Programm startet dann ohne Speichern und zeigt den Grund an. Ein zweites Fenster kann dieselbe Library nicht öffnen. `MIGRATIONS` bringt ältere Dateien auf den neuen Stand.

Der Export eines Songs (`.olsong`) ist ein ZIP mit demselben JSON, den benutzten Formen und der unveränderten Audiodatei. Beim Import entsteht immer ein neuer Song. Gleiche Formen werden wiederverwendet, inzwischen geänderte bringt der Song als eigene mit. Laser werden über ihre ID und sonst über ihren Namen zugeordnet. Das Audio landet im Ordner `Songs` neben der Library.

Das Backup (`.olbackup`) enthält ebenso die ganze Library. Einspielen ersetzt alles in einem Undo-Schritt und schaltet die Laser vorher dunkel.

## Automatische Show **(neu)**

MIDI-Noten lösen `ShowAction` aus: `Load`, `Preload`, `Play`, `Pause`, `TogglePlay`, `ReturnToStart`, `HoldShape`, `Blackout`.

- `Preload` macht den nächsten Song im Hintergrund bereit, der laufende spielt ungestört weiter. `Load` desselben Songs geht danach sofort.
- `Play`, bevor `Load` fertig ist, wird gemerkt und ausgeführt, sobald der Song bereit ist.
- Nach dem Songende bleibt das Programm bereit für das nächste `Load`.
- Alle MIDI-Eingänge sind offen, neue Geräte werden jede Sekunde gesucht. Unter macOS und Linux gibt es zusätzlich einen eigenen Eingang „OpenLaser“, an den andere Programme auf demselben Rechner direkt senden können.
- Formen von Noten enden mit der Note, bei „All Notes Off“ und wenn das Gerät abgezogen wird.
- Ein defekter Song hält die Show nicht an. Der Fehler wird gemeldet, das nächste `Load` geht ganz normal.
- Knöpfe in der App und MIDI-Noten nehmen denselben Weg und teilen sich die Plätze für Live-Formen.
- `Blackout` lässt sich nicht per MIDI aufheben, nur in der App.
