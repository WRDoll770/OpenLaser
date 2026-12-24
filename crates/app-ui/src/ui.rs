use std::time::Duration;

use core_model::{
    Command, InterfaceConfig, InterfaceId, MAX_SYNC_OFFSET_MS, Point, SafetyZone, ScannerProfile,
};
use eframe::egui::{
    self, Button, Color32, ComboBox, DragValue, Event, Key, Modifiers, Panel, RichText, ScrollArea,
    Sense, Slider, Ui, Vec2,
};

use crate::preview;
use crate::session::Session;

const RED: Color32 = Color32::from_rgb(200, 40, 40);
const GREEN: Color32 = Color32::from_rgb(40, 140, 70);

pub struct App {
    pub session: Session,
    selected: Option<InterfaceId>,
}

impl App {
    pub fn new(session: Session) -> Self {
        let selected = session.project().interfaces.keys().next().copied();
        Self { session, selected }
    }

    pub fn show(&mut self, ui: &mut Ui) {
        self.keyboard(ui);
        Panel::top("top").show(ui, |ui| self.top_bar(ui));
        if let Some(problem) = self.session.save_problem() {
            let text = format!("Änderungen werden nicht gespeichert. {problem}");
            Panel::top("unsaved").show(ui, |ui| {
                ui.colored_label(ui.visuals().warn_fg_color, text);
            });
        }
        Panel::left("shapes")
            .default_size(190.0)
            .show(ui, |ui| self.shapes(ui));
        Panel::right("settings").default_size(330.0).show(ui, |ui| {
            ScrollArea::vertical().show(ui, |ui| self.settings(ui));
        });
        egui::CentralPanel::default().show(ui, |ui| self.previews(ui));

        // An edit ends when mouse and keyboard let go of the control.
        let ctx = ui.ctx();
        if !ctx.input(|i| i.pointer.any_down()) && !ctx.text_edit_focused() {
            self.session.commit_draft();
        }
        ctx.request_repaint_after(Duration::from_millis(16));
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
            self.session.engine.blackout();
        }
        if typing {
            return;
        }
        // Redo first: the plain shortcut would also match with Shift held.
        let redo = ctx.input_mut(|i| {
            i.consume_key(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z)
                || i.consume_key(Modifiers::COMMAND, Key::Y)
        });
        if redo {
            self.session.redo();
        } else if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Z)) {
            self.session.undo();
        }
    }

    fn top_bar(&mut self, ui: &mut Ui) {
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            let armed = self.session.engine.is_armed();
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
                self.session.engine.blackout();
            }
            if ui
                .add_enabled(!armed, button("Scharf schalten", GREEN))
                .clicked()
            {
                self.session.engine.arm();
            }
            ui.separator();
            if armed {
                ui.label(RichText::new("LASER AN").size(18.0).strong().color(RED));
            } else {
                ui.label(RichText::new("Laser aus").size(18.0));
            }
            ui.separator();
            if ui.button("Rückgängig").clicked() {
                self.session.undo();
            }
            if ui.button("Wiederholen").clicked() {
                self.session.redo();
            }
            if let Some(error) = self.session.error.clone() {
                ui.separator();
                ui.colored_label(ui.visuals().error_fg_color, error);
                if ui.button("Verstanden").clicked() {
                    self.session.error = None;
                }
            }
        });
        ui.add_space(4.0);
    }

    fn shapes(&mut self, ui: &mut Ui) {
        ui.heading("Formen");
        let mut shapes: Vec<_> = self
            .session
            .project()
            .shapes
            .values()
            .map(|s| (s.id, s.name.clone()))
            .collect();
        shapes.sort_by(|a, b| a.1.cmp(&b.1));
        for (id, name) in shapes {
            let on = self.session.is_live(id);
            let size = Vec2::new(ui.available_width(), 34.0);
            if ui.add_sized(size, Button::new(name).selected(on)).clicked() {
                self.session.toggle_live(id);
            }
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

    fn previews(&mut self, ui: &mut Ui) {
        let ids: Vec<_> = self.session.project().interfaces.keys().copied().collect();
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
        let stats = self.session.engine.stats(id);
        let connected = stats.is_some_and(|s| s.connected);
        let notice = if stats.is_none() {
            Some("Treiber nicht gestartet")
        } else if !connected {
            Some("Keine Verbindung")
        } else if !self.session.engine.is_armed() {
            Some("Blackout")
        } else {
            None
        };
        ui.vertical(|ui| {
            ui.set_width(side);
            let title = format!("{}  ({:+.0} ms)", config.name, config.sync_offset_ms);
            ui.label(RichText::new(title).strong());
            let (rect, response) = ui.allocate_exact_size(Vec2::splat(side), Sense::click());
            let points = if connected {
                self.session.engine.preview(id)
            } else {
                &[]
            };
            let selected = self.selected == Some(id);
            preview::draw(
                ui.painter(),
                rect,
                points,
                &config.safety.zones,
                selected,
                notice,
            );
            if response.clicked() {
                self.selected = Some(id);
            }
        });
    }

    fn settings(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.heading("Interface");
            if ui.button("+ Neues Interface").clicked() {
                self.selected = Some(self.session.add_interface());
            }
        });
        let interfaces: Vec<_> = self
            .session
            .project()
            .interfaces
            .values()
            .map(|i| (i.id, i.name.clone()))
            .collect();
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
        ui.push_id(id, |ui| self.interface_form(ui, &mut config));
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

    fn interface_form(&self, ui: &mut Ui, config: &mut InterfaceConfig) {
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
        if ui.button("+ Sperrzone").clicked() {
            config.safety.zones.push(SafetyZone {
                name: format!("Zone {}", config.safety.zones.len() + 1),
                outline: rectangle(-1.0, 1.0, -1.0, -0.4),
                max_intensity: 0.0,
                margin: 0.02,
            });
        }
    }

    fn status(&self, ui: &mut Ui, id: InterfaceId) {
        let Some(stats) = self.session.engine.stats(id) else {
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

fn rectangle(left: f32, right: f32, bottom: f32, top: f32) -> Vec<Point> {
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
mod tests {
    use std::thread::sleep;

    use egui_kittest::{Harness, kittest::Queryable};

    use super::*;

    fn harness() -> Harness<'static, App> {
        Harness::builder()
            .with_size(Vec2::new(1280.0, 800.0))
            .build_ui_state(
                |ui, app: &mut App| app.show(ui),
                App::new(Session::unsaved("Test.")),
            )
    }

    fn click(h: &mut Harness<'_, App>, label: &str) {
        h.get_by_label(label).click();
        h.run_steps(3);
    }

    fn lit(h: &mut Harness<'_, App>) -> Vec<bool> {
        sleep(Duration::from_millis(120));
        let session = &mut h.state_mut().session;
        let ids: Vec<_> = session.project().interfaces.keys().copied().collect();
        ids.iter()
            .map(|id| {
                let points = session.engine.preview(*id);
                points.iter().any(|p| p.color.is_lit())
            })
            .collect()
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
    fn space_and_escape_only_ever_darken() {
        for key in [Key::Space, Key::Escape] {
            let mut h = harness();
            click(&mut h, "Scharf schalten");
            assert!(h.state().session.engine.is_armed());
            h.key_press(key);
            h.run_steps(2);
            assert!(!h.state().session.engine.is_armed());
            // Even with the arming button focused.
            h.get_by_label("Scharf schalten").focus();
            h.run_steps(2);
            h.key_press(key);
            h.run_steps(2);
            assert!(!h.state().session.engine.is_armed());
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
        assert!(h.state().session.engine.is_armed());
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

    #[test]
    fn tiles_fill_the_space() {
        assert_eq!(tile_layout(Vec2::new(800.0, 400.0), 2).1, 2);
        assert_eq!(tile_layout(Vec2::new(400.0, 800.0), 2).1, 1);
        assert_eq!(tile_layout(Vec2::new(800.0, 800.0), 4).1, 2);
        assert_eq!(tile_layout(Vec2::new(100.0, 100.0), 9).0, 140.0);
    }

    /// Writes a picture of the window, for looking at rather than for comparing:
    /// `OPENLASER_SCREENSHOT=out/app.png cargo test -p app-ui -- --ignored`
    #[test]
    #[ignore = "needs a graphics driver"]
    fn screenshot() {
        let path = std::env::var("OPENLASER_SCREENSHOT").expect("OPENLASER_SCREENSHOT is set");
        let mut h = Harness::builder()
            .with_size(Vec2::new(1280.0, 800.0))
            .wgpu()
            .build_ui_state(
                |ui, app: &mut App| app.show(ui),
                App::new(Session::unsaved("Test.")),
            );
        click(&mut h, "+ Neues Interface");
        let session = &mut h.state_mut().session;
        let ids: Vec<_> = session.project().interfaces.keys().copied().collect();
        let mut config = session.interface(ids[1]).unwrap().clone();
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
        // Previews only keep a few frames, so they have to be read all the time.
        for _ in 0..40 {
            sleep(Duration::from_millis(16));
            h.step();
        }
        h.render().unwrap().save(path).unwrap();
    }
}
