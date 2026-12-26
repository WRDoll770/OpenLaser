//! Access for AI assistants: carries out their calls, and the window for it.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};

use core_model::{Command, ShowAction};
use eframe::egui::{self, TextEdit, Ui};
use mcp_server::{Call, Listener, Step, plan};
use serde_json::{Value, json};

use crate::audio_files;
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
            // Otherwise it would undo what the user is just changing there.
            if call.tool == "update_interface" && !self.lock().is_locked() && !self.show_mode() {
                self.commit_draft();
            }
            let result = plan(self.project(), &call.tool, call.arguments);
            let result = match result {
                // Neither the answer nor the error may tell anything.
                Ok(Step::Blackout) => self.carry_out(Step::Blackout),
                _ if self.lock().is_locked() => {
                    Err("The app is locked. Only blackout works until the user logs in.".into())
                }
                Ok(Step::FindFiles { query, folder }) if !self.show_mode() => {
                    let folder = folder.map(|f| audio_files::absolute(&f)).transpose();
                    match folder {
                        Ok(folder) => {
                            self.assistant.last = Some((call.tool, true));
                            self.find_files(query, folder, call.answer);
                            continue;
                        }
                        Err(reason) => Err(reason),
                    }
                }
                Ok(Step::Picture(order)) => {
                    self.assistant.last = Some((call.tool, true));
                    self.draw_scene(order, call.answer);
                    continue;
                }
                result => result.and_then(|step| self.carry_out(step)),
            };
            self.assistant.last = Some((call.tool, result.is_ok()));
            // It may have given up waiting.
            let _ = call.answer.send(result);
        }
    }

    /// Answers by itself, as soon as it has found them.
    fn find_files(
        &self,
        query: String,
        folder: Option<PathBuf>,
        answer: Sender<Result<Value, String>>,
    ) {
        let songs = self.project().songs.values();
        let known = songs.map(|s| audio_files::same_letters(&s.audio_file));
        let known: BTreeSet<_> = known.collect();
        let own = self.own_folders();
        std::thread::spawn(move || {
            let folders = folder.map_or_else(audio_files::usual_folders, |f| vec![f]);
            // It may have given up waiting.
            let _ = answer.send(Ok(audio_files::find(&folders, &query, &known, &own)));
        });
    }

    fn import_for_assistant(&mut self, files: &[String]) -> Result<Value, String> {
        let mut new = Vec::new();
        let mut known = Vec::new();
        for file in files {
            let path = audio_files::absolute(file)?;
            if !audio_files::is_song(&path) {
                return Err(format!("{file} is not an audio file, nothing was imported"));
            }
            let name = audio_files::same_letters(&path);
            let mut songs = self.project().songs.values();
            match songs.find(|s| audio_files::same_letters(&s.audio_file) == name) {
                Some(song) => known.push(json!({"file": file, "song_id": song.id})),
                None if new.contains(&path) || self.is_importing(&path) => {}
                None => new.push(path),
            }
        }
        let answer = json!({"importing": new, "already_in_library": known});
        self.import(new);
        Ok(answer)
    }

    fn carry_out(&mut self, step: Step) -> Result<Value, String> {
        if self.show_mode() && !matches!(step, Step::Answer(_) | Step::Blackout | Step::Progress) {
            return Err(
                "The app is in show mode. The user has locked everything but playback; \
                        only reading and blackout work until they leave it."
                    .into(),
            );
        }
        match step {
            Step::Answer(answer) => Ok(answer),
            Step::Edit(command, answer) => {
                // Where the lasers stand decides what is dark. While there is light
                // only somebody who can see it may change that.
                if moves_lasers(&command)
                    && !self.project().room_zones.is_empty()
                    && self.control().rig.engine.is_armed()
                {
                    return Err(
                        "The lasers are armed and there are zones in the room that no beam \
                                may cross. Lasers can only be moved while it is dark."
                            .into(),
                    );
                }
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
                self.no_mix_under_way()?;
                let title = self.song_title(song).to_owned();
                self.render_mix(title, mix, tempo_map, Some(song));
                Ok(json!({"rendering": song}))
            }
            Step::Arrange(order) => self.order_mix(order),
            Step::Import(files) => self.import_for_assistant(&files),
            Step::Progress => Ok(self.progress()),
            Step::FindFiles { .. } | Step::Picture(_) => {
                Err("this tool is answered elsewhere".into())
            }
        }
    }
}

fn moves_lasers(command: &Command) -> bool {
    match command {
        Command::PutLaser(_) | Command::RemoveLaser(_) => true,
        Command::Batch(commands) => commands.iter().any(moves_lasers),
        _ => false,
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
             setzen, Beatgrids ändern und Mixe erstellen und ändern. Er kann Interfaces anlegen, \
             Laser im Raum aufstellen und ausrichten und sich die 3D-Ansicht als Bild ansehen. \
             Er kann auch nach Audiodateien auf diesem \
             Computer suchen und sie importieren. Alles lässt sich rückgängig machen. Laser \
             scharf schalten kann er nicht.",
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
    use base64::Engine as _;
    use base64::prelude::BASE64_STANDARD;
    use std::time::{Duration, Instant};

    use show_control::Trigger;

    use super::*;
    use crate::login::Login;
    use crate::timeline::tests::write_clicks;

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

    #[test]
    fn assistant_cannot_move_lasers_past_a_zone_while_they_are_armed() {
        let dir = tempfile::tempdir().unwrap();
        let library = dir.path().join("library.sqlite");
        let file = address_file(&library);
        let mut session = Session::open(&library);
        session.execute(Command::AllowAssistant(true));
        session.poll();
        let place = json!({"lasers": [{"name": "A"}]});
        session.control().rig.engine.arm();
        call(&mut session, &file, "place_lasers", place.clone()).unwrap();
        let laser = *session.project().lasers.keys().next().unwrap();
        let zone = core_model::RoomZone::new("Publikum");
        session.execute(Command::PutRoomZone(zone));
        for (tool, arguments) in [
            ("place_lasers", place),
            ("place_laser", json!({"laser_id": laser, "tilt": 10})),
            ("remove_laser", json!({"laser_id": laser})),
        ] {
            let refused = call(&mut session, &file, tool, arguments.clone());
            assert!(refused.unwrap_err().contains("armed"), "{tool}");
        }
        assert!(session.control().rig.engine.is_armed(), "the show goes on");
        session.control().rig.engine.blackout();
        let remove = json!({"laser_id": laser});
        call(&mut session, &file, "remove_laser", remove).unwrap();
        assert!(session.project().lasers.is_empty());
    }

    #[test]
    fn locked_app_only_goes_dark_for_an_assistant() {
        let dir = tempfile::tempdir().unwrap();
        let library = dir.path().join("library.sqlite");
        let file = address_file(&library);
        let mut session = Session::open(&library);
        session.execute(Command::AllowAssistant(true));
        session.poll();
        let shapes = call(&mut session, &file, "list_shapes", json!({})).unwrap();
        let shape = shapes["shapes"][0]["id"].clone();
        let (login, _) = Login::new("Erika", "geheim").unwrap();
        session.with_lock(|lock| {
            lock.set_login(Some(login));
            lock.lock();
        });
        session.control().rig.engine.arm();
        for (tool, arguments) in [
            ("list_shapes", json!({})),
            ("list_songs", json!({})),
            ("get_progress", json!({})),
            ("find_audio_files", json!({"query": ""})),
            (
                "trigger_live_shape",
                json!({"shape_id": shape, "seconds": 1}),
            ),
            ("no such tool", json!({})),
        ] {
            let error = call(&mut session, &file, tool, arguments).unwrap_err();
            assert!(error.contains("locked"), "{tool}: {error}");
        }
        call(&mut session, &file, "blackout", json!({})).unwrap();
        assert!(!session.control().rig.engine.is_armed());
        session.with_lock(|lock| lock.unlock("Erika".into()));
        assert!(call(&mut session, &file, "list_shapes", json!({})).is_ok());
    }

    fn finish(session: &mut Session, file: &Path) -> Value {
        let start = Instant::now();
        loop {
            let now = call(session, file, "get_progress", json!({})).unwrap();
            let analyzing = now["songs_being_analyzed"].as_array().unwrap();
            if now["failed"] != json!([])
                || now["mix"].is_null() && now["files_being_imported"] == 0 && analyzing.is_empty()
            {
                return now["failed"].clone();
            }
            assert!(start.elapsed() < Duration::from_secs(60), "{now}");
        }
    }

    #[test]
    fn assistant_finds_songs_and_makes_a_mix_of_them() {
        let dir = tempfile::tempdir().unwrap();
        let library = dir.path().join("library.sqlite");
        let file = address_file(&library);
        let music = dir.path().join("Musik");
        std::fs::create_dir(&music).unwrap();
        for name in ["A.wav", "B.wav"] {
            write_clicks(&music.join(name));
        }
        std::fs::write(music.join("kaputt.mp3"), "nothing").unwrap();
        let mut session = Session::open(&library);
        session.execute(Command::AllowAssistant(true));
        session.poll();
        let session = &mut session;

        let search = json!({"folder": music, "query": "wav"});
        let found = call(session, &file, "find_audio_files", search.clone()).unwrap();
        let files: Vec<_> = found["files"].as_array().unwrap().iter().collect();
        assert_eq!(files.len(), 2, "{found}");
        let paths: Vec<_> = files.iter().map(|f| f["path"].clone()).collect();
        let import = json!({"files": paths});
        call(session, &file, "import_songs", import.clone()).unwrap();
        // Asked twice at once, for example after an answer that took too long.
        let paths = import["files"].as_array().unwrap().iter();
        let paths = paths.map(|p| p.as_str().unwrap().to_owned());
        let twice: Vec<_> = paths.collect();
        session.import_for_assistant(&twice).unwrap();
        session.import_for_assistant(&twice).unwrap();
        assert_eq!(finish(session, &file), json!([]));
        assert_eq!(session.project().songs.len(), 2);
        assert_eq!(finish(session, &file), json!([]));
        let again = call(session, &file, "import_songs", import).unwrap();
        assert_eq!(again["importing"], json!([]));
        assert_eq!(again["already_in_library"].as_array().unwrap().len(), 2);
        let found = call(session, &file, "find_audio_files", search).unwrap();
        assert_eq!(found["files"][0]["in_library"], true);
        for wrong in ["A.wav", "/etc/passwd"] {
            let wrong = json!({"files": [wrong]});
            assert!(call(session, &file, "import_songs", wrong).is_err());
        }
        let broken = json!({"files": [music.join("kaputt.mp3")]});
        call(session, &file, "import_songs", broken).unwrap();
        let failed = finish(session, &file);
        assert!(failed[0].as_str().unwrap().contains("kaputt"), "{failed}");

        let id = |session: &Session, title: &str| {
            let mut songs = session.project().songs.values();
            songs.find(|s| s.title == title).unwrap().id
        };
        let (a, b) = (id(session, "A"), id(session, "B"));
        let new = json!({"title": "Abend", "songs": [
            {"song_id": a}, {"song_id": b, "overlap_beats": 4, "volume": 0.5}]});
        let made = call(session, &file, "create_mix", new.clone()).unwrap();
        assert_eq!(finish(session, &file), json!([]));
        let mix = id(session, "Abend");
        assert_eq!(made["song_id"], json!(mix));
        let recipe = |s: &Session| s.project().songs[&mix].mix.clone().unwrap().parts;
        let parts = recipe(session);
        assert_eq!((parts[1].overlap_beats, parts[1].volume), (4.0, 0.5));
        assert!(session.project().songs[&mix].audio_file.exists());

        // Everything open: the app chooses, also right after a start, when the
        // sound of the songs is not known yet.
        let auto = json!({"title": "Auto", "songs": [{"song_id": a}, {"song_id": b}]});
        call(session, &file, "create_mix", auto).unwrap();
        assert_eq!(finish(session, &file), json!([]));
        let auto = id(session, "Auto");
        let auto = session.project().songs[&auto].mix.clone().unwrap();
        assert!(auto.parts[1].overlap_beats > 0.0);

        // A song that is cut and doubled, with a piece of the other one over it.
        let over = |stems: Value| {
            let layer = json!({"song_id": b, "at_beat": 8, "from_beat": 4, "length_beats": 8,
                "stems": stems});
            json!({"title": "Schnitt", "songs": [
                {"song_id": a, "to_beat": 16, "layers": [layer]},
                {"song_id": a, "to_beat": 16, "overlap_beats": 0}]})
        };
        let error = call(session, &file, "create_mix", over(json!(["other"]))).unwrap_err();
        assert!(error.contains("stems"), "{error}");
        let all = json!(["drums", "bass", "vocals", "other"]);
        call(session, &file, "create_mix", over(all)).unwrap();
        finish(session, &file);
        let cut = session.project().songs[&id(session, "Schnitt")].clone();
        let parts = cut.mix.unwrap().parts;
        assert_eq!((parts.len(), parts[0].layers.len()), (2, 1));

        // What is done in the mix while it is rendered again is not lost.
        let shape = *session.project().shapes.keys().next().unwrap();
        let longer = json!({"song_id": mix, "transition": 1, "overlap_beats": 8});
        call(session, &file, "modify_transition", longer).unwrap();
        let cue = json!({"song_id": mix, "shape_id": shape, "start_beat": 4, "length_beats": 2});
        call(session, &file, "add_laser_cue", cue).unwrap();
        assert_eq!(finish(session, &file), json!([]));
        assert_eq!(recipe(session)[1].overlap_beats, 8.0);
        assert_eq!(session.project().songs[&mix].cues.len(), 1);
        let outside =
            json!({"song_id": mix, "shape_id": shape, "start_beat": 1e9, "length_beats": 1});
        let error = call(session, &file, "add_laser_cue", outside).unwrap_err();
        assert!(error.contains("outside"), "{error}");
        session.undo();
        session.undo();

        // The other way round, cut, and three songs.
        let edit = json!({"song_id": mix, "songs": [
            {"song_id": b, "to_beat": 24}, {"song_id": a}, {"song_id": b, "overlap_beats": 0}]});
        call(session, &file, "edit_mix", edit).unwrap();
        assert_eq!(finish(session, &file), json!([]));
        let parts = recipe(session);
        assert_eq!(parts.iter().map(|p| p.song).collect::<Vec<_>>(), [b, a, b]);
        assert_eq!(parts[0].from_beat + parts[0].length_beats, 24.0);
        session.undo();
        assert_eq!(recipe(session).len(), 2);

        for (songs, reason) in [
            (json!([{"song_id": a, "to_beat": 1000}]), "ends at beat"),
            (
                json!([{"song_id": a, "from_beat": 8, "to_beat": 8}]),
                "before",
            ),
            (
                json!([{"song_id": a}, {"song_id": b, "overlap_beats": 500}]),
                "longer",
            ),
        ] {
            let wrong = json!({"title": "x", "songs": songs});
            let error = call(session, &file, "create_mix", wrong).unwrap_err();
            assert!(error.contains(reason), "{error}");
        }
        session.set_show_mode(true);
        assert!(call(session, &file, "create_mix", new).is_err());
        assert!(call(session, &file, "get_progress", json!({})).is_ok());
    }

    /// `OPENLASER_SCENE=out cargo test -p app-ui assistant_builds` keeps the pictures.
    #[test]
    fn assistant_builds_a_scene_and_looks_at_it() {
        let dir = tempfile::tempdir().unwrap();
        let library = dir.path().join("library.sqlite");
        let file = address_file(&library);
        let mut session = Session::open(&library);
        session.execute(Command::AllowAssistant(true));
        session.poll();
        let session = &mut session;

        // Two fans from the upper corners that cross, and a tunnel in the middle.
        let fan = json!({"name": "Fächer 9", "paths": [{"color": {"r": 0, "g": 1, "b": 0},
            "geometry": {"type": "beam_fan", "count": 9,
                         "from": {"x": -1, "y": 0}, "to": {"x": 1, "y": 0}}}]});
        let ring = json!({"name": "Ring", "paths": [{"color": {"r": 0, "g": 0.2, "b": 1},
            "geometry": {"type": "circle", "center": {"x": 0, "y": 0}, "radius": 0.6}}]});
        let fan = call(session, &file, "create_shape", fan).unwrap()["shape_id"].clone();
        let ring = call(session, &file, "create_shape", ring).unwrap()["shape_id"].clone();
        let mut interface = |name: &str| {
            let new = call(session, &file, "add_interface", json!({"name": name}));
            new.unwrap()["interface"]["id"].clone()
        };
        let (sides, middle) = (interface("Seiten"), interface("Mitte"));
        let lasers = json!({"lasers": [
            {"name": "Oben links", "interface_id": sides, "power_w": 10, "spread": 40,
             "position": {"x": -8, "y": 6, "z": 0}, "aim_at": {"x": 4, "y": 3, "z": 14}},
            {"name": "Oben rechts", "interface_id": sides, "power_w": 10, "spread": 40,
             "position": {"x": 8, "y": 6, "z": 0}, "aim_at": {"x": -4, "y": 3, "z": 14}},
            {"name": "Mitte", "interface_id": middle, "power_w": 5,
             "position": {"x": 0, "y": 1, "z": -2}, "tilt": 20},
        ]});
        call(session, &file, "place_lasers", lasers).unwrap();

        let looks = json!([{"shape_id": fan, "interface_ids": [sides]},
                           {"shape_id": ring, "interface_ids": [middle]}]);
        let mut look = |name: &str, order: Value| {
            let mut answer = call(session, &file, "view_scene", order).unwrap();
            let png = answer.as_object_mut().unwrap().remove(mcp_server::PICTURE);
            let png = png.unwrap().as_str().unwrap().to_owned();
            let png = BASE64_STANDARD.decode(png).unwrap();
            if let Ok(folder) = std::env::var("OPENLASER_SCENE") {
                std::fs::write(Path::new(&folder).join(format!("{name}.png")), &png).unwrap();
            }
            let mut reader = png::Decoder::new(std::io::Cursor::new(png))
                .read_info()
                .unwrap();
            let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
            reader.next_frame(&mut pixels).unwrap();
            let sum = |i| {
                pixels
                    .iter()
                    .skip(i)
                    .step_by(3)
                    .map(|v| u64::from(*v))
                    .sum::<u64>()
            };
            (answer, [sum(0), sum(1), sum(2)])
        };
        let camera = json!({"position": {"x": 0, "y": 1.7, "z": 22},
                            "look_at": {"x": 0, "y": 5, "z": 0}, "field_of_view": 60});
        let (answer, [red, green, blue]) = look(
            "foto",
            json!({"camera": camera, "looks": looks, "labels": false}),
        );
        assert!(
            red < green && red < blue && green > 0,
            "{red} {green} {blue}"
        );
        let lasers = answer["lasers"].as_array().unwrap();
        assert!(lasers.iter().all(|l| l["lit"] == true));
        let x = |name: &str| {
            let laser = lasers.iter().find(|l| l["name"] == name).unwrap();
            laser["pixel"]["x"].as_f64().unwrap()
        };
        assert!(x("Oben links") < x("Mitte") && x("Mitte") < x("Oben rechts"));
        for view in ["angled", "audience", "side", "top", "sky"] {
            look(view, json!({"view": view, "looks": looks}));
        }
        let (_, dark) = look("dunkel", json!({"looks": [], "labels": false}));
        assert_eq!(dark, [0, 0, 0]);

        // Nothing of it was sent, and looking is allowed in show mode.
        assert!(!session.control().rig.engine.is_armed());
        session.set_show_mode(true);
        assert!(call(session, &file, "view_scene", json!({})).is_ok());
        assert!(call(session, &file, "add_interface", json!({})).is_err());
        session.set_show_mode(false);
        session.undo();
        assert!(session.project().lasers.is_empty(), "one undo step");
        assert_eq!(session.error, None);
    }

    #[test]
    fn assistant_keeps_what_the_user_is_changing_on_an_interface() {
        let dir = tempfile::tempdir().unwrap();
        let library = dir.path().join("library.sqlite");
        let file = address_file(&library);
        let mut session = Session::open(&library);
        session.execute(Command::AllowAssistant(true));
        session.poll();
        let mut config = session
            .project()
            .interfaces
            .values()
            .next()
            .unwrap()
            .clone();
        config.safety.max_intensity = 0.2;
        session.edit_interface(config.clone());
        let change = json!({"interface_id": config.id, "name": "Links"});
        call(&mut session, &file, "update_interface", change).unwrap();
        let after = session.interface(config.id).unwrap();
        assert_eq!((after.safety.max_intensity, &*after.name), (0.2, "Links"));
    }
}
