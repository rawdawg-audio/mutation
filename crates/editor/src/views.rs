//! Painters for the spectrograms, their axes and legend, and the level bars.
//!
//! They draw what they are handed: the history's own image, its own marker
//! columns, levels that were measured. Geometry comes from the plain
//! functions in [`crate::spectrogram`], which the tests check.

use crate::spectrogram::{self, Column, History, DB_CEILING, DB_FLOOR, MAX_COLUMNS};
use crate::theme;
use egui::{Align2, Color32, FontId, Pos2, Rect, Stroke};
use mut_core::HOP;

/// Width left of a spectrogram for its frequency labels.
pub const AXIS_WIDTH: f32 = 30.0;

/// The part of `outer` the picture itself occupies (right of the frequency labels).
pub fn plot_rect(outer: Rect) -> Rect {
    Rect::from_min_max(Pos2::new(outer.left() + AXIS_WIDTH, outer.top()), outer.max)
}

/// Draws one spectrogram: its background, the history image, the marker of
/// every gap and restart, and the frequency ticks. `message` is written in
/// the middle when there is nothing to show.
pub fn paint_spectrogram(
    painter: &egui::Painter,
    outer: Rect,
    texture: Option<egui::TextureId>,
    history: &History,
    sample_rate: Option<f64>,
    message: Option<&str>,
) {
    let plot = plot_rect(outer);
    // Not a colour of the scale: where no column is, the panel shows through.
    painter.rect_filled(plot, 0.0, theme::PANEL);
    if let (Some(texture), false) = (texture, history.is_empty()) {
        painter.image(texture, plot, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
    }
    let font = FontId::monospace(9.0);
    // Frequency ticks: the axis is the one the bands were pooled on.
    match sample_rate {
        Some(fs) => {
            for (hz, label) in spectrogram::TICKS {
                let Some(frac) = spectrogram::hz_fraction(hz, fs) else { continue };
                let y = plot.bottom() - plot.height() * frac as f32;
                let major = matches!(label, "100" | "1k" | "10k");
                painter.line_segment(
                    [Pos2::new(plot.left() - if major { 5.0 } else { 2.0 }, y), Pos2::new(plot.left(), y)],
                    Stroke::new(1.0, theme::DIM),
                );
                if major {
                    painter.line_segment(
                        [Pos2::new(plot.left(), y), Pos2::new(plot.right(), y)],
                        Stroke::new(1.0, Color32::from_white_alpha(14)),
                    );
                    painter.text(Pos2::new(plot.left() - 7.0, y), Align2::RIGHT_CENTER, label, font.clone(), theme::DIM);
                }
            }
        }
        None => {
            painter.text(Pos2::new(plot.left() - 3.0, plot.center().y), Align2::RIGHT_CENTER, "band", font.clone(), theme::DIM);
        }
    }
    // A marker above every column that stands for missing frames.
    let len = history.len();
    for (i, column) in history.columns().iter().enumerate() {
        let colour = match column {
            Column::Frame { .. } => continue,
            Column::Gap { .. } => spectrogram::GAP_COLOUR,
            Column::Restart => spectrogram::RESTART_COLOUR,
        };
        let (x0, x1) = spectrogram::slot_span(plot, spectrogram::slot_of(len, i));
        let x = 0.5 * (x0 + x1);
        painter.add(egui::Shape::convex_polygon(
            vec![Pos2::new(x - 3.5, plot.top()), Pos2::new(x + 3.5, plot.top()), Pos2::new(x, plot.top() + 6.0)],
            colour,
            Stroke::NONE,
        ));
    }
    painter.rect_stroke(plot, 0.0, Stroke::new(1.0, theme::RAISED), egui::StrokeKind::Outside);
    if let Some(message) = message {
        painter.text(plot.center(), Align2::CENTER_CENTER, message, FontId::proportional(12.0), theme::DIM);
    }
}

/// Seconds between two columns that are `columns` frames apart.
pub fn columns_seconds(columns: usize, sample_rate: f64) -> f64 {
    columns as f64 * HOP as f64 / sample_rate
}

/// Draws the shared time axis under a spectrogram: how long ago each
/// quarter of the picture was, counted in frames (a marker column counts as
/// one whatever it stands for).
pub fn paint_time_axis(painter: &egui::Painter, outer: Rect, sample_rate: Option<f64>) {
    let plot = plot_rect(outer);
    let font = FontId::monospace(9.0);
    for quarter in 0..4 {
        let slot = quarter * MAX_COLUMNS / 4;
        let x = plot.left() + plot.width() * slot as f32 / MAX_COLUMNS as f32;
        painter.line_segment([Pos2::new(x, plot.top()), Pos2::new(x, plot.top() + 3.0)], Stroke::new(1.0, theme::DIM));
        let back = MAX_COLUMNS - slot;
        let text = match sample_rate {
            Some(fs) => format!("-{:.2} s", columns_seconds(back, fs)),
            None => format!("-{back} frames"),
        };
        painter.text(Pos2::new(x + 2.0, plot.top() + 1.0), Align2::LEFT_TOP, text, font.clone(), theme::DIM);
    }
    painter.text(Pos2::new(plot.right(), plot.top() + 1.0), Align2::RIGHT_TOP, "newest", font, theme::DIM);
}

/// Width of the colour legend.
pub const LEGEND_WIDTH: f32 = 214.0;

/// Draws the colour scale with its ends in dBFS, and the gap marker.
pub fn paint_legend(painter: &egui::Painter, rect: Rect) {
    let font = FontId::monospace(9.0);
    let y = rect.center().y;
    let low = format!("{DB_FLOOR:.0}");
    painter.text(Pos2::new(rect.left(), y), Align2::LEFT_CENTER, &low, font.clone(), theme::DIM);
    let bar = Rect::from_min_max(Pos2::new(rect.left() + 20.0, y - 4.0), Pos2::new(rect.left() + 110.0, y + 4.0));
    let steps = 45;
    for k in 0..steps {
        let x0 = bar.left() + bar.width() * k as f32 / steps as f32;
        let x1 = bar.left() + bar.width() * (k + 1) as f32 / steps as f32;
        painter.rect_filled(
            Rect::from_min_max(Pos2::new(x0, bar.top()), Pos2::new(x1 + 0.5, bar.bottom())),
            0.0,
            spectrogram::colour((k as f32 + 0.5) / steps as f32),
        );
    }
    painter.rect_stroke(bar, 0.0, Stroke::new(1.0, theme::RAISED), egui::StrokeKind::Outside);
    painter.text(Pos2::new(bar.right() + 4.0, y), Align2::LEFT_CENTER, format!("{DB_CEILING:.0} dBFS"), font.clone(), theme::DIM);
    let swatch = Rect::from_min_max(Pos2::new(rect.left() + 166.0, y - 4.0), Pos2::new(rect.left() + 172.0, y + 4.0));
    painter.rect_filled(swatch, 0.0, spectrogram::GAP_DARK);
    painter.rect_filled(Rect::from_min_max(swatch.min, Pos2::new(swatch.right(), y)), 0.0, spectrogram::GAP_COLOUR);
    painter.text(Pos2::new(swatch.right() + 4.0, y), Align2::LEFT_CENTER, "gap", font, theme::DIM);
}

/// Level in decibels relative to full scale (`-inf` for zero).
pub fn db(value: f32) -> f64 {
    if value > 0.0 {
        20.0 * (value as f64).log10()
    } else {
        f64::NEG_INFINITY
    }
}

/// A measured level as text.
pub fn format_db(value: f32) -> String {
    let d = db(value);
    if d.is_finite() {
        format!("{d:+.1} dB")
    } else {
        "-inf dB".to_owned()
    }
}

/// Lowest level a bar shows.
pub const BAR_FLOOR_DB: f64 = -60.0;

/// Filled share of a level bar: 0 at -60 dB and below, 1 at 0 dB and above.
pub fn bar_fraction(value: f32) -> f32 {
    let d = db(value);
    if !d.is_finite() {
        return 0.0;
    }
    (((d - BAR_FLOOR_DB) / -BAR_FLOOR_DB) as f32).clamp(0.0, 1.0)
}

/// Draws a level bar.
pub fn paint_bar(painter: &egui::Painter, rect: Rect, value: f32, hot: bool) {
    painter.rect_filled(rect, 2.0, theme::RAISED);
    let mut fill = rect;
    fill.set_width(rect.width() * bar_fraction(value));
    if fill.width() > 0.0 {
        painter.rect_filled(fill, 2.0, if hot { theme::WARN } else { theme::COLD });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_read_in_decibels() {
        assert_eq!(format_db(1.0), "+0.0 dB");
        assert_eq!(format_db(0.5), "-6.0 dB");
        assert_eq!(format_db(0.25), "-12.0 dB");
        assert_eq!(format_db(0.0), "-inf dB");
        assert_eq!(format_db(2.0), "+6.0 dB");
        assert_eq!(bar_fraction(0.0), 0.0);
        assert_eq!(bar_fraction(1.0), 1.0);
        assert_eq!(bar_fraction(4.0), 1.0);
        assert!((bar_fraction(0.001) - 0.0).abs() < 1e-6, "-60 dB is the left end");
        assert!((bar_fraction(10f32.powf(-30.0 / 20.0)) - 0.5).abs() < 1e-4);
    }

    #[test]
    fn the_time_axis_counts_frames_of_512_samples() {
        assert!((columns_seconds(MAX_COLUMNS, 48_000.0) - 256.0 * 512.0 / 48_000.0).abs() < 1e-12);
        assert!((columns_seconds(1, 44_100.0) - 512.0 / 44_100.0).abs() < 1e-15);
        let outer = Rect::from_min_size(Pos2::new(10.0, 10.0), egui::vec2(300.0, 100.0));
        assert_eq!(plot_rect(outer), Rect::from_min_max(Pos2::new(10.0 + AXIS_WIDTH, 10.0), Pos2::new(310.0, 110.0)));
    }
}
