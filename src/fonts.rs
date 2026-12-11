//! UI fonts: use the platform's own UI and monospace fonts instead of egui's
//! bundled ones, keeping the bundled fonts as fallbacks for missing glyphs.

use std::{fs, sync::Arc};

use egui::{FontData, FontDefinitions, FontFamily, FontId, TextStyle};

/// First readable file wins. `FIGMA_LITE_FONT` / `FIGMA_LITE_MONO_FONT` override.
const UI_FONTS: &[&str] = &[
    "/System/Library/Fonts/SFNS.ttf",
    "/System/Library/Fonts/HelveticaNeue.ttc",
    "C:\\Windows\\Fonts\\segoeui.ttf",
    "/usr/share/fonts/opentype/inter/Inter-Regular.otf",
    "/usr/share/fonts/truetype/inter/Inter-Regular.ttf",
    "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
    "/usr/share/fonts/noto/NotoSans-Regular.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
];

const MONO_FONTS: &[&str] = &[
    "/System/Library/Fonts/SFNSMono.ttf",
    "/System/Library/Fonts/Menlo.ttc",
    "C:\\Windows\\Fonts\\CascadiaMono.ttf",
    "C:\\Windows\\Fonts\\consola.ttf",
    "/usr/share/fonts/truetype/jetbrains-mono/JetBrainsMono-Regular.ttf",
    "/usr/share/fonts/truetype/noto/NotoSansMono-Regular.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
];

pub fn install(ctx: &egui::Context) {
    let mut defs = FontDefinitions::default();
    add_first(
        &mut defs,
        "ui",
        FontFamily::Proportional,
        "FIGMA_LITE_FONT",
        UI_FONTS,
    );
    add_first(
        &mut defs,
        "mono",
        FontFamily::Monospace,
        "FIGMA_LITE_MONO_FONT",
        MONO_FONTS,
    );
    ctx.set_fonts(defs);

    // egui's defaults are tuned for its bundled font; system fonts read better a bit larger.
    ctx.all_styles_mut(|style| {
        style.text_styles = [
            (TextStyle::Small, FontId::proportional(11.0)),
            (TextStyle::Body, FontId::proportional(13.5)),
            (TextStyle::Button, FontId::proportional(13.5)),
            (TextStyle::Monospace, FontId::monospace(12.5)),
            (TextStyle::Heading, FontId::proportional(18.0)),
        ]
        .into();
    });
}

fn add_first(
    defs: &mut FontDefinitions,
    name: &str,
    family: FontFamily,
    env: &str,
    candidates: &[&str],
) {
    let from_env = std::env::var(env).ok();
    let paths = from_env
        .iter()
        .map(String::as_str)
        .chain(candidates.iter().copied());
    let Some(bytes) = paths.filter_map(|p| fs::read(p).ok()).next() else {
        return;
    };
    defs.font_data
        .insert(name.to_owned(), Arc::new(FontData::from_owned(bytes)));
    defs.families
        .entry(family)
        .or_default()
        .insert(0, name.to_owned());
}
