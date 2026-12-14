//! Framelens: a lightweight, read-only Figma viewer and inspector for developers.

mod api;
mod app;
mod bundle;
mod cache;
mod canvas;
mod codegen;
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
mod svgcut;
mod translate;

fn main() -> eframe::Result {
    // Keeps memory freed while parsing large files from lingering (macOS).
    mem::disable_large_cache();
    // Data from the app's former name (Figma Lite) moves before anything reads it.
    config::migrate_legacy_dirs();
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("Framelens")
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
        "Framelens",
        options,
        Box::new(|cc| Ok(Box::new(app::App::new(cc)))),
    )
}
