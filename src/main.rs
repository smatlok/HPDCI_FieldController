#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod clipboard;
mod connection;
mod control;
mod field;
mod firmware;
mod live;
mod monitor;
mod operation;
mod telemetry;
mod thermal;

use eframe::egui;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_drag_and_drop(true)
            .with_inner_size([1280.0, 704.0])
            .with_min_inner_size([690.0, 450.0]),
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };
    eframe::run_native(
        "HPDCI_FieldController",
        options,
        Box::new(|cc| Ok(Box::new(app::Controller::new(&cc.egui_ctx)))),
    )
}
