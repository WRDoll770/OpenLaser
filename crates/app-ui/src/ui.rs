use std::time::Duration;

use core_model::{
    Command, InterfaceConfig, InterfaceId, MAX_SYNC_OFFSET_MS, Point, SafetyZone, ScannerProfile,
    SongId, StrokeSmoothing,
};
use eframe::egui::{
    self, Button, Color32, ComboBox, DragValue, Event, Key, Modifiers, Panel, RichText, ScrollArea,
    Sense, Slider, Ui, Vec2,
};

use storage::BACKUP_EXTENSION;

use crate::cues::CueEditor;
use crate::dimmer_lanes::DimmerLanes;
use crate::drawing::Drawing;
use crate::file_dialog::{FileDialog, Question};
use crate::lock::LockWindow;
use crate::midi::MidiWindow;
use crate::mixes::MixWindow;
use crate::preview;
use crate::session::Session;
use crate::show_mode::ShowMode;
use crate::space::Space;
use crate::stem_lanes::StemLanes;
use crate::stems::StemWindow;
use crate::timecode::TimecodeWindow;
use crate::timeline::Timeline;
use crate::zone_drawing::ZoneDrawing;

const RED: Color32 = Color32::from_rgb(200, 40, 40);
const GREEN: Color32 = Color32::from_rgb(40, 140, 70);

pub struct App {
    pub session: Session,
    pub(crate) files: FileDialog,
    /// Asks where to put this song.
    pub(crate) export: (FileDialog, Option<SongId>),
    pub(crate) backup: (FileDialog, Question),
    /// Position while the slider is being dragged.
    pub(crate) seeking: Option<f64>,
    pub(crate) volume: f32,
    selected: Option<InterfaceId>,
    drawing: Option<Drawing>,
    pub(crate) zone_drawing: ZoneDrawing,
    pub(crate) midi: MidiWindow,
    pub(crate) timeline: Timeline,
    pub(crate) cues: CueEditor,
    pub(crate) dimmers: DimmerLanes,
    pub(crate) mixes: MixWindow,
    pub(crate) stems: StemWindow,
    pub(crate) stem_lanes: StemLanes,
    pub(crate) timecode: TimecodeWindow,
    pub(crate) space: Space,
    pub(crate) show_mode: ShowMode,
    pub(crate) lock: LockWindow,
}

impl App {
    pub fn new(session: Session) -> Self {
        let selected = session.project().interfaces.keys().next().copied();
        Self {
            session,
            files: FileDialog::default(),
            export: Default::default(),
            backup: (FileDialog::default(), Question::SaveBackup),
            seeking: None,
            volume: 1.0,
            selected,
            drawing: None,
            zone_drawing: ZoneDrawing::default(),
            midi: MidiWindow::default(),
            timeline: Timeline::default(),
            cues: CueEditor::default(),
            dimmers: DimmerLanes::default(),
            mixes: MixWindow::default(),
            stems: StemWindow::default(),
            stem_lanes: StemLanes::default(),
            timecode: TimecodeWindow::default(),
            space: Space::default(),
            show_mode: ShowMode::default(),
            lock: LockWindow::default(),
        }
    }

    /// Everything that has to go on while the window is minimised or the screen
    /// is locked. Nothing is drawn then, so none of it may be left to `show`.
    fn work(&mut self, ctx: &egui::Context) {
        self.session.poll();
        self.follow_sticks();
        self.stay_open_while_locked(ctx);
        ctx.request_repaint_after(Duration::from_millis(16));
    }

    pub fn show(&mut self, ui: &mut Ui) {
        let shut = self.session.lock().is_locked();
        let locked = self.session.show_mode();
        if !locked && !shut {
            self.take_files(ui);
        }
        self.keyboard(ui);
        let top = Panel::top("top").show(ui, |ui| self.top_bar(ui));
        let mut bottom = top.response.rect.bottom();
        // In a line of its own: in the top bar there is no room for long texts.
        // Locked, it waits: it may name songs, and somebody else could close it.
        if !self.session.lock().is_locked()
            && let Some(error) = self.session.error.clone()
        {
            let line = Panel::top("error").show(ui, |ui| self.error_line(ui, &error));
            bottom = line.response.rect.bottom();
        }
        if let Some(problem) = self.session.save_problem() {
            let text = format!("Änderungen werden nicht gespeichert. {problem}");
            Panel::top("unsaved").show(ui, |ui| {
                ui.colored_label(ui.visuals().warn_fg_color, text);
            });
        }
        // Not `shut`: whoever locks it with a button must not see the rest again.
        if self.session.lock().is_locked() {
            self.lock_screen(ui);
            return;
        }
        self.unplugged_question(ui, bottom);
        // Leaving it with a button in the top bar still draws it once more.
        if locked {
            self.show_mode(ui);
            return;
        }
        Panel::bottom("player").show(ui, |ui| self.player_bar(ui));
        self.timeline(ui);
        Panel::left("shapes").default_size(250.0).show(ui, |ui| {
            ScrollArea::vertical().show(ui, |ui| {
                self.songs(ui);
                ui.add_space(12.0);
                self.shapes(ui);
            });
        });
        let lasers = self.space.selected.clone();
        Panel::right("settings").default_size(330.0).show(ui, |ui| {
            ScrollArea::vertical().show(ui, |ui| self.settings(ui));
        });
        if self.drawing.is_some() {
            Panel::bottom("drawing")
                .resizable(true)
                .default_size(430.0)
                .show(ui, |ui| self.draw_panel(ui));
        }
        egui::CentralPanel::default().show(ui, |ui| self.stage_view(ui));
        // Otherwise the delete key would still remove the cue selected before.
        if self.space.selected != lasers && !self.space.selected.is_empty() {
            self.cues.deselect();
        }
        self.midi_window(ui, bottom);
        self.mix_window(ui, bottom);
        self.stem_window(ui, bottom);
        self.timecode_window(ui, bottom);
        self.assistant_window(ui, bottom);
        self.login_window(ui, bottom);

        // An edit ends when mouse and keyboard let go of the control.
        let ctx = ui.ctx();
        if !ctx.input(|i| i.pointer.any_down()) && !ctx.text_edit_focused() {
            self.finish_edits();
        }
    }

    pub(crate) fn finish_edits(&mut self) {
        self.session.commit_draft();
        self.commit_grid();
        self.commit_stems();
        self.commit_laser();
        self.commit_zone();
    }

    /// What the lasers show, flat or in 3D.
    pub(crate) fn stage_view(&mut self, ui: &mut Ui) {
        self.space_tools(ui);
        if self.space.open {
            self.space_view(ui);
        } else {
            self.previews(ui);
        }
    }

    /// Runs before any control sees the input, so that the space bar can never
    /// press a focused button, least of all the one that arms the lasers.
    fn keyboard(&mut self, ui: &Ui) {
        let ctx = ui.ctx();
        let typing = ctx.text_edit_focused();
        let mut blackout = false;
        ctx.input_mut(|input| {
            input.events.retain(|event| {
                let Event::Key { key, pressed, .. } = event else {
                    return true;
                };
                match key {
                    Key::Escape => {
                        blackout |= *pressed;
                        true
                    }
                    Key::Space if !typing => {
                        blackout |= *pressed;
                        false
                    }
                    _ => true,
                }
            });
        });
        if blackout {
            self.session.control().rig.engine.blackout();
        }
        if typing || self.session.show_mode() || self.session.lock().is_locked() {
            return;
        }
        self.mix_keys(ctx);
        // Redo first: the plain shortcut would also match with Shift held.
        let redo = ctx.input_mut(|i| {
            i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z)
                || i.consume_key(Modifiers::COMMAND, Key::Y)
        });
        if redo {
            self.session.redo();
        } else if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Z)) {
            match &mut self.drawing {
                Some(drawing) if !drawing.is_empty() => {
                    drawing.undo_stroke();
                    self.show_drawing_live();
                }
                _ if self.mixes.undo() => {}
                _ => self.session.undo(),
            }
        }
    }

    fn top_bar(&mut self, ui: &mut Ui) {
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            let shut = self.session.lock().is_locked();
            let armed = self.session.control().rig.engine.is_armed();
            let button = |text: &str, fill| {
                Button::new(
                    RichText::new(text)
                        .size(18.0)
                        .strong()
                        .color(Color32::WHITE),
                )
                .fill(fill)
                .min_size(Vec2::new(130.0, 40.0))
            };
            if ui
                .add(button("Blackout", RED))
                .on_hover_text("Leertaste oder Esc")
                .clicked()
            {
                self.session.control().rig.engine.blackout();
            }
            if !shut
                && ui
                    .add_enabled(!armed, button("Scharf schalten", GREEN))
                    .clicked()
            {
                self.session.control().rig.engine.arm();
            }
            ui.separator();
            if armed {
                ui.label(RichText::new("LASER AN").size(18.0).strong().color(RED));
            } else {
                ui.label(RichText::new("Laser aus").size(18.0));
            }
            ui.separator();
            if shut {
                ui.label(RichText::new("Gesperrt").size(18.0));
                return;
            }
            if self.session.show_mode() {
                self.leave_button(ui);
                self.lock_button(ui);
            } else {
                self.show_mode_button(ui);
                if ui.button("Rückgängig").clicked() {
                    self.session.undo();
                }
                if ui.button("Wiederholen").clicked() {
                    self.session.redo();
                }
                self.stem_button(ui);
                self.midi_button(ui);
                self.timecode_button(ui);
                self.library_menu(ui);
                self.assistant_button(ui);
                self.lock_button(ui);
            }
        });
        ui.add_space(4.0);
    }

    fn error_line(&mut self, ui: &mut Ui, error: &str) {
        ui.horizontal(|ui| {
            // First, so that it is always there to be clicked.
            if ui.button("Verstanden").clicked() {
                self.session.error = None;
            }
            let text = RichText::new(error).color(ui.visuals().error_fg_color);
            ui.add(egui::Label::new(text).wrap());
        });
    }

    fn library_menu(&mut self, ui: &mut Ui) {
        if self.session.is_saving_backup() || self.backup.0.is_open() {
            ui.weak("Backup läuft");
            return;
        }
        ui.menu_button("Library", |ui| {
            let hint = "Alle Songs mit Audio, Mixe, Formen, Interfaces und MIDI-Noten";
            let save = ui.button("Backup sichern").on_hover_text(hint);
            if save.clicked() {
                self.backup.1 = Question::SaveBackup;
                let name = format!("OpenLaser.{BACKUP_EXTENSION}");
                self.backup.0.save(Question::SaveBackup, &name);
            }
            let hint = "Ersetzt den ganzen Inhalt und schaltet die Laser dunkel. „Rückgängig“ holt den alten Stand zurück.";
            let open = ui.button("Backup einspielen").on_hover_text(hint);
            if open.clicked() {
                self.backup.1 = Question::OpenBackup;
                self.backup.0.open(Question::OpenBackup);
            }
        });
    }

    fn shapes(&mut self, ui: &mut Ui) {
        ui.heading("Formen");
        let mut shapes: Vec<_> = self.session.project().shapes.values().cloned().collect();
        shapes.sort_by(|a, b| a.name.cmp(&b.name));
        let (mut remove, mut add) = (None, None);
        let takes_cues = self.takes_cues();
        for shape in shapes {
            let id = shape.id;
            let on = self.session.is_live(id);
            let response = ui
                .horizontal(|ui| {
                    let (rect, picture) =
                        ui.allocate_exact_size(Vec2::splat(44.0), Sense::click_and_drag());
                    preview::thumbnail(ui.painter(), rect, &shape);
                    let button = Button::new(&shape.name)
                        .selected(on)
                        .truncate()
                        .sense(Sense::click_and_drag());
                    picture | ui.add_sized(ui.available_size(), button)
                })
                .inner;
            if response.clicked() {
                self.session.toggle_live(id);
            }
            response.dnd_set_drag_payload(id);
            response.context_menu(|ui| {
                let cue = Button::new("Als Cue an der Wiedergabestelle einsetzen");
                if ui.add_enabled(takes_cues, cue).clicked() {
                    add = Some(id);
                }
                if ui.button("Form löschen").clicked() {
                    remove = Some(id);
                }
            });
        }
        if let Some(id) = add {
            self.add_cue_at_playhead(id);
        }
        if let Some(id) = remove {
            self.session.execute(Command::RemoveShape(id));
        }
        ui.weak("Ziehen: in die Timeline. Rechtsklick: mehr.");
        if ui
            .add_enabled(self.drawing.is_none(), Button::new("+ Form zeichnen"))
            .clicked()
        {
            self.drawing = Some(Drawing::new(self.session.free_shape_name()));
        }
        ui.add_space(12.0);
        ui.heading("Effekte");
        let mut look = self.session.look();
        ui.checkbox(&mut look.rotate, "Drehen");
        ui.checkbox(&mut look.pulse, "Pulsieren");
        ui.checkbox(&mut look.strobe, "Strobe");
        ui.horizontal(|ui| {
            let label = ui.label("Tempo");
            ui.add(
                DragValue::new(&mut look.bpm)
                    .range(20.0..=400.0)
                    .speed(0.5)
                    .suffix(" bpm"),
            )
            .labelled_by(label.id);
        });
        if look != self.session.look() {
            self.session.set_look(look);
        }
    }

    fn draw_panel(&mut self, ui: &mut Ui) {
        let Some(drawing) = &mut self.drawing else {
            return;
        };
        let mut changed = false;
        let (mut save, mut close) = (false, false);
        ui.add_space(6.0);
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(250.0);
                ui.heading("Form zeichnen");
                ui.horizontal(|ui| {
                    let label = ui.label("Titel");
                    ui.text_edit_singleline(&mut drawing.name)
                        .labelled_by(label.id);
                });
                ui.horizontal(|ui| {
                    let label = ui.label("Farbe");
                    ui.color_edit_button_rgb(&mut drawing.color)
                        .labelled_by(label.id);
                });
                let mut smoothing = drawing.smoothing();
                ui.add(
                    Slider::new(&mut smoothing.tolerance, 0.004..=0.06)
                        .show_value(false)
                        .text("Glättung"),
                );
                let mut join = smoothing.close_within.is_some();
                if ui.checkbox(&mut join, "Offene Enden verbinden").changed() {
                    let default = StrokeSmoothing::default().close_within;
                    smoothing.close_within = default.filter(|_| join);
                }
                if smoothing != drawing.smoothing() {
                    drawing.set_smoothing(smoothing);
                    changed = true;
                }
                changed |= ui
                    .checkbox(&mut drawing.live, "Beim Zeichnen auf den Lasern zeigen")
                    .changed();
                ui.add_space(6.0);
                ui.add_enabled_ui(!drawing.is_empty(), |ui| {
                    ui.horizontal(|ui| {
                        if ui.button("Letzten Strich löschen").clicked() {
                            drawing.undo_stroke();
                            changed = true;
                        }
                        if ui.button("Leeren").clicked() {
                            drawing.clear();
                            changed = true;
                        }
                    });
                });
                ui.horizontal(|ui| {
                    let ready = !drawing.is_empty() && !drawing.name.trim().is_empty();
                    save = ui
                        .add_enabled(ready, Button::new("Form speichern"))
                        .clicked();
                    close = ui.button("Schließen").clicked();
                });
                ui.weak("Ziehen malt eine Linie, ein Klick setzt einen einzelnen Strahl.");
                if drawing.is_full() {
                    ui.weak("Mehr Striche passen nicht in eine Form.");
                }
            });
            changed |= drawing.canvas(ui);
        });
        if save && let Some(shape) = drawing.shape() {
            let (id, live) = (shape.id, drawing.live);
            self.session.execute(Command::PutShape(shape));
            close = self.session.error.is_none();
            if close && live {
                // What is on the lasers stays there, now as a saved shape.
                self.session.toggle_live(id);
            }
        }
        if close {
            self.drawing = None;
        }
        if changed || close {
            self.show_drawing_live();
        }
    }

    pub(crate) fn show_drawing_live(&mut self) {
        let shape = self
            .drawing
            .as_ref()
            .filter(|d| d.live && !d.name.trim().is_empty())
            .and_then(Drawing::shape);
        self.session.show_drawing(shape);
    }

    /// All interfaces in the order they are shown.
    pub(crate) fn interfaces(&self) -> Vec<(InterfaceId, String)> {
        let all = self.session.project().interfaces.values();
        let mut list: Vec<_> = all.map(|i| (i.id, i.name.clone())).collect();
        list.sort_by_cached_key(|(id, name)| (name.to_lowercase(), *id));
        list
    }

    fn previews(&mut self, ui: &mut Ui) {
        let mut ids: Vec<_> = self.interfaces().into_iter().map(|(id, _)| id).collect();
        if self.draws_zones() {
            // As large as possible.
            ids.retain(|id| Some(*id) == self.selected);
            self.zone_drawing_line(ui);
        }
        if ids.is_empty() {
            ui.centered_and_justified(|ui| ui.label("Noch kein Interface angelegt."));
            return;
        }
        let (side, columns) = tile_layout(ui.available_size(), ids.len());
        ScrollArea::vertical().show(ui, |ui| {
            for row in ids.chunks(columns) {
                ui.horizontal(|ui| {
                    for id in row {
                        self.preview_tile(ui, *id, side);
                    }
                });
            }
        });
    }

    fn preview_tile(&mut self, ui: &mut Ui, id: InterfaceId, side: f32) {
        let Some(config) = self.session.interface(id).cloned() else {
            return;
        };
        let stats = self.session.control().rig.engine.stats(id);
        let connected = stats.is_some_and(|s| s.connected);
        let state = if stats.is_none() {
            preview::State::Unavailable("Treiber nicht gestartet")
        } else if !connected {
            preview::State::Unavailable("Keine Verbindung")
        } else if !self.session.control().rig.engine.is_armed() {
            preview::State::Blackout
        } else {
            preview::State::Live
        };
        let draws = self.draws_zones();
        let shows = self.shows_flat_zones();
        let sense = if draws {
            Sense::click_and_drag()
        } else {
            Sense::click()
        };
        ui.vertical(|ui| {
            ui.set_width(side);
            let title = format!("{}  ({:+.0} ms)", config.name, config.sync_offset_ms);
            ui.label(RichText::new(title).strong());
            let (rect, response) = ui.allocate_exact_size(Vec2::splat(side), sense);
            let mut control = self.session.control();
            let points = if connected {
                control.rig.engine.preview(id)
            } else {
                &[]
            };
            let selected = self.selected == Some(id);
            preview::draw(
                ui.painter(),
                rect,
                points,
                if shows { &config.safety.zones } else { &[] },
                self.session.blocked(id).filter(|_| shows),
                selected,
                state,
            );
            drop(control);
            if draws {
                self.draw_zones(ui, &response, config);
            } else if response.clicked() {
                self.selected = Some(id);
            }
        });
    }

    fn settings(&mut self, ui: &mut Ui) {
        if self.space.open {
            self.laser_settings(ui);
            ui.separator();
            self.zone_settings(ui);
            ui.separator();
        }
        ui.horizontal(|ui| {
            ui.heading("Interface");
            if ui.button("+ Neues Interface").clicked() {
                self.selected = Some(self.session.add_interface());
            }
        });
        let interfaces = self.interfaces();
        if !interfaces.iter().any(|(id, _)| Some(*id) == self.selected) {
            self.selected = interfaces.first().map(|(id, _)| *id);
        }
        ui.horizontal_wrapped(|ui| {
            for (id, name) in interfaces {
                ui.selectable_value(&mut self.selected, Some(id), name);
            }
        });
        let Some(id) = self.selected else { return };
        let Some(before) = self.session.interface(id).cloned() else {
            return;
        };
        ui.separator();

        // Each interface has its own widget ids, so that focus and drags never
        // carry over to another one.
        let mut config = before.clone();
        let drew = self.draws_zones();
        let mut draw = drew;
        ui.push_id(id, |ui| self.interface_form(ui, &mut config, &mut draw));
        if draw != drew {
            self.zone_drawing.on = draw;
            if draw {
                // There the pictures are flat.
                self.space.open = false;
            }
        }
        if config != before {
            self.session.edit_interface(config);
        }

        ui.separator();
        self.status(ui, id);
        ui.add_space(8.0);
        if ui.button("Interface entfernen").clicked() {
            self.session.execute(Command::RemoveInterface(id));
        }
    }

    fn interface_form(&self, ui: &mut Ui, config: &mut InterfaceConfig, draw: &mut bool) {
        ui.horizontal(|ui| {
            let label = ui.label("Name");
            ui.text_edit_singleline(&mut config.name)
                .labelled_by(label.id);
        });
        ComboBox::from_label("Treiber")
            .selected_text(driver_name(&config.driver.id))
            .show_ui(ui, |ui| {
                for id in self.session.drivers.ids() {
                    ui.selectable_value(&mut config.driver.id, id.to_owned(), driver_name(id));
                }
            });

        ui.add_space(8.0);
        ui.strong("Synchronisation");
        ui.horizontal(|ui| {
            ui.add(
                Slider::new(
                    &mut config.sync_offset_ms,
                    -MAX_SYNC_OFFSET_MS..=MAX_SYNC_OFFSET_MS,
                )
                .step_by(1.0)
                .suffix(" ms")
                .text("Sync-Offset"),
            );
            if ui.button("0").on_hover_text("Zurücksetzen").clicked() {
                config.sync_offset_ms = 0.0;
            }
        });
        ui.weak("Plus: Laser kommt später. Minus: früher, nur bei Timecode-Cues.");

        ui.add_space(8.0);
        ui.strong("Ausrichtung");
        let correction = &mut config.correction;
        ui.add(Slider::new(&mut correction.scale_x, -1.0..=1.0).text("Breite"));
        ui.add(Slider::new(&mut correction.scale_y, -1.0..=1.0).text("Höhe"));
        ui.add(Slider::new(&mut correction.offset.x, -1.0..=1.0).text("Links / rechts"));
        ui.add(Slider::new(&mut correction.offset.y, -1.0..=1.0).text("Unten / oben"));
        let mut degrees = correction.rotation_turns * 360.0;
        if ui
            .add(
                Slider::new(&mut degrees, -180.0..=180.0)
                    .suffix("°")
                    .text("Drehung"),
            )
            .changed()
        {
            correction.rotation_turns = degrees / 360.0;
        }
        ui.weak("Negative Breite oder Höhe spiegelt das Bild.");

        ui.add_space(8.0);
        ui.strong("Scanner");
        ui.add(
            Slider::new(
                &mut config.scanner.color_delay_us,
                0.0..=ScannerProfile::MAX_COLOR_DELAY_US,
            )
            .step_by(10.0)
            .suffix(" µs")
            .text("Farbverzögerung"),
        );
        ui.weak("Höher stellen, wenn Linien zu früh beginnen und Enden fehlen.");

        ui.add_space(8.0);
        ui.strong("Sicherheit");
        percent(ui, &mut config.safety.max_intensity, "Max. Helligkeit");
        percent(ui, &mut config.safety.max_spot_exposure, "Max. pro Punkt");
        let mut remove = None;
        for (i, zone) in config.safety.zones.iter_mut().enumerate() {
            ui.push_id(i, |ui| {
                ui.group(|ui| {
                    ui.horizontal(|ui| {
                        let label = ui.label("Zone");
                        ui.add(egui::TextEdit::singleline(&mut zone.name).desired_width(130.0))
                            .labelled_by(label.id);
                        if ui.button("Zone löschen").clicked() {
                            remove = Some(i);
                        }
                    });
                    zone_bounds(ui, zone);
                    percent(ui, &mut zone.max_intensity, "Helligkeit darin");
                });
            });
        }
        if let Some(i) = remove {
            config.safety.zones.remove(i);
        }
        ui.horizontal(|ui| {
            if ui.button("+ Sperrzone").clicked() {
                let outline = rectangle(-1.0, 1.0, -1.0, -0.4);
                config
                    .safety
                    .zones
                    .push(new_zone(&config.safety.zones, outline));
            }
            ui.toggle_value(draw, "Zonen im Bild zeichnen");
        });
        if !self.shows_flat_zones() && !config.safety.zones.is_empty() {
            ui.weak("Die Zonen sind im Bild ausgeblendet, aber weiter gesperrt.");
        }
        ui.weak(
            "Diese Zonen gelten nur für dieses Interface. Zonen im Raum gibt es in der 3D-Ansicht.",
        );
    }

    fn status(&self, ui: &mut Ui, id: InterfaceId) {
        let stats = self.session.control().rig.engine.stats(id);
        let Some(stats) = stats else {
            ui.colored_label(ui.visuals().error_fg_color, "Treiber nicht gestartet");
            return;
        };
        if stats.connected {
            ui.label("Verbunden");
        } else {
            ui.colored_label(
                ui.visuals().error_fg_color,
                "Keine Verbindung, neuer Versuch läuft",
            );
        }
        ui.weak(format!(
            "Aussetzer: {} · Verbindungsfehler: {}",
            stats.underruns, stats.connection_errors
        ));
        ui.weak(format!(
            "Vom Safety-Guard gesperrte Bilder: {} · Gekürzte Bilder: {}",
            stats.safety_faults, stats.simplified_frames
        ));
        if stats.connected && !stats.realtime_priority {
            ui.weak("Das Betriebssystem erlaubt keine erhöhte Priorität.");
        }
    }
}

impl eframe::App for App {
    /// Called before every `ui`, and also without it while the window is hidden.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.work(ctx);
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        self.show(ui);
    }
}

fn driver_name(id: &str) -> &str {
    match id {
        "simulated" => "Simulation",
        other => other,
    }
}

fn percent(ui: &mut Ui, value: &mut f32, label: &str) {
    let mut shown = *value * 100.0;
    if ui
        .add(
            Slider::new(&mut shown, 0.0..=100.0)
                .step_by(1.0)
                .suffix(" %")
                .text(label),
        )
        .changed()
    {
        *value = shown / 100.0;
    }
}

/// Completely dark, until somebody sets it otherwise.
pub(crate) fn new_zone(zones: &[SafetyZone], outline: Vec<Point>) -> SafetyZone {
    let mut names = (1..).map(|n| format!("Zone {n}"));
    let free = names.find(|name| !zones.iter().any(|z| z.name == *name));
    SafetyZone {
        name: free.expect("an unused number always exists"),
        outline,
        max_intensity: 0.0,
        margin: 0.02,
    }
}

pub(crate) fn rectangle(left: f32, right: f32, bottom: f32, top: f32) -> Vec<Point> {
    vec![
        Point::new(left, bottom),
        Point::new(right, bottom),
        Point::new(right, top),
        Point::new(left, top),
    ]
}

/// Zones drawn as anything but an upright rectangle keep their outline.
fn zone_bounds(ui: &mut Ui, zone: &mut SafetyZone) {
    let [a, _, c, _] = zone.outline[..] else {
        return;
    };
    if zone.outline != rectangle(a.x, c.x, a.y, c.y) {
        return;
    }
    let (mut left, mut bottom, mut right, mut top) = (a.x, a.y, c.x, c.y);
    let mut changed = false;
    egui::Grid::new("bounds").show(ui, |ui| {
        let mut field = |ui: &mut Ui, label: &str, value: &mut f32, min: f32, max: f32| {
            let label = ui.label(label);
            let drag = DragValue::new(value).range(min..=max).speed(0.01);
            changed |= ui.add(drag).labelled_by(label.id).changed();
        };
        field(ui, "Links", &mut left, -1.0, right);
        field(ui, "Rechts", &mut right, left, 1.0);
        ui.end_row();
        field(ui, "Unten", &mut bottom, -1.0, top);
        field(ui, "Oben", &mut top, bottom, 1.0);
    });
    if changed {
        zone.outline = rectangle(left, right, bottom, top);
    }
}

/// Largest square tiles that fit without scrolling, down to a usable minimum.
fn tile_layout(space: Vec2, count: usize) -> (f32, usize) {
    const TITLE: f32 = 28.0;
    const GAP: f32 = 12.0;
    let side = |columns: usize| {
        let rows = count.div_ceil(columns);
        let width = space.x / columns as f32 - GAP;
        let height = space.y / rows as f32 - TITLE - GAP;
        width.min(height)
    };
    let columns = (1..=count)
        .max_by(|a, b| side(*a).total_cmp(&side(*b)))
        .unwrap_or(1);
    (side(columns).max(140.0), columns)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::thread::sleep;
    use std::time::Instant;

    use egui_kittest::{Harness, kittest::Queryable};

    use super::*;
    use crate::login::Login;

    impl App {
        /// One turn of a visible window, in the order of eframe.
        pub(crate) fn frame(&mut self, ui: &mut Ui) {
            self.work(ui.ctx());
            self.show(ui);
        }
    }

    pub(crate) fn harness() -> Harness<'static, App> {
        Harness::builder()
            .with_size(Vec2::new(1280.0, 800.0))
            .build_ui_state(
                |ui, app: &mut App| app.frame(ui),
                App::new(Session::unsaved("Test.")),
            )
    }

    pub(crate) fn click(h: &mut Harness<'_, App>, label: &str) {
        h.get_by_label(label).click();
        h.run_steps(3);
    }

    /// Which interfaces shine, once everything done so far has reached them.
    pub(crate) fn lit(h: &mut Harness<'_, App>) -> Vec<bool> {
        let session = &mut h.state_mut().session;
        let ids: Vec<_> = session.project().interfaces.keys().copied().collect();
        ids.iter().map(|id| is_lit(session, *id)).collect()
    }

    fn is_lit(session: &Session, id: InterfaceId) -> bool {
        // Frames that nobody has fetched yet may be older than the last change.
        const FRAMES: u64 = 6;
        let start = Instant::now();
        let mut first = None;
        loop {
            let mut control = session.control();
            let engine = &mut control.rig.engine;
            // Without this the preview would show what is not really there.
            let armed = engine.is_armed();
            let lit = engine.preview(id).iter().any(|p| p.color.is_lit());
            let frames = engine.stats(id).unwrap().frames;
            if frames >= *first.get_or_insert(frames) + FRAMES {
                return armed && lit;
            }
            drop(control);
            assert!(start.elapsed() < Duration::from_secs(20), "no frames");
            sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn two_interfaces_show_a_shape_once_armed() {
        let mut h = harness();
        click(&mut h, "+ Neues Interface");
        click(&mut h, "Tunnel");
        assert_eq!(lit(&mut h), [false, false]);
        click(&mut h, "Scharf schalten");
        assert_eq!(lit(&mut h), [true, true]);
        click(&mut h, "Tunnel");
        assert_eq!(lit(&mut h), [false, false]);
    }

    #[test]
    fn long_errors_and_small_windows_leave_every_button_in_reach() {
        let mut h = harness();
        h.set_size(Vec2::new(900.0, 560.0));
        h.state_mut().session.error = Some("Ein langer Fehler. ".repeat(20));
        h.run_steps(3);
        for label in ["Verstanden", "KI-Zugang", "Library", "Sperre"] {
            let place = h.get_by_label(label).rect();
            assert!(place.right() <= 900.0, "{label}: {place}");
        }
        // Nobody but the user gets to read it or to close it.
        let (login, _) = Login::new("Erika", "geheim").unwrap();
        let session = &mut h.state_mut().session;
        session.with_lock(|lock| {
            lock.set_login(Some(login));
            lock.lock();
        });
        h.run_steps(3);
        assert!(h.query_by_label("Verstanden").is_none());
        let session = &mut h.state_mut().session;
        session.with_lock(|lock| lock.unlock("Erika".into()));
        h.run_steps(3);
        click(&mut h, "Verstanden");
        assert_eq!(h.state().session.error, None);
    }

    #[test]
    fn space_and_escape_only_ever_darken() {
        for key in [Key::Space, Key::Escape] {
            let mut h = harness();
            click(&mut h, "Scharf schalten");
            assert!(h.state().session.control().rig.engine.is_armed());
            h.key_press(key);
            h.run_steps(2);
            assert!(!h.state().session.control().rig.engine.is_armed());
            // Even with the arming button focused.
            h.get_by_label("Scharf schalten").focus();
            h.run_steps(2);
            h.key_press(key);
            h.run_steps(2);
            assert!(!h.state().session.control().rig.engine.is_armed());
        }
    }

    #[test]
    fn keyboard_undo_and_redo() {
        let mut h = harness();
        click(&mut h, "+ Neues Interface");
        let count = |h: &Harness<'_, App>| h.state().session.project().interfaces.len();
        assert_eq!(count(&h), 2);
        h.key_press_modifiers(Modifiers::COMMAND, Key::Z);
        h.run_steps(2);
        assert_eq!(count(&h), 1);
        h.key_press_modifiers(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z);
        h.run_steps(2);
        assert_eq!(count(&h), 2);
    }

    #[test]
    fn typing_a_name_with_a_space_does_not_black_out() {
        let mut h = harness();
        click(&mut h, "Scharf schalten");
        h.get_by_label("Name").focus();
        h.run_steps(2);
        h.key_press(Key::Space);
        h.get_by_label("Name").type_text(" links");
        h.run_steps(2);
        assert!(h.state().session.control().rig.engine.is_armed());
        let names: Vec<_> = h.state().session.project().interfaces.values().collect();
        assert_eq!(names.len(), 1);
        let id = names[0].id;
        assert!(
            h.state()
                .session
                .interface(id)
                .unwrap()
                .name
                .contains("links")
        );
    }

    /// Draws a circle somewhere on the canvas.
    fn draw_circle(h: &mut Harness<'_, App>, radius: f32) {
        // The canvas starts right of the controls, level with the heading.
        let heading = h.get_by_label("Form zeichnen").rect();
        let center = heading.left_top() + Vec2::new(270.0 + 200.0, 200.0);
        let at = |i: usize| {
            let angle = i as f32 / 40.0 * std::f32::consts::TAU;
            center + radius * Vec2::angled(angle)
        };
        h.drag_at(at(0));
        h.step();
        for i in 1..=40 {
            h.hover_at(at(i));
            h.step();
        }
        h.drop_at(at(40));
        h.run_steps(2);
    }

    #[test]
    fn drawn_shape_is_saved_and_reaches_the_lasers() {
        let mut h = harness();
        click(&mut h, "Scharf schalten");
        click(&mut h, "+ Form zeichnen");
        draw_circle(&mut h, 120.0);
        assert_eq!(lit(&mut h), [false], "only when asked for");
        click(&mut h, "Beim Zeichnen auf den Lasern zeigen");
        assert_eq!(lit(&mut h), [true]);

        // A second stroke, taken back with the keyboard; the first one stays.
        draw_circle(&mut h, 60.0);
        h.key_press_modifiers(Modifiers::COMMAND, Key::Z);
        h.run_steps(2);
        click(&mut h, "Form speichern");
        assert_eq!(lit(&mut h), [true], "stays on, now as a saved shape");

        let shapes = &h.state().session.project().shapes;
        let shape = shapes.values().find(|s| s.name == "Zeichnung 1").unwrap();
        assert_eq!(shape.paths.len(), 1);
        assert!(matches!(
            shape.paths[0].geometry,
            core_model::Geometry::Polygon { .. }
        ));
        click(&mut h, "Zeichnung 1");
        assert_eq!(lit(&mut h), [false], "and can be switched off");
    }

    #[test]
    fn tiles_fill_the_space() {
        assert_eq!(tile_layout(Vec2::new(800.0, 400.0), 2).1, 2);
        assert_eq!(tile_layout(Vec2::new(400.0, 800.0), 2).1, 1);
        assert_eq!(tile_layout(Vec2::new(800.0, 800.0), 4).1, 2);
        assert_eq!(tile_layout(Vec2::new(100.0, 100.0), 9).0, 140.0);
    }

    /// A minimised window or a locked screen: eframe calls `logic` only, and only
    /// as long as it keeps asking for the next call.
    #[test]
    fn assistants_are_answered_while_nothing_is_drawn() {
        let dir = tempfile::tempdir().unwrap();
        let library = dir.path().join("library.sqlite");
        let mut app = App::new(Session::open(&library));
        app.session.execute(Command::AllowAssistant(true));
        app.session.poll();
        let file = crate::assistant::address_file(&library);
        let asking = std::thread::spawn(move || {
            mcp_server::ask(&file, "list_shapes", serde_json::Value::Null)
        });
        let ctx = egui::Context::default();
        let wakeups = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        ctx.set_request_repaint_callback({
            let wakeups = wakeups.clone();
            move |_| {
                wakeups.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        });
        let start = Instant::now();
        let mut calls = 0;
        while !asking.is_finished() {
            assert!(start.elapsed() < Duration::from_secs(20));
            let _ = ctx.run_logic(&egui::RawInput::default(), |ctx| app.work(ctx));
            calls += 1;
            assert!(wakeups.load(std::sync::atomic::Ordering::Relaxed) >= calls);
            sleep(Duration::from_millis(1));
        }
        assert!(asking.join().unwrap().is_ok());
    }

    /// Writes a picture of the window, for looking at rather than for comparing:
    /// `OPENLASER_SCREENSHOT=out/app.png cargo test -p app-ui -- --ignored`
    #[test]
    #[ignore = "needs a graphics driver"]
    fn screenshot() {
        let path = std::env::var("OPENLASER_SCREENSHOT").expect("OPENLASER_SCREENSHOT is set");
        let dir = tempfile::tempdir().unwrap();
        let app = App::new(Session::open(&dir.path().join("library.sqlite")));
        let mut h = Harness::builder()
            .with_size(Vec2::new(1280.0, 800.0))
            .wgpu()
            .build_ui_state(|ui, app: &mut App| app.frame(ui), app);
        click(&mut h, "+ Neues Interface");
        let second = h.state().interfaces()[1].0;
        let session = &mut h.state_mut().session;
        let mut config = session.interface(second).unwrap().clone();
        config.sync_offset_ms = 120.0;
        config.safety.zones.push(SafetyZone {
            name: "Publikum".into(),
            outline: rectangle(-1.0, 1.0, -1.0, -0.4),
            max_intensity: 0.0,
            margin: 0.02,
        });
        session.edit_interface(config);
        for label in ["Tunnel", "Quadrat", "Drehen", "Scharf schalten"] {
            click(&mut h, label);
        }
        click(&mut h, "+ Form zeichnen");
        draw_circle(&mut h, 150.0);
        draw_circle(&mut h, 60.0);
        click(&mut h, "Beim Zeichnen auf den Lasern zeigen");
        // Previews only keep a few frames, so they have to be read all the time.
        for _ in 0..40 {
            sleep(Duration::from_millis(16));
            h.step();
        }
        h.render().unwrap().save(path).unwrap();
    }
}
