// Hide the console window in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod api;
mod log;
mod app;
mod model;
mod routeros;
mod secrets;
mod selfupdate;
mod theme;

use eframe::egui;

fn main() -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("MT Overseer")
            .with_app_id("mt-overseer")
            .with_inner_size([1150.0, 700.0])
            .with_min_inner_size([800.0, 480.0]),
        // Window size and position are saved on exit and restored at start.
        persist_window: true,
        ..Default::default()
    };
    eframe::run_native(
        "MT Overseer",
        options,
        Box::new(|cc| Ok(Box::new(app::OverseerApp::new(cc)))),
    )
}
