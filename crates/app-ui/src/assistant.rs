//! Access for AI assistants: carries out their calls, and the window for it.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};

use core_model::{Command, ShowAction};
use eframe::egui::{self, TextEdit, Ui};
use mcp_server::{Call, Listener, Step, plan};
use serde_json::{Value, json};

use crate::session::Session;
use crate::stage::show_for;
use crate::ui::App;

/// Starts the program as a go-between for an assistant, without a window.
pub const ARGUMENT: &str = "--mcp";

/// Tells the go-between how to reach the app that has this library open.
pub fn address_file(library: &Path) -> PathBuf {
    library.with_extension("assistant.json")
}

/// What the assistant may do is decided by [`plan`] and [`Session::carry_out`].
#[derive(Default)]
pub struct Assistant {
    /// `None` without a library.
    file: Option<PathBuf>,
    listening: Option<(Listener, Receiver<Call>)>,
    /// Why it cannot be reached.
    problem: Option<String>,
    /// Name of the latest call, and whether it worked.
    last: Option<(String, bool)>,
    window: bool,
}

impl Assistant {
    pub fn new(library: &Path) -> Self {
        Self {
            file: Some(address_file(library)),
            ..Self::default()
        }
    }

    fn switch(&mut self, on: bool) {
        if !on {
            self.listening = None;
            self.problem = None;
        } else if self.listening.is_none() && self.problem.is_none() {
            let Some(file) = &self.file else {
                self.problem = Some("Das geht nur mit einer Library.".into());
                return;
            };
            let (sender, calls) = channel();
            match Listener::start(file, sender) {
                Ok(listener) => self.listening = Some((listener, calls)),
                Err(error) => self.problem = Some(error.to_string()),
            }
        }
    }
}

impl Session {
    pub(crate) fn poll_assistant(&mut self) {
        let on = self.project().assistant_access;
        self.assistant.switch(on);
        while let Some((_, calls)) = &self.assistant.listening
            && let Ok(call) = calls.try_recv()
        {
            let result = plan(self.project(), &call.tool, call.arguments);
            let result = result.and_then(|step| self.carry_out(step));
            self.assistant.last = Some((call.tool, result.is_ok()));
            // It may have given up waiting.
            let _ = call.answer.send(result);
        }
    }

    fn carry_out(&mut self, step: Step) -> Result<Value, String> {
        if self.show_mode() && !matches!(step, Step::Answer(_) | Step::Blackout) {
            return Err(
                "The app is in show mode. The user has locked everything but playback; \
                        only reading and blackout work until they leave it."
                    .into(),
            );
        }
        match step {
            Step::Answer(answer) => Ok(answer),
            Step::Edit(command, answer) => {
                self.commit_draft();
                self.try_run(command).map_err(|e| e.to_string())?;
                Ok(answer)
            }
            Step::Light {
                shape,
                effects,
                targets,
                seconds,
            } => {
                let action = ShowAction::HoldShape {
                    shape,
                    effects,
                    targets,
                };
                let mut control = self.control();
                show_for(&mut control, &action, seconds).map_err(|e| e.to_string())?;
                Ok(json!({"seconds": seconds, "lasers_armed": control.rig.engine.is_armed()}))
            }
            Step::Blackout => {
                self.control().rig.engine.blackout();
                Ok(json!({"lasers_armed": false}))
            }
            Step::Render {
                song,
                mix,
                tempo_map,
            } => {
                if self.mix_progress().is_some() {
                    return Err("another mix is being rendered, try again later".into());
                }
                let title = self.song_title(song).to_owned();
                self.render_mix(title, mix, tempo_map, Some(song));
                Ok(json!({"rendering": song}))
            }
        }
    }
}

impl App {
    pub(crate) fn assistant_button(&mut self, ui: &mut Ui) {
        let window = &mut self.session.assistant.window;
        if ui.selectable_label(*window, "KI-Zugang").clicked() {
            *window = !*window;
        }
    }

    /// The window never covers the blackout button, which ends at `top`.
    pub(crate) fn assistant_window(&mut self, ui: &Ui, top: f32) {
        let mut open = self.session.assistant.window;
        let mut area = ui.ctx().content_rect();
        area.min.y = top;
        egui::Window::new("Zugang für KI-Assistenten")
            .open(&mut open)
            .default_width(480.0)
            .default_pos([280.0, top + 30.0])
            .constrain_to(area)
            .show(ui.ctx(), |ui| self.assistant_settings(ui));
        self.session.assistant.window = open;
    }

    fn assistant_settings(&mut self, ui: &mut Ui) {
        let mut on = self.session.project().assistant_access;
        if ui
            .checkbox(&mut on, "KI-Assistenten auf diesem Computer erlauben")
            .changed()
        {
            self.session.execute(Command::AllowAssistant(on));
        }
        ui.label(
            "Ein Assistent wie Claude kann dann Songs und Cues lesen, Formen erstellen, Cues \
             setzen und Übergänge ändern. Alles lässt sich rückgängig machen. Laser scharf \
             schalten kann er nicht.",
        );
        if !on {
            return;
        }
        let assistant = &self.session.assistant;
        if let Some(problem) = &assistant.problem {
            ui.colored_label(ui.visuals().warn_fg_color, problem);
            return;
        }
        match &assistant.last {
            None => ui.weak("Bisher kein Zugriff."),
            Some((tool, true)) => ui.weak(format!("Letzter Zugriff: {tool}")),
            Some((tool, false)) => ui.weak(format!("Letzter Zugriff: {tool} (abgelehnt)")),
        };
        ui.separator();
        let program = std::env::current_exe().unwrap_or_default();
        let program = program.to_string_lossy();
        ui.strong("Claude Desktop");
        ui.label("Einstellungen, Entwickler, Konfiguration bearbeiten. Dort eintragen:");
        copyable(ui, &desktop_config(&program));
        ui.strong("Claude Code");
        ui.label("Im Terminal ausführen:");
        copyable(
            ui,
            &format!("claude mcp add openlaser -- \"{program}\" {ARGUMENT}"),
        );
    }
}

fn desktop_config(program: &str) -> String {
    let server = json!({"command": program, "args": [ARGUMENT]});
    let config = json!({"mcpServers": {"openlaser": server}});
    serde_json::to_string_pretty(&config).unwrap_or_default()
}

fn copyable(ui: &mut Ui, text: &str) {
    let mut shown = text;
    ui.add(
        TextEdit::multiline(&mut shown)
            .code_editor()
            .desired_rows(1)
            .desired_width(f32::INFINITY),
    );
    if ui.button("Kopieren").clicked() {
        ui.ctx().copy_text(text.to_owned());
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use show_control::Trigger;

    use super::*;

    /// Calls like the go-between does, while the app goes on.
    fn call(
        session: &mut Session,
        file: &Path,
        tool: &str,
        arguments: Value,
    ) -> Result<Value, String> {
        let asking = std::thread::spawn({
            let (file, tool) = (file.to_owned(), tool.to_owned());
            move || mcp_server::ask(&file, &tool, arguments)
        });
        let start = Instant::now();
        while !asking.is_finished() {
            assert!(start.elapsed() < Duration::from_secs(20));
            session.poll();
            std::thread::sleep(Duration::from_millis(1));
        }
        asking.join().unwrap()
    }

    #[test]
    fn assistant_edits_only_if_allowed_and_never_arms() {
        let dir = tempfile::tempdir().unwrap();
        let library = dir.path().join("library.sqlite");
        let file = address_file(&library);
        let mut session = Session::open(&library);
        assert!(call(&mut session, &file, "list_shapes", json!({})).is_err());
        assert!(!file.exists());

        session.execute(Command::AllowAssistant(true));
        session.poll();
        let shapes = call(&mut session, &file, "list_shapes", json!({})).unwrap();
        let shape = shapes["shapes"][0]["id"].clone();
        let shown = call(
            &mut session,
            &file,
            "trigger_live_shape",
            json!({"shape_id": shape, "seconds": 0.2}),
        );
        assert_eq!(shown.unwrap()["lasers_armed"], false);
        assert!(!session.control().rig.engine.is_armed());
        assert!(session.control().is_held(Trigger::Timed(1)));

        let line = json!({"color": {"r": 1, "g": 1, "b": 1}, "geometry":
            {"type": "polyline", "points": [{"x": 0, "y": 0}, {"x": 1, "y": 1}]}});
        let new = json!({"name": "Neu", "paths": [line]});
        call(&mut session, &file, "create_shape", new.clone()).unwrap();
        let named = |s: &Session| s.project().shapes.values().any(|s| s.name == "Neu");
        assert!(named(&session));
        session.undo();
        assert!(!named(&session));

        session.set_show_mode(true);
        let refused = call(&mut session, &file, "create_shape", new.clone());
        assert!(refused.unwrap_err().contains("show mode"));
        assert!(call(&mut session, &file, "list_shapes", json!({})).is_ok());
        session.control().rig.engine.arm();
        call(&mut session, &file, "blackout", json!({})).unwrap();
        assert!(!session.control().rig.engine.is_armed());
        assert_eq!(session.error, None);
        session.set_show_mode(false);

        session.execute(Command::AllowAssistant(false));
        session.poll();
        assert!(!file.exists());
        assert!(call(&mut session, &file, "create_shape", new).is_err());
        assert!(!named(&session));
    }
}
