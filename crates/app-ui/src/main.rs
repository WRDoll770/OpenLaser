#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod analysis;
mod assistant;
mod audio_files;
mod awake;
mod cues;
mod drawing;
mod file_dialog;
mod lock;
mod login;
mod midi;
mod mix_lanes;
mod mix_orders;
mod mixes;
mod player;
mod preview;
mod second_factor;
mod separation;
mod session;
mod show_mode;
mod space;
mod stage;
mod stem_lanes;
mod stems;
mod sticks;
mod timecode;
mod timeline;
mod ui;

use std::path::PathBuf;

use eframe::egui;

/// `OPENLASER_LIBRARY` picks another file, for example for a second show.
fn library() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("OPENLASER_LIBRARY") {
        return Some(path.into());
    }
    let dirs = directories::ProjectDirs::from("", "", "OpenLaser")?;
    Some(dirs.data_dir().join("library.sqlite"))
}

fn open_session() -> session::Session {
    match library() {
        Some(library) => session::Session::open(&library),
        None => session::Session::unsaved("Kein Benutzerordner gefunden."),
    }
}

fn main() -> eframe::Result {
    // Started by an AI assistant: no window, only a go-between to the running app.
    if std::env::args_os()
        .nth(1)
        .is_some_and(|a| a == assistant::ARGUMENT)
    {
        let file = assistant::address_file(&library().unwrap_or_default());
        if let Err(error) = mcp_server::run_helper(&file) {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return Ok(());
    }
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([1280.0, 800.0])
        .with_min_inner_size([900.0, 560.0]);
    if cfg!(target_os = "macos") {
        // Empty keeps the icon of the app bundle in the Dock. Without this, eframe
        // puts its own logo there.
        viewport = viewport.with_icon(egui::IconData::default());
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    let _awake = awake::Awake::new();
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
