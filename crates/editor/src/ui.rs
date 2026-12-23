//! The editor's widgets and behaviour, independent of any window system.
//!
//! [`EditorUi::draw`] is a plain egui function: the embedded window calls it
//! every frame, and the tests drive the very same function with real pointer
//! and keyboard input.
//!
//! The editor keeps no copy of the patch. Every frame it reads the values
//! from the [`HostPort`], so host automation and state restores show up by
//! themselves and nothing can be echoed back. Everything it shows as live
//! came from the audio thread through the port: the two spectrograms and
//! the erosion mask from the frames the engine published, the levels and
//! counters from its meter. The transfer curve is `mut_core`'s own warp map
//! evaluated for the values the controls are set to, and says so. The editor
//! changes the sound only through the port.
//!
//! The gesture handling, the preset file workflow and the meter liveness
//! rule are adapted from Attractor's `crates/editor/src/ui.rs` (same owner
//! and licence; ADR 0001 records the commit).

use crate::library::{self, LibraryError};
use crate::port::HostPort;
use crate::spectrogram::{self, History, Side, MAX_COLUMNS};
use crate::theme;
use crate::transfer::{self, Transfer};
use crate::views;
use egui::{Align, Layout, Rect, RichText, Sense, Vec2};
use mut_core::engine::{Meter, WET_KNEE};
use mut_core::params::{Group, ParamId, Patch, Transition, DESCRIPTORS, PARAM_COUNT, WARP_MODE_COUNT, WARP_MODE_NAMES};
use mut_core::presets::FACTORY;
use mut_core::spectral::telemetry::DISPLAY_BINS;
use mut_core::spectral::warp::{WarpMode, TRANSLATE_SPAN_HZ};
use mut_core::state::{Preset, MAX_NAME_BYTES};
use mut_core::{FFT_SIZE, HOP, LATENCY_FRAMES};
use std::path::PathBuf;

/// Seconds without a new publish after which telemetry is shown as "audio
/// not running" instead of a stale value.
pub const STALE_SECONDS: f64 = 1.0;
/// Status text when the plugin refuses an edit.
pub const QUEUE_FULL: &str = "The plugin is not taking edits right now (its edit queue is full)";
/// Status text when a patch is asked for in the middle of a drag.
pub const DRAG_OPEN: &str = "Finish the edit in progress first: a patch replaces every value at once";
/// Status text when the plugin could not take a whole patch.
pub const LOAD_REFUSED: &str = "The plugin could not take the patch right now: nothing was changed";
/// Share of a continuous control's travel one wheel notch moves it.
pub const WHEEL_STEP: f64 = 0.01;
/// What the preset selector shows when the patch is no factory preset and
/// not the user preset that was loaded last.
pub const EDITED: &str = "Edited";
/// Shown where levels would be when the port has no meter.
pub const NO_TELEMETRY: &str = "No telemetry in this host: levels and counters are not available";
/// Shown where levels would be when the audio thread is not publishing.
pub const NOT_RUNNING: &str = "Audio not running: no current levels";
/// Shown in the spectrogram's place when the port has no frame ring.
pub const NO_FRAMES_HERE: &str = "No spectral telemetry in this host";

/// The reasons a control does nothing with the current values.
pub mod reason {
    pub const WARP_ZERO: &str = "No effect: Warp is 0";
    pub const SHAPE_IN_MIRROR: &str = "No effect: Mirror does not use Shape";
    pub const PIVOT_IN_TRANSLATE: &str = "No effect: Translate does not use Pivot";
    pub const SHAPE_ZERO: &str = "No effect: Shape is 0, the map is the identity";
    pub const REPLICATION_ZERO: &str = "No effect: Replication is 0";
    pub const DIFFUSION_ZERO: &str = "No effect: Diffusion is 0";
    pub const EROSION_ZERO: &str = "No effect: Erosion is 0";
    pub const PATTERN_IDLE: &str = "No effect: Erosion and Phase Mutation are 0";
    pub const FEEDBACK_ZERO: &str = "No effect: Feedback is 0";
}

/// One operator section: its title and its controls, in display order.
#[derive(Clone, Copy, Debug)]
pub struct Section {
    pub title: &'static str,
    pub params: &'static [ParamId],
}

/// The operator sections in pipeline order (TDD 4 and 9). The pattern
/// section is the clock and seed of the two stages before it.
pub const SECTIONS: [Section; 8] = [
    Section { title: "1 WARP", params: &[ParamId::WarpMode, ParamId::WarpMix, ParamId::WarpShape, ParamId::PivotHz] },
    Section { title: "2 REPLICATION", params: &[ParamId::Replication, ParamId::IntervalSt] },
    Section { title: "3 DIFFUSION", params: &[ParamId::Diffusion, ParamId::RadiusBins] },
    Section { title: "4 EROSION", params: &[ParamId::Erosion, ParamId::Density] },
    Section { title: "5 PHASE MUTATION", params: &[ParamId::Phase] },
    Section { title: "PATTERN OF 4 AND 5", params: &[ParamId::EvolutionHz, ParamId::Seed] },
    Section { title: "6 FEEDBACK", params: &[ParamId::Feedback, ParamId::DriftBins] },
    Section { title: "7 PROTECT", params: &[ParamId::TransientProtect] },
];

/// The controls in the header.
pub const HEADER: [ParamId; 3] = [ParamId::Mix, ParamId::WetGainDb, ParamId::Bypass];

/// Every parameter that is edited with a slider.
pub fn slider_params() -> impl Iterator<Item = ParamId> {
    ParamId::ALL.into_iter().filter(|id| !matches!(id, ParamId::WarpMode | ParamId::Bypass))
}

/// Why the control of `id` changes nothing while the patch is `values`
/// (`None`: it has an effect). The control stays editable either way.
pub fn inactive_reason(values: &Patch, id: ParamId) -> Option<&'static str> {
    use ParamId as P;
    let mode = WarpMode::from_plain(values.get(P::WarpMode));
    let zero = |id: P| values.get(id) == 0.0;
    match id {
        P::WarpMode if zero(P::WarpMix) => Some(reason::WARP_ZERO),
        P::WarpMix if mode.is_identity(values.get(P::WarpShape)) => Some(reason::SHAPE_ZERO),
        P::WarpShape if zero(P::WarpMix) => Some(reason::WARP_ZERO),
        P::WarpShape if mode == WarpMode::Mirror => Some(reason::SHAPE_IN_MIRROR),
        P::PivotHz if zero(P::WarpMix) => Some(reason::WARP_ZERO),
        P::PivotHz if mode == WarpMode::Translate => Some(reason::PIVOT_IN_TRANSLATE),
        P::PivotHz if mode.is_identity(values.get(P::WarpShape)) => Some(reason::SHAPE_ZERO),
        P::IntervalSt if zero(P::Replication) => Some(reason::REPLICATION_ZERO),
        P::RadiusBins if zero(P::Diffusion) => Some(reason::DIFFUSION_ZERO),
        P::Density if zero(P::Erosion) => Some(reason::EROSION_ZERO),
        P::EvolutionHz | P::Seed if zero(P::Erosion) && zero(P::Phase) => Some(reason::PATTERN_IDLE),
        P::DriftBins if zero(P::Feedback) => Some(reason::FEEDBACK_ZERO),
        _ => None,
    }
}

/// What a control's value means in other units, for the controls that have
/// such a reading: the Bend exponent or the Translate shift, the copy
/// ratios, the Diffusion width and the Feedback drift in hertz at the
/// current sample rate, the period of the pattern.
pub fn detail(values: &Patch, sample_rate: Option<f64>, id: ParamId) -> Option<String> {
    use ParamId as P;
    let v = values.get(id);
    let bin_hz = sample_rate.map(|fs| fs / FFT_SIZE as f64);
    match id {
        P::WarpShape => match WarpMode::from_plain(values.get(P::WarpMode)) {
            WarpMode::Bend => Some(format!("frequency ratios to the power {:.3}", (2.0 * v).exp2())),
            WarpMode::Translate => Some(format!("shift {:+.0} Hz", TRANSLATE_SPAN_HZ * v)),
            WarpMode::Mirror => None,
        },
        P::IntervalSt => {
            let ratio = (v / 12.0).exp2();
            Some(format!("copies at {:.3} and {:.3} times the frequency", ratio, 1.0 / ratio))
        }
        P::RadiusBins => Some(match bin_hz {
            Some(hz) => format!("{:.1} Hz to each side", v * hz),
            None => "width in Hz: not active".to_owned(),
        }),
        P::EvolutionHz => Some(format!("one cycle of the pattern in {:.2} s", 1.0 / v)),
        P::DriftBins => Some(match (bin_hz, sample_rate) {
            (Some(hz), Some(fs)) => format!("{:+.1} Hz per frame, {:+.0} Hz/s", v * hz, v * hz * fs / HOP as f64),
            _ => "speed in Hz: not active".to_owned(),
        }),
        _ => None,
    }
}

/// `true` for the controls that have a line of their own for
/// [`inactive_reason`] and [`detail`].
fn has_subline(id: ParamId) -> bool {
    use ParamId as P;
    matches!(
        id,
        P::WarpMix | P::WarpShape | P::PivotHz | P::IntervalSt | P::RadiusBins | P::Density | P::EvolutionHz | P::Seed | P::DriftBins
    )
}

/// The help of a control: what it does, its range and default, and when a
/// change is heard.
pub fn tooltip(id: ParamId) -> String {
    let d = id.desc();
    let timing = match (d.group, d.transition) {
        (Group::Output, _) if id == ParamId::WetGainDb => {
            "Acts per sample, on the wet signal only: the dry signal is never changed. Glides over about 20 ms.".to_owned()
        }
        (Group::Output, Transition::Ramp(ms)) => format!("Acts per sample: a {ms:.0} ms crossfade."),
        (Group::Output, _) => "Acts per sample. Glides over about 10 ms.".to_owned(),
        (_, Transition::Frame) => "Spectral control: taken at the next analysis frame (every 512 samples).".to_owned(),
        (_, Transition::Smooth(ms) | Transition::SmoothLog(ms) | Transition::SmoothGain(ms) | Transition::Ramp(ms)) => {
            format!("Spectral control: takes effect per analysis frame (every 512 samples), gliding over about {ms:.0} ms.")
        }
    };
    let reset = if id == ParamId::Bypass { "" } else { "; double-click the name for the default" };
    format!("{}\n{} to {}, default {}{reset}.\n{timing}", d.help, d.format_plain(d.min), d.format_plain(d.max), d.format_plain(d.default))
}

/// The complete patch as the plugin currently has it.
pub fn snapshot(port: &dyn HostPort) -> Patch {
    Patch(std::array::from_fn(|i| port.param(DESCRIPTORS[i].id)))
}

/// Index of the factory preset whose patch is exactly `values`.
pub fn matching_factory(values: &Patch) -> Option<usize> {
    FACTORY.iter().position(|p| p.patch() == *values)
}

/// How many columns the operator sections are laid out in.
pub fn column_count(width: f32) -> usize {
    if width >= 1400.0 {
        4
    } else if width >= 1010.0 {
        3
    } else {
        2
    }
}

/// Which sections go into which column.
fn column_layout(columns: usize) -> &'static [&'static [usize]] {
    match columns {
        2 => &[&[0, 1, 2], &[3, 4, 5, 6, 7]],
        3 => &[&[0, 1], &[2, 3, 4], &[5, 6, 7]],
        _ => &[&[0], &[1, 2], &[3, 4, 5], &[6, 7]],
    }
}

/// Room kept free at the right edge for the vertical scroll bar, which
/// floats over the content when the window is too short for all of it.
const SCROLL_GUTTER: f32 = 10.0;
/// Width of the value field of an operator control: room for the widest
/// text any of them shows.
pub const VALUE_WIDTH: f32 = 118.0;
/// Width of the value field of Mix and Wet Gain in the header.
pub const HEADER_VALUE_WIDTH: f32 = 68.0;
/// Narrowest content the layout is made for: the minimum window less its
/// margins and the scroll bar's gutter.
const MIN_CONTENT_WIDTH: f32 = 780.0 - 16.0 - SCROLL_GUTTER;
/// Smallest and largest height of the spectrogram and transfer view.
const MAIN_HEIGHT: (f32, f32) = (250.0, 1200.0);

/// Widths of one control row.
#[derive(Clone, Copy)]
struct Metrics {
    label: f32,
    slider: f32,
    value: f32,
}

/// The largest of the last few meter readings: steadies the read-out
/// without inventing a decay. Every value shown was measured.
#[derive(Clone, Copy, Debug, Default)]
struct Hold {
    readings: [[f32; 5]; Hold::LEN],
    next: usize,
}

impl Hold {
    const LEN: usize = 12;

    fn push(&mut self, reading: [f32; 5]) {
        self.readings[self.next] = reading;
        self.next = (self.next + 1) % Hold::LEN;
    }

    fn max(&self) -> [f32; 5] {
        let mut out = [0.0f32; 5];
        for r in &self.readings {
            for (o, v) in out.iter_mut().zip(r) {
                *o = o.max(*v);
            }
        }
        out
    }
}

/// The measured levels the read-outs show: each the largest of the last
/// twelve readings the audio thread published.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Levels {
    /// Input peak, larger of the channels.
    pub input: f32,
    /// Wet peak after Wet Gain, before the ceiling.
    pub wet_pre: f32,
    /// Wet peak after the ceiling.
    pub wet_post: f32,
    /// Output peak, larger of the channels.
    pub output: f32,
    /// Largest transient blend.
    pub transient: f32,
}

/// Editor view state. Holds nothing the plugin needs to persist.
pub struct EditorUi {
    /// Parameter whose slider is being dragged inside a begun gesture.
    dragging: Option<ParamId>,
    /// A drag that a state restore interrupted: ignored until it ends.
    suppressed: Option<ParamId>,
    seen_restores: Option<u32>,
    /// Parameter whose value is being typed, and the text so far.
    editing: Option<ParamId>,
    edit_text: String,
    edit_focus: bool,
    /// Last user-visible message.
    pub status: String,
    /// Factory preset the previous and next buttons count from.
    last_factory: usize,
    /// The user preset loaded last, shown by name while the patch is still it.
    user_loaded: Option<(String, Patch)>,
    library_open: bool,
    save_name: String,
    import_path: String,
    confirm_overwrite: bool,
    /// Folder for user presets (`None`: unavailable).
    pub preset_dir: Option<PathBuf>,
    listing: Vec<(String, PathBuf)>,
    meter: Meter,
    meter_seq: Option<u32>,
    meter_time: Option<f64>,
    hold: Hold,
    history: History,
    frames_time: Option<f64>,
    textures: Option<[egui::TextureHandle; 2]>,
    pixels: Vec<egui::Color32>,
    painted: Option<(u64, usize)>,
    transfer: Option<Transfer>,
    mask_shown: Option<[f32; DISPLAY_BINS]>,
    /// Height of everything under the main view in the last frame.
    below_height: Option<f32>,
    rects: [Option<Rect>; PARAM_COUNT],
    mode_rects: [Option<Rect>; WARP_MODE_COUNT],
    spectrogram_rects: Option<[Rect; 2]>,
    transfer_rect: Option<Rect>,
    mask_rect: Option<Rect>,
}

impl std::fmt::Debug for EditorUi {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EditorUi")
            .field("dragging", &self.dragging)
            .field("editing", &self.editing)
            .field("status", &self.status)
            .field("columns", &self.history.len())
            .finish_non_exhaustive()
    }
}

impl Default for EditorUi {
    fn default() -> Self {
        Self::new()
    }
}

impl EditorUi {
    pub fn new() -> Self {
        EditorUi {
            dragging: None,
            suppressed: None,
            seen_restores: None,
            editing: None,
            edit_text: String::new(),
            edit_focus: false,
            status: String::new(),
            last_factory: 0,
            user_loaded: None,
            library_open: false,
            save_name: String::new(),
            import_path: String::new(),
            confirm_overwrite: false,
            preset_dir: library::user_preset_dir(),
            listing: Vec::new(),
            meter: Meter::default(),
            meter_seq: None,
            meter_time: None,
            hold: Hold::default(),
            history: History::new(),
            frames_time: None,
            textures: None,
            pixels: Vec::with_capacity(MAX_COLUMNS * DISPLAY_BINS),
            painted: None,
            transfer: None,
            mask_shown: None,
            below_height: None,
            rects: [None; PARAM_COUNT],
            mode_rects: [None; WARP_MODE_COUNT],
            spectrogram_rects: None,
            transfer_rect: None,
            mask_rect: None,
        }
    }

    /// The frames the spectrograms are drawn from.
    pub fn history(&self) -> &History {
        &self.history
    }

    /// The map the transfer view of the last frame drew (`None` while the
    /// plugin is not active).
    pub fn transfer(&self) -> Option<&Transfer> {
        self.transfer.as_ref()
    }

    /// The erosion gains the mask strip of the last frame drew (`None`
    /// when it drew none).
    pub fn mask(&self) -> Option<&[f32; DISPLAY_BINS]> {
        self.mask_shown.as_ref()
    }

    /// The parameter currently being dragged, if any.
    pub fn dragging(&self) -> Option<ParamId> {
        self.dragging
    }

    /// Where the main control of `id` was drawn in the last frame: its
    /// slider, or for Warp Mode the button of the current mode, or the
    /// Bypass button.
    pub fn control_rect(&self, id: ParamId) -> Option<Rect> {
        self.rects[id.index()]
    }

    /// Where the button of warp mode `mode` (0, 1, 2) was drawn in the last frame.
    pub fn mode_button_rect(&self, mode: usize) -> Option<Rect> {
        self.mode_rects.get(mode).copied().flatten()
    }

    /// Where the pictures of the input and the wet spectrogram were drawn
    /// in the last frame.
    pub fn spectrogram_rects(&self) -> Option<[Rect; 2]> {
        self.spectrogram_rects
    }

    /// Where the transfer plot was drawn in the last frame.
    pub fn transfer_rect(&self) -> Option<Rect> {
        self.transfer_rect
    }

    /// Where the erosion mask strip was drawn in the last frame.
    pub fn mask_rect(&self) -> Option<Rect> {
        self.mask_rect
    }

    /// The measured levels the read-outs show (`None` unless the meter is live).
    pub fn levels(&self) -> Option<Levels> {
        if !self.meter_live() {
            return None;
        }
        let [input, wet_pre, wet_post, output, transient] = self.hold.max();
        Some(Levels { input, wet_pre, wet_post, output, transient })
    }

    /// The editor is going away, possibly in the middle of a drag: ends the
    /// open gesture so the host is not left waiting for it, and stops the
    /// audio thread publishing frames nobody looks at.
    pub fn closing(&mut self, port: &dyn HostPort) {
        if let Some(id) = self.dragging.take() {
            port.end(id);
        }
        self.suppressed = None;
        self.editing = None;
        if let Some(ring) = port.telemetry() {
            self.history.close(ring);
        }
        self.frames_time = None;
        self.painted = None;
    }

    /// Reads the meter. `false`: this port has none.
    fn poll_meter(&mut self, port: &dyn HostPort, now: f64) -> bool {
        let Some(reading) = port.meter() else { return false };
        // No complete reading this time counts as nothing new.
        let Some((m, seq)) = reading else { return true };
        match self.meter_seq {
            // The first reading only says where the counter stands: what it
            // holds may have been published long ago.
            None => self.meter_seq = Some(seq),
            Some(seen) if seen != seq => {
                // The counter moves only when the audio thread publishes.
                self.meter_seq = Some(seq);
                self.meter_time = Some(now);
                self.meter = m;
                self.hold.push([
                    m.input_peak[0].max(m.input_peak[1]),
                    m.wet_pre_peak,
                    m.wet_post_peak,
                    m.output_peak[0].max(m.output_peak[1]),
                    m.transient,
                ]);
            }
            Some(_) => {}
        }
        true
    }

    /// Whether real, current audio telemetry is available.
    pub fn meter_live(&self) -> bool {
        self.meter_time.is_some()
    }

    /// Whether spectral frames arrived within the last [`STALE_SECONDS`].
    pub fn frames_live(&self) -> bool {
        self.frames_time.is_some()
    }

    fn poll_frames(&mut self, port: &dyn HostPort, now: f64) {
        if let Some(ring) = port.telemetry() {
            if self.history.poll(ring) > 0 {
                self.frames_time = Some(now);
            }
        }
    }

    /// Forgets readings that are older than [`STALE_SECONDS`].
    fn expire(&mut self, now: f64) {
        if self.meter_time.is_some_and(|t| now - t > STALE_SECONDS) {
            self.meter_time = None;
            self.hold = Hold::default();
        }
        if self.frames_time.is_some_and(|t| now - t > STALE_SECONDS) {
            self.frames_time = None;
        }
    }

    /// A state restore replaced the patch: an open drag is over (the host
    /// gets its end), and the rest of that drag is ignored.
    fn follow_restores(&mut self, port: &dyn HostPort) {
        let now = port.restore_generation();
        if self.seen_restores.is_some_and(|seen| seen != now) {
            if let Some(id) = self.dragging.take() {
                port.end(id);
                self.suppressed = Some(id);
            }
            self.editing = None;
            self.status = "The host restored a state".into();
        }
        self.seen_restores = Some(now);
    }

    /// One complete gesture: begin, value, end. `false` (and a status
    /// line) if the plugin refused it.
    fn set_once(&mut self, port: &dyn HostPort, id: ParamId, plain: f64) -> bool {
        // The queue can have room for a gesture's begin and end but not for
        // its value: that counts as refused too.
        let rejected = port.rejected_edits();
        let taken = port.begin(id) && {
            port.set(id, plain);
            port.end(id);
            port.rejected_edits() == rejected
        };
        if !taken {
            self.status = QUEUE_FULL.into();
        }
        taken
    }

    /// Replaces the whole patch through the port, as one call. Never while
    /// a gesture is open. Says what happened in the status line and returns
    /// whether the patch is now `patch`.
    fn load(&mut self, port: &dyn HostPort, patch: &Patch, name: &str) -> bool {
        if self.dragging.is_some() {
            self.status = DRAG_OPEN.into();
            return false;
        }
        self.editing = None;
        if snapshot(port) == *patch {
            self.status = format!("{name}: already loaded");
            return true;
        }
        if port.load_patch(patch) {
            self.status = format!("Loaded {name}");
            true
        } else {
            self.status = LOAD_REFUSED.into();
            false
        }
    }

    /// Draws the whole editor.
    pub fn draw(&mut self, ui: &mut egui::Ui, port: &dyn HostPort) {
        theme::apply(ui.ctx());
        let now = ui.input(|i| i.time);
        self.follow_restores(port);
        let has_meter = self.poll_meter(port, now);
        self.poll_frames(port, now);
        self.expire(now);
        let values = snapshot(port);
        let sample_rate = port.sample_rate().filter(|fs| fs.is_finite() && *fs > 0.0);
        self.transfer = sample_rate.map(|fs| Transfer::compute(&values, fs));
        self.rects = [None; PARAM_COUNT];
        self.mode_rects = [None; WARP_MODE_COUNT];
        self.mask_shown = None;
        egui::Frame::new().fill(theme::BG).inner_margin(8.0).show(ui, |ui| {
            egui::ScrollArea::both().auto_shrink([false, false]).show(ui, |ui| {
                let width = (ui.available_width() - SCROLL_GUTTER).max(MIN_CONTENT_WIDTH).floor();
                self.header(ui, port, &values, sample_rate, width);
                ui.separator();
                let columns = column_count(width);
                let below = self.below_height.unwrap_or(if columns == 2 { 420.0 } else { 330.0 });
                let height = (ui.available_height() - below).clamp(MAIN_HEIGHT.0, MAIN_HEIGHT.1).floor();
                self.main_view(ui, port, &values, sample_rate, width, height);
                let main_bottom = ui.cursor().top();
                ui.separator();
                self.operators(ui, port, &values, sample_rate, width, columns);
                ui.separator();
                self.readouts(ui, port, sample_rate, has_meter, width);
                if self.library_open {
                    ui.separator();
                    self.library(ui, port);
                }
                self.status_line(ui, port, &values);
                // Keeps the last row clear of the scroll bar that floats over the bottom edge.
                ui.add_space(12.0);
                let below_now = ui.cursor().top() - main_bottom;
                if self.below_height.is_none_or(|b| (b - below_now).abs() > 0.5) {
                    // The main view takes the room the rest leaves: lay out once more with the measured height.
                    self.below_height = Some(below_now);
                    ui.ctx().request_repaint();
                }
            });
        });
    }

    fn header(&mut self, ui: &mut egui::Ui, port: &dyn HostPort, values: &Patch, sample_rate: Option<f64>, width: f32) {
        ui.set_min_width(width);
        ui.horizontal_wrapped(|ui| {
            ui.set_max_width(width);
            ui.label(RichText::new("MUTATION").strong().color(theme::ACCENT));

            // Preset selector: previous, chooser, next.
            let current = matching_factory(values);
            if let Some(i) = current {
                self.last_factory = i;
            }
            let mut pick: Option<usize> = None;
            if ui.button("<").on_hover_text("Previous factory preset").clicked() {
                pick = Some((self.last_factory + FACTORY.len() - 1) % FACTORY.len());
            }
            let shown = match (current, &self.user_loaded) {
                (Some(i), _) => FACTORY[i].name.to_owned(),
                (None, Some((name, patch))) if patch == values => name.clone(),
                _ => EDITED.to_owned(),
            };
            ui.label("Preset");
            let combo = egui::ComboBox::from_id_salt("preset").selected_text(shown.clone()).width(178.0).height(460.0).show_ui(ui, |ui| {
                for (i, p) in FACTORY.iter().enumerate() {
                    if ui.selectable_label(current == Some(i), p.name).on_hover_text(p.description).clicked() {
                        pick = Some(i);
                    }
                }
            });
            // The accessible name carries what is selected, so assistive tools (and tests) read it.
            combo.response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::ComboBox, true, format!("Preset: {shown}")));
            if ui.button(">").on_hover_text("Next factory preset").clicked() {
                pick = Some(if current.is_some() { (self.last_factory + 1) % FACTORY.len() } else { self.last_factory });
            }
            if let Some(i) = pick {
                if self.load(port, &FACTORY[i].patch(), FACTORY[i].name) {
                    self.last_factory = i;
                }
            }
            if ui.button("Defaults").on_hover_text("Every control back to its default: the neutral patch (the Reference preset)").clicked()
            {
                let _ = self.load(port, &Patch::default(), "the defaults");
            }
            if ui.selectable_label(self.library_open, "Save / Load").on_hover_text("Your own preset files").clicked() {
                self.library_open = !self.library_open;
                if self.library_open {
                    self.refresh_listing();
                }
            }
            self.bypass_button(ui, port, values);
        });
        ui.horizontal_wrapped(|ui| {
            ui.set_max_width(width);
            let metrics = Metrics { label: 56.0, slider: if width < 900.0 { 80.0 } else { 110.0 }, value: HEADER_VALUE_WIDTH };
            for id in [ParamId::Mix, ParamId::WetGainDb] {
                ui.horizontal(|ui| self.param_controls(ui, port, id, metrics, false));
            }
            let latency = match sample_rate {
                Some(fs) => {
                    format!("Latency {LATENCY_FRAMES} samples / {:.2} ms at {:.1} kHz", LATENCY_FRAMES as f64 * 1000.0 / fs, fs / 1000.0)
                }
                None => format!("Latency {LATENCY_FRAMES} samples / not active"),
            };
            // One piece: it moves to a row of its own before it is broken in two.
            ui.add(egui::Label::new(RichText::new(latency).color(theme::DIM)).extend()).on_hover_text(
                "Fixed: the analysis window of 2048 samples. It is the same for every patch, Mix and Bypass, and the dry signal is delayed by it too.",
            );
        });
    }

    fn bypass_button(&mut self, ui: &mut egui::Ui, port: &dyn HostPort, values: &Patch) {
        let id = ParamId::Bypass;
        let on = values.get(id) >= 0.5;
        let button = egui::Button::new(RichText::new("Bypass").color(if on { theme::BG } else { theme::TEXT }).strong())
            .fill(if on { theme::WARN } else { theme::RAISED })
            .min_size(Vec2::new(62.0, 20.0));
        let resp = ui.add(button).on_hover_text(tooltip(id));
        resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, "Bypass"));
        self.rects[id.index()] = Some(resp.rect);
        if resp.clicked() {
            let _ = self.set_once(port, id, if on { 0.0 } else { 1.0 });
        }
    }

    /// The two spectrograms and, beside them, the transfer view.
    fn main_view(&mut self, ui: &mut egui::Ui, port: &dyn HostPort, values: &Patch, sample_rate: Option<f64>, width: f32, height: f32) {
        let gap = 10.0;
        let transfer_width = (width * 0.3).clamp(232.0, 420.0).floor();
        let spectrogram_width = width - transfer_width - gap;
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            ui.vertical(|ui| self.spectrogram_panel(ui, port, sample_rate, spectrogram_width, height));
            ui.vertical(|ui| self.transfer_panel(ui, port, values, transfer_width, height));
        });
    }

    fn spectrogram_panel(&mut self, ui: &mut egui::Ui, port: &dyn HostPort, sample_rate: Option<f64>, width: f32, height: f32) {
        ui.set_width(width);
        ui.spacing_mut().item_spacing.y = 2.0;
        const CAPTION: f32 = 15.0;
        const AXIS: f32 = 12.0;
        let plot_height = ((height - 3.0 * CAPTION - AXIS - 6.0 * 2.0) * 0.5).floor().max(40.0);
        let has_ring = port.telemetry().is_some();
        let latest = self.history.latest().copied();
        let small = |text: String, colour: egui::Color32| egui::Label::new(RichText::new(text).size(11.0).color(colour)).truncate();
        let caption = |side: Side| match (&latest, side) {
            (Some(f), Side::Input) => format!("Input frame · {}", spectrogram::describe(&f.input, sample_rate)),
            (Some(f), Side::Wet) => {
                format!("Wet frame before overlap-add, wet gain and ceiling · {}", spectrogram::describe(&f.output, sample_rate))
            }
            (None, Side::Input) => "Input frame".to_owned(),
            (None, Side::Wet) => "Wet frame before overlap-add, wet gain and ceiling".to_owned(),
        };

        // The image rows follow the plot's height in pixels; the image is repainted when a column arrived.
        let rows = spectrogram::rows_for(plot_height * ui.ctx().pixels_per_point());
        let textures = self.textures.get_or_insert_with(|| {
            let blank = || egui::ColorImage::filled([MAX_COLUMNS, 1], egui::Color32::TRANSPARENT);
            [
                ui.ctx().load_texture("mutation-input-spectrogram", blank(), egui::TextureOptions::NEAREST),
                ui.ctx().load_texture("mutation-wet-spectrogram", blank(), egui::TextureOptions::NEAREST),
            ]
        });
        if self.painted != Some((self.history.revision(), rows)) {
            for (texture, side) in textures.iter_mut().zip([Side::Input, Side::Wet]) {
                self.history.paint_into(side, rows, &mut self.pixels);
                texture.set(egui::ColorImage::new([MAX_COLUMNS, rows], self.pixels.clone()), egui::TextureOptions::NEAREST);
            }
            self.painted = Some((self.history.revision(), rows));
        }
        let ids = [textures[0].id(), textures[1].id()];

        let message = if !has_ring {
            Some(NO_FRAMES_HERE)
        } else if !self.history.is_empty() {
            None
        } else if self.meter_live() {
            Some("Waiting for the first frame")
        } else {
            Some("Audio not running: no frames received")
        };

        ui.horizontal(|ui| {
            ui.set_height(CAPTION);
            ui.allocate_ui_with_layout(Vec2::new(width - views::LEGEND_WIDTH - 10.0, CAPTION), Layout::left_to_right(Align::Center), |ui| {
                ui.set_min_width(width - views::LEGEND_WIDTH - 10.0);
                ui.add(small(caption(Side::Input), theme::TEXT))
                    .on_hover_text("The analysis frames of the input, newest at the right. The text is read from the newest frame received.");
            });
            let (legend, painter) = ui.allocate_painter(Vec2::new(views::LEGEND_WIDTH, CAPTION), Sense::hover());
            views::paint_legend(&painter, legend.rect);
            legend.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, true, "Colour scale -90 to 0 dBFS"));
            legend.on_hover_text(
                "0 dBFS is a full-scale sine centred on an FFT bin. A sine between two bins reads up to about 1.4 dB lower; noise reads by its level per band. Each band shows the loudest FFT bin it covers.",
            );
        });
        let mut rects = [Rect::NOTHING; 2];
        for (i, (side, name)) in [(Side::Input, "Input spectrogram"), (Side::Wet, "Wet spectrogram")].into_iter().enumerate() {
            if side == Side::Wet {
                ui.allocate_ui_with_layout(Vec2::new(width, CAPTION), Layout::left_to_right(Align::Center), |ui| {
                    ui.set_min_size(Vec2::new(width, CAPTION));
                    ui.add(small(caption(Side::Wet), theme::TEXT)).on_hover_text(
                        "The wet spectral frames after every operator and the transient blend, before overlap-add, Wet Gain and the ceiling: not the output samples. The text is read from the newest frame received.",
                    );
                });
            }
            let (resp, painter) = ui.allocate_painter(Vec2::new(width, plot_height), Sense::hover());
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, true, name));
            views::paint_spectrogram(&painter, resp.rect, Some(ids[i]), &self.history, sample_rate, message);
            rects[i] = views::plot_rect(resp.rect);
        }
        self.spectrogram_rects = Some(rects);
        let (axis, painter) = ui.allocate_painter(Vec2::new(width, AXIS), Sense::hover());
        views::paint_time_axis(&painter, axis.rect, sample_rate);

        // What the picture is, right now.
        let (text, colour) = if !has_ring {
            (NO_FRAMES_HERE.to_owned(), theme::DIM)
        } else {
            let ring = port.telemetry().expect("checked above");
            let counts = format!(
                "{} of {MAX_COLUMNS} columns · gaps {} ({} frames missing) · dropped {}",
                self.history.len(),
                self.history.gaps(),
                self.history.missing_frames(),
                self.history.dropped(ring)
            );
            if self.frames_live() {
                let frame = sample_rate.map_or_else(String::new, |fs| format!(" · {:.2} ms per column", HOP as f64 * 1000.0 / fs));
                (format!("Live{frame} · {counts}"), theme::TEXT)
            } else if self.history.is_empty() {
                ("Audio not running: no frames received".to_owned(), theme::WARN)
            } else if self.meter_live() {
                (format!("No frames are arriving: the picture does not move · {counts}"), theme::WARN)
            } else {
                (format!("Audio not running: the picture does not move · {counts}"), theme::WARN)
            }
        };
        ui.allocate_ui_with_layout(Vec2::new(width, CAPTION), Layout::left_to_right(Align::Center), |ui| {
            ui.set_min_size(Vec2::new(width, CAPTION));
            ui.add(small(text, colour)).on_hover_text(
                "Each column is one analysis frame (512 samples) as the audio thread published it, newest at the right; while no frame arrives the picture stands still. Frames that did not reach the editor are a marked gap column, whatever their number, and nothing is drawn across them. Dropped: frames the audio thread could not publish because the editor had not taken the earlier ones yet.",
            );
        });
    }

    fn transfer_panel(&mut self, ui: &mut egui::Ui, port: &dyn HostPort, values: &Patch, width: f32, height: f32) {
        ui.set_width(width);
        ui.spacing_mut().item_spacing.y = 2.0;
        const LINE: f32 = 14.0;
        const MASK_WIDTH: f32 = 30.0;
        let small = |text: String, colour: egui::Color32| egui::Label::new(RichText::new(text).size(11.0).color(colour)).truncate();
        let line = |ui: &mut egui::Ui, text: String, colour: egui::Color32| {
            ui.allocate_ui_with_layout(Vec2::new(width, LINE), Layout::left_to_right(Align::Center), |ui| {
                ui.set_min_size(Vec2::new(width, LINE));
                // The whole line on hover, for when the panel is too narrow for it.
                let whole = text.clone();
                ui.add(small(text, colour)).on_hover_text(whole);
            });
        };
        let transfer = self.transfer.clone();
        let routes = transfer.as_ref().map_or(1, |t| t.active().count());
        let plot_height = (height - (3 + routes) as f32 * (LINE + 2.0) - 2.0).floor().max(60.0);

        line(ui, "Transfer: input frequency to output frequency".to_owned(), theme::TEXT);
        let what = transfer.as_ref().map_or_else(|| "Not active: the map needs the sample rate".to_owned(), Transfer::describe_warp);
        line(ui, what, if transfer.as_ref().is_some_and(|t| t.identity.is_none()) { theme::ACCENT } else { theme::DIM });

        let (resp, painter) = ui.allocate_painter(Vec2::new(width, plot_height), Sense::hover());
        let plot = Rect::from_min_max(resp.rect.min, egui::pos2(resp.rect.right() - MASK_WIDTH - 6.0, resp.rect.bottom()));
        let strip = Rect::from_min_max(
            egui::pos2(resp.rect.right() - MASK_WIDTH, resp.rect.top() + transfer::DROP_STRIP),
            egui::pos2(resp.rect.right(), resp.rect.bottom() - transfer::DROP_STRIP),
        );
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Image, true, "Transfer curve"));
        resp.on_hover_text(
            "The frequency map of the values the controls are set to: the engine's own warp function and copy ratios. Left to right: input 30 Hz to Nyquist. Bottom to top: where it goes. A bar along the top or bottom edge marks input the route drops because its target is outside 0 Hz to Nyquist; nothing folds back. The engine glides to new values and fades a mode change over four frames.",
        );
        self.transfer_rect = Some(plot);
        self.mask_rect = Some(strip);
        match &transfer {
            Some(t) => transfer::paint(&painter, plot, t),
            None => {
                painter.rect_filled(plot, 3.0, theme::PANEL);
                painter.text(plot.center(), egui::Align2::CENTER_CENTER, "not active", egui::FontId::proportional(12.0), theme::DIM);
            }
        }
        // The erosion mask: the engine's gains of the newest frame, only while Erosion is on.
        let erosion = values.get(ParamId::Erosion);
        let mask = self.history.latest().filter(|_| erosion > 0.0 && port.telemetry().is_some()).map(|f| f.mask);
        let mask_note = match (&mask, erosion > 0.0) {
            (Some(_), _) if self.frames_live() => "right: erosion gain per band, newest frame",
            (Some(_), _) => "right: erosion gain per band, last frame received",
            (None, true) => "right: erosion mask (no frame received)",
            (None, false) => "right: erosion mask (Erosion is 0: none)",
        };
        match &mask {
            Some(m) => transfer::paint_mask(&painter, strip, m),
            None => {
                painter.rect_filled(strip, 2.0, theme::PANEL);
                painter.rect_stroke(strip, 2.0, egui::Stroke::new(1.0, theme::RAISED), egui::StrokeKind::Inside);
            }
        }
        self.mask_shown = mask;
        line(ui, mask_note.to_owned(), theme::DIM);
        if let Some(t) = &transfer {
            for route in t.active() {
                line(ui, t.describe_route(route.kind), route.kind.colour());
            }
        } else {
            line(ui, String::new(), theme::DIM);
        }
    }

    fn operators(&mut self, ui: &mut egui::Ui, port: &dyn HostPort, values: &Patch, sample_rate: Option<f64>, width: f32, columns: usize) {
        let gap = 14.0;
        let column_width = ((width - gap * (columns as f32 - 1.0)) / columns as f32).floor();
        let spacing = ui.spacing().item_spacing.x;
        let (label, value) = (98.0, VALUE_WIDTH);
        let metrics = Metrics { label, value, slider: (column_width - label - value - 2.0 * spacing).floor() };
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for sections in column_layout(columns) {
                ui.vertical(|ui| {
                    ui.set_width(column_width);
                    ui.spacing_mut().item_spacing.x = spacing;
                    for index in sections.iter() {
                        self.section(ui, port, values, sample_rate, &SECTIONS[*index], metrics);
                    }
                });
            }
        });
    }

    fn section(
        &mut self,
        ui: &mut egui::Ui,
        port: &dyn HostPort,
        values: &Patch,
        sample_rate: Option<f64>,
        section: &Section,
        metrics: Metrics,
    ) {
        ui.label(RichText::new(section.title).size(11.0).strong().color(theme::ACCENT));
        for id in section.params {
            if *id == ParamId::WarpMode {
                ui.horizontal(|ui| self.mode_selector(ui, port, values, metrics));
                continue;
            }
            let why = inactive_reason(values, *id);
            ui.horizontal(|ui| self.param_controls(ui, port, *id, metrics, why.is_some()));
            if has_subline(*id) {
                let (text, colour) = match why {
                    Some(why) => (why.to_owned(), theme::WARN.gamma_multiply(0.8)),
                    None => (detail(values, sample_rate, *id).unwrap_or_default(), theme::DIM),
                };
                let width = metrics.slider + metrics.value + ui.spacing().item_spacing.x;
                ui.horizontal(|ui| {
                    ui.add_space(metrics.label + ui.spacing().item_spacing.x);
                    ui.allocate_ui_with_layout(Vec2::new(width, 12.0), Layout::left_to_right(Align::Center), |ui| {
                        ui.set_min_size(Vec2::new(width, 12.0));
                        ui.add(egui::Label::new(RichText::new(text).size(10.5).color(colour)).truncate());
                    });
                });
            }
        }
        ui.add_space(3.0);
    }

    /// The three warp modes.
    fn mode_selector(&mut self, ui: &mut egui::Ui, port: &dyn HostPort, values: &Patch, metrics: Metrics) {
        let id = ParamId::WarpMode;
        let current = WarpMode::from_plain(values.get(id)) as usize;
        let idle = inactive_reason(values, id).is_some();
        self.name_label(ui, port, id, metrics.label, idle);
        for (i, name) in WARP_MODE_NAMES.iter().enumerate() {
            let on = i == current;
            let button = egui::Button::new(RichText::new(*name).color(if on { theme::BG } else { theme::TEXT }).strong())
                .fill(if on { theme::ACCENT.gamma_multiply(if idle { 0.6 } else { 1.0 }) } else { theme::RAISED })
                .min_size(Vec2::new(58.0, 20.0));
            let resp = ui.add(button).on_hover_text(tooltip(id));
            resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, *name));
            self.mode_rects[i] = Some(resp.rect);
            if on {
                self.rects[id.index()] = Some(resp.rect);
            }
            if resp.clicked() && !on {
                let _ = self.set_once(port, id, i as f64);
            }
        }
    }

    /// The name of a control. Double-click: back to the default.
    fn name_label(&mut self, ui: &mut egui::Ui, port: &dyn HostPort, id: ParamId, width: f32, idle: bool) -> egui::Response {
        let d = id.desc();
        let text = RichText::new(d.name).color(if idle { theme::DIM } else { theme::TEXT });
        let name = ui
            .allocate_ui_with_layout(Vec2::new(width, 18.0), Layout::left_to_right(Align::Center), |ui| {
                ui.set_min_size(Vec2::new(width, 18.0));
                ui.add(egui::Label::new(text).truncate().sense(Sense::click()))
            })
            .inner
            .on_hover_text(tooltip(id));
        if name.double_clicked() {
            let _ = self.set_once(port, id, d.default);
        }
        name
    }

    /// One slider with its name, its value field and its gesture handling.
    /// `idle`: the control changes nothing right now; it is dimmed and
    /// works all the same.
    fn param_controls(&mut self, ui: &mut egui::Ui, port: &dyn HostPort, id: ParamId, metrics: Metrics, idle: bool) {
        let d = id.desc();
        let plain = port.param(id);
        let name = self.name_label(ui, port, id, metrics.label, idle);
        // Whole-number controls slide in their own units, one step per key press.
        let (resp, value) = ui
            .scope(|ui| {
                ui.spacing_mut().slider_width = metrics.slider;
                if idle {
                    ui.multiply_opacity(0.45);
                }
                if d.is_stepped() {
                    let mut v = plain;
                    let resp = ui.add(egui::Slider::new(&mut v, d.min..=d.max).step_by(1.0).show_value(false));
                    (resp, v.round())
                } else {
                    let mut n = d.to_normalized(plain);
                    let resp = ui.add(egui::Slider::new(&mut n, 0.0..=1.0).show_value(false));
                    (resp, d.to_plain(n))
                }
            })
            .inner;
        let resp = resp.on_hover_text(tooltip(id));
        resp.widget_info(|| egui::WidgetInfo::slider(true, d.to_normalized(plain), d.name));
        self.rects[id.index()] = Some(resp.rect);

        if resp.drag_started() && self.suppressed != Some(id) {
            if port.begin(id) {
                self.dragging = Some(id);
            } else {
                self.suppressed = Some(id);
                self.status = QUEUE_FULL.into();
            }
        }
        if resp.changed() && self.suppressed != Some(id) {
            if self.dragging == Some(id) {
                port.set(id, value);
            } else if self.dragging.is_none() {
                // A click on the track or a keyboard step: a complete edit.
                let _ = self.set_once(port, id, value);
            }
        }
        if resp.drag_stopped() {
            if self.dragging == Some(id) {
                port.end(id);
                self.dragging = None;
            }
            if self.suppressed == Some(id) {
                self.suppressed = None;
            }
        }
        // The wheel over a slider moves it (one complete edit per notch) and does not scroll the page.
        if resp.hovered() && self.dragging.is_none() {
            let notches: i32 = ui.input(|i| {
                i.events
                    .iter()
                    .map(|e| match e {
                        egui::Event::MouseWheel { delta, .. } if delta.y > 0.0 => 1,
                        egui::Event::MouseWheel { delta, .. } if delta.y < 0.0 => -1,
                        _ => 0,
                    })
                    .sum()
            });
            ui.ctx().input_mut(|i| i.smooth_scroll_delta = Vec2::ZERO);
            if notches != 0 && self.suppressed != Some(id) {
                let now = port.param(id);
                let next = if d.is_stepped() {
                    now + notches as f64
                } else {
                    d.to_plain((d.to_normalized(now) + notches as f64 * WHEEL_STEP).clamp(0.0, 1.0))
                };
                if let Some(next) = d.sanitize_plain(next).filter(|v| *v != now) {
                    let _ = self.set_once(port, id, next);
                }
            }
        }

        // The value: click it to type one.
        let text = d.format_plain(port.param(id));
        ui.allocate_ui_with_layout(Vec2::new(metrics.value, 18.0), Layout::left_to_right(Align::Center), |ui| {
            ui.set_min_size(Vec2::new(metrics.value, 18.0));
            if self.editing == Some(id) {
                let edit = ui
                    .add(egui::TextEdit::singleline(&mut self.edit_text).desired_width(metrics.value - 10.0).char_limit(24).hint_text(text))
                    .labelled_by(name.id);
                if std::mem::take(&mut self.edit_focus) {
                    edit.request_focus();
                } else if edit.lost_focus() {
                    if ui.input(|i| i.key_pressed(egui::Key::Enter)) && !self.edit_text.trim().is_empty() {
                        if self.dragging.is_some() {
                            self.status = DRAG_OPEN.into();
                        } else {
                            match d.parse_plain(&self.edit_text) {
                                Some(v) => {
                                    let _ = self.set_once(port, id, v);
                                }
                                None => self.status = format!("\"{}\" is not a value for {}", self.edit_text.trim(), d.name),
                            }
                        }
                    }
                    self.editing = None;
                }
            } else {
                let colour = if idle { theme::COLD.gamma_multiply(0.6) } else { theme::COLD };
                let field = ui
                    .add(egui::Label::new(RichText::new(&text).color(colour).monospace()).truncate().sense(Sense::click()))
                    .on_hover_text("Click to type a value, then press Enter");
                field.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, format!("{} value {text}", d.name)));
                if field.clicked() {
                    self.editing = Some(id);
                    self.edit_text.clear();
                    self.edit_focus = true;
                }
            }
        });
    }

    /// Levels and counters: real measurements, or a plain statement that
    /// there are none.
    fn readouts(&mut self, ui: &mut egui::Ui, port: &dyn HostPort, sample_rate: Option<f64>, has_meter: bool, width: f32) {
        ui.set_max_width(width);
        ui.label(RichText::new("READOUTS: the processed samples").size(11.0).strong().color(theme::ACCENT)).on_hover_text(
            "Peaks of the samples themselves, after overlap-add: unlike the spectrograms, which show spectral frames before it.",
        );
        let chip = |ui: &mut egui::Ui, text: String, colour: egui::Color32, help: &str| {
            ui.label(RichText::new(text).size(11.5).color(colour)).on_hover_text(help);
        };
        if !has_meter {
            ui.label(RichText::new(NO_TELEMETRY).color(theme::DIM));
        } else if let Some(levels) = self.levels() {
            let m = self.meter;
            let shaping = levels.wet_pre > WET_KNEE as f32;
            // Four levels, as many to a row as fit: each is a name, its level and a bar.
            let meters = [
                ("Input", levels.input, false),
                ("Wet before ceiling", levels.wet_pre, shaping),
                ("Wet after ceiling", levels.wet_post, false),
                ("Output", levels.output, false),
            ];
            const METER_WIDTH: f32 = 262.0;
            let gap = ui.spacing().item_spacing.x;
            let per_row = (((width + gap) / (METER_WIDTH + gap)).floor() as usize).clamp(1, meters.len());
            for row in meters.chunks(per_row) {
                ui.horizontal(|ui| {
                    for (name, value, hot) in row {
                        ui.allocate_ui_with_layout(Vec2::new(METER_WIDTH, 16.0), Layout::left_to_right(Align::Center), |ui| {
                            ui.set_min_size(Vec2::new(METER_WIDTH, 16.0));
                            ui.allocate_ui_with_layout(Vec2::new(METER_WIDTH - 66.0 - gap, 16.0), Layout::left_to_right(Align::Center), |ui| {
                                ui.set_min_width(METER_WIDTH - 66.0 - gap);
                                ui.add(egui::Label::new(RichText::new(format!("{name} {}", views::format_db(*value))).monospace().size(11.5)).truncate())
                                    .on_hover_text("Largest sample peak of the last few readings from the audio thread (both channels). The bar runs from -60 to 0 dB.");
                            });
                            let (rect, _) = ui.allocate_exact_size(Vec2::new(58.0, 9.0), Sense::hover());
                            views::paint_bar(ui.painter(), rect, *value, *hot);
                        });
                    }
                });
            }
            ui.horizontal_wrapped(|ui| {
                let dim = |on: bool, colour: egui::Color32| if on { colour } else { theme::DIM };
                chip(
                    ui,
                    if shaping { "Ceiling active".to_owned() } else { "Ceiling idle".to_owned() },
                    dim(shaping, theme::WARN),
                    "The wet signal above 0.85 of full scale is rounded off so it never passes 0.99. Lower Wet Gain if this is active most of the time. The dry signal is not limited.",
                );
                chip(
                    ui,
                    format!("Ceiling changed {} samples", m.protected_samples),
                    dim(m.protected_samples > 0, theme::WARN),
                    "Wet samples the ceiling has changed since the engine was prepared or reset.",
                );
                chip(
                    ui,
                    format!("Protect blend {:.0} %", levels.transient * 100.0),
                    dim(levels.transient > 0.0, theme::TEXT),
                    "Largest share of the unprocessed spectrum restored on a detected attack in the last few readings (Protect times the detector's envelope).",
                );
                chip(
                    ui,
                    if m.feedback_norm > 0.0 { format!("Feedback memory {:.4}", m.feedback_norm) } else { "Feedback memory empty".to_owned() },
                    dim(m.feedback_norm > 0.0, theme::TEXT),
                    "Sum of the coefficient magnitudes of the remembered spectral frame. Empty: nothing recirculates.",
                );
                let tail = if m.quiet {
                    "Quiet: nothing left to sound".to_owned()
                } else {
                    match sample_rate {
                        Some(fs) => format!("Tail up to {} samples ({:.2} s)", m.tail_frames_left, m.tail_frames_left as f64 / fs),
                        None => format!("Tail up to {} samples", m.tail_frames_left),
                    }
                };
                chip(ui, tail, dim(!m.quiet, theme::TEXT), "A conservative bound on how long the output can still sound if the input stays silent from now on.");
                chip(
                    ui,
                    format!("Invalid input samples {}", m.invalid_samples),
                    dim(m.invalid_samples > 0, theme::WARN),
                    "Input samples that were not numbers or were beyond 8 times full scale; they were replaced or limited before processing.",
                );
                chip(
                    ui,
                    format!("DSP faults {}", m.dsp_faults),
                    dim(m.dsp_faults > 0, theme::HOT),
                    "Frames silenced because the transform produced a value that is not a number. Stays 0; if it does not, please report it.",
                );
                chip(
                    ui,
                    format!("Rejected event sets {}", m.rejected_event_sets),
                    dim(m.rejected_event_sets > 0, theme::WARN),
                    "Blocks whose parameter events were malformed or too many: none of them was applied, audio continued with the previous values.",
                );
                if m.ignored_events > 0 {
                    chip(ui, format!("Ignored events {}", m.ignored_events), theme::DIM, "Events for parameters this version does not have.");
                }
            });
        } else {
            ui.label(RichText::new(NOT_RUNNING).color(theme::DIM));
        }
        // What the editor itself counts, whether audio runs or not.
        ui.horizontal_wrapped(|ui| {
            if let Some(ring) = port.telemetry() {
                let (gaps, dropped) = (self.history.gaps(), self.history.dropped(ring));
                chip(
                    ui,
                    format!("Spectrogram gaps {gaps} · frames dropped {dropped}"),
                    if gaps > 0 || dropped > 0 { theme::WARN } else { theme::DIM },
                    "Frames the audio thread could not hand to the editor (it never waits for it). The sound is not affected; the picture marks each gap.",
                );
            }
            let rejected = port.rejected_edits();
            chip(
                ui,
                format!("Rejected edits {rejected}"),
                if rejected > 0 { theme::WARN } else { theme::DIM },
                "Edits made here that the plugin could not take because its edit queue was full.",
            );
            let refused = port.refused_reports();
            if refused > 0 {
                chip(
                    ui,
                    format!("Gesture reports dropped {refused}"),
                    theme::WARN,
                    "Begin or end reports the host kept refusing. The edits themselves were applied.",
                );
            }
        });
    }

    fn status_line(&mut self, ui: &mut egui::Ui, port: &dyn HostPort, values: &Patch) {
        let mut notes: Vec<&str> = Vec::new();
        if values.get(ParamId::Bypass) >= 0.5 {
            notes.push("Bypassed: the output is the delayed dry signal; processing continues inside, and the spectrograms show it");
        } else if values.get(ParamId::Mix) == 0.0 {
            notes.push("Mix is 0: the output is the delayed dry signal");
        }
        if port.rejected_edits() > 0 {
            notes.push("Some edits were rejected: the edit queue was full");
        }
        if !self.status.is_empty() || !notes.is_empty() {
            ui.separator();
        }
        if !self.status.is_empty() {
            ui.colored_label(theme::WARN, &self.status);
        }
        if !notes.is_empty() {
            ui.label(RichText::new(notes.join("   ·   ")).color(theme::DIM).small());
        }
    }

    fn refresh_listing(&mut self) {
        self.listing = self.preset_dir.as_deref().map(library::list).unwrap_or_default();
    }

    fn library(&mut self, ui: &mut egui::Ui, port: &dyn HostPort) {
        ui.label(RichText::new("PRESET FILES").size(11.0).strong().color(theme::ACCENT));
        match &self.preset_dir {
            Some(d) => ui.label(RichText::new(format!("Folder: {}", d.display())).color(theme::DIM).small()),
            None => ui.label(RichText::new("No preset folder is available on this system").color(theme::WARN)),
        };
        ui.horizontal(|ui| {
            let label = ui.label("Save as");
            let edit = ui
                .add(
                    egui::TextEdit::singleline(&mut self.save_name)
                        .char_limit(MAX_NAME_BYTES / 4)
                        .desired_width(160.0)
                        .hint_text("preset name"),
                )
                .labelled_by(label.id);
            if edit.changed() {
                self.confirm_overwrite = false;
            }
            let label = if self.confirm_overwrite { "Overwrite" } else { "Save" };
            if ui.button(label).clicked() {
                self.save(port);
            }
        });
        ui.horizontal(|ui| {
            let label = ui.label("Load file");
            ui.add(egui::TextEdit::singleline(&mut self.import_path).desired_width(300.0).hint_text("path to a .mutationpreset file"))
                .labelled_by(label.id);
            if ui.button("Load").clicked() {
                let path = PathBuf::from(self.import_path.trim());
                self.import(&path, port);
            }
        });
        let listing = self.listing.clone();
        if listing.is_empty() {
            ui.label(RichText::new("No saved presets yet").color(theme::DIM));
        }
        ui.horizontal_wrapped(|ui| {
            for (name, path) in listing {
                if ui.button(format!("Load {name}")).clicked() {
                    self.import(&path, port);
                }
            }
        });
    }

    fn save(&mut self, port: &dyn HostPort) {
        let Some(dir) = self.preset_dir.clone() else {
            self.status = LibraryError::NoDirectory.to_string();
            return;
        };
        let Ok(preset) = Preset::new(&self.save_name, "", &snapshot(port)) else {
            self.status = LibraryError::BadName.to_string();
            return;
        };
        match library::save(&dir, &preset, self.confirm_overwrite) {
            Ok(path) => {
                self.status = format!("Saved {}", path.display());
                self.confirm_overwrite = false;
                self.user_loaded = Some((preset.name.clone(), preset.patch));
                self.refresh_listing();
            }
            Err(LibraryError::Exists(path)) => {
                self.status = format!("{} already exists. Press Overwrite to replace it.", path.display());
                self.confirm_overwrite = true;
            }
            Err(e) => self.status = e.to_string(),
        }
    }

    /// Loads a preset file. On any error the current patch is untouched.
    fn import(&mut self, path: &std::path::Path, port: &dyn HostPort) {
        match library::load(path) {
            Ok(preset) => {
                if self.load(port, &preset.patch, &preset.name) {
                    self.user_loaded = Some((preset.name, preset.patch));
                }
                // A pending "Overwrite" question belonged to the sound that was just replaced.
                self.confirm_overwrite = false;
            }
            Err(e) => self.status = format!("{}: {e}", path.display()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ParamId as P;

    #[test]
    fn every_parameter_has_exactly_one_place() {
        let mut seen: Vec<ParamId> = SECTIONS.iter().flat_map(|s| s.params.iter().copied()).chain(HEADER).collect();
        assert_eq!(seen.len(), PARAM_COUNT);
        seen.sort();
        assert_eq!(seen, ParamId::ALL.to_vec());
        assert_eq!(slider_params().count(), PARAM_COUNT - 2);
        // The sections follow the pipeline: the groups of the schema appear in its order.
        let groups: Vec<Group> = SECTIONS.iter().map(|s| s.params[0].desc().group).collect();
        assert_eq!(
            groups,
            [
                Group::Warp,
                Group::Replication,
                Group::Diffusion,
                Group::Erosion,
                Group::Phase,
                Group::Motion,
                Group::Feedback,
                Group::Protect
            ]
        );
        for columns in 2..=4 {
            let order: Vec<usize> = column_layout(columns).iter().flat_map(|c| c.iter().copied()).collect();
            assert_eq!(order, (0..SECTIONS.len()).collect::<Vec<_>>(), "{columns} columns keep the order");
        }
        assert_eq!((column_count(764.0), column_count(1084.0), column_count(2184.0)), (2, 3, 4));
    }

    #[test]
    fn the_reasons_follow_what_the_engine_does_with_the_values() {
        let d = Patch::default();
        // The default patch: every secondary control is idle, and says which amount is zero.
        assert_eq!(inactive_reason(&d, P::WarpShape), Some(reason::WARP_ZERO));
        assert_eq!(inactive_reason(&d, P::PivotHz), Some(reason::WARP_ZERO));
        assert_eq!(inactive_reason(&d, P::WarpMode), Some(reason::WARP_ZERO));
        assert_eq!(inactive_reason(&d, P::WarpMix), Some(reason::SHAPE_ZERO));
        assert_eq!(inactive_reason(&d, P::IntervalSt), Some(reason::REPLICATION_ZERO));
        assert_eq!(inactive_reason(&d, P::RadiusBins), Some(reason::DIFFUSION_ZERO));
        assert_eq!(inactive_reason(&d, P::Density), Some(reason::EROSION_ZERO));
        assert_eq!(inactive_reason(&d, P::EvolutionHz), Some(reason::PATTERN_IDLE));
        assert_eq!(inactive_reason(&d, P::Seed), Some(reason::PATTERN_IDLE));
        assert_eq!(inactive_reason(&d, P::DriftBins), Some(reason::FEEDBACK_ZERO));
        for id in [P::Replication, P::Diffusion, P::Erosion, P::Phase, P::Feedback, P::TransientProtect, P::Mix, P::WetGainDb, P::Bypass] {
            assert_eq!(inactive_reason(&d, id), None, "{id:?} is never idle");
        }
        // Bend with a shape: everything in Warp works.
        let bend = d.with(P::WarpMix, 0.5).with(P::WarpShape, 0.2);
        for id in [P::WarpMode, P::WarpMix, P::WarpShape, P::PivotHz] {
            assert_eq!(inactive_reason(&bend, id), None, "{id:?}");
        }
        // Bend with Shape 0 is the identity whatever Warp and Pivot are.
        let flat = d.with(P::WarpMix, 0.5);
        assert_eq!(inactive_reason(&flat, P::WarpMix), Some(reason::SHAPE_ZERO));
        assert_eq!(inactive_reason(&flat, P::PivotHz), Some(reason::SHAPE_ZERO));
        assert_eq!(inactive_reason(&flat, P::WarpShape), None, "Shape is the control that would change it");
        // Translate ignores Pivot; Mirror ignores Shape and has no identity setting.
        let translate = bend.with(P::WarpMode, 1.0);
        assert_eq!(inactive_reason(&translate, P::PivotHz), Some(reason::PIVOT_IN_TRANSLATE));
        assert_eq!(inactive_reason(&translate, P::WarpShape), None);
        let mirror = d.with(P::WarpMix, 0.5).with(P::WarpMode, 2.0);
        assert_eq!(inactive_reason(&mirror, P::WarpShape), Some(reason::SHAPE_IN_MIRROR));
        assert_eq!(inactive_reason(&mirror, P::PivotHz), None);
        assert_eq!(inactive_reason(&mirror, P::WarpMix), None);
        // The pattern runs for either of its two users.
        for id in [P::Erosion, P::Phase] {
            let p = d.with(id, 0.3);
            assert_eq!(inactive_reason(&p, P::EvolutionHz), None);
            assert_eq!(inactive_reason(&p, P::Seed), None);
        }
        assert_eq!(inactive_reason(&d.with(P::Phase, 0.3), P::Density), Some(reason::EROSION_ZERO), "Density is Erosion's alone");
        // Each reason agrees with the engine's own neutrality test: a patch whose only
        // non-default values are idle controls is spectrally neutral.
        let idle_only = d
            .with(P::WarpShape, 0.7)
            .with(P::PivotHz, 300.0)
            .with(P::IntervalSt, 5.0)
            .with(P::RadiusBins, 9.0)
            .with(P::Density, 0.2)
            .with(P::Seed, 7.0)
            .with(P::DriftBins, 3.0);
        assert!(idle_only.is_spectrally_neutral());
        assert!(d.with(P::WarpMix, 1.0).with(P::PivotHz, 300.0).is_spectrally_neutral(), "Warp with Shape 0 in Bend");
    }

    #[test]
    fn details_are_the_controls_own_units_converted() {
        let d = Patch::default();
        assert_eq!(detail(&d.with(P::RadiusBins, 4.0), Some(48_000.0), P::RadiusBins).unwrap(), "93.8 Hz to each side");
        assert_eq!(detail(&d.with(P::RadiusBins, 4.0), Some(96_000.0), P::RadiusBins).unwrap(), "187.5 Hz to each side");
        assert_eq!(detail(&d, None, P::RadiusBins).unwrap(), "width in Hz: not active");
        // 1.5 bins per hop at 48 kHz: 1.5 * 23.4375 Hz per frame, 93.75 frames a second.
        assert_eq!(detail(&d.with(P::DriftBins, 1.5), Some(48_000.0), P::DriftBins).unwrap(), "+35.2 Hz per frame, +3296 Hz/s");
        assert_eq!(detail(&d.with(P::DriftBins, -2.0), Some(44_100.0), P::DriftBins).unwrap(), "-43.1 Hz per frame, -3709 Hz/s");
        assert_eq!(detail(&d, None, P::DriftBins).unwrap(), "speed in Hz: not active");
        assert_eq!(detail(&d.with(P::IntervalSt, 12.0), None, P::IntervalSt).unwrap(), "copies at 2.000 and 0.500 times the frequency");
        assert_eq!(detail(&d.with(P::IntervalSt, 7.0), None, P::IntervalSt).unwrap(), "copies at 1.498 and 0.667 times the frequency");
        assert_eq!(detail(&d.with(P::EvolutionHz, 0.25), None, P::EvolutionHz).unwrap(), "one cycle of the pattern in 4.00 s");
        assert_eq!(detail(&d.with(P::WarpShape, 0.5), None, P::WarpShape).unwrap(), "frequency ratios to the power 2.000");
        assert_eq!(detail(&d.with(P::WarpMode, 1.0).with(P::WarpShape, 0.075), None, P::WarpShape).unwrap(), "shift +150 Hz");
        assert_eq!(detail(&d.with(P::WarpMode, 2.0), None, P::WarpShape), None);
        assert_eq!(detail(&d, Some(48_000.0), P::Mix), None);
    }

    #[test]
    fn tooltips_say_when_a_change_is_heard() {
        for d in DESCRIPTORS.iter() {
            let tip = tooltip(d.id);
            assert!(tip.starts_with(d.help), "{}", d.key);
            if d.group == Group::Output {
                assert!(tip.contains("per sample"), "{}: {tip}", d.key);
            } else {
                assert!(tip.contains("analysis frame (every 512 samples)"), "{}: {tip}", d.key);
            }
        }
        assert!(tooltip(P::WetGainDb).contains("wet signal only"));
        assert!(tooltip(P::Erosion).contains("gliding over about 25 ms"));
        assert!(tooltip(P::Seed).contains("taken at the next analysis frame"));
        assert!(tooltip(P::Mix).contains("0.0 % to 100.0 %, default 100.0 %"));
    }

    #[test]
    fn the_hold_is_the_largest_recent_reading_and_nothing_else() {
        let mut h = Hold::default();
        assert_eq!(h.max(), [0.0; 5]);
        h.push([0.5, 0.1, 0.1, 0.4, 0.0]);
        h.push([0.2, 0.3, 0.1, 0.1, 0.2]);
        assert_eq!(h.max(), [0.5, 0.3, 0.1, 0.4, 0.2]);
        for _ in 0..Hold::LEN {
            h.push([0.25, 0.0, 0.0, 0.0, 0.0]);
        }
        assert_eq!(h.max(), [0.25, 0.0, 0.0, 0.0, 0.0], "older readings are gone, nothing decays in between");
    }
}
