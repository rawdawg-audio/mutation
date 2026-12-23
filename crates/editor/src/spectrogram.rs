//! The spectrogram history: what the editor keeps of the frames the audio
//! thread published, and how a column and a band become a place and a
//! colour on screen.
//!
//! Every column is one [`TelemetryFrame`] popped from the plugin's
//! [`TelemetryRing`], or a marker that says frames are missing there. A
//! step of more than one in the frame index is a gap: it becomes a
//! [`Column::Gap`] of its own, is counted, and nothing is ever interpolated
//! across it. When no frame arrives, nothing is added: the picture stands
//! still, it does not scroll on its own.
//!
//! The history is bounded: at most [`MAX_COLUMNS`] columns of
//! [`DISPLAY_BINS`] bands, allocated once.

use egui::{Color32, Rect};
use mut_core::rt::TelemetryRing;
use mut_core::spectral::telemetry::{band_edge_hz, coefficient_dbfs, TelemetryFrame, DISPLAY_BINS, DISPLAY_MIN_HZ};
use std::collections::VecDeque;

/// Most columns kept (and the width of the texture).
pub const MAX_COLUMNS: usize = 256;
/// Lower end of the colour scale in dBFS (see
/// [`coefficient_dbfs`]: 0 dBFS is a full-scale sine centred on a bin).
pub const DB_FLOOR: f64 = -90.0;
/// Upper end of the colour scale in dBFS.
pub const DB_CEILING: f64 = 0.0;
/// Most frames taken from the ring in one editor frame. More than any ring
/// holds; it only bounds the loop against a producer that never stops.
pub const MAX_FRAMES_PER_POLL: usize = 4096;

/// One column of the history. Stored in place in the history's fixed ring
/// (no allocation per frame), which is why the frame is not boxed.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Column {
    /// A frame the audio thread published, exactly as it arrived.
    Frame { index: u64, input: [f32; DISPLAY_BINS], output: [f32; DISPLAY_BINS] },
    /// `missing` frames between its neighbours never reached the editor.
    Gap { missing: u64 },
    /// The engine's frame counter started over (a reset or a re-activation):
    /// what follows does not continue what came before.
    Restart,
}

/// Which of a frame's two spectra.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// The analysis frame of the input.
    Input,
    /// The wet frame after every operator and the transient blend, before
    /// overlap-add, wet gain and the ceiling.
    Wet,
}

/// The frames the editor has received, newest last.
#[derive(Debug)]
pub struct History {
    columns: VecDeque<Column>,
    last_index: Option<u64>,
    gaps: u64,
    missing: u64,
    restarts: u64,
    frames: u64,
    latest: Option<TelemetryFrame>,
    revision: u64,
    /// Ring drop counter when this editor started listening.
    dropped_at_open: Option<u64>,
}

impl Default for History {
    fn default() -> Self {
        Self::new()
    }
}

impl History {
    pub fn new() -> History {
        History {
            columns: VecDeque::with_capacity(MAX_COLUMNS),
            last_index: None,
            gaps: 0,
            missing: 0,
            restarts: 0,
            frames: 0,
            latest: None,
            revision: 0,
            dropped_at_open: None,
        }
    }

    fn push_column(&mut self, column: Column) {
        while self.columns.len() >= MAX_COLUMNS {
            self.columns.pop_front();
        }
        self.columns.push_back(column);
        self.revision = self.revision.wrapping_add(1);
    }

    /// Adds a received frame. A frame index that does not follow the
    /// previous one puts a marker column in front of it.
    pub fn push(&mut self, frame: &TelemetryFrame) {
        if let Some(prev) = self.last_index {
            if frame.frame_index > prev.wrapping_add(1) {
                let missing = frame.frame_index - prev - 1;
                self.gaps += 1;
                self.missing = self.missing.saturating_add(missing);
                self.push_column(Column::Gap { missing });
            } else if frame.frame_index <= prev {
                self.restarts += 1;
                self.push_column(Column::Restart);
            }
        }
        self.last_index = Some(frame.frame_index);
        self.frames += 1;
        self.latest = Some(*frame);
        self.push_column(Column::Frame { index: frame.frame_index, input: frame.input, output: frame.output });
    }

    /// Takes everything the audio thread published since the last call and
    /// returns how many frames that was. The first call turns publishing on
    /// and throws away what an earlier editor left in the ring. Never waits.
    pub fn poll(&mut self, ring: &TelemetryRing) -> usize {
        if self.dropped_at_open.is_none() {
            // Whatever is in the ring was published for an editor that has
            // closed: it is old, and showing it as the newest frames would
            // be wrong. Discard first, then ask for frames.
            for _ in 0..MAX_FRAMES_PER_POLL {
                if ring.pop().is_none() {
                    break;
                }
            }
            self.dropped_at_open = Some(ring.dropped());
            ring.set_enabled(true);
            return 0;
        }
        let mut taken = 0;
        while taken < MAX_FRAMES_PER_POLL {
            let Some(frame) = ring.pop() else { break };
            self.push(&frame);
            taken += 1;
        }
        taken
    }

    /// The editor is closing: publishing stops and the history is dropped.
    pub fn close(&mut self, ring: &TelemetryRing) {
        ring.set_enabled(false);
        *self = History { columns: std::mem::take(&mut self.columns), ..History::new() };
        self.columns.clear();
    }

    /// Frames the audio thread could not publish (the ring was full) since
    /// this editor started listening.
    pub fn dropped(&self, ring: &TelemetryRing) -> u64 {
        self.dropped_at_open.map_or(0, |at| ring.dropped().saturating_sub(at))
    }

    /// The columns, oldest first.
    pub fn columns(&self) -> &VecDeque<Column> {
        &self.columns
    }

    pub fn len(&self) -> usize {
        self.columns.len()
    }

    pub fn is_empty(&self) -> bool {
        self.columns.is_empty()
    }

    /// Places where frames were missing.
    pub fn gaps(&self) -> u64 {
        self.gaps
    }

    /// Frames that were missing in those places, in total.
    pub fn missing_frames(&self) -> u64 {
        self.missing
    }

    /// Times the engine's frame counter started over.
    pub fn restarts(&self) -> u64 {
        self.restarts
    }

    /// Frames received so far.
    pub fn frames_received(&self) -> u64 {
        self.frames
    }

    /// The newest frame, complete (its mask and scalars too).
    pub fn latest(&self) -> Option<&TelemetryFrame> {
        self.latest.as_ref()
    }

    /// Changes whenever a column was added.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Writes the picture of one side into `pixels` as a
    /// [`MAX_COLUMNS`]` x rows` image in row order, top row first. The
    /// newest column is the rightmost; places that hold no column yet are
    /// transparent. With fewer rows than bands (a plot less than
    /// [`DISPLAY_BINS`] pixels high) a row shows the loudest of the bands
    /// it covers ([`row_bands`]), so a narrow line is never skipped.
    pub fn paint_into(&self, side: Side, rows: usize, pixels: &mut Vec<Color32>) {
        let rows = rows.clamp(1, DISPLAY_BINS);
        pixels.clear();
        pixels.resize(MAX_COLUMNS * rows, Color32::TRANSPARENT);
        for (i, column) in self.columns.iter().enumerate() {
            let x = slot_of(self.columns.len(), i);
            match column {
                Column::Frame { input, output, .. } => {
                    let bands = match side {
                        Side::Input => input,
                        Side::Wet => output,
                    };
                    for y in 0..rows {
                        let (lo, hi) = row_bands(rows, y);
                        let mut loudest = 0.0f32;
                        for m in &bands[lo..=hi] {
                            if *m > loudest {
                                loudest = *m;
                            }
                        }
                        pixels[y * MAX_COLUMNS + x] = colour(level(loudest));
                    }
                }
                Column::Gap { .. } | Column::Restart => {
                    let bright = if matches!(column, Column::Gap { .. }) { GAP_COLOUR } else { RESTART_COLOUR };
                    for y in 0..rows {
                        pixels[y * MAX_COLUMNS + x] = if (y / 4) % 2 == 0 { bright } else { GAP_DARK };
                    }
                }
            }
        }
    }
}

/// Colour of a gap column: not a colour of the level scale.
pub const GAP_COLOUR: Color32 = Color32::from_rgb(0, 200, 190);
/// The dark dashes of a marker column.
pub const GAP_DARK: Color32 = Color32::from_rgb(8, 40, 44);
/// Colour of a restart column.
pub const RESTART_COLOUR: Color32 = Color32::from_rgb(120, 150, 170);

/// The image column that holds history column `i` of `len`: the newest is
/// the last one, [`MAX_COLUMNS`]` - 1`.
#[inline]
pub fn slot_of(len: usize, i: usize) -> usize {
    MAX_COLUMNS - len.min(MAX_COLUMNS) + i
}

/// The bands `(lowest, highest)` shown in image row `y` of `rows` (row 0 is
/// the top: the highest bands). With [`DISPLAY_BINS`] rows that is one band
/// per row; with fewer, the rows share the bands out evenly and every band
/// belongs to exactly one row.
#[inline]
pub fn row_bands(rows: usize, y: usize) -> (usize, usize) {
    let rows = rows.clamp(1, DISPLAY_BINS);
    let r = rows - 1 - y.min(rows - 1);
    (r * DISPLAY_BINS / rows, (r + 1) * DISPLAY_BINS / rows - 1)
}

/// How many image rows a plot of `pixels` physical pixels gets: one per
/// band when there is room, otherwise one per pixel.
#[inline]
pub fn rows_for(pixels: f32) -> usize {
    if pixels.is_finite() && pixels >= 1.0 {
        (pixels.floor() as usize).clamp(1, DISPLAY_BINS)
    } else {
        1
    }
}

/// Position on the colour scale of a coefficient magnitude: 0 at
/// [`DB_FLOOR`] and below (and for anything that is not a number), 1 at
/// [`DB_CEILING`] and above, linear in decibels between.
#[inline]
pub fn level(magnitude: f32) -> f32 {
    if !(magnitude > 0.0) || !magnitude.is_finite() {
        return 0.0;
    }
    (((coefficient_dbfs(magnitude as f64) - DB_FLOOR) / (DB_CEILING - DB_FLOOR)) as f32).clamp(0.0, 1.0)
}

/// The level in dBFS a position on the colour scale stands for.
#[inline]
pub fn level_db(level: f32) -> f64 {
    DB_FLOOR + level.clamp(0.0, 1.0) as f64 * (DB_CEILING - DB_FLOOR)
}

/// The colour scale: `(position, [r, g, b])`, dark to bright. Brightness
/// rises all the way, so a louder band is never drawn darker.
pub const SCALE: [(f32, [u8; 3]); 6] =
    [(0.0, [3, 4, 10]), (0.25, [34, 22, 96]), (0.5, [128, 32, 112]), (0.72, [220, 84, 60]), (0.9, [250, 196, 76]), (1.0, [255, 255, 236])];

/// Colour of a position on the scale.
pub fn colour(level: f32) -> Color32 {
    let t = if level.is_finite() { level.clamp(0.0, 1.0) } else { 0.0 };
    for pair in SCALE.windows(2) {
        let ((t0, a), (t1, b)) = (pair[0], pair[1]);
        if t <= t1 {
            let u = ((t - t0) / (t1 - t0)).clamp(0.0, 1.0);
            let mix = |i: usize| (a[i] as f32 + (b[i] as f32 - a[i] as f32) * u).round() as u8;
            return Color32::from_rgb(mix(0), mix(1), mix(2));
        }
    }
    let last = SCALE[SCALE.len() - 1].1;
    Color32::from_rgb(last[0], last[1], last[2])
}

/// Horizontal extent in `rect` of image column `slot`.
#[inline]
pub fn slot_span(rect: Rect, slot: usize) -> (f32, f32) {
    let w = rect.width() / MAX_COLUMNS as f32;
    (rect.left() + slot as f32 * w, rect.left() + (slot + 1) as f32 * w)
}

/// Vertical extent `(top, bottom)` in `rect` of band `band`: band 0 is at
/// the bottom.
#[inline]
pub fn band_span(rect: Rect, band: usize) -> (f32, f32) {
    let h = rect.height() / DISPLAY_BINS as f32;
    (rect.bottom() - (band + 1) as f32 * h, rect.bottom() - band as f32 * h)
}

/// Where a frequency lies on the logarithmic axis of the display: 0 at
/// 30 Hz, 1 at Nyquist. `None` outside that range or for a rate that is not
/// usable.
pub fn hz_fraction(hz: f64, sample_rate: f64) -> Option<f64> {
    let nyquist = sample_rate * 0.5;
    if !(nyquist > DISPLAY_MIN_HZ) || !(hz >= DISPLAY_MIN_HZ && hz <= nyquist) {
        return None;
    }
    Some((hz / DISPLAY_MIN_HZ).ln() / (nyquist / DISPLAY_MIN_HZ).ln())
}

/// The inverse of [`hz_fraction`].
pub fn fraction_hz(fraction: f64, sample_rate: f64) -> f64 {
    let nyquist = sample_rate * 0.5;
    DISPLAY_MIN_HZ * (nyquist / DISPLAY_MIN_HZ).powf(fraction)
}

/// Geometric centre frequency of a display band.
pub fn band_centre_hz(band: usize, sample_rate: f64) -> f64 {
    (band_edge_hz(band, sample_rate) * band_edge_hz(band + 1, sample_rate)).sqrt()
}

/// Frequencies that get a labelled tick, with their labels.
pub const TICKS: [(f64, &str); 9] = [
    (50.0, "50"),
    (100.0, "100"),
    (200.0, "200"),
    (500.0, "500"),
    (1000.0, "1k"),
    (2000.0, "2k"),
    (5000.0, "5k"),
    (10000.0, "10k"),
    (20000.0, "20k"),
];

/// The loudest band of one side of a frame: `(band, magnitude)`, or `None`
/// if every band is exactly zero.
pub fn loudest(bands: &[f32; DISPLAY_BINS]) -> Option<(usize, f32)> {
    let mut best: Option<(usize, f32)> = None;
    for (b, m) in bands.iter().enumerate() {
        if *m > 0.0 && best.is_none_or(|(_, top)| *m > top) {
            best = Some((b, *m));
        }
    }
    best
}

/// Formats a frequency for a read-out.
pub fn format_hz(hz: f64) -> String {
    if hz >= 10_000.0 {
        format!("{:.1} kHz", hz / 1000.0)
    } else if hz >= 1000.0 {
        format!("{:.2} kHz", hz / 1000.0)
    } else {
        format!("{hz:.0} Hz")
    }
}

/// What a frame holds on one side, in words: its loudest band, or that it
/// is silent. Read from the frame; nothing is estimated.
pub fn describe(bands: &[f32; DISPLAY_BINS], sample_rate: Option<f64>) -> String {
    match loudest(bands) {
        None => "silent (every band exactly zero)".to_owned(),
        Some((band, m)) => {
            let db = coefficient_dbfs(m as f64);
            let place = sample_rate.map_or_else(|| format!("band {band}"), |fs| format!("near {}", format_hz(band_centre_hz(band, fs))));
            if db < DB_FLOOR {
                format!("below the scale (loudest band {db:.0} dBFS {place})")
            } else {
                format!("loudest band {db:.1} dBFS {place}")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mut_core::spectral::telemetry::FULL_SCALE_COEFFICIENT;

    fn frame(index: u64, fill: f32) -> TelemetryFrame {
        let mut f = TelemetryFrame { frame_index: index, ..TelemetryFrame::default() };
        for b in 0..DISPLAY_BINS {
            f.input[b] = fill * (b + 1) as f32;
            f.output[b] = fill * (DISPLAY_BINS - b) as f32;
        }
        f
    }

    fn frames_of(h: &History) -> Vec<u64> {
        h.columns()
            .iter()
            .filter_map(|c| match c {
                Column::Frame { index, .. } => Some(*index),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn consecutive_frames_are_columns_in_order_with_the_frames_own_values() {
        let mut h = History::new();
        for i in 10..20 {
            h.push(&frame(i, 0.001));
        }
        assert_eq!(h.len(), 10);
        assert_eq!(frames_of(&h), (10..20).collect::<Vec<u64>>());
        assert_eq!((h.gaps(), h.missing_frames(), h.restarts(), h.frames_received()), (0, 0, 0, 10));
        let want = frame(19, 0.001);
        assert_eq!(h.columns().back(), Some(&Column::Frame { index: 19, input: want.input, output: want.output }));
        assert_eq!(h.latest(), Some(&want));
    }

    #[test]
    fn a_jump_in_the_frame_index_is_a_gap_column_and_is_counted() {
        let mut h = History::new();
        h.push(&frame(5, 0.01));
        h.push(&frame(6, 0.01));
        h.push(&frame(9, 0.01)); // 7 and 8 never arrived
        h.push(&frame(10, 0.01));
        h.push(&frame(500, 0.01));
        let kinds: Vec<String> = h
            .columns()
            .iter()
            .map(|c| match c {
                Column::Frame { index, .. } => format!("f{index}"),
                Column::Gap { missing } => format!("gap{missing}"),
                Column::Restart => "restart".into(),
            })
            .collect();
        assert_eq!(kinds, ["f5", "f6", "gap2", "f9", "f10", "gap489", "f500"]);
        assert_eq!((h.gaps(), h.missing_frames()), (2, 491));
        // The gap is drawn as its own column in a colour that is not on the level scale, on both sides.
        let mut px = Vec::new();
        for side in [Side::Input, Side::Wet] {
            h.paint_into(side, DISPLAY_BINS, &mut px);
            let gap_x = slot_of(h.len(), 2);
            let column: Vec<Color32> = (0..DISPLAY_BINS).map(|y| px[y * MAX_COLUMNS + gap_x]).collect();
            assert!(column.iter().all(|c| *c == GAP_COLOUR || *c == GAP_DARK), "{side:?}");
            assert!(column.contains(&GAP_COLOUR) && column.contains(&GAP_DARK));
            // Its neighbours are the frames on either side, unblended.
            for (i, want) in [(1usize, frame(6, 0.01)), (3, frame(9, 0.01))] {
                let x = slot_of(h.len(), i);
                let bands = if side == Side::Input { want.input } else { want.output };
                for y in 0..DISPLAY_BINS {
                    assert_eq!(px[y * MAX_COLUMNS + x], colour(level(bands[DISPLAY_BINS - 1 - y])));
                }
            }
        }
        assert!((0..=100).all(|k| colour(k as f32 / 100.0) != GAP_COLOUR && colour(k as f32 / 100.0) != RESTART_COLOUR));
    }

    #[test]
    fn a_counter_that_starts_over_is_marked_as_a_restart_not_as_a_gap() {
        let mut h = History::new();
        h.push(&frame(100, 0.01));
        h.push(&frame(0, 0.01));
        h.push(&frame(1, 0.01));
        h.push(&frame(1, 0.01));
        assert_eq!((h.gaps(), h.restarts(), h.len()), (0, 2, 6));
        assert_eq!(h.columns()[1], Column::Restart);
        assert_eq!(h.columns()[4], Column::Restart);
    }

    #[test]
    fn memory_is_bounded_and_the_oldest_columns_leave_first() {
        let mut h = History::new();
        let capacity = h.columns.capacity();
        for i in 0..5000u64 {
            // A gap every seventh frame, so marker columns take part too.
            h.push(&frame(i + i / 7, 0.001));
            assert!(h.len() <= MAX_COLUMNS);
        }
        assert_eq!(h.len(), MAX_COLUMNS);
        assert_eq!(h.columns.capacity(), capacity, "the history never grew");
        assert_eq!(h.frames_received(), 5000);
        let kept = frames_of(&h);
        assert_eq!(*kept.last().unwrap(), 4999 + 4999 / 7);
        assert!(kept.windows(2).all(|w| w[1] > w[0]));
        // The picture is right-aligned: the newest column is the last image column.
        assert_eq!(slot_of(h.len(), h.len() - 1), MAX_COLUMNS - 1);
        assert_eq!(slot_of(3, 0), MAX_COLUMNS - 3);
    }

    #[test]
    fn empty_places_are_transparent_and_silence_is_the_floor_colour() {
        let mut h = History::new();
        let mut px = vec![Color32::RED; 7];
        h.paint_into(Side::Input, DISPLAY_BINS, &mut px);
        assert_eq!(px.len(), MAX_COLUMNS * DISPLAY_BINS);
        assert!(px.iter().all(|c| *c == Color32::TRANSPARENT), "nothing received: nothing drawn");
        h.push(&TelemetryFrame { frame_index: 0, ..TelemetryFrame::default() });
        h.paint_into(Side::Wet, DISPLAY_BINS, &mut px);
        for y in 0..DISPLAY_BINS {
            assert_eq!(px[y * MAX_COLUMNS + MAX_COLUMNS - 1], colour(0.0), "a silent frame is drawn at the bottom of the scale");
            assert_eq!(px[y * MAX_COLUMNS + MAX_COLUMNS - 2], Color32::TRANSPARENT);
        }
        assert_ne!(colour(0.0), Color32::TRANSPARENT);
    }

    #[test]
    fn the_colour_scale_is_calibrated_in_dbfs_and_only_gets_brighter() {
        assert_eq!(level(FULL_SCALE_COEFFICIENT as f32), 1.0);
        assert!((level((FULL_SCALE_COEFFICIENT * 10f64.powf(-45.0 / 20.0)) as f32) - 0.5).abs() < 1e-4, "-45 dBFS is the middle");
        assert!((level((FULL_SCALE_COEFFICIENT * 10f64.powf(-30.0 / 20.0)) as f32) - 2.0 / 3.0).abs() < 1e-4);
        assert_eq!(level((FULL_SCALE_COEFFICIENT * 10f64.powf(-90.0 / 20.0)) as f32 * 0.99), 0.0);
        assert_eq!(level(0.0), 0.0);
        assert_eq!(level(-1.0), 0.0);
        assert_eq!(level(f32::NAN), 0.0);
        assert_eq!(level(f32::INFINITY), 0.0);
        assert_eq!(level(10.0), 1.0, "above full scale stays at the top");
        assert!((level_db(0.5) + 45.0).abs() < 1e-9 && level_db(0.0) == DB_FLOOR && level_db(1.0) == DB_CEILING);
        let luma = |c: Color32| 0.2126 * c.r() as f32 + 0.7152 * c.g() as f32 + 0.0722 * c.b() as f32;
        let mut last = -1.0;
        for k in 0..=200 {
            let l = luma(colour(k as f32 / 200.0));
            assert!(l >= last, "the scale gets darker at {k}");
            last = l;
        }
        assert!(luma(colour(1.0)) > 240.0 && luma(colour(0.0)) < 8.0);
        assert_eq!(colour(f32::NAN), colour(0.0));
    }

    #[test]
    fn columns_and_bands_map_to_the_rectangle() {
        let rect = Rect::from_min_size(egui::pos2(100.0, 50.0), egui::vec2(512.0, 256.0));
        assert_eq!(slot_span(rect, 0), (100.0, 102.0));
        assert_eq!(slot_span(rect, MAX_COLUMNS - 1), (610.0, 612.0));
        assert_eq!(band_span(rect, 0), (304.0, 306.0), "the lowest band is at the bottom");
        assert_eq!(band_span(rect, DISPLAY_BINS - 1), (50.0, 52.0));
        assert_eq!(row_bands(DISPLAY_BINS, 0), (DISPLAY_BINS - 1, DISPLAY_BINS - 1));
        assert_eq!(row_bands(DISPLAY_BINS, DISPLAY_BINS - 1), (0, 0));
        // The frequency axis is the one the bands were pooled on.
        for fs in [44_100.0, 48_000.0, 96_000.0] {
            for b in 0..=DISPLAY_BINS {
                let f = hz_fraction(band_edge_hz(b, fs), fs).unwrap_or(if b == 0 { 0.0 } else { 1.0 });
                assert!((f - b as f64 / DISPLAY_BINS as f64).abs() < 1e-9, "fs {fs} band {b}: {f}");
            }
            assert!((fraction_hz(0.5, fs) - (30.0 * fs / 2.0).sqrt()).abs() < 1e-6);
            assert_eq!(hz_fraction(29.0, fs), None);
            assert_eq!(hz_fraction(fs, fs), None);
            let c = band_centre_hz(40, fs);
            assert!(c > band_edge_hz(40, fs) && c < band_edge_hz(41, fs));
        }
        assert_eq!(hz_fraction(100.0, 0.0), None);
    }

    #[test]
    fn a_plot_shorter_than_the_bands_shows_the_loudest_band_of_each_row() {
        for rows in [1usize, 16, 97, 100, 127, 128] {
            // Every band belongs to exactly one row, rows go down in frequency.
            let mut next = DISPLAY_BINS;
            for y in 0..rows {
                let (lo, hi) = row_bands(rows, y);
                assert!(lo <= hi && hi + 1 == next, "rows {rows} row {y}: {lo}..={hi}, expected to end at {next}");
                next = lo;
            }
            assert_eq!(next, 0, "rows {rows}: the lowest band is covered");
            // One loud band in an otherwise silent frame is on screen whichever band it is.
            for band in 0..DISPLAY_BINS {
                let mut f = TelemetryFrame { frame_index: 0, ..TelemetryFrame::default() };
                f.input[band] = FULL_SCALE_COEFFICIENT as f32;
                let mut h = History::new();
                h.push(&f);
                let mut px = Vec::new();
                h.paint_into(Side::Input, rows, &mut px);
                assert_eq!(px.len(), MAX_COLUMNS * rows);
                let lit: Vec<usize> = (0..rows).filter(|y| px[y * MAX_COLUMNS + MAX_COLUMNS - 1] == colour(1.0)).collect();
                assert_eq!(lit.len(), 1, "rows {rows} band {band}");
                let (lo, hi) = row_bands(rows, lit[0]);
                assert!((lo..=hi).contains(&band));
            }
        }
        assert_eq!((rows_for(300.0), rows_for(128.0), rows_for(101.7), rows_for(0.2), rows_for(f32::NAN)), (128, 128, 101, 1, 1));
    }

    #[test]
    fn polling_takes_what_was_published_and_discards_what_an_earlier_editor_left() {
        let ring = TelemetryRing::new(8);
        // Left over from an editor that closed.
        for i in 0..3 {
            ring.push(&frame(i, 0.5));
        }
        let mut h = History::new();
        assert_eq!(h.poll(&ring), 0);
        assert!(ring.is_enabled(), "the first poll asks for frames");
        assert!(h.is_empty() && ring.pop().is_none(), "old frames are not shown");
        for i in 40..44 {
            ring.push(&frame(i, 0.5));
        }
        assert_eq!(h.poll(&ring), 4);
        assert_eq!(frames_of(&h), [40, 41, 42, 43]);
        assert_eq!(h.gaps(), 0);
        assert_eq!(h.poll(&ring), 0, "nothing new: nothing added");
        assert_eq!(h.len(), 4);
        // The ring fills while the editor does not draw: the audio thread drops and counts.
        for i in 44..60 {
            ring.push(&frame(i, 0.5));
        }
        assert_eq!(h.dropped(&ring), 8);
        assert_eq!(h.poll(&ring), 8);
        ring.push(&frame(60, 0.5));
        assert_eq!(h.poll(&ring), 1);
        assert_eq!((h.gaps(), h.missing_frames()), (1, 8), "the dropped frames are a gap, where they were lost");
        // Closing stops publishing and forgets the picture.
        h.close(&ring);
        assert!(!ring.is_enabled() && h.is_empty() && h.latest().is_none() && h.gaps() == 0);
    }

    #[test]
    fn the_newest_frame_is_described_from_its_own_numbers() {
        let mut bands = [0.0f32; DISPLAY_BINS];
        assert_eq!(loudest(&bands), None);
        assert!(describe(&bands, Some(48_000.0)).contains("silent"));
        bands[10] = 0.001;
        bands[70] = (FULL_SCALE_COEFFICIENT * 10f64.powf(-12.0 / 20.0)) as f32;
        assert_eq!(loudest(&bands).map(|(b, _)| b), Some(70));
        let text = describe(&bands, Some(48_000.0));
        assert!(text.contains("-12.0 dBFS") && text.contains(&format_hz(band_centre_hz(70, 48_000.0))), "{text}");
        assert!(describe(&bands, None).contains("band 70"));
        let quiet = [1e-9f32; DISPLAY_BINS];
        assert!(describe(&quiet, Some(48_000.0)).contains("below the scale"));
        assert_eq!((format_hz(440.0), format_hz(1234.0), format_hz(12_345.0)), ("440 Hz".into(), "1.23 kHz".into(), "12.3 kHz".into()));
    }
}
