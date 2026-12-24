#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod analysis;
mod cues;
mod drawing;
mod file_dialog;
mod midi;
mod mixes;
mod player;
mod preview;
mod session;
mod stage;
mod timecode;
mod timeline;
mod ui;

use eframe::egui;

/// `OPENLASER_LIBRARY` picks another file, for example for a second show.
fn open_session() -> session::Session {
    if let Some(path) = std::env::var_os("OPENLASER_LIBRARY") {
        return session::Session::open(path.as_ref());
    }
    match directories::ProjectDirs::from("", "", "OpenLaser") {
        Some(dirs) => session::Session::open(&dirs.data_dir().join("library.sqlite")),
        None => session::Session::unsaved("Kein Benutzerordner gefunden."),
    }
}

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([900.0, 560.0]),
        ..Default::default()
    };
    eframe::run_native(
        "OpenLaser",
        options,
        Box::new(|_| {
            let mut session = open_session();
            session.go_live();
            Ok(Box::new(ui::App::new(session)))
        }),
    )
}
