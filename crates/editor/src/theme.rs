//! The editor's own dark theme.

use egui::{Color32, CornerRadius, Stroke, Visuals};

pub const BG: Color32 = Color32::from_rgb(10, 11, 18);
pub const PANEL: Color32 = Color32::from_rgb(18, 20, 32);
pub const RAISED: Color32 = Color32::from_rgb(30, 33, 52);
pub const HOVER: Color32 = Color32::from_rgb(44, 48, 76);
pub const TEXT: Color32 = Color32::from_rgb(214, 218, 235);
pub const DIM: Color32 = Color32::from_rgb(128, 134, 160);
pub const ACCENT: Color32 = Color32::from_rgb(120, 220, 170);
pub const COLD: Color32 = Color32::from_rgb(90, 200, 250);
pub const WARN: Color32 = Color32::from_rgb(255, 170, 70);
pub const HOT: Color32 = Color32::from_rgb(255, 90, 90);

/// Applies the theme to an egui context.
pub fn apply(ctx: &egui::Context) {
    let mut v = Visuals::dark();
    v.panel_fill = BG;
    v.window_fill = PANEL;
    v.extreme_bg_color = Color32::from_rgb(6, 7, 12);
    v.faint_bg_color = PANEL;
    v.override_text_color = Some(TEXT);
    v.widgets.noninteractive.bg_fill = PANEL;
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    v.widgets.inactive.bg_fill = RAISED;
    v.widgets.inactive.weak_bg_fill = RAISED;
    v.widgets.hovered.bg_fill = HOVER;
    v.widgets.hovered.weak_bg_fill = HOVER;
    v.widgets.active.bg_fill = ACCENT;
    v.widgets.active.weak_bg_fill = ACCENT;
    v.selection.bg_fill = ACCENT.linear_multiply(0.45);
    v.selection.stroke = Stroke::new(1.0, ACCENT);
    for w in [&mut v.widgets.noninteractive, &mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open] {
        w.corner_radius = CornerRadius::same(4);
    }
    ctx.set_visuals(v);
}
