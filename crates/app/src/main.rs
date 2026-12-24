#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod clip;
mod code;
mod config;
mod inspector;
mod overlay;
mod pane;
mod theme;
mod thumbs;
mod views;
mod work;

use eframe::egui;

fn main() -> eframe::Result {
    let start = std::env::args_os().nth(1).map(std::path::PathBuf::from);
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")).unwrap_or_default();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Foldback")
            .with_app_id("foldback")
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([640.0, 420.0])
            .with_drag_and_drop(true)
            .with_icon(icon),
        ..Default::default()
    };
    eframe::run_native("Foldback", options, Box::new(|cc| Ok(Box::new(app::App::new(&cc.egui_ctx, start)?))))
}
