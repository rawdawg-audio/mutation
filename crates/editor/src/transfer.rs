//! The transfer view: where the current settings send each input frequency.
//!
//! Nothing here is a model of the engine. The warped curve is
//! [`mut_core::spectral::warp::warp_hz`], the function the engine calls for
//! every moved spectral lobe; the copies multiply and divide by the same
//! `2^(I/12)`; the weights are [`mut_core::spectral::replicate::route_weights`].
//! A frequency whose target is not strictly between 0 Hz and Nyquist is
//! *dropped* by the engine (it never folds back), and is marked as dropped
//! here.
//!
//! The picture is the map of the values the controls are set to. The engine
//! glides to new values over some tens of milliseconds and fades a mode
//! change over four analysis frames; while it does, the sound is between two
//! such pictures.

use crate::spectrogram::{format_hz, hz_fraction};
use crate::theme;
use egui::{Align2, Color32, FontId, Pos2, Rect, Stroke};
use mut_core::params::{ParamId, Patch, WARP_MODE_NAMES};
use mut_core::spectral::replicate::{route, route_weights};
use mut_core::spectral::telemetry::{band_edge_hz, DISPLAY_BINS, DISPLAY_MIN_HZ};
use mut_core::spectral::warp::{pivot_limit_hz, warp_hz, WarpMode, TRANSLATE_SPAN_HZ};
use mut_core::FFT_SIZE;

/// Input frequencies the curves are evaluated at: the edges of the display
/// bands, 30 Hz to Nyquist.
pub const POINTS: usize = DISPLAY_BINS + 1;

/// The six routes a frame's spectrum is split into (TDD 4.1, 4.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouteKind {
    /// The original spectrum, untouched.
    Direct,
    /// Through the warp map.
    Warped,
    /// The unwarped spectrum, `2^(+I/12)` times its frequencies.
    CopyUp,
    /// The unwarped spectrum, `2^(-I/12)` times its frequencies.
    CopyDown,
    /// The warped spectrum, copied up.
    WarpedUp,
    /// The warped spectrum, copied down.
    WarpedDown,
}

impl RouteKind {
    pub const ALL: [RouteKind; 6] =
        [RouteKind::Direct, RouteKind::Warped, RouteKind::CopyUp, RouteKind::CopyDown, RouteKind::WarpedUp, RouteKind::WarpedDown];

    pub const fn is_warped(self) -> bool {
        matches!(self, RouteKind::Warped | RouteKind::WarpedUp | RouteKind::WarpedDown)
    }

    /// `+1` for an upper copy, `-1` for a lower one, `0` for a main branch.
    pub const fn copy(self) -> i32 {
        match self {
            RouteKind::CopyUp | RouteKind::WarpedUp => 1,
            RouteKind::CopyDown | RouteKind::WarpedDown => -1,
            _ => 0,
        }
    }

    /// Index of this route in the engine's own route table (`None` for the
    /// direct spectrum, which is not a transformed route).
    pub const fn engine_route(self) -> Option<usize> {
        match self {
            RouteKind::Direct => None,
            RouteKind::Warped => Some(route::WARP_MAIN),
            RouteKind::CopyUp => Some(route::PLAIN_UP),
            RouteKind::CopyDown => Some(route::PLAIN_DOWN),
            RouteKind::WarpedUp => Some(route::WARP_UP),
            RouteKind::WarpedDown => Some(route::WARP_DOWN),
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            RouteKind::Direct => "direct",
            RouteKind::Warped => "warped",
            RouteKind::CopyUp | RouteKind::CopyDown => "copy",
            RouteKind::WarpedUp | RouteKind::WarpedDown => "warped copy",
        }
    }

    pub const fn colour(self) -> Color32 {
        match self {
            RouteKind::Direct => Color32::from_rgb(200, 204, 222),
            RouteKind::Warped => theme::ACCENT,
            RouteKind::CopyUp | RouteKind::CopyDown => theme::COLD,
            RouteKind::WarpedUp | RouteKind::WarpedDown => Color32::from_rgb(196, 150, 255),
        }
    }
}

/// What happens to the contribution of one input frequency on one route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fate {
    /// Lands inside the plotted range.
    Shown,
    /// Lands between 0 Hz and the 30 Hz lower edge of the plot: it sounds,
    /// the plot does not reach that far down.
    BelowPlot,
    /// Its target is not strictly between 0 Hz and Nyquist: the engine drops it.
    Dropped,
}

/// `true` if the engine keeps a contribution mapped to `hz`.
#[inline]
pub fn in_band_hz(hz: f64, sample_rate: f64) -> bool {
    hz.is_finite() && hz > 0.0 && hz < sample_rate * 0.5
}

/// One route: its weight and where each input frequency goes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Route {
    pub kind: RouteKind,
    /// Share of the spectrum on this route (the six sum to one).
    pub weight: f64,
    /// Target frequency in hertz of each input frequency. May be negative,
    /// above Nyquist or not a number: see [`Route::fate`].
    pub mapped: [f64; POINTS],
}

impl Route {
    pub fn fate(&self, i: usize, sample_rate: f64) -> Fate {
        if self.kind == RouteKind::Direct {
            return Fate::Shown;
        }
        let f = self.mapped[i];
        if !in_band_hz(f, sample_rate) {
            Fate::Dropped
        } else if f < DISPLAY_MIN_HZ {
            Fate::BelowPlot
        } else {
            Fate::Shown
        }
    }
}

/// Input ranges a route drops, in hertz.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Dropped {
    /// Everything from 30 Hz up to this frequency is dropped.
    pub below: Option<f64>,
    /// Everything from this frequency up to Nyquist is dropped.
    pub above: Option<f64>,
    /// Dropped points that are in neither of those two ranges (a range in
    /// the middle of the band).
    pub inside: bool,
}

impl Dropped {
    pub fn any(&self) -> bool {
        self.below.is_some() || self.above.is_some() || self.inside
    }

    /// In words, or `None` if the route drops nothing.
    pub fn describe(&self, nyquist: f64) -> Option<String> {
        match (self.below, self.above) {
            (Some(b), _) if b >= nyquist => Some("drops everything".to_owned()),
            (Some(b), Some(a)) => Some(format!("drops input below {} and above {}", format_hz(b), format_hz(a))),
            (Some(b), None) => Some(format!("drops input below {}", format_hz(b))),
            (None, Some(a)) => Some(format!("drops input above {}", format_hz(a))),
            (None, None) if self.inside => Some("drops part of the band".to_owned()),
            (None, None) => None,
        }
    }
}

/// The map of one set of control values at one sample rate.
#[derive(Clone, Debug, PartialEq)]
pub struct Transfer {
    pub sample_rate: f64,
    pub mode: WarpMode,
    /// Warp amount as set.
    pub warp: f64,
    pub shape: f64,
    /// The pivot the engine uses: the control's value, limited to two bins
    /// below Nyquist.
    pub pivot_hz: f64,
    pub replication: f64,
    pub interval_st: f64,
    /// `2^(I/12)`.
    pub ratio: f64,
    /// Why the warp does nothing with these values, if it does nothing.
    pub identity: Option<&'static str>,
    pub input_hz: [f64; POINTS],
    pub routes: [Route; 6],
}

/// Shown when Warp is zero.
pub const IDENTITY_WARP_ZERO: &str = "Identity: Warp is 0";
/// Shown when Shape is zero in Bend or Translate.
pub const IDENTITY_SHAPE_ZERO: &str = "Identity: Shape is 0";

impl Transfer {
    /// Evaluates the map for `values` at `sample_rate`.
    pub fn compute(values: &Patch, sample_rate: f64) -> Transfer {
        let mode = WarpMode::from_plain(values.get(ParamId::WarpMode));
        let warp = values.get(ParamId::WarpMix);
        let shape = values.get(ParamId::WarpShape);
        let pivot_hz = values.get(ParamId::PivotHz).min(pivot_limit_hz(sample_rate, FFT_SIZE));
        let replication = values.get(ParamId::Replication);
        let interval_st = values.get(ParamId::IntervalSt);
        let ratio = (interval_st / 12.0).exp2();
        let identity = if warp == 0.0 {
            Some(IDENTITY_WARP_ZERO)
        } else if mode.is_identity(shape) {
            Some(IDENTITY_SHAPE_ZERO)
        } else {
            None
        };
        // The engine's own weights; the warped routes carry nothing while the map is the identity.
        let (direct, moved) = route_weights(if identity.is_some() { 0.0 } else { warp }, replication, 1.0);
        let input_hz: [f64; POINTS] = std::array::from_fn(|i| band_edge_hz(i, sample_rate));
        let routes = RouteKind::ALL.map(|kind| {
            let weight = kind.engine_route().map_or(direct, |r| moved[r]);
            let mapped = std::array::from_fn(|i| {
                let f = input_hz[i];
                let g = if kind.is_warped() { warp_hz(mode, shape, pivot_hz, f) } else { f };
                match kind.copy() {
                    1 => g * ratio,
                    -1 => g / ratio,
                    _ => g,
                }
            });
            Route { kind, weight, mapped }
        });
        Transfer { sample_rate, mode, warp, shape, pivot_hz, replication, interval_st, ratio, identity, input_hz, routes }
    }

    pub fn nyquist(&self) -> f64 {
        self.sample_rate * 0.5
    }

    pub fn route(&self, kind: RouteKind) -> &Route {
        &self.routes[RouteKind::ALL.iter().position(|k| *k == kind).expect("every kind is in ALL")]
    }

    /// The routes that carry part of the spectrum.
    pub fn active(&self) -> impl Iterator<Item = &Route> {
        self.routes.iter().filter(|r| r.weight > 0.0)
    }

    /// Where route `kind` sends input frequency `hz` (the same expression
    /// the sampled curve was built from).
    pub fn map(&self, kind: RouteKind, hz: f64) -> f64 {
        let g = if kind.is_warped() { warp_hz(self.mode, self.shape, self.pivot_hz, hz) } else { hz };
        match kind.copy() {
            1 => g * self.ratio,
            -1 => g / self.ratio,
            _ => g,
        }
    }

    /// Input frequency between `lo` (kept or dropped) and `hi` (the
    /// opposite) at which the route's target leaves the band, by bisection
    /// on the logarithmic axis.
    fn crossing(&self, kind: RouteKind, mut lo: f64, mut hi: f64) -> f64 {
        let kept = |f: f64| in_band_hz(self.map(kind, f), self.sample_rate);
        let lo_kept = kept(lo);
        for _ in 0..40 {
            let mid = (lo * hi).sqrt();
            if kept(mid) == lo_kept {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        (lo * hi).sqrt()
    }

    /// The input ranges route `kind` drops.
    pub fn dropped(&self, kind: RouteKind) -> Dropped {
        let route = self.route(kind);
        let gone: [bool; POINTS] = std::array::from_fn(|i| route.fate(i, self.sample_rate) == Fate::Dropped);
        let mut out = Dropped::default();
        if !gone.contains(&true) {
            return out;
        }
        // A run from the lower end.
        let low_run = gone.iter().take_while(|g| **g).count();
        if low_run == POINTS {
            out.below = Some(self.nyquist());
            return out;
        }
        if low_run > 0 {
            out.below = Some(self.crossing(kind, self.input_hz[low_run - 1], self.input_hz[low_run]));
        }
        // A run up to the upper end. The last point is Nyquist itself, which
        // a route that leaves frequencies in place maps to Nyquist: out of
        // band by definition, and not a range worth a mark on its own.
        let high_run = gone.iter().rev().take_while(|g| **g).count();
        let just_below_nyquist = self.nyquist() * (1.0 - 1e-9);
        if high_run > 1 || (high_run == 1 && !in_band_hz(self.map(kind, just_below_nyquist), self.sample_rate)) {
            let first = POINTS - high_run;
            out.above = Some(self.crossing(kind, self.input_hz[first - 1], self.input_hz[first]));
        }
        let end = POINTS - high_run.max(1);
        out.inside = gone[low_run..end].contains(&true);
        out
    }

    /// One line that says what the warp map is.
    pub fn describe_warp(&self) -> String {
        if let Some(why) = self.identity {
            return why.to_owned();
        }
        let name = WARP_MODE_NAMES[self.mode as usize];
        match self.mode {
            WarpMode::Bend => {
                format!("{name}: f' = P (f/P)^{:.3}, P = {}", (2.0 * self.shape).exp2(), format_hz(self.pivot_hz))
            }
            WarpMode::Translate => format!("{name}: f' = f {:+.0} Hz", TRANSLATE_SPAN_HZ * self.shape),
            WarpMode::Mirror => format!("{name}: f' = {} - f", format_hz(2.0 * self.pivot_hz)),
        }
    }

    /// The legend line of an active route: its share and what it drops.
    pub fn describe_route(&self, kind: RouteKind) -> String {
        let route = self.route(kind);
        let mut text = match kind.copy() {
            0 => format!("{} {:.1} %", kind.name(), route.weight * 100.0),
            c => format!("{} {:+.2} st {:.1} %", kind.name(), c as f64 * self.interval_st, route.weight * 100.0),
        };
        if let Some(d) = self.dropped(kind).describe(self.nyquist()) {
            text.push_str(" · ");
            text.push_str(&d);
        }
        text
    }
}

/// Where the pair (input frequency, target frequency) is drawn: input to
/// the right, target upwards, both logarithmic from 30 Hz to Nyquist.
/// `None` if either is off the plot.
pub fn plot_pos(rect: Rect, input_hz: f64, target_hz: f64, sample_rate: f64) -> Option<Pos2> {
    let x = hz_fraction(input_hz, sample_rate)?;
    let y = hz_fraction(target_hz, sample_rate)?;
    Some(Pos2::new(rect.left() + rect.width() * x as f32, rect.bottom() - rect.height() * y as f32))
}

/// Height of the strips at the top and bottom of the plot in which dropped
/// input ranges are marked.
pub const DROP_STRIP: f32 = 9.0;

/// Draws the axes, the active routes and their dropped ranges.
pub fn paint(painter: &egui::Painter, rect: Rect, t: &Transfer) {
    painter.rect_filled(rect, 3.0, theme::PANEL);
    let fs = t.sample_rate;
    // The axes run inside the two strips that mark dropped ranges.
    let plot = Rect::from_min_max(Pos2::new(rect.left(), rect.top() + DROP_STRIP), Pos2::new(rect.right(), rect.bottom() - DROP_STRIP));
    let grid = Stroke::new(1.0, theme::RAISED);
    let font = FontId::monospace(9.0);
    for (hz, label) in crate::spectrogram::TICKS {
        if !matches!(label, "100" | "1k" | "10k") {
            continue;
        }
        if let Some(p) = plot_pos(plot, hz, hz, fs) {
            painter.line_segment([Pos2::new(p.x, plot.top()), Pos2::new(p.x, plot.bottom())], grid);
            painter.line_segment([Pos2::new(plot.left(), p.y), Pos2::new(plot.right(), p.y)], grid);
            painter.text(Pos2::new(p.x + 2.0, plot.bottom() - 1.0), Align2::LEFT_BOTTOM, label, font.clone(), theme::DIM);
            painter.text(Pos2::new(plot.left() + 2.0, p.y - 1.0), Align2::LEFT_BOTTOM, label, font.clone(), theme::DIM);
        }
    }
    painter.rect_stroke(plot, 0.0, grid, egui::StrokeKind::Inside);
    let clipped = painter.with_clip_rect(rect);
    let mut lane = [0usize; 2];
    for route in t.active() {
        let colour = route.kind.colour();
        let stroke = Stroke::new(1.0 + 1.6 * route.weight as f32, colour.gamma_multiply(0.55 + 0.45 * route.weight as f32));
        // Runs of points that land on the plot are joined; a run ends where the target leaves it.
        let mut run: Vec<Pos2> = Vec::with_capacity(POINTS);
        for i in 0..POINTS {
            let pos = match route.fate(i, fs) {
                Fate::Shown => plot_pos(plot, t.input_hz[i], route.mapped[i], fs),
                _ => None,
            };
            match pos {
                Some(p) => run.push(p),
                None => {
                    if run.len() > 1 {
                        clipped.add(egui::Shape::line(std::mem::take(&mut run), stroke));
                    }
                    run.clear();
                }
            }
        }
        if run.len() > 1 {
            clipped.add(egui::Shape::line(run, stroke));
        }
        // Dropped input ranges: a bar in the route's colour along the top
        // edge (target at or above Nyquist) or the bottom edge (at or below 0 Hz).
        let mut start: Option<usize> = None;
        for i in 0..=POINTS {
            let gone = i < POINTS && route.fate(i, fs) == Fate::Dropped;
            match (gone, start) {
                (true, None) => start = Some(i),
                (false, Some(s)) => {
                    start = None;
                    if i - s < 2 {
                        continue;
                    }
                    let high = route.mapped[s] >= t.nyquist() || !route.mapped[s].is_finite();
                    let side = usize::from(!high);
                    let x0 = plot.left() + plot.width() * (s as f32 / DISPLAY_BINS as f32);
                    let x1 = plot.left() + plot.width() * ((i - 1) as f32 / DISPLAY_BINS as f32);
                    let y = if high { rect.top() + 1.0 + 2.0 * lane[side] as f32 } else { rect.bottom() - 3.0 - 2.0 * lane[side] as f32 };
                    clipped.rect_filled(Rect::from_min_max(Pos2::new(x0, y), Pos2::new(x1, y + 2.0)), 0.0, colour);
                    lane[side] = (lane[side] + 1).min(3);
                }
                _ => {}
            }
        }
    }
    // The pivot, where the map uses one.
    if t.identity.is_none() && t.mode != WarpMode::Translate {
        if let Some(p) = plot_pos(plot, t.pivot_hz, t.pivot_hz, fs) {
            clipped.circle_stroke(p, 3.5, Stroke::new(1.0, theme::WARN));
        }
    }
}

/// Draws the erosion gain of each display band (0 to the left edge, 1 to
/// the full width), lowest band at the bottom: the same frequency axis as
/// the target axis of the transfer plot beside it.
pub fn paint_mask(painter: &egui::Painter, rect: Rect, mask: &[f32; DISPLAY_BINS]) {
    painter.rect_filled(rect, 2.0, theme::PANEL);
    for (band, gain) in mask.iter().enumerate() {
        let (top, bottom) = crate::spectrogram::band_span(rect, band);
        let g = if gain.is_finite() { gain.clamp(0.0, 1.0) } else { 0.0 };
        if g > 0.0 {
            painter.rect_filled(
                Rect::from_min_max(Pos2::new(rect.left(), top), Pos2::new(rect.left() + rect.width() * g, bottom)),
                0.0,
                theme::ACCENT.gamma_multiply(0.35 + 0.5 * g),
            );
        }
    }
    painter.rect_stroke(rect, 2.0, Stroke::new(1.0, theme::RAISED), egui::StrokeKind::Inside);
}

#[cfg(test)]
mod tests {
    use super::*;
    use mut_core::spectral::replicate::{map_bin, RemapControls};
    use mut_core::spectral::warp::in_band;
    use mut_core::BINS;
    use ParamId as P;

    fn patch(mode: f64, warp: f64, shape: f64, pivot: f64, replication: f64, interval: f64) -> Patch {
        Patch::default()
            .with(P::WarpMode, mode)
            .with(P::WarpMix, warp)
            .with(P::WarpShape, shape)
            .with(P::PivotHz, pivot)
            .with(P::Replication, replication)
            .with(P::IntervalSt, interval)
    }

    #[test]
    fn every_curve_is_the_engines_own_route_map() {
        for fs in [44_100.0, 48_000.0, 96_000.0] {
            for (mode, shape, pivot) in
                [(0.0, 0.4, 700.0), (0.0, -0.8, 3000.0), (1.0, 0.3, 1000.0), (1.0, -0.6, 1000.0), (2.0, 0.0, 1600.0)]
            {
                let values = patch(mode, 0.7, shape, pivot, 0.5, 7.0);
                let t = Transfer::compute(&values, fs);
                let ctl = RemapControls {
                    mode: WarpMode::from_plain(mode),
                    warp: 0.7,
                    fade: 1.0,
                    shape,
                    pivot_hz: pivot,
                    replication: 0.5,
                    ratio: (7.0f64 / 12.0).exp2(),
                    bin_hz: fs / FFT_SIZE as f64,
                };
                let (direct, moved) = route_weights(0.7, 0.5, 1.0);
                assert_eq!(t.route(RouteKind::Direct).weight, direct);
                assert!((t.routes.iter().map(|r| r.weight).sum::<f64>() - 1.0).abs() < 1e-12);
                for kind in RouteKind::ALL {
                    let route = t.route(kind);
                    let Some(r) = kind.engine_route() else {
                        assert_eq!(route.mapped, t.input_hz, "the direct spectrum stays where it is");
                        continue;
                    };
                    assert_eq!(route.weight, moved[r]);
                    for i in 0..POINTS {
                        let f = t.input_hz[i];
                        let bin = map_bin(&ctl, r, f / ctl.bin_hz);
                        let want = bin * ctl.bin_hz;
                        assert!(
                            (route.mapped[i] - want).abs() <= 1e-9 * want.abs().max(1.0),
                            "{kind:?} fs {fs} f {f}: {} vs {want}",
                            route.mapped[i]
                        );
                        // "Dropped" is the engine's own band test.
                        let fate = route.fate(i, fs);
                        if (bin - (BINS - 1) as f64).abs() > 1e-6 && bin.abs() > 1e-6 {
                            assert_eq!(fate == Fate::Dropped, !in_band(bin, BINS), "{kind:?} fs {fs} f {f} -> bin {bin}");
                        }
                        if kind == RouteKind::Warped {
                            assert_eq!(route.mapped[i], warp_hz(ctl.mode, shape, pivot, f));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn identity_is_stated_and_carries_no_warped_weight() {
        let fs = 48_000.0;
        let t = Transfer::compute(&Patch::default(), fs);
        assert_eq!(t.identity, Some(IDENTITY_WARP_ZERO));
        assert_eq!(t.active().map(|r| r.kind).collect::<Vec<_>>(), [RouteKind::Direct]);
        assert_eq!(t.route(RouteKind::Direct).weight, 1.0);
        assert_eq!(t.describe_warp(), IDENTITY_WARP_ZERO);
        for mode in [0.0, 1.0] {
            let t = Transfer::compute(&patch(mode, 1.0, 0.0, 1000.0, 0.0, 12.0), fs);
            assert_eq!(t.identity, Some(IDENTITY_SHAPE_ZERO), "mode {mode}");
            assert_eq!(t.route(RouteKind::Warped).weight, 0.0);
            assert_eq!(t.route(RouteKind::Direct).weight, 1.0);
        }
        // Mirror has no identity setting but Warp = 0.
        let t = Transfer::compute(&patch(2.0, 1.0, 0.0, 1000.0, 0.0, 12.0), fs);
        assert_eq!(t.identity, None);
        assert_eq!(t.active().map(|r| r.kind).collect::<Vec<_>>(), [RouteKind::Warped]);
        assert!(t.describe_warp().starts_with("Mirror: f' = 2.00 kHz - f"));
        // Replication alone: the direct spectrum and its two copies.
        let t = Transfer::compute(&patch(0.0, 0.0, 0.0, 1000.0, 0.8, 12.0), fs);
        assert_eq!(t.identity, Some(IDENTITY_WARP_ZERO));
        assert_eq!(
            t.active().map(|r| (r.kind, r.weight)).collect::<Vec<_>>(),
            [(RouteKind::Direct, 1.0 - 0.8), (RouteKind::CopyUp, 0.4), (RouteKind::CopyDown, 0.4)]
        );
        assert_eq!(t.route(RouteKind::CopyUp).mapped[64], t.input_hz[64] * 2.0);
        assert_eq!(t.route(RouteKind::CopyDown).mapped[64], t.input_hz[64] / 2.0);
    }

    #[test]
    fn dropped_ranges_are_where_the_target_leaves_the_band() {
        let fs = 48_000.0;
        // Translate up by 1500 Hz: everything above 22.5 kHz is pushed past Nyquist.
        let t = Transfer::compute(&patch(1.0, 1.0, 0.75, 1000.0, 0.0, 12.0), fs);
        let d = t.dropped(RouteKind::Warped);
        assert!((d.above.unwrap() - 22_500.0).abs() < 0.01, "{d:?}");
        assert_eq!((d.below, d.inside), (None, false));
        assert_eq!(t.describe_route(RouteKind::Warped), "warped 100.0 % · drops input above 22.5 kHz");
        // Translate down by 1000 Hz: everything at or below 1 kHz would land at or below 0 Hz.
        let t = Transfer::compute(&patch(1.0, 1.0, -0.52, 1000.0, 0.0, 12.0), fs);
        let d = t.dropped(RouteKind::Warped);
        assert!((d.below.unwrap() - 1040.0).abs() < 0.01 && d.above.is_none(), "{d:?}");
        // Between 1040 and 1070 Hz the target is in the band but below the plot.
        let i = t.input_hz.iter().position(|f| *f > 1040.0).unwrap();
        assert!(t.input_hz[i] < 1070.0, "the fixture has a sample point in that range");
        assert_eq!(t.route(RouteKind::Warped).fate(i, fs), Fate::BelowPlot);
        assert_eq!(t.route(RouteKind::Warped).fate(i - 1, fs), Fate::Dropped);
        // Mirror around 1 kHz: everything at or above 2 kHz reflects to 0 Hz or below.
        let t = Transfer::compute(&patch(2.0, 0.5, 0.0, 1000.0, 0.0, 12.0), fs);
        let d = t.dropped(RouteKind::Warped);
        assert!((d.above.unwrap() - 2000.0).abs() < 0.01 && d.below.is_none(), "{d:?}");
        // Mirror around 8 kHz: only the lowest input reflects above Nyquist... none does (16 kHz - 30 Hz < 24 kHz).
        let t = Transfer::compute(&patch(2.0, 0.5, 0.0, 8000.0, 0.0, 12.0), fs);
        assert!((t.dropped(RouteKind::Warped).above.unwrap() - 16_000.0).abs() < 0.01);
        // An octave copy up loses the top octave; the copy down loses nothing.
        let t = Transfer::compute(&patch(0.0, 0.0, 0.0, 1000.0, 0.5, 12.0), fs);
        assert!((t.dropped(RouteKind::CopyUp).above.unwrap() - 12_000.0).abs() < 0.01);
        assert!(!t.dropped(RouteKind::CopyDown).any());
        assert!(!t.dropped(RouteKind::Direct).any(), "the direct spectrum is never dropped");
        assert_eq!(t.describe_route(RouteKind::CopyDown), "copy -12.00 st 25.0 %");
        // Bend with a strong positive shape throws both ends out... the low end goes towards 0 Hz but stays above it.
        let t = Transfer::compute(&patch(0.0, 1.0, 1.0, 1000.0, 0.0, 12.0), fs);
        let d = t.dropped(RouteKind::Warped);
        let want = 1000.0 * 24.0f64.powf(0.25);
        assert!((d.above.unwrap() - want).abs() < 0.01 && d.below.is_none(), "{d:?} vs {want}");
        // A range narrower than one sample step is still found: 20 Hz up drops the last 20 Hz.
        let t20 = Transfer::compute(&patch(1.0, 1.0, 0.01, 1000.0, 0.0, 12.0), fs);
        assert!((t20.dropped(RouteKind::Warped).above.unwrap() - 23_980.0).abs() < 0.01);
        // Each crossing is exact: just inside is kept, just outside is dropped.
        let a = d.above.unwrap();
        assert!(in_band_hz(t.map(RouteKind::Warped, a * 0.9999), fs) && !in_band_hz(t.map(RouteKind::Warped, a * 1.0001), fs));
    }

    #[test]
    fn the_pivot_is_the_engines_limited_pivot_and_points_are_the_band_edges() {
        let t = Transfer::compute(&patch(2.0, 1.0, 0.0, 8000.0, 0.0, 12.0), 48_000.0);
        assert_eq!(t.pivot_hz, 8000.0);
        assert_eq!(t.input_hz[0], 30.0);
        assert!((t.input_hz[POINTS - 1] - 24_000.0).abs() < 1e-6);
        // A pivot above the limit would be limited exactly as the engine limits it.
        let mut odd = Patch::default();
        odd.0[P::PivotHz.index()] = 50_000.0;
        assert_eq!(Transfer::compute(&odd, 48_000.0).pivot_hz, pivot_limit_hz(48_000.0, FFT_SIZE));
    }

    #[test]
    fn points_are_placed_on_log_axes() {
        let rect = Rect::from_min_size(Pos2::new(10.0, 20.0), egui::vec2(200.0, 100.0));
        let fs = 48_000.0;
        assert_eq!(plot_pos(rect, 30.0, 30.0, fs), Some(Pos2::new(10.0, 120.0)));
        assert_eq!(plot_pos(rect, 24_000.0, 24_000.0, fs), Some(Pos2::new(210.0, 20.0)));
        let mid = (30.0f64 * 24_000.0).sqrt();
        let p = plot_pos(rect, mid, mid, fs).unwrap();
        assert!((p.x - 110.0).abs() < 1e-3 && (p.y - 70.0).abs() < 1e-3);
        assert_eq!(plot_pos(rect, 1000.0, 25_000.0, fs), None);
        assert_eq!(plot_pos(rect, 1000.0, 10.0, fs), None);
    }
}
