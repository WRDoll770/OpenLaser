#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod preview;
mod session;
mod ui;

use eframe::egui;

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
        Box::new(|_| Ok(Box::new(ui::App::new()))),
    )
}
