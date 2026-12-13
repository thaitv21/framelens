//! Look and feel: Figma-like neutral palettes for light and dark, with the
//! Figma blue as the accent, and roomier spacing than egui's defaults.

use egui::{Color32, CornerRadius, Shadow, Stroke, Theme, Visuals, vec2};

pub const ACCENT: Color32 = Color32::from_rgb(0x0D, 0x99, 0xFF);
/// Figma's component purple, and a lighter one readable on dark panels.
pub const COMPONENT: Color32 = Color32::from_rgb(0x97, 0x47, 0xFF);
pub const COMPONENT_DARK: Color32 = Color32::from_rgb(0xB5, 0x87, 0xFF);
/// Auto layout padding and gaps (canvas overlay and inspector diagram).
pub const SPACING: Color32 = Color32::from_rgb(0xE8, 0x3E, 0x8C);
/// Hidden layers and other warnings.
pub const WARN: Color32 = Color32::from_rgb(0xE5, 0x9E, 0x2D);

pub fn component_color(v: &Visuals) -> Color32 {
    if v.dark_mode {
        COMPONENT_DARK
    } else {
        COMPONENT
    }
}

pub fn install(ctx: &egui::Context) {
    ctx.set_visuals_of(Theme::Dark, dark());
    ctx.set_visuals_of(Theme::Light, light());
    ctx.all_styles_mut(|style| {
        let s = &mut style.spacing;
        s.item_spacing = vec2(8.0, 5.0);
        s.button_padding = vec2(8.0, 3.0);
        s.interact_size.y = 22.0;
        s.indent = 14.0;
        s.menu_margin = egui::Margin::same(6);
        s.window_margin = egui::Margin::same(14);
        s.scroll.bar_width = 8.0;
        s.scroll.floating = true;
    });
}

struct Palette {
    dark: bool,
    panel: Color32,
    canvas: Color32,
    raised: Color32,
    hover: Color32,
    border: Color32,
    text: Color32,
    weak: Color32,
}

fn visuals(p: &Palette) -> Visuals {
    let mut v = if p.dark {
        Visuals::dark()
    } else {
        Visuals::light()
    };
    let radius = CornerRadius::same(6);
    v.panel_fill = p.panel;
    v.window_fill = p.panel;
    v.extreme_bg_color = p.canvas;
    v.faint_bg_color = p.raised;
    v.window_stroke = Stroke::new(1.0, p.border);
    v.window_corner_radius = CornerRadius::same(10);
    v.menu_corner_radius = CornerRadius::same(8);
    v.window_shadow = Shadow {
        offset: [0, 6],
        blur: 24,
        spread: 0,
        color: Color32::from_black_alpha(if p.dark { 110 } else { 40 }),
    };
    v.popup_shadow = Shadow {
        offset: [0, 4],
        blur: 14,
        spread: 0,
        color: Color32::from_black_alpha(if p.dark { 90 } else { 30 }),
    };
    v.hyperlink_color = ACCENT;
    v.selection.bg_fill = ACCENT.linear_multiply(if p.dark { 0.45 } else { 0.25 });
    v.selection.stroke = Stroke::new(1.0, if p.dark { Color32::WHITE } else { p.text });

    let w = &mut v.widgets;
    w.noninteractive.bg_fill = p.panel;
    w.noninteractive.weak_bg_fill = p.panel;
    w.noninteractive.bg_stroke = Stroke::new(1.0, p.border);
    w.noninteractive.fg_stroke = Stroke::new(1.0, p.text);
    w.noninteractive.corner_radius = radius;
    for (state, bg) in [
        (&mut w.inactive, p.raised),
        (&mut w.hovered, p.hover),
        (&mut w.active, p.hover),
        (&mut w.open, p.hover),
    ] {
        state.bg_fill = bg;
        state.weak_bg_fill = bg;
        state.bg_stroke = Stroke::NONE;
        state.corner_radius = radius;
        state.expansion = 0.0;
    }
    w.inactive.fg_stroke = Stroke::new(1.0, p.text);
    w.hovered.fg_stroke = Stroke::new(1.0, p.text);
    w.active.fg_stroke = Stroke::new(1.0, p.text);
    w.open.fg_stroke = Stroke::new(1.0, p.text);
    w.hovered.bg_stroke = Stroke::new(1.0, p.border);
    w.inactive.bg_stroke = Stroke::NONE;
    v.weak_text_color = Some(p.weak);
    v
}

fn dark() -> Visuals {
    visuals(&Palette {
        dark: true,
        panel: Color32::from_rgb(0x2C, 0x2C, 0x2C),
        canvas: Color32::from_rgb(0x1E, 0x1E, 0x1E),
        raised: Color32::from_rgb(0x38, 0x38, 0x38),
        hover: Color32::from_rgb(0x44, 0x44, 0x44),
        border: Color32::from_rgb(0x44, 0x44, 0x44),
        text: Color32::from_rgb(0xE6, 0xE6, 0xE6),
        weak: Color32::from_rgb(0x9A, 0x9A, 0x9A),
    })
}

fn light() -> Visuals {
    visuals(&Palette {
        dark: false,
        panel: Color32::WHITE,
        canvas: Color32::from_rgb(0xF5, 0xF5, 0xF5),
        raised: Color32::from_rgb(0xF0, 0xF0, 0xF0),
        hover: Color32::from_rgb(0xE6, 0xE6, 0xE6),
        border: Color32::from_rgb(0xE3, 0xE3, 0xE3),
        text: Color32::from_rgb(0x1E, 0x1E, 0x1E),
        weak: Color32::from_rgb(0x75, 0x75, 0x75),
    })
}
