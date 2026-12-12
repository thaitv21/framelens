//! Figma Lite: a lightweight, read-only Figma viewer and inspector for developers.

mod api;
mod app;
mod bundle;
mod cache;
mod canvas;
mod config;
mod css;
mod figma_url;
mod fonts;
mod icon;
mod inspector;
mod jobs;
mod layers;
mod mcp;
mod measure;
mod mem;
mod menu;
mod model;
mod progress;
mod render;
mod spacing;
mod style;
mod translate;

fn main() -> eframe::Result {
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Figma Lite")
        .with_inner_size([1440.0, 900.0])
        .with_min_inner_size([800.0, 500.0]);
    // Window icon, and the Dock icon on macOS.
    if let Some(icon) = icon::icon_data(512) {
        viewport = viewport.with_icon(icon);
    }
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "Figma Lite",
        options,
        Box::new(|cc| Ok(Box::new(app::App::new(cc)))),
    )
}
