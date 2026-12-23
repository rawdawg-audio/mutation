//! MUT-08: the shared editor, driven through real pointer, wheel, text and
//! keyboard input against a recording control port.
//!
//! The function under test is the one the embedded window runs every frame
//! (`EditorUi::draw`). Everything shown as live in these tests comes from
//! the production engine processing a built-in stimulus, published through
//! the real telemetry ring and meter, unless a test says it publishes
//! chosen numbers to check that exactly those are shown. Embedding in a
//! native window is tested in the adapter crates; the example
//! `mut08_screenshots` captures the embedded editor.

mod common;

use common::{Rig, BLOCK};
use egui::accesskit::Role;
use egui_kittest::kittest::{By, NodeT, Queryable};
use egui_kittest::Harness;
use mut_core::engine::{Meter, WET_KNEE};
use mut_core::params::{ParamId as P, Patch, DESCRIPTORS, WARP_MODE_NAMES};
use mut_core::presets::{self, FACTORY};
use mut_core::spectral::telemetry::{BandMap, TelemetryFrame, DISPLAY_BINS};
use mut_core::spectral::warp::{warp_hz, WarpMode};
use mut_core::state::{state_to_bytes, Preset};
use mut_core::{TimedEvent, FFT_SIZE, LATENCY_FRAMES};
use mut_editor::port::well_formed;
use mut_editor::spectrogram::{self, Column, MAX_COLUMNS};
use mut_editor::transfer::{self, Fate, RouteKind, POINTS};
use mut_editor::ui::{self, reason, slider_params, HEADER, SECTIONS};
use mut_editor::{EditorUi, HostPort, LoopbackPort, PortEvent};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;

struct Fixture {
    ui: EditorUi,
    port: Arc<LoopbackPort>,
}

impl Fixture {
    fn new(with_meter: bool) -> Fixture {
        Fixture::with_values(&Patch::default(), with_meter)
    }

    fn with_values(values: &Patch, with_meter: bool) -> Fixture {
        let mut ui = EditorUi::new();
        ui.preset_dir = None;
        Fixture { ui, port: Arc::new(LoopbackPort::new(values, with_meter)) }
    }
}

type H = Harness<'static, Fixture>;

/// The embedded window hands the editor a root `Ui` that covers the whole
/// window. The test harness puts its own panel, with a margin, around the
/// closure: step out of it, so that a 780 x 520 harness is a 780 x 520 editor.
fn draw_as_the_window_does(ui: &mut egui::Ui, fx: &mut Fixture) {
    let window = ui.ctx().content_rect();
    let mut root = ui.new_child(egui::UiBuilder::new().max_rect(window));
    root.set_clip_rect(window);
    fx.ui.draw(&mut root, fx.port.as_ref());
}

fn harness_with(fx: Fixture, w: f32, h: f32, ppp: f32) -> H {
    // 50 ms per frame, so two clicks a few frames apart are a double click.
    let mut h = Harness::builder()
        .with_size(egui::vec2(w, h))
        .with_pixels_per_point(ppp)
        .with_step_dt(0.05)
        .with_max_steps(16)
        .build_ui_state(draw_as_the_window_does, fx);
    h.run();
    h
}

/// The initial size of the editor.
fn harness(fx: Fixture) -> H {
    harness_with(fx, mut_editor::INITIAL_SIZE.0 as f32, mut_editor::INITIAL_SIZE.1 as f32, 1.0)
}

/// Tall enough that nothing needs scrolling, the preset files included.
fn tall(fx: Fixture) -> H {
    harness_with(fx, 1100.0, 1200.0, 1.0)
}

fn value(h: &H, id: P) -> f64 {
    h.state().port.param(id)
}

fn values(h: &H) -> Patch {
    h.state().port.params.snapshot()
}

fn loads(h: &H) -> Vec<Patch> {
    std::mem::take(&mut *h.state().port.loads.lock().unwrap())
}

fn sets(events: &[PortEvent]) -> Vec<P> {
    let mut ids: Vec<P> = Vec::new();
    for e in events {
        if let PortEvent::Set(id, _) = e {
            if !ids.contains(id) {
                ids.push(*id);
            }
        }
    }
    ids
}

fn begins(events: &[PortEvent]) -> usize {
    events.iter().filter(|e| matches!(e, PortEvent::Begin(_))).count()
}

fn one_edit(id: P, value: f64) -> Vec<PortEvent> {
    vec![PortEvent::Begin(id), PortEvent::Set(id, value), PortEvent::End(id)]
}

fn press(h: &mut H, at: egui::Pos2) {
    h.hover_at(at);
    h.run();
    h.drag_at(at);
    h.run();
}

fn move_to(h: &mut H, from: egui::Pos2, to: egui::Pos2) {
    for k in 1..=6 {
        h.hover_at(from + (to - from) * (k as f32 / 6.0));
        h.run();
    }
}

fn release(h: &mut H, at: egui::Pos2) {
    h.event(egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE });
    h.run();
    h.remove_cursor();
    h.run();
}

/// Presses, moves and releases the primary button, running frames between.
fn drag(h: &mut H, from: egui::Pos2, to: egui::Pos2) {
    press(h, from);
    move_to(h, from, to);
    release(h, to);
}

fn slider_points(h: &H, label: &str, a: f32, b: f32) -> (egui::Pos2, egui::Pos2) {
    let rect = h.get_by_role_and_label(Role::Slider, label).rect();
    (egui::pos2(rect.left() + rect.width() * a, rect.center().y), egui::pos2(rect.left() + rect.width() * b, rect.center().y))
}

fn wheel_event(h: &H, unit: egui::MouseWheelUnit, delta: egui::Vec2) {
    h.event(egui::Event::MouseWheel {
        unit,
        delta,
        phase: egui::TouchPhase::Move,
        modifiers: egui::Modifiers::NONE,
        source: egui::MouseWheelSource::Wheel,
    });
}

fn wheel(h: &mut H, at: egui::Pos2, up: bool) {
    h.hover_at(at);
    h.run();
    wheel_event(h, egui::MouseWheelUnit::Line, egui::vec2(0.0, if up { 1.0 } else { -1.0 }));
    h.run_steps(6);
    h.remove_cursor();
    h.run();
}

fn double_click(h: &mut H, at: egui::Pos2) {
    h.hover_at(at);
    h.step();
    for _ in 0..2 {
        // Single frames (50 ms each): the two clicks are 100 ms apart.
        h.drag_at(at);
        h.step();
        h.event(egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        });
        h.step();
    }
    h.remove_cursor();
    h.run();
}

/// Types `text` into the value field of the control called `label` and presses Enter.
fn type_value(h: &mut H, label: &str, text: &str) {
    h.get_by_label_contains(&format!("{label} value")).click();
    h.run_steps(3);
    let field = h.get_by_role_and_label(Role::TextInput, label);
    assert!(field.is_focused(), "{label}: the value field takes the keyboard when it opens");
    field.type_text(text);
    h.run();
    h.key_press(egui::Key::Enter);
    h.run_steps(3);
}

fn choose_preset(h: &mut H, name: &str) {
    for _ in 0..3 {
        if h.query_by_label(name).is_some() {
            break;
        }
        h.get_by_role(Role::ComboBox).click();
        h.run();
    }
    h.get_by_label(name).click();
    h.run();
}

fn has_text(h: &H, needle: &str) -> bool {
    h.query_all_by_label_contains(needle).next().is_some()
}

fn count_text(h: &H, exact: &str) -> usize {
    h.query_all_by_label(exact).count()
}

fn sliders() -> Vec<P> {
    slider_params().collect()
}

/// Runs the rig for `blocks` blocks, drawing a frame after each, and
/// returns the frames that reached the port and the last meter.
fn play(h: &mut H, rig: &mut Rig, blocks: usize) -> (Vec<TelemetryFrame>, Meter) {
    let port = h.state().port.clone();
    let (mut frames, mut meter) = (Vec::new(), Meter::default());
    for _ in 0..blocks {
        let (f, m) = rig.block(&port, &[]);
        frames.extend(f);
        meter = m;
        h.run_steps(1);
    }
    (frames, meter)
}

/// The frame columns of the history, oldest first.
fn shown_frames(h: &H) -> Vec<(u64, [f32; DISPLAY_BINS], [f32; DISPLAY_BINS])> {
    h.state()
        .ui
        .history()
        .columns()
        .iter()
        .filter_map(|c| match c {
            Column::Frame { index, input, output } => Some((*index, *input, *output)),
            _ => None,
        })
        .collect()
}

fn as_shown(frames: &[TelemetryFrame]) -> Vec<(u64, [f32; DISPLAY_BINS], [f32; DISPLAY_BINS])> {
    frames.iter().map(|f| (f.frame_index, f.input, f.output)).collect()
}

#[test]
fn one_screen_shows_every_control_and_drawing_sends_nothing() {
    let h = harness(Fixture::new(true));
    for id in sliders() {
        h.get_by_role_and_label(Role::Slider, id.desc().name);
        h.get_by_label_contains(&format!("{} value", id.desc().name));
        h.get_by_role_and_label(Role::Label, id.desc().name);
    }
    for name in WARP_MODE_NAMES.iter().chain(["Bypass", "<", ">", "Defaults", "Save / Load"].iter()) {
        h.get_by_label(name);
    }
    h.get_by_role_and_label(Role::ComboBox, &format!("Preset: {}", presets::REFERENCE));
    for picture in ["Input spectrogram", "Wet spectrogram", "Transfer curve", "Colour scale -90 to 0 dBFS"] {
        h.get_by_role_and_label(Role::Image, picture);
    }
    // Every one of the 19 parameters has a control, in the order of the pipeline.
    assert_eq!(sliders().len() + 2, DESCRIPTORS.len(), "no parameter is left without a place");
    let ui = &h.state().ui;
    for d in DESCRIPTORS.iter() {
        assert!(ui.control_rect(d.id).is_some(), "{} has no control on screen", d.key);
    }
    assert_eq!(ui.control_rect(P::WarpMode), ui.mode_button_rect(0), "the default mode is Bend");
    // In reading order (down each column, then the next column) the sections are the pipeline.
    let mut previous: Option<egui::Rect> = None;
    for section in SECTIONS.iter() {
        let title = h.get_by_label(section.title).rect();
        if let Some(before) = previous {
            let same_column = (title.left() - before.left()).abs() < 1.0;
            assert!(
                if same_column { title.top() > before.bottom() } else { title.left() > before.right() },
                "{} is out of order: {title:?} after {before:?}",
                section.title
            );
        }
        previous = Some(title);
        for id in section.params {
            let control = ui.control_rect(*id).unwrap();
            assert!(control.top() > title.top() && control.left() >= title.left(), "{:?} belongs under {}", id, section.title);
        }
    }
    // The fixed latency, in samples and in milliseconds of the current rate.
    assert!(has_text(&h, &format!("Latency {LATENCY_FRAMES} samples / 42.67 ms at 48.0 kHz")));
    // The pictures say what they are.
    assert!(has_text(&h, "Wet frame before overlap-add, wet gain and ceiling"));
    assert!(has_text(&h, "READOUTS: the processed samples"));
    // Nothing was sent to the host by drawing.
    assert!(h.state().port.take_events().is_empty());
    assert!(loads(&h).is_empty());
    assert_eq!(values(&h), Patch::default());

    // Not activated: no rate, so no milliseconds, no hertz and no curve are claimed.
    let h = harness(Fixture::new(false));
    assert!(has_text(&h, &format!("Latency {LATENCY_FRAMES} samples / not active")));
    assert!(has_text(&h, "Not active: the map needs the sample rate"));
    assert!(h.state().ui.transfer().is_none());
    h.state().port.host_sets(P::Diffusion, 0.5);
    h.state().port.host_sets(P::Feedback, 0.5);
    let mut h = h;
    h.run();
    assert!(has_text(&h, "width in Hz: not active") && has_text(&h, "speed in Hz: not active"));
}

/// The rectangles of everything that takes input or shows a picture, by name.
fn control_rects(h: &H) -> Vec<(String, egui::Rect)> {
    let ui = &h.state().ui;
    let mut rects: Vec<(String, egui::Rect)> = Vec::new();
    for id in sliders() {
        let name = id.desc().name;
        rects.push((name.to_owned(), h.get_by_role_and_label(Role::Slider, name).rect()));
        rects.push((format!("{name} value"), h.get_by_label_contains(&format!("{name} value")).rect()));
        rects.push((format!("{name} name"), h.get_by_role_and_label(Role::Label, name).rect()));
    }
    for (i, name) in WARP_MODE_NAMES.iter().enumerate() {
        rects.push(((*name).to_owned(), ui.mode_button_rect(i).unwrap()));
    }
    for name in ["Bypass", "<", ">", "Defaults", "Save / Load"] {
        rects.push((name.to_owned(), h.get_by_label(name).rect()));
    }
    rects.push(("Warp Mode name".to_owned(), h.get_by_role_and_label(Role::Label, "Warp Mode").rect()));
    rects.push(("preset".to_owned(), h.get_by_role(Role::ComboBox).rect()));
    let [input, wet] = ui.spectrogram_rects().unwrap();
    rects.push(("input spectrogram".to_owned(), input));
    rects.push(("wet spectrogram".to_owned(), wet));
    rects.push(("transfer".to_owned(), ui.transfer_rect().unwrap()));
    rects.push(("mask".to_owned(), ui.mask_rect().unwrap()));
    for section in SECTIONS.iter() {
        rects.push((section.title.to_owned(), h.get_by_label(section.title).rect()));
    }
    rects
}

/// Nothing the editor draws reaches past the right edge of a `width` wide
/// window (so there is nothing to scroll sideways for), and the latency
/// read-out is in one piece.
fn assert_fits_sideways(h: &H, width: f32, what: &str) {
    let mut seen = 0;
    for node in h.query_all(By::new().predicate(|n| n.bounding_box().is_some())) {
        let r = node.rect();
        if r.width() <= 0.0 || r.width() >= width {
            continue; // the root and the scroll area itself
        }
        seen += 1;
        assert!(
            r.right() <= width - 7.5 && r.left() >= 7.5,
            "{what}: a widget reaches past the edge: {r:?} {:?}",
            node.accesskit_node().label()
        );
    }
    assert!(seen > 80, "{what}: only {seen} widgets were checked");
    let latency = h.get_by_label_contains("Latency 2048 samples").rect();
    assert!(latency.height() < 20.0, "{what}: the latency read-out is broken over two rows: {latency:?}");
}

fn assert_no_overlap(rects: &[(String, egui::Rect)], what: &str) {
    for (name, r) in rects {
        assert!(r.width() >= 8.0 && r.height() >= 8.0, "{what}: {name} collapsed: {r:?}");
    }
    for (i, (a_name, a)) in rects.iter().enumerate() {
        for (b_name, b) in rects.iter().skip(i + 1) {
            assert!(!a.shrink(0.5).intersects(b.shrink(0.5)), "{what}: {a_name} {a:?} overlaps {b_name} {b:?}");
        }
    }
}

#[test]
fn at_the_initial_size_nothing_is_clipped_or_overlapping_at_any_scale() {
    for ppp in [1.0, 1.5, 2.0] {
        // The busiest patch (every operator on, six routes in the transfer legend), with audio
        // running, so that every read-out takes its room.
        let patch = presets::find("Alien Orchestra").unwrap().patch();
        let mut h = harness_with(Fixture::with_values(&patch, true), 1100.0, 700.0, ppp);
        let mut rig = Rig::new(&patch, 48_000.0, "chord");
        play(&mut h, &mut rig, 40);
        assert!(h.state().ui.meter_live() && h.state().ui.frames_live());
        let what = format!("scale {ppp}");
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1100.0, 700.0)).shrink(4.0);
        let rects = control_rects(&h);
        for (name, r) in &rects {
            assert!(screen.contains_rect(*r), "{what}: {name} is clipped: {r:?}");
        }
        assert_no_overlap(&rects, &what);
        assert_fits_sideways(&h, 1100.0, &what);
        // The read-outs are on screen too, without scrolling.
        for text in [
            "Wet before ceiling",
            "Wet after ceiling",
            "Output ",
            "Ceiling changed",
            "DSP faults 0",
            "Rejected edits 0",
            "Spectrogram gaps 0",
        ] {
            let r = h.get_by_label_contains(text).rect();
            assert!(screen.contains_rect(r), "{what}: read-out {text:?} is clipped: {r:?}");
        }
        // Large enough to hit: sliders and buttons.
        for id in sliders() {
            let r = h.get_by_role_and_label(Role::Slider, id.desc().name).rect();
            assert!(r.width() >= 88.0 && r.height() >= 14.0, "{what}: {} slider {r:?}", id.desc().name);
            // A value is never cut short: the widest text the control can show fits its field.
            let d = id.desc();
            let room = if HEADER.contains(&id) { ui::HEADER_VALUE_WIDTH } else { ui::VALUE_WIDTH };
            for plain in [d.min, d.max, d.default, d.to_plain(1.0 / 3.0), d.to_plain(2.0 / 3.0)] {
                let text = d.format_plain(plain);
                let font = egui::TextStyle::Monospace.resolve(&h.ctx.global_style());
                let wide = h.ctx.fonts_mut(|f| f.layout_no_wrap(text.clone(), font, egui::Color32::WHITE)).size().x;
                assert!(wide <= room, "{what}: {} shows {text:?}, {wide} wide, in a field of {room}", d.name);
            }
            let field = h.get_by_label_contains(&format!("{} value", d.name)).rect();
            assert!(field.width() <= room, "{what}: {} value {field:?}", d.name);
        }
        for i in 0..3 {
            let r = h.state().ui.mode_button_rect(i).unwrap();
            assert!(r.width() >= 56.0 && r.height() >= 20.0, "{r:?}");
        }
        // The pictures have real room: a pixel or more per column, and the two spectrograms
        // share one time axis (same left and right edge) with the input above the wet frame.
        let [input, wet] = h.state().ui.spectrogram_rects().unwrap();
        assert!(input.width() >= MAX_COLUMNS as f32 * 2.0 && input.height() >= 80.0, "{what}: {input:?}");
        assert_eq!((input.left(), input.right(), input.height()), (wet.left(), wet.right(), wet.height()));
        assert!(input.bottom() < wet.top());
        let curve = h.state().ui.transfer_rect().unwrap();
        assert!(curve.width() >= 200.0 && curve.height() >= 90.0, "{what}: {curve:?}");
    }
}

#[test]
fn the_minimum_size_and_high_dpi_keep_every_control_reachable() {
    for (w, hgt, ppp) in [(780.0, 520.0, 1.0), (780.0, 520.0, 2.0), (2200.0, 1400.0, 1.0)] {
        let what = format!("{w}x{hgt}@{ppp}");
        let patch = presets::find("Alien Orchestra").unwrap().patch();
        let mut h = harness_with(Fixture::with_values(&patch, true), w, hgt, ppp);
        let mut rig = Rig::new(&patch, 48_000.0, "chord");
        play(&mut h, &mut rig, 20);
        let rects = control_rects(&h);
        assert_no_overlap(&rects, &what);
        // Nothing is cut off sideways, and the scroll bar that floats over the right edge at this
        // height (10 points wide at most) covers no control.
        for (name, r) in &rects {
            assert!(r.left() >= 8.0 && r.right() <= w - 8.0 - 10.0, "{what}: {name} is cut off sideways or under the scroll bar: {r:?}");
        }
        assert_fits_sideways(&h, w, &what);
        // The upper part needs no scrolling even at the minimum size.
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, hgt));
        for name in ["Bypass", "<", ">", "Defaults"] {
            assert!(screen.contains_rect(h.get_by_label(name).rect()), "{what}: {name}");
        }
        for id in HEADER.iter().filter(|id| **id != P::Bypass) {
            assert!(screen.contains_rect(h.get_by_role_and_label(Role::Slider, id.desc().name).rect()), "{what}: {id:?}");
        }
        let [input, wet] = h.state().ui.spectrogram_rects().unwrap();
        assert!(screen.contains_rect(input) && screen.contains_rect(wet), "{what}: the spectrograms are on screen");
        assert!(input.width() >= MAX_COLUMNS as f32 && input.height() >= 60.0, "{what}: {input:?}");
        assert!(screen.contains_rect(h.state().ui.transfer_rect().unwrap()));
        // Every control below the fold can be scrolled into view and used.
        for id in sliders() {
            let name = id.desc().name;
            for _ in 0..60 {
                let rect = h.get_by_role_and_label(Role::Slider, name).rect();
                if rect.bottom() < hgt - 24.0 && rect.top() > 4.0 {
                    break;
                }
                // Over the spectrogram: the wheel scrolls the page there.
                h.hover_at(egui::pos2(w * 0.3, 140.0));
                wheel_event(&h, egui::MouseWheelUnit::Point, egui::vec2(0.0, if rect.top() <= 4.0 { 40.0 } else { -40.0 }));
                h.run_steps(8); // the scroll animates over a few frames
                h.remove_cursor();
                h.run_steps(2);
            }
            let rect = h.get_by_role_and_label(Role::Slider, name).rect();
            assert!(screen.shrink(4.0).contains_rect(rect), "{what}: {name} cannot be reached: {rect:?}");
            h.state().port.take_events();
            let before = value(&h, id);
            let (from, to) = slider_points(&h, name, 0.5, if h.state().port.params.normalized(id) > 0.5 { 0.1 } else { 0.9 });
            drag(&mut h, from, to);
            let events = h.state().port.take_events();
            assert!(well_formed(&events) && begins(&events) == 1 && sets(&events) == vec![id], "{what}: {name}: {events:?}");
            assert_ne!(value(&h, id), before, "{what}: the scrolled-to {name} slider did not respond");
        }
        // And the read-outs at the very bottom.
        for _ in 0..60 {
            if h.get_by_label_contains("Rejected edits").rect().bottom() < hgt - 4.0 {
                break;
            }
            h.hover_at(egui::pos2(w * 0.5, hgt * 0.5));
            wheel_event(&h, egui::MouseWheelUnit::Point, egui::vec2(0.0, -40.0));
            h.run_steps(8);
            h.remove_cursor();
            h.run_steps(2);
        }
        assert!(screen.contains_rect(h.get_by_label_contains("Rejected edits").rect()), "{what}: the last read-out cannot be reached");
    }
}

#[test]
fn dragging_a_slider_is_exactly_one_gesture() {
    let mut h = harness(Fixture::new(true));
    let before = value(&h, P::Erosion);
    let (from, to) = slider_points(&h, "Erosion", 0.1, 0.9);
    drag(&mut h, from, to);
    let events = h.state().port.take_events();
    assert!(well_formed(&events), "{events:?}");
    assert_eq!(events.first(), Some(&PortEvent::Begin(P::Erosion)));
    assert_eq!(events.last(), Some(&PortEvent::End(P::Erosion)));
    assert_eq!(begins(&events), 1, "one gesture for the whole drag");
    assert_eq!(events.iter().filter(|e| matches!(e, PortEvent::End(_))).count(), 1, "and one end");
    assert!(events.iter().filter(|e| matches!(e, PortEvent::Set(..))).count() >= 3);
    assert_eq!(sets(&events), vec![P::Erosion], "no other parameter was touched");
    let after = value(&h, P::Erosion);
    assert!(after > before + 0.6 && after <= 1.0, "{before} -> {after}");
    assert!(h.state().ui.dragging().is_none());
    assert!(loads(&h).is_empty(), "a drag is not a patch load");
    // The value text follows.
    assert!(has_text(&h, &P::Erosion.desc().format_plain(after)));
    // The last value sent is the value the plugin has.
    let last = events.iter().rev().find_map(|e| if let PortEvent::Set(_, v) = e { Some(*v) } else { None }).unwrap();
    assert_eq!(last, after);
}

#[test]
fn every_slider_takes_drag_wheel_keys_text_and_reset_as_whole_gestures() {
    let mut h = tall(Fixture::new(true));
    for id in sliders() {
        let d = id.desc();
        let check = |h: &H, what: &str, gestures: usize| {
            let events = h.state().port.take_events();
            assert!(well_formed(&events), "{} {what}: {events:?}", d.key);
            assert_eq!(begins(&events), gestures, "{} {what}: {events:?}", d.key);
            assert!(sets(&events).iter().all(|s| *s == id), "{} {what}: another parameter was touched", d.key);
            let v = value(h, id);
            assert!(d.accepts_exact(v), "{} {what}: {v} is not a valid value", d.key);
            for e in &events {
                if let PortEvent::Set(_, v) = e {
                    assert!(d.accepts_exact(*v), "{} {what}: sent {v}", d.key);
                }
            }
            assert!(loads(h).is_empty(), "{} {what}: an edit is never a patch load", d.key);
            v
        };
        // Drag to the left part, then to the right part.
        let (from, to) = slider_points(&h, d.name, 0.5, 0.2);
        drag(&mut h, from, to);
        let low = check(&h, "drag down", 1);
        let (from, to) = slider_points(&h, d.name, 0.2, 0.7);
        drag(&mut h, from, to);
        let high = check(&h, "drag up", 1);
        assert!(high > low, "{}: {low} -> {high}", d.key);
        // The wheel: one notch, one complete edit, and the page does not scroll.
        let at = h.get_by_role_and_label(Role::Slider, d.name).rect().center();
        wheel(&mut h, at, true);
        let up = check(&h, "wheel up", 1);
        assert!(up > high, "{}: wheel up {high} -> {up}", d.key);
        if d.is_stepped() {
            assert_eq!(up, high + 1.0, "{}: one notch is one step", d.key);
        } else {
            let moved = d.to_normalized(up) - d.to_normalized(high);
            assert!((moved - ui::WHEEL_STEP).abs() < 1e-6, "{}: one notch moved {moved} of the travel", d.key);
        }
        wheel(&mut h, at, false);
        let down = check(&h, "wheel down", 1);
        assert!(down < up);
        assert_eq!(h.get_by_role_and_label(Role::Slider, d.name).rect().center(), at, "{}: the wheel did not scroll the page", d.key);
        // Keyboard: focus the slider and step it with the arrow keys.
        h.get_by_role_and_label(Role::Slider, d.name).focus();
        h.run();
        h.key_press(egui::Key::ArrowRight);
        h.run();
        let right = check(&h, "arrow right", 1);
        assert!(right > down, "{}: arrow right {down} -> {right}", d.key);
        if d.is_stepped() {
            assert_eq!(right, down + 1.0, "{}: one key press is one step", d.key);
        }
        h.key_press(egui::Key::ArrowLeft);
        h.run();
        assert!(check(&h, "arrow left", 1) < right);
        // Text: the control's own text for a value parses back to it.
        let want = d.sanitize_plain(d.to_plain(0.31)).unwrap();
        type_value(&mut h, d.name, &d.format_plain(want));
        let typed = check(&h, "text", 1);
        assert_eq!(Some(typed), d.parse_plain(&d.format_plain(want)), "{}: the value is what the schema parses from the text", d.key);
        let tolerance = if d.is_stepped() { 0.0 } else { 0.02 * (d.max - d.min).abs().max(want.abs()) };
        assert!((typed - want).abs() <= tolerance, "{}: typed {:?}, got {typed}", d.key, d.format_plain(want));
        // Double click on the name: back to the default, exactly.
        let at = h.get_by_role_and_label(Role::Label, d.name).rect().center();
        double_click(&mut h, at);
        let events = h.state().port.take_events();
        assert_eq!(events, one_edit(id, d.default), "{}", d.key);
        assert_eq!(value(&h, id), d.default);
        // A single click on the name does nothing.
        h.get_by_role_and_label(Role::Label, d.name).click();
        h.run();
        assert!(h.state().port.take_events().is_empty());
    }
    assert_eq!(values(&h), Patch::default(), "every control went back to its default");
    // Tab moves the focus to another control.
    h.get_by_role_and_label(Role::Slider, "Radius").focus();
    h.run();
    assert!(h.get_by_role_and_label(Role::Slider, "Radius").is_focused());
    h.key_press(egui::Key::Tab);
    h.run();
    assert!(!h.get_by_role_and_label(Role::Slider, "Radius").is_focused());
}

#[test]
fn typed_values_take_units_clamp_and_reject_nonsense() {
    let mut h = tall(Fixture::new(true));
    type_value(&mut h, "Pivot", "440 Hz");
    assert_eq!(value(&h, P::PivotHz), 440.0);
    type_value(&mut h, "Mix", "25 %");
    assert_eq!(value(&h, P::Mix), 0.25);
    type_value(&mut h, "Wet Gain", "-12 dB");
    assert_eq!(value(&h, P::WetGainDb), -12.0);
    type_value(&mut h, "Seed", "77.6");
    assert_eq!(value(&h, P::Seed), 78.0, "a seed is a whole number");
    type_value(&mut h, "Drift", "-99");
    assert_eq!(value(&h, P::DriftBins), -8.0, "out of range is clamped to the end");
    type_value(&mut h, "Feedback", "100 %");
    assert_eq!(value(&h, P::Feedback), 0.96, "the feedback cap cannot be typed past");
    let events = h.state().port.take_events();
    assert!(well_formed(&events) && begins(&events) == 6, "{events:?}");
    // Nonsense changes nothing and says so.
    let before = values(&h);
    type_value(&mut h, "Erosion", "lots");
    assert_eq!(values(&h), before);
    assert!(h.state().port.take_events().is_empty());
    assert!(has_text(&h, "is not a value for Erosion"), "status: {}", h.state().ui.status);
    // Escape, or an empty field, cancels.
    h.get_by_label_contains("Erosion value").click();
    h.run_steps(3);
    h.get_by_role_and_label(Role::TextInput, "Erosion").type_text("0.5");
    h.run();
    h.key_press(egui::Key::Escape);
    h.run_steps(3);
    assert_eq!(values(&h), before);
    assert!(h.query_by_role_and_label(Role::TextInput, "Erosion").is_none(), "the field closed");
    h.get_by_label_contains("Erosion value").click();
    h.run_steps(3);
    h.key_press(egui::Key::Enter);
    h.run_steps(3);
    assert!(h.query_by_role_and_label(Role::TextInput, "Erosion").is_none());
    assert!(h.state().port.take_events().is_empty());
    assert!(loads(&h).is_empty());
}

#[test]
fn the_mode_buttons_and_bypass_are_whole_edits_by_pointer_and_keyboard() {
    let mut h = harness(Fixture::new(true));
    let port = h.state().port.clone();
    // Pointer: each mode once; the selected button sends nothing.
    for (i, name) in [(2usize, "Mirror"), (1, "Translate"), (0, "Bend")] {
        h.get_by_label(name).click();
        h.run();
        assert_eq!(port.take_events(), one_edit(P::WarpMode, i as f64), "{name}");
        assert_eq!(h.state().ui.control_rect(P::WarpMode), h.state().ui.mode_button_rect(i));
        h.get_by_label(name).click();
        h.run();
        assert!(port.take_events().is_empty(), "{name} is already selected");
    }
    // Keyboard: focus a button and press Space or Enter.
    h.get_by_label("Translate").focus();
    h.run();
    h.key_press(egui::Key::Space);
    h.run();
    assert_eq!(port.take_events(), one_edit(P::WarpMode, 1.0));
    h.get_by_label("Mirror").focus();
    h.run();
    h.key_press(egui::Key::Enter);
    h.run();
    assert_eq!(port.take_events(), one_edit(P::WarpMode, 2.0));
    // Double click on the name: the default mode.
    let at = h.get_by_role_and_label(Role::Label, "Warp Mode").rect().center();
    double_click(&mut h, at);
    assert_eq!(port.take_events(), one_edit(P::WarpMode, 0.0));
    // Bypass toggles, and the editor says what that means.
    h.get_by_label("Bypass").click();
    h.run();
    assert_eq!(port.take_events(), one_edit(P::Bypass, 1.0));
    assert!(has_text(&h, "Bypassed: the output is the delayed dry signal"));
    assert_eq!(h.state().ui.control_rect(P::Bypass), Some(h.get_by_label("Bypass").rect()));
    h.get_by_label("Bypass").focus();
    h.run();
    h.key_press(egui::Key::Space);
    h.run();
    assert_eq!(port.take_events(), one_edit(P::Bypass, 0.0));
    assert!(!has_text(&h, "Bypassed"));
    assert!(loads(&h).is_empty());
    // Mix at zero says so too.
    port.host_sets(P::Mix, 0.0);
    h.run();
    assert!(has_text(&h, "Mix is 0: the output is the delayed dry signal"));
}

/// `true` if a label with exactly `text` sits directly under the slider of `id`.
fn says_under(h: &H, id: P, text: &str) -> bool {
    let slider = h.get_by_role_and_label(Role::Slider, id.desc().name).rect();
    h.query_all_by_label(text).any(|n| {
        let r = n.rect();
        r.top() >= slider.bottom() - 2.0
            && r.top() <= slider.bottom() + 8.0
            && r.left() >= slider.left() - 4.0
            && r.left() <= slider.right()
    })
}

#[test]
fn inactive_controls_say_why_stay_editable_and_wake_up() {
    let mut h = tall(Fixture::new(true));
    let port = h.state().port.clone();
    // The default patch: every secondary control is idle and says which amount is zero.
    let idle = [
        (P::WarpShape, reason::WARP_ZERO),
        (P::PivotHz, reason::WARP_ZERO),
        (P::WarpMix, reason::SHAPE_ZERO),
        (P::IntervalSt, reason::REPLICATION_ZERO),
        (P::RadiusBins, reason::DIFFUSION_ZERO),
        (P::Density, reason::EROSION_ZERO),
        (P::EvolutionHz, reason::PATTERN_IDLE),
        (P::Seed, reason::PATTERN_IDLE),
        (P::DriftBins, reason::FEEDBACK_ZERO),
    ];
    for (id, why) in idle {
        assert!(says_under(&h, id, why), "{id:?} does not say {why:?}");
        assert_eq!(ui::inactive_reason(&values(&h), id), Some(why));
    }
    assert_eq!(count_text(&h, reason::WARP_ZERO), 2);
    assert_eq!(count_text(&h, reason::PATTERN_IDLE), 2);
    // An idle control is still a control: it edits through the host and keeps its value.
    for (id, _) in idle {
        let name = id.desc().name;
        let before = value(&h, id);
        let (from, to) = slider_points(&h, name, 0.5, if port.params.normalized(id) > 0.5 { 0.15 } else { 0.85 });
        drag(&mut h, from, to);
        let events = port.take_events();
        assert!(well_formed(&events) && begins(&events) == 1 && sets(&events) == vec![id], "{name}: {events:?}");
        assert_ne!(value(&h, id), before, "{name} did not move");
    }
    port.host_restores(&Patch::default());
    h.run();

    // Each amount wakes its secondary controls, which then show what their value means.
    port.host_sets(P::Replication, 0.4);
    port.host_sets(P::IntervalSt, 7.0);
    port.host_sets(P::Diffusion, 0.4);
    port.host_sets(P::Feedback, 0.4);
    port.host_sets(P::DriftBins, 1.5);
    h.run();
    for why in [reason::REPLICATION_ZERO, reason::DIFFUSION_ZERO, reason::FEEDBACK_ZERO] {
        assert_eq!(count_text(&h, why), 0, "{why}");
    }
    assert!(says_under(&h, P::IntervalSt, "copies at 1.498 and 0.667 times the frequency"));
    assert!(says_under(&h, P::RadiusBins, "93.8 Hz to each side"), "4 bins at 48 kHz");
    assert!(says_under(&h, P::DriftBins, "+35.2 Hz per frame, +3296 Hz/s"));
    // The same bins are other hertz at another rate.
    port.sample_rate.store(96_000, Ordering::Relaxed);
    h.run();
    assert!(says_under(&h, P::RadiusBins, "187.5 Hz to each side"));
    assert!(has_text(&h, "ms at 96.0 kHz") && has_text(&h, &format!("{:.2} ms", LATENCY_FRAMES as f64 / 96.0)));
    port.sample_rate.store(48_000, Ordering::Relaxed);

    // The pattern runs for Erosion or for Phase Mutation; Density is Erosion's alone.
    port.host_sets(P::Phase, 0.3);
    h.run();
    assert_eq!(count_text(&h, reason::PATTERN_IDLE), 0);
    assert!(says_under(&h, P::Density, reason::EROSION_ZERO));
    assert!(says_under(&h, P::EvolutionHz, "one cycle of the pattern in 5.00 s"));
    port.host_sets(P::Phase, 0.0);
    port.host_sets(P::Erosion, 0.3);
    h.run();
    assert_eq!(count_text(&h, reason::PATTERN_IDLE) + count_text(&h, reason::EROSION_ZERO), 0);

    // Warp: with an amount, Shape 0 is still the identity in Bend and Translate.
    port.host_sets(P::WarpMix, 0.6);
    h.run();
    assert!(says_under(&h, P::WarpMix, reason::SHAPE_ZERO) && says_under(&h, P::PivotHz, reason::SHAPE_ZERO));
    assert!(!says_under(&h, P::WarpShape, reason::WARP_ZERO));
    port.host_sets(P::WarpShape, 0.5);
    h.run();
    assert_eq!(count_text(&h, reason::SHAPE_ZERO) + count_text(&h, reason::WARP_ZERO), 0, "Bend with a shape: all of Warp works");
    assert!(says_under(&h, P::WarpShape, "frequency ratios to the power 2.000"));
    // Translate does not use Pivot.
    h.get_by_label("Translate").click();
    h.run();
    assert!(says_under(&h, P::PivotHz, reason::PIVOT_IN_TRANSLATE));
    assert!(says_under(&h, P::WarpShape, "shift +1000 Hz"));
    // Mirror does not use Shape.
    h.get_by_label("Mirror").click();
    h.run();
    assert!(says_under(&h, P::WarpShape, reason::SHAPE_IN_MIRROR));
    assert_eq!(count_text(&h, reason::PIVOT_IN_TRANSLATE), 0);
    // And in Mirror, Shape still edits and keeps its value for when the mode changes back.
    port.take_events();
    type_value(&mut h, "Shape", "-0.25");
    assert_eq!(port.take_events(), one_edit(P::WarpShape, -0.25));
    h.get_by_label("Bend").click();
    h.run();
    assert_eq!(value(&h, P::WarpShape), -0.25);
    assert!(says_under(&h, P::WarpShape, "frequency ratios to the power 0.707"));
}

#[test]
fn presets_load_as_one_atomic_patch_never_as_gestures() {
    let mut h = harness(Fixture::new(true));
    let port = h.state().port.clone();
    for name in ["Broken Harmonics", "Hollow Signal", "Percussive Ruin"] {
        choose_preset(&mut h, name);
        let preset = presets::find(name).unwrap().patch();
        assert_eq!(loads(&h), vec![preset], "{name}: exactly one load, of the factory patch");
        assert!(port.take_events().is_empty(), "{name}: no per-parameter gesture");
        assert_eq!(values(&h), preset);
        assert!(has_text(&h, &format!("Loaded {name}")));
        h.get_by_role_and_label(Role::ComboBox, &format!("Preset: {name}"));
    }
    // Previous / next walk the factory list and wrap, one load each.
    port.host_restores(&FACTORY[0].patch());
    h.run();
    h.get_by_label("<").click();
    h.run();
    assert_eq!(loads(&h), vec![FACTORY[FACTORY.len() - 1].patch()], "previous from the first preset wraps to the last");
    h.get_by_label(">").click();
    h.run();
    assert_eq!(loads(&h), vec![FACTORY[0].patch()]);
    h.get_by_label(">").click();
    h.run();
    assert_eq!(loads(&h), vec![FACTORY[1].patch()]);
    assert_eq!(values(&h), FACTORY[1].patch());
    assert!(port.take_events().is_empty());
    // Selecting the preset that is already loaded sends nothing.
    choose_preset(&mut h, FACTORY[1].name);
    assert!(loads(&h).is_empty() && port.take_events().is_empty());
    assert!(has_text(&h, "already loaded"));
    // An edit makes it an edited patch; the selector says so, and next goes back to the preset.
    let (from, to) = slider_points(&h, "Protect", 0.2, 0.8);
    drag(&mut h, from, to);
    port.take_events();
    h.get_by_role_and_label(Role::ComboBox, &format!("Preset: {}", ui::EDITED));
    h.get_by_label(">").click();
    h.run();
    assert_eq!(loads(&h), vec![FACTORY[1].patch()], "from an edited patch, next reloads the preset it came from");
    // Defaults: one load of the default patch.
    h.get_by_label("Defaults").click();
    h.run();
    assert_eq!(loads(&h), vec![Patch::default()]);
    assert!(port.take_events().is_empty());
    assert_eq!(values(&h), Patch::default());
    h.get_by_role_and_label(Role::ComboBox, &format!("Preset: {}", presets::REFERENCE));
    h.get_by_label("Defaults").click();
    h.run();
    assert!(loads(&h).is_empty(), "the defaults are already loaded");
    // Every factory preset is a canonical patch the selector can load.
    for p in FACTORY.iter() {
        assert!(p.patch().is_canonical(), "{}", p.name);
        choose_preset(&mut h, p.name);
        assert_eq!(values(&h), p.patch(), "{}", p.name);
    }
    assert_eq!(loads(&h).len(), FACTORY.len() - 1, "one load each (the first was already loaded)");
    assert!(port.take_events().is_empty());
}

#[test]
fn no_patch_is_loaded_while_a_gesture_is_open_or_when_the_plugin_refuses() {
    let mut h = harness(Fixture::new(true));
    let port = h.state().port.clone();
    // A drag is open: the pointer is down on a slider.
    let (from, to) = slider_points(&h, "Diffusion", 0.2, 0.7);
    press(&mut h, from);
    move_to(&mut h, from, to);
    assert_eq!(h.state().ui.dragging(), Some(P::Diffusion));
    let during = values(&h);
    // Another input device asks for the next preset, for the defaults and for a preset by name.
    for label in [">", "<", "Defaults"] {
        h.get_by_label(label).click_accesskit();
        h.run_steps(2);
        assert!(loads(&h).is_empty(), "{label}: a patch must not be loaded in the middle of a gesture");
        assert_eq!(values(&h), during);
        assert!(has_text(&h, ui::DRAG_OPEN), "{label}: the refusal is shown; status: {}", h.state().ui.status);
        h.state_mut().ui.status.clear();
    }
    assert_eq!(h.state().ui.dragging(), Some(P::Diffusion), "the drag goes on");
    release(&mut h, to);
    let events = port.take_events();
    assert!(well_formed(&events) && begins(&events) == 1 && sets(&events) == vec![P::Diffusion], "{events:?}");
    // With the gesture over, the same button loads.
    h.get_by_label(">").click();
    h.run();
    assert_eq!(loads(&h).len(), 1);

    // The plugin cannot take a patch: nothing changes and the editor says so.
    port.refuse.store(true, Ordering::Relaxed);
    let before = values(&h);
    choose_preset(&mut h, "Spectral Fog");
    assert!(loads(&h).is_empty());
    assert_eq!(values(&h), before);
    assert!(has_text(&h, ui::LOAD_REFUSED));
    assert!(!has_text(&h, "Loaded Spectral Fog"), "a refused patch is not reported as loaded");
    h.get_by_label("Defaults").click();
    h.run();
    assert_eq!(values(&h), before);
    port.refuse.store(false, Ordering::Relaxed);
    choose_preset(&mut h, "Spectral Fog");
    assert_eq!(values(&h), presets::find("Spectral Fog").unwrap().patch());
    assert!(port.take_events().is_empty());
}

#[test]
fn host_automation_and_restores_show_up_and_are_never_echoed() {
    let mut h = harness(Fixture::new(true));
    let port = h.state().port.clone();
    port.host_sets(P::PivotHz, 2500.0);
    port.host_sets(P::WetGainDb, -6.0);
    port.host_sets(P::WarpMode, 2.0);
    port.host_sets(P::WarpMix, 0.75);
    port.host_sets(P::Bypass, 1.0);
    h.run_steps(5);
    assert!(port.take_events().is_empty(), "a host change must not come back as an edit");
    assert!(loads(&h).is_empty());
    assert!(has_text(&h, "2500.0 Hz"), "the read-out follows the host");
    assert!(has_text(&h, "-6.0 dB") && has_text(&h, "75.0 %"));
    assert_eq!(h.state().ui.control_rect(P::WarpMode), h.state().ui.mode_button_rect(2));
    assert!(has_text(&h, "Bypassed"));
    h.get_by_role_and_label(Role::ComboBox, &format!("Preset: {}", ui::EDITED));
    // The transfer view follows too: it is drawn from the port's values.
    let t = h.state().ui.transfer().unwrap();
    assert_eq!((t.mode, t.pivot_hz, t.warp), (WarpMode::Mirror, 2500.0, 0.75));
    // The slider handles follow: a drag starts from the host's value.
    assert_eq!(h.get_by_role_and_label(Role::Slider, "Warp").accesskit_node().numeric_value(), Some(0.75));
    // A whole-state restore.
    let restored = presets::find("Recursive Decay").unwrap().patch();
    port.host_restores(&restored);
    h.run_steps(5);
    assert!(port.take_events().is_empty() && loads(&h).is_empty());
    assert!(has_text(&h, "The host restored a state"));
    h.get_by_role_and_label(Role::ComboBox, "Preset: Recursive Decay");
    assert_eq!(h.state().ui.transfer().unwrap().identity, Some(transfer::IDENTITY_WARP_ZERO));
}

#[test]
fn a_restore_during_a_drag_ends_the_gesture_and_wins() {
    let mut h = harness(Fixture::new(true));
    let port = h.state().port.clone();
    let (from, to) = slider_points(&h, "Feedback", 0.2, 0.9);
    press(&mut h, from);
    let mid = from + (to - from) * 0.5;
    move_to(&mut h, from, mid);
    assert_eq!(h.state().ui.dragging(), Some(P::Feedback));
    // The host restores a state while the button is still down.
    let restored = Patch::default().with(P::Feedback, 0.123);
    port.host_restores(&restored);
    h.run();
    let so_far = port.take_events();
    assert_eq!(so_far.last(), Some(&PortEvent::End(P::Feedback)), "the open gesture is ended at once");
    assert!(well_formed(&so_far));
    assert!(h.state().ui.dragging().is_none());
    // The user keeps moving and then lets go: the abandoned drag sends nothing more.
    move_to(&mut h, mid, to);
    release(&mut h, to);
    assert!(port.take_events().is_empty(), "the rest of an interrupted drag is ignored");
    assert_eq!(value(&h, P::Feedback), 0.123, "the restored value stands");
    // A new drag works normally again.
    let (from, to) = slider_points(&h, "Feedback", 0.2, 0.9);
    drag(&mut h, from, to);
    let events = port.take_events();
    assert!(well_formed(&events) && begins(&events) == 1);
    assert!(value(&h, P::Feedback) > 0.5);
    // A restore also closes an open value field.
    h.get_by_label_contains("Density value").click();
    h.run_steps(3);
    h.get_by_role_and_label(Role::TextInput, "Density");
    port.host_restores(&restored);
    h.run_steps(2);
    assert!(h.query_by_role_and_label(Role::TextInput, "Density").is_none());
    assert!(port.take_events().is_empty());
}

#[test]
fn a_full_edit_queue_is_visible_and_breaks_nothing() {
    let mut h = harness(Fixture::new(true));
    let port = h.state().port.clone();
    port.refuse.store(true, Ordering::Relaxed);
    let before = values(&h);
    let (from, to) = slider_points(&h, "Erosion", 0.2, 0.9);
    drag(&mut h, from, to);
    h.get_by_label("Mirror").click();
    h.run();
    h.get_by_label("Bypass").click();
    h.run();
    let at = h.get_by_role_and_label(Role::Slider, "Diffusion").rect().center();
    wheel(&mut h, at, true);
    type_value(&mut h, "Seed", "7");
    assert!(port.take_events().is_empty(), "a refused gesture sends no values and no end");
    assert_eq!(values(&h), before);
    assert!(has_text(&h, "not taking edits"), "the user is told");
    assert!(has_text(&h, "Rejected edits 5"), "and the count is the plugin's own");
    assert_eq!(port.rejected_edits(), 5);
    // The queue may have room for a gesture's begin and end but not for its value: refused too.
    port.refuse.store(false, Ordering::Relaxed);
    port.refuse_values.store(true, Ordering::Relaxed);
    h.state_mut().ui.status.clear();
    h.get_by_label("Translate").click();
    h.run();
    assert_eq!(values(&h), before);
    assert!(has_text(&h, "not taking edits"));
    let events = port.take_events();
    assert!(well_formed(&events) && sets(&events).is_empty(), "{events:?}");
    port.refuse_values.store(false, Ordering::Relaxed);
    // When the plugin takes edits again, the editor works again.
    let (from, to) = slider_points(&h, "Erosion", 0.2, 0.9);
    drag(&mut h, from, to);
    let events = port.take_events();
    assert!(well_formed(&events) && begins(&events) == 1, "{events:?}");
    assert!(value(&h, P::Erosion) > 0.5);
}

#[test]
fn closing_in_the_middle_of_a_drag_ends_the_gesture_and_stops_the_frames() {
    let mut h = harness(Fixture::new(true));
    let port = h.state().port.clone();
    let ring = port.telemetry.as_ref().unwrap();
    assert!(ring.is_enabled(), "an open editor asks for frames");
    let mut rig = Rig::new(&Patch::default(), 48_000.0, "stack");
    assert!(!play(&mut h, &mut rig, 8).0.is_empty());
    let (from, to) = slider_points(&h, "Phase Mutation", 0.2, 0.9);
    press(&mut h, from);
    move_to(&mut h, from, to);
    assert_eq!(h.state().ui.dragging(), Some(P::Phase));
    h.state_mut().ui.closing(port.as_ref());
    let events = port.take_events();
    assert!(well_formed(&events), "the host is not left with an open gesture: {events:?}");
    assert_eq!(events.last(), Some(&PortEvent::End(P::Phase)));
    assert_eq!(events.iter().filter(|e| matches!(e, PortEvent::End(_))).count(), 1);
    assert!(!ring.is_enabled(), "a closed editor asks for none");
    // The engine stops publishing at once: it builds no frame nobody will look at.
    let (frames, _) = rig.block(&port, &[]);
    rig.block(&port, &[]);
    assert!(frames.is_empty() && ring.pop().is_none() && rig.ring.pop().is_none());
    assert!(h.state().ui.history().is_empty());
    // Closing with nothing open sends nothing.
    h.state_mut().ui.closing(port.as_ref());
    assert!(port.take_events().is_empty());
    // A port without telemetry is fine too.
    let mut ui = EditorUi::new();
    ui.closing(&LoopbackPort::new(&Patch::default(), false));
}

#[test]
fn the_transfer_curve_is_the_warp_map_of_the_current_values() {
    let mut h = harness(Fixture::new(true));
    let port = h.state().port.clone();
    // The default patch: the identity, stated.
    assert!(has_text(&h, transfer::IDENTITY_WARP_ZERO));
    assert!(has_text(&h, "direct 100.0 %"));
    let fs = 48_000.0;
    for (mode, shape, pivot, warp) in [
        (WarpMode::Bend, 0.16, 440.0, 1.0),
        (WarpMode::Bend, -0.6, 2000.0, 0.5),
        (WarpMode::Translate, 0.075, 1000.0, 1.0),
        (WarpMode::Translate, -0.4, 1000.0, 0.3),
        (WarpMode::Mirror, 0.0, 1600.0, 1.0),
        (WarpMode::Mirror, 0.3, 6000.0, 0.8),
    ] {
        port.host_sets(P::WarpMode, mode as u8 as f64);
        port.host_sets(P::WarpShape, shape);
        port.host_sets(P::PivotHz, pivot);
        port.host_sets(P::WarpMix, warp);
        h.run();
        let t = h.state().ui.transfer().expect("an active plugin has a transfer view").clone();
        assert_eq!((t.mode, t.shape, t.pivot_hz, t.warp, t.sample_rate), (mode, shape, pivot, warp, fs));
        assert_eq!(t.identity, None);
        let warped = t.route(RouteKind::Warped);
        assert_eq!(warped.weight, warp, "{mode:?}");
        assert!((t.route(RouteKind::Direct).weight - (1.0 - warp)).abs() < 1e-12);
        let (mut shown, mut dropped) = (0, 0);
        for i in 0..POINTS {
            let f = t.input_hz[i];
            // The plotted value is the core's own map of that frequency.
            let want = warp_hz(mode, shape, pivot, f);
            assert_eq!(warped.mapped[i], want, "{mode:?} S {shape} P {pivot}: f = {f}");
            // Out of the band is marked as dropped, never folded or clamped onto the plot.
            let out_of_band = !(want > 0.0 && want < fs / 2.0);
            assert_eq!(warped.fate(i, fs) == Fate::Dropped, out_of_band, "{mode:?}: f = {f} -> {want}");
            if warped.fate(i, fs) == Fate::Shown {
                let rect = h.state().ui.transfer_rect().unwrap();
                let pos = transfer::plot_pos(rect, f, want, fs).expect("a shown point has a place");
                assert!(rect.expand(0.01).contains(pos));
                shown += 1;
            } else if out_of_band {
                assert_eq!(transfer::plot_pos(h.state().ui.transfer_rect().unwrap(), f, want, fs), None);
                dropped += 1;
            }
        }
        assert!(shown > 20, "{mode:?} S {shape}: a curve is on the plot ({shown} points)");
        // What it is and what it drops are written beside it.
        assert!(has_text(&h, &t.describe_warp()), "missing {:?}", t.describe_warp());
        assert!(has_text(&h, &t.describe_route(RouteKind::Warped)), "missing {:?}", t.describe_route(RouteKind::Warped));
        if dropped > 1 {
            assert!(t.dropped(RouteKind::Warped).any(), "{mode:?} S {shape}");
        }
        assert_eq!(t.dropped(RouteKind::Warped).any(), has_text(&h, "drops input"), "{mode:?} S {shape}: dropped input is named");
    }
    // Known cases: Translate by +150 Hz pushes the last 150 Hz out; Mirror around 1.6 kHz drops everything above 3.2 kHz.
    port.host_restores(&presets::find("Frequency Drift").unwrap().patch());
    h.run();
    assert!(has_text(&h, "Translate: f' = f +150 Hz"));
    assert!(has_text(&h, "warped 100.0 % · drops input above 23.9 kHz"));
    port.host_restores(&presets::find("Mirror World").unwrap().patch());
    h.run();
    assert!(has_text(&h, "Mirror: f' = 3.20 kHz - f"));
    assert!(has_text(&h, "warped 100.0 % · drops input above 3.20 kHz"));
    // Identity is stated when Shape is 0 in Bend and Translate, whatever Warp is.
    for mode in [0.0, 1.0] {
        port.host_restores(&Patch::default().with(P::WarpMode, mode).with(P::WarpMix, 1.0));
        h.run();
        assert!(has_text(&h, transfer::IDENTITY_SHAPE_ZERO), "mode {mode}");
        assert!(has_text(&h, "direct 100.0 %") && !has_text(&h, "warped "));
    }
    // The copies of Replication: 2^(I/12) above and below, with the engine's weights.
    port.host_restores(&Patch::default().with(P::Replication, 0.6).with(P::IntervalSt, 7.0));
    h.run();
    let t = h.state().ui.transfer().unwrap().clone();
    // Computed at run time, like the view's: a compiler may fold `exp2` of a literal with another routine
    // than the platform's own, and the two differ in the last bit with the MSVC runtime.
    let ratio = (std::hint::black_box(7.0f64) / 12.0).exp2();
    for i in 0..POINTS {
        assert_eq!(t.route(RouteKind::CopyUp).mapped[i], t.input_hz[i] * ratio);
        assert_eq!(t.route(RouteKind::CopyDown).mapped[i], t.input_hz[i] / ratio);
    }
    assert!((t.route(RouteKind::CopyUp).weight - 0.3).abs() < 1e-12 && (t.route(RouteKind::Direct).weight - 0.4).abs() < 1e-12);
    assert!(has_text(&h, "copy +7.00 st 30.0 % · drops input above 16.0 kHz"));
    assert!(has_text(&h, "copy -7.00 st 30.0 %") && !has_text(&h, "copy -7.00 st 30.0 % · drops"));
    assert!(has_text(&h, transfer::IDENTITY_WARP_ZERO), "Replication alone leaves the warp the identity, and the view says so");
    // The rate decides where Nyquist is.
    port.sample_rate.store(96_000, Ordering::Relaxed);
    h.run();
    assert!(has_text(&h, "copy +7.00 st 30.0 % · drops input above 32.0 kHz"));
    assert!(port.take_events().is_empty());
}

#[test]
fn the_spectrograms_show_exactly_the_frames_the_engine_published() {
    let patch = presets::find("Shattered Glass").unwrap().patch();
    let mut h = harness(Fixture::with_values(&patch, true));
    let port = h.state().port.clone();
    assert!(has_text(&h, "Audio not running: no frames received"), "before any audio the editor says so");
    assert!(h.state().ui.history().is_empty());
    let mut rig = Rig::new(&patch, 48_000.0, "chord");
    let (frames, _) = play(&mut h, &mut rig, 300);
    assert_eq!(frames.len(), 300 * BLOCK / 512, "one frame per 512 samples");
    // Column for column, the history is what the audio thread published: same index, same numbers.
    assert_eq!(shown_frames(&h), as_shown(&frames));
    assert_eq!(h.state().ui.history().latest(), frames.last());
    assert_eq!((h.state().ui.history().gaps(), h.state().ui.history().restarts()), (0, 0));
    assert!(frames.windows(2).all(|w| w[1].frame_index == w[0].frame_index + 1));
    // And those numbers are the production engine's spectra of that frame, pooled as documented:
    // the input side is the analysis frame, the wet side the final wet frame before overlap-add.
    let last = frames.last().unwrap();
    let map = BandMap::new(48_000.0, FFT_SIZE);
    let (mut input, mut wet) = ([0.0f32; DISPLAY_BINS], [0.0f32; DISPLAY_BINS]);
    for ch in 0..2 {
        map.pool_max_complex(rig.engine.input_spectrum(ch), &mut input);
        map.pool_max_complex(rig.engine.output_spectrum(ch), &mut wet);
    }
    for b in 0..DISPLAY_BINS {
        assert!((last.input[b] - input[b]).abs() <= 1e-6 * input[b].max(1e-9), "input band {b}: {} vs {}", last.input[b], input[b]);
        assert!((last.output[b] - wet[b]).abs() <= 1e-6 * wet[b].max(1e-9), "wet band {b}: {} vs {}", last.output[b], wet[b]);
    }
    assert!(last.input.iter().any(|m| *m > 1e-3), "the stimulus is not silence");
    assert_ne!(last.input, last.output, "the preset changes the spectrum: the two pictures differ");
    // The history is bounded, newest last.
    let (more, _) = play(&mut h, &mut rig, 400);
    let all: Vec<TelemetryFrame> = frames.iter().chain(more.iter()).copied().collect();
    assert_eq!(h.state().ui.history().len(), MAX_COLUMNS);
    assert_eq!(shown_frames(&h), as_shown(&all[all.len() - MAX_COLUMNS..]));
    // What is on screen says what it is, from the newest frame's own numbers.
    let newest = all.last().unwrap();
    assert!(has_text(&h, &format!("Input frame · {}", spectrogram::describe(&newest.input, Some(48_000.0)))));
    assert!(has_text(
        &h,
        &format!("Wet frame before overlap-add, wet gain and ceiling · {}", spectrogram::describe(&newest.output, Some(48_000.0)))
    ));
    assert!(has_text(&h, "Live · 10.67 ms per column · 256 of 256 columns · gaps 0 (0 frames missing) · dropped 0"));
    assert!(h.state().ui.frames_live());
    assert!(port.take_events().is_empty(), "showing telemetry sends nothing");
}

#[test]
fn a_skipped_frame_is_a_marked_gap_that_is_counted_and_never_bridged() {
    let mut h = harness(Fixture::new(true));
    let mut rig = Rig::new(&Patch::default(), 48_000.0, "chirp");
    let (before, _) = play(&mut h, &mut rig, 40);
    // Five frames the engine published never reach the editor.
    rig.withhold = 5;
    let (after, _) = play(&mut h, &mut rig, 60);
    let (first_after, last_before) = (after[0].frame_index, before.last().unwrap().frame_index);
    assert_eq!(first_after, last_before + 6, "the fixture lost exactly five frames");
    let history = h.state().ui.history();
    assert_eq!((history.gaps(), history.missing_frames()), (1, 5));
    let columns: Vec<Column> = history.columns().iter().copied().collect();
    assert_eq!(columns.len(), before.len() + 1 + after.len(), "the gap is one column of its own");
    assert_eq!(columns[before.len()], Column::Gap { missing: 5 });
    // The neighbours of the gap are the real frames on either side, untouched: nothing was made up for the hole.
    let frame = |f: &TelemetryFrame| Column::Frame { index: f.frame_index, input: f.input, output: f.output };
    assert_eq!(columns[before.len() - 1], frame(before.last().unwrap()));
    assert_eq!(columns[before.len() + 1], frame(&after[0]));
    assert_eq!(columns.iter().filter(|c| matches!(c, Column::Frame { .. })).count(), before.len() + after.len(), "no frame was invented");
    // The picture has the gap's own colour in that column, in both spectrograms.
    let mut px = Vec::new();
    for side in [spectrogram::Side::Input, spectrogram::Side::Wet] {
        history.paint_into(side, DISPLAY_BINS, &mut px);
        let x = spectrogram::slot_of(history.len(), before.len());
        assert!((0..DISPLAY_BINS).all(|y| [spectrogram::GAP_COLOUR, spectrogram::GAP_DARK].contains(&px[y * MAX_COLUMNS + x])));
    }
    // And the editor says so in words.
    assert!(has_text(&h, "gaps 1 (5 frames missing)"));
    assert!(has_text(&h, "Spectrogram gaps 1"));
    // A reset of the engine starts its frame counter over: marked as a restart, not as a gap.
    rig.engine.reset();
    play(&mut h, &mut rig, 10);
    assert_eq!((h.state().ui.history().gaps(), h.state().ui.history().restarts()), (1, 1));
    assert!(h.state().ui.history().columns().iter().any(|c| *c == Column::Restart));
}

#[test]
fn a_full_ring_drops_frames_and_the_editor_shows_how_many() {
    let mut h = harness(Fixture::new(true));
    let port = h.state().port.clone();
    let ring = port.telemetry.as_ref().unwrap();
    let mut rig = Rig::new(&Patch::default(), 48_000.0, "noise");
    let (first, _) = play(&mut h, &mut rig, 20);
    // The editor does not draw for a while: the ring (64 frames) fills and the audio thread drops.
    let mut delivered = Vec::new();
    for _ in 0..2 * (ring.capacity() + 9) {
        delivered.extend(rig.block(&port, &[]).0);
    }
    assert_eq!(delivered.len(), ring.capacity());
    assert_eq!(ring.dropped(), 9);
    h.run_steps(1);
    assert!(has_text(&h, "gaps 0 (0 frames missing) · dropped 9"));
    assert!(has_text(&h, "frames dropped 9"), "in the read-outs too");
    assert_eq!(h.state().ui.history().gaps(), 0, "what was in the ring is one unbroken run");
    assert_eq!(shown_frames(&h), as_shown(&first.iter().chain(delivered.iter()).copied().collect::<Vec<_>>()));
    // The next frame is the first after the loss: the gap is there, with its size.
    let (next, _) = play(&mut h, &mut rig, 4);
    assert_eq!(next[0].frame_index, delivered.last().unwrap().frame_index + 10);
    assert_eq!((h.state().ui.history().gaps(), h.state().ui.history().missing_frames()), (1, 9));
    assert!(has_text(&h, "gaps 1 (9 frames missing) · dropped 9"));
    // The engine's own ring, when nobody takes frames out of it, counts what it drops the same way.
    rig.relay = false;
    for _ in 0..2 * (rig.ring.capacity() + 7) {
        rig.block(&port, &[]);
    }
    assert_eq!(rig.ring.dropped(), 7);
}

#[test]
fn when_the_audio_stops_the_picture_stands_still_and_says_so() {
    let patch = presets::find("Octave Swarm").unwrap().patch();
    let mut h = harness(Fixture::with_values(&patch, true));
    let mut rig = Rig::new(&patch, 48_000.0, "guitar");
    play(&mut h, &mut rig, 120);
    assert!(h.state().ui.meter_live() && h.state().ui.frames_live());
    assert!(has_text(&h, "Live · 10.67 ms per column"));
    assert!(h.state().ui.levels().is_some_and(|l| l.input > 0.0 && l.output > 0.0));
    let before: Vec<Column> = h.state().ui.history().columns().iter().copied().collect();
    let revision = h.state().ui.history().revision();
    // The audio thread stops: nothing is published. Under a second later the editor still calls it live...
    h.run_steps(10);
    assert!(h.state().ui.meter_live());
    // ...and after that it does not.
    h.run_steps(30);
    assert!(!h.state().ui.meter_live() && !h.state().ui.frames_live());
    assert!(has_text(&h, "Audio not running: the picture does not move"));
    assert!(has_text(&h, ui::NOT_RUNNING));
    assert!(!has_text(&h, "Live ·"));
    assert_eq!(h.state().ui.levels(), None, "a stale level is not shown as current");
    assert!(!has_text(&h, "Input -") && !has_text(&h, "Ceiling idle"));
    // Nothing was added to the picture, however many frames the editor drew meanwhile.
    h.run_steps(200);
    assert_eq!(h.state().ui.history().revision(), revision);
    assert_eq!(h.state().ui.history().columns().iter().copied().collect::<Vec<_>>(), before);
    // The audio comes back: the same stream continues, and it is live again.
    let (frames, _) = play(&mut h, &mut rig, 4);
    assert_eq!(frames.len(), 2);
    assert!(h.state().ui.meter_live() && h.state().ui.frames_live());
    assert_eq!(h.state().ui.history().gaps(), 0);
    assert_eq!(h.state().ui.history().revision(), revision + 2);
    assert!(has_text(&h, "Live ·"));
}

#[test]
fn silent_input_is_shown_as_silence() {
    let patch = presets::find("Alien Orchestra").unwrap().patch();
    let mut h = harness(Fixture::with_values(&patch, true));
    let mut rig = Rig::new(&patch, 48_000.0, "voice");
    rig.silent = true;
    let (frames, meter) = play(&mut h, &mut rig, 80);
    assert_eq!(frames.len(), 40);
    // The engine published frames of exact zeros, and that is what the history holds: no noise floor, no pattern.
    for (_, input, output) in shown_frames(&h) {
        assert!(input.iter().all(|m| *m == 0.0) && output.iter().all(|m| *m == 0.0));
    }
    let mut px = Vec::new();
    h.state().ui.history().paint_into(spectrogram::Side::Wet, DISPLAY_BINS, &mut px);
    let x = MAX_COLUMNS - 1;
    assert!((0..DISPLAY_BINS).all(|y| px[y * MAX_COLUMNS + x] == spectrogram::colour(0.0)), "silence is drawn at the bottom of the scale");
    assert!(has_text(&h, "Input frame · silent (every band exactly zero)"), "{:?}", spectrogram::describe(&[0.0; DISPLAY_BINS], None));
    assert!(has_text(&h, "Wet frame before overlap-add, wet gain and ceiling · silent (every band exactly zero)"));
    // The meters agree: no level, nothing left to sound. Audio is running, so this is not "not running".
    assert!(meter.quiet && meter.input_peak == [0.0, 0.0] && meter.output_peak == [0.0, 0.0]);
    assert!(h.state().ui.meter_live());
    assert!(has_text(&h, "Input -inf dB") && has_text(&h, "Output -inf dB"));
    assert!(has_text(&h, "Quiet: nothing left to sound") && has_text(&h, "Feedback memory empty"));
    assert!(has_text(&h, "Live ·"));
    // Sound arrives: the same columns then show it.
    rig.silent = false;
    let (frames, _) = play(&mut h, &mut rig, 40);
    assert!(frames.last().unwrap().input.iter().any(|m| *m > 1e-4));
    assert!(!has_text(&h, "Input frame · silent"));
}

#[test]
fn the_readouts_are_the_engines_measurements() {
    // Wet gain at its top through heavy feedback on a loud source reaches the ceiling.
    let patch = presets::find("Recursive Decay").unwrap().patch().with(P::WetGainDb, 12.0).with(P::TransientProtect, 1.0);
    let mut h = harness(Fixture::with_values(&patch, true));
    let port = h.state().port.clone();
    assert!(has_text(&h, ui::NOT_RUNNING), "no audio has run yet: the editor says so instead of guessing");
    assert!(!h.state().ui.meter_live() && h.state().ui.levels().is_none());
    let mut rig = Rig::new(&patch, 48_000.0, "drums");
    let mut readings: Vec<Meter> = Vec::new();
    for _ in 0..400 {
        readings.push(rig.block(&port, &[]).1);
        h.run_steps(1);
    }
    let m = *readings.last().unwrap();
    assert!(h.state().ui.meter_live());
    // The levels are the largest of the last twelve readings, nothing else.
    let recent = &readings[readings.len() - 12..];
    let top = |f: &dyn Fn(&Meter) -> f32| recent.iter().map(f).fold(0.0f32, f32::max);
    let want = ui::Levels {
        input: top(&|m| m.input_peak[0].max(m.input_peak[1])),
        wet_pre: top(&|m| m.wet_pre_peak),
        wet_post: top(&|m| m.wet_post_peak),
        output: top(&|m| m.output_peak[0].max(m.output_peak[1])),
        transient: top(&|m| m.transient),
    };
    assert_eq!(h.state().ui.levels(), Some(want));
    assert!(want.input > 0.01 && want.output > 0.01, "the fixture is not silence: {want:?}");
    let db = |v: f32| format!("{:+.1} dB", 20.0 * (v as f64).log10());
    assert!(has_text(&h, &format!("Input {}", db(want.input))));
    assert!(has_text(&h, &format!("Wet before ceiling {}", db(want.wet_pre))));
    assert!(has_text(&h, &format!("Wet after ceiling {}", db(want.wet_post))));
    assert!(has_text(&h, &format!("Output {}", db(want.output))));
    // The ceiling: the fixture really drives it, and the count is the engine's.
    assert!(m.protected_samples > 0 && readings.iter().any(|m| m.wet_pre_peak > WET_KNEE as f32), "{m:?}");
    assert!(has_text(&h, &format!("Ceiling changed {} samples", m.protected_samples)));
    assert!(has_text(&h, if want.wet_pre > WET_KNEE as f32 { "Ceiling active" } else { "Ceiling idle" }));
    assert!(want.wet_post <= 0.99 + 1e-6, "after the ceiling the wet peak is bounded");
    // Transient protection, the feedback memory and the tail.
    assert!(readings.iter().any(|m| m.transient > 0.0), "drums trigger the detector");
    assert!(has_text(&h, &format!("Protect blend {:.0} %", want.transient * 100.0)));
    assert!(m.feedback_norm > 0.0 && has_text(&h, &format!("Feedback memory {:.4}", m.feedback_norm)));
    assert!(
        !m.quiet && has_text(&h, &format!("Tail up to {} samples ({:.2} s)", m.tail_frames_left, m.tail_frames_left as f64 / 48_000.0))
    );
    assert!(has_text(&h, "Invalid input samples 0") && has_text(&h, "DSP faults 0") && has_text(&h, "Rejected event sets 0"));

    // Every counter is shown with the number that was published (chosen numbers, to tell them apart).
    let odd = Meter {
        input_peak: [0.5, 0.25],
        output_peak: [0.125, 0.25],
        wet_pre_peak: 0.9,
        wet_post_peak: 0.86,
        transient: 0.42,
        feedback_norm: 0.0625,
        protected_samples: 5_000_000_123,
        invalid_samples: 17,
        dsp_faults: 3,
        rejected_event_sets: 4,
        ignored_events: 6,
        tail_frames_left: 96_000,
        quiet: false,
    };
    for _ in 0..12 {
        port.meter.as_ref().unwrap().publish(&odd);
        h.run_steps(1);
    }
    for text in [
        "Input -6.0 dB",
        "Wet before ceiling -0.9 dB",
        "Wet after ceiling -1.3 dB",
        "Output -12.0 dB",
        "Ceiling active",
        "Ceiling changed 5000000123 samples",
        "Protect blend 42 %",
        "Feedback memory 0.0625",
        "Tail up to 96000 samples (2.00 s)",
        "Invalid input samples 17",
        "DSP faults 3",
        "Rejected event sets 4",
        "Ignored events 6",
    ] {
        assert!(has_text(&h, text), "missing: {text}");
    }
    // Just below the knee the ceiling is idle.
    for _ in 0..12 {
        port.meter.as_ref().unwrap().publish(&Meter { wet_pre_peak: 0.84, wet_post_peak: 0.84, ..odd });
        h.run_steps(1);
    }
    assert!(has_text(&h, "Ceiling idle") && !has_text(&h, "Ceiling active"));
    // A publish in progress is nothing new, not a zero.
    port.meter_busy.store(true, Ordering::Relaxed);
    h.run_steps(3);
    assert!(has_text(&h, "Input -6.0 dB"));
    port.meter_busy.store(false, Ordering::Relaxed);
}

#[test]
fn a_port_without_telemetry_says_so_and_shows_no_level_and_no_spectrum() {
    let mut h = harness(Fixture::new(false));
    h.run_steps(5);
    h.get_by_label(ui::NO_TELEMETRY);
    assert!(has_text(&h, ui::NO_FRAMES_HERE));
    assert!(h.state().ui.history().is_empty() && h.state().ui.levels().is_none() && h.state().ui.mask().is_none());
    for text in ["Input -", "Ceiling", "Live ·", "Spectrogram gaps", "DSP faults"] {
        assert!(!has_text(&h, text), "{text:?} is shown without telemetry");
    }
    assert!(has_text(&h, "Rejected edits 0"), "what the editor itself knows is still shown");
    // The controls work all the same.
    let (from, to) = slider_points(&h, "Mix", 0.9, 0.2);
    drag(&mut h, from, to);
    let events = h.state().port.take_events();
    assert!(well_formed(&events) && begins(&events) == 1 && sets(&events) == vec![P::Mix]);
}

#[test]
fn the_erosion_mask_is_the_engines_own_gains_and_only_while_erosion_is_on() {
    let patch = presets::find("Hollow Signal").unwrap().patch();
    let mut h = harness(Fixture::with_values(&patch, true));
    let port = h.state().port.clone();
    assert!(h.state().ui.mask().is_none() && has_text(&h, "right: erosion mask (no frame received)"));
    let mut rig = Rig::new(&patch, 48_000.0, "noise");
    let (frames, _) = play(&mut h, &mut rig, 100);
    let last = frames.last().unwrap();
    // The strip shows the mask row of the newest frame, as published.
    assert_eq!(h.state().ui.mask(), Some(&last.mask));
    assert!(has_text(&h, "right: erosion gain per band, newest frame"));
    // Those are the engine's erosion gains of that frame (their mean per band): full-depth erosion has real holes.
    let mut gains = vec![0.0f64; mut_core::BINS];
    rig.engine.pattern().erosion_gains(rig.engine.last_frame_controls().erosion, rig.engine.last_frame_controls().density, &mut gains);
    let mut want = [0.0f32; DISPLAY_BINS];
    BandMap::new(48_000.0, FFT_SIZE).pool_mean(&gains, &mut want);
    assert_eq!(last.mask, want);
    assert!(last.mask.iter().any(|g| *g < 0.1) && last.mask.iter().any(|g| *g > 0.9), "holes and passes: {:?}", &last.mask[..16]);
    // The mask moves with the pattern: a later frame has other gains.
    let (later, _) = play(&mut h, &mut rig, 100);
    assert_ne!(later.last().unwrap().mask, last.mask);
    assert_eq!(h.state().ui.mask(), Some(&later.last().unwrap().mask));
    // Erosion off: no mask is drawn, even though frames keep arriving with a row of ones.
    port.host_sets(P::Erosion, 0.0);
    let off = [TimedEvent::new(0, P::Erosion, 0.0)];
    rig.block(&port, &off);
    let (frames, _) = play(&mut h, &mut rig, 200);
    assert!(frames.last().unwrap().mask.iter().all(|g| *g == 1.0), "the engine publishes no mask when Erosion is 0");
    assert!(h.state().ui.mask().is_none());
    assert!(has_text(&h, "right: erosion mask (Erosion is 0: none)"));
    // When the audio stops, the strip says the mask is the last one received.
    port.host_sets(P::Erosion, 1.0);
    rig.block(&port, &[TimedEvent::new(0, P::Erosion, 1.0)]);
    play(&mut h, &mut rig, 50);
    h.run_steps(40);
    assert!(has_text(&h, "right: erosion gain per band, last frame received"));
}

#[test]
fn a_reopened_editor_shows_nothing_old_as_current() {
    let patch = presets::find("Spectral Fog").unwrap().patch();
    let mut h = harness(Fixture::with_values(&patch, true));
    let port = h.state().port.clone();
    let mut rig = Rig::new(&patch, 48_000.0, "stack");
    play(&mut h, &mut rig, 60);
    // The editor goes away without closing properly: the ring fills with frames nobody draws, and overflows.
    for _ in 0..2 * (64 + 5) {
        rig.block(&port, &[]);
    }
    assert_eq!(port.telemetry.as_ref().unwrap().dropped(), 5);
    drop(h);
    // Much later a new editor opens on the same plugin. Audio is not running.
    let mut ui = EditorUi::new();
    ui.preset_dir = None;
    let mut h = harness(Fixture { ui, port: port.clone() });
    h.run_steps(3);
    assert!(h.state().ui.history().is_empty(), "frames published for an earlier editor are not shown as the newest");
    assert!(!h.state().ui.meter_live(), "a reading published before the editor opened is not live");
    assert!(has_text(&h, ui::NOT_RUNNING) && has_text(&h, "Audio not running: no frames received"));
    assert!(has_text(&h, "frames dropped 0"), "and what an earlier editor lost is not this editor's loss");
    // A publish that is in progress when the editor first looks is no reading either.
    port.meter_busy.store(true, Ordering::Relaxed);
    rig.block(&port, &[]);
    h.run_steps(2);
    assert!(!h.state().ui.meter_live());
    port.meter_busy.store(false, Ordering::Relaxed);
    // Audio runs again: live, from frames published now.
    let (frames, _) = play(&mut h, &mut rig, 20);
    assert!(h.state().ui.meter_live());
    let shown = shown_frames(&h);
    assert_eq!(&shown[shown.len() - frames.len()..], &as_shown(&frames)[..]);
    assert!(shown.len() <= frames.len() + 1, "at most the frame of the block that ran while the meter was busy");
    assert!(has_text(&h, "gaps 0 (0 frames missing) · dropped 0"));
}

/// One performance through the production engine, with a parameter timeline.
fn performance(port: &LoopbackPort, relay: bool, mut each_block: impl FnMut()) -> Vec<u32> {
    let patch = presets::find("Alien Orchestra").unwrap().patch();
    let mut rig = Rig::new(&patch, 48_000.0, "drums");
    rig.relay = relay;
    let mut out = Vec::new();
    for block in 0..500u32 {
        let mut events = Vec::new();
        if block % 7 == 0 {
            events.push(TimedEvent::new(17, P::Erosion, (block % 100) as f64 / 100.0));
            events.push(TimedEvent::new(200, P::DriftBins, (block % 30) as f64 / 10.0 - 1.5));
        }
        if block == 150 {
            events.push(TimedEvent::new(0, P::WarpMode, 2.0));
        }
        rig.block(port, &events);
        each_block();
        let (l, r) = rig.output();
        out.extend(l.iter().chain(r.iter()).map(|v| v.to_bits()));
    }
    out
}

#[test]
fn the_audio_is_bit_identical_whatever_the_editor_does() {
    // No editor: the ring is never enabled.
    let closed = LoopbackPort::new(&Patch::default(), true);
    let reference = performance(&closed, true, || {});
    assert_eq!(closed.telemetry.as_ref().unwrap().dropped(), 0);
    assert!(closed.telemetry.as_ref().unwrap().pop().is_none(), "no editor: nothing is published");
    assert!(reference.iter().any(|b| f32::from_bits(*b) != 0.0), "the performance is not silence");
    // A real editor, open and drawing every block.
    let mut h = harness(Fixture::with_values(&presets::find("Alien Orchestra").unwrap().patch(), true));
    let port = h.state().port.clone();
    assert!(port.telemetry.as_ref().unwrap().is_enabled());
    let mut live = 0;
    let open = performance(&port, true, || {
        h.run_steps(1);
        live += usize::from(h.state().ui.frames_live() && h.state().ui.meter_live());
    });
    assert!(live > 400, "the editor really was showing the performance: {live} frames");
    assert_eq!(h.state().ui.history().len(), 250);
    assert_eq!(port.telemetry.as_ref().unwrap().dropped(), 0, "an editor that draws loses nothing");
    assert!(open == reference, "an open editor changes no sample");
    assert!(port.take_events().is_empty());
    // An editor that asked for frames and then never draws: the engine's ring fills, frames are dropped and counted.
    let stuck = LoopbackPort::new(&Patch::default(), true);
    stuck.telemetry.as_ref().unwrap().set_enabled(true);
    let full = performance(&stuck, false, || {});
    assert!(full == reference, "telemetry pressure changes no sample");
}

fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("mut-editor-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

#[test]
fn presets_save_load_and_never_overwrite_silently() {
    let dir = temp_dir("presets");
    let mut fx = Fixture::new(true);
    fx.ui.preset_dir = Some(dir.clone());
    let mut h = tall(fx);
    let port = h.state().port.clone();
    h.get_by_label("Save / Load").click();
    h.run();
    h.get_by_label("No saved presets yet");

    // Shape a sound, name it, save it.
    h.get_by_label("Mirror").click();
    h.run();
    type_value(&mut h, "Warp", "80 %");
    type_value(&mut h, "Pivot", "2000");
    let saved = values(&h);
    port.take_events();
    h.get_by_role_and_label(Role::TextInput, "Save as").click();
    h.run();
    h.get_by_role_and_label(Role::TextInput, "Save as").type_text("Glass Thing");
    h.run();
    h.get_by_label("Save").click();
    h.run();
    let file = dir.join("Glass Thing.mutationpreset");
    assert!(file.is_file(), "the preset file was written");
    assert_eq!(Preset::from_bytes(&std::fs::read(&file).unwrap()).unwrap(), Preset::new("Glass Thing", "", &saved).unwrap());
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no temporary file is left behind");
    assert!(port.take_events().is_empty() && loads(&h).is_empty(), "saving changes nothing in the plugin");
    h.get_by_role_and_label(Role::ComboBox, "Preset: Glass Thing");

    // Change the sound; saving under the same name asks first and changes nothing.
    h.get_by_label("Bend").click();
    h.run();
    h.get_by_role_and_label(Role::ComboBox, &format!("Preset: {}", ui::EDITED));
    h.get_by_label("Save").click();
    h.run();
    assert!(has_text(&h, "already exists"));
    assert_eq!(Preset::from_bytes(&std::fs::read(&file).unwrap()).unwrap().patch, saved, "the existing preset is untouched");
    // The listed preset loads back: one atomic patch, no gestures.
    port.take_events();
    h.get_by_label("Load Glass Thing").click();
    h.run();
    assert_eq!(loads(&h), vec![saved]);
    assert!(port.take_events().is_empty());
    assert_eq!(values(&h), saved);
    assert!(has_text(&h, "Loaded Glass Thing"));
    h.get_by_role_and_label(Role::ComboBox, "Preset: Glass Thing");
    // Saving again asks again; the explicit second click overwrites.
    h.get_by_label("Translate").click();
    h.run();
    h.get_by_label("Save").click();
    h.run();
    assert!(has_text(&h, "already exists"));
    h.get_by_label("Overwrite").click();
    h.run();
    assert_eq!(Preset::from_bytes(&std::fs::read(&file).unwrap()).unwrap().patch.get(P::WarpMode), 1.0);
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);

    // Loading a file by path; a broken file changes nothing and says why.
    let bad = dir.join("broken.mutationpreset");
    std::fs::write(&bad, b"{ not a preset").unwrap();
    // So does a state document under a preset's name, a preset with a value out of range,
    // one with an unknown key, and a file that does not exist.
    let state = dir.join("state.mutationpreset");
    std::fs::write(&state, state_to_bytes(&saved)).unwrap();
    let text = String::from_utf8(Preset::new("X", "", &saved).unwrap().to_bytes()).unwrap();
    let out_of_range = dir.join("range.mutationpreset");
    assert!(text.contains("\"pivot_hz\": 2000.0"), "{text}");
    std::fs::write(&out_of_range, text.replace("\"pivot_hz\": 2000.0", "\"pivot_hz\": 20000.0")).unwrap();
    let unknown = dir.join("unknown.mutationpreset");
    std::fs::write(&unknown, text.replace("\"pivot_hz\"", "\"pivot\"")).unwrap();
    let missing = dir.join("missing.mutationpreset");
    // While a drag is open, a valid file is not loaded either.
    for file in [&bad, &state, &out_of_range, &unknown, &missing] {
        let before = values(&h);
        h.state_mut().ui.status.clear();
        let field = h.get_by_role_and_label(Role::TextInput, "Load file");
        field.click();
        h.run();
        h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
        h.run();
        h.get_by_role_and_label(Role::TextInput, "Load file").type_text(file.to_str().unwrap());
        h.run();
        port.take_events();
        h.get_by_label("Load").click();
        h.run();
        assert_eq!(values(&h), before, "{}: a rejected file leaves the patch alone", file.display());
        assert!(port.take_events().is_empty() && loads(&h).is_empty());
        assert!(h.state().ui.status.contains(file.file_name().unwrap().to_str().unwrap()), "status: {}", h.state().ui.status);
        assert!(!h.state().ui.status.contains("Loaded"), "status: {}", h.state().ui.status);
        assert!(has_text(&h, file.file_name().unwrap().to_str().unwrap()), "the error is on screen");
    }
    // A valid file by path loads as one patch.
    let good = dir.join("elsewhere.mutationpreset");
    let other = presets::find("Entropic Trail").unwrap().patch();
    std::fs::write(&good, Preset::new("From Elsewhere", "kept apart", &other).unwrap().to_bytes()).unwrap();
    let field = h.get_by_role_and_label(Role::TextInput, "Load file");
    field.click();
    h.run();
    h.key_press_modifiers(egui::Modifiers::COMMAND, egui::Key::A);
    h.run();
    h.get_by_role_and_label(Role::TextInput, "Load file").type_text(good.to_str().unwrap());
    h.run();
    h.get_by_label("Load").click();
    h.run();
    assert_eq!(loads(&h), vec![other]);
    assert!(port.take_events().is_empty());
    assert!(has_text(&h, "Loaded From Elsewhere"));
    // The plugin refuses a patch: the file's values are not applied and not reported as loaded.
    port.refuse.store(true, Ordering::Relaxed);
    h.get_by_label("Load Glass Thing").click();
    h.run();
    assert_eq!(values(&h), other);
    assert!(has_text(&h, ui::LOAD_REFUSED));
    port.refuse.store(false, Ordering::Relaxed);

    // An empty name is refused before anything is written.
    let mut fx = Fixture::new(true);
    fx.ui.preset_dir = Some(dir.clone());
    let mut h = tall(fx);
    h.get_by_label("Save / Load").click();
    h.run();
    let files = std::fs::read_dir(&dir).unwrap().count();
    h.get_by_label("Save").click();
    h.run();
    assert!(has_text(&h, "give the preset a name"));
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), files);
    // Without a folder, saving says so.
    let mut h = tall(Fixture::new(true));
    h.get_by_label("Save / Load").click();
    h.run();
    h.get_by_label("No preset folder is available on this system");
    h.get_by_role_and_label(Role::TextInput, "Save as").click();
    h.run();
    h.get_by_role_and_label(Role::TextInput, "Save as").type_text("Nowhere");
    h.run();
    h.get_by_label("Save").click();
    h.run();
    assert!(has_text(&h, "no preset folder is available"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn every_gesture_stream_of_a_long_mixed_session_is_well_formed() {
    // Drags, wheel, keys, text, buttons, presets, host automation and restores, interleaved.
    let mut h = tall(Fixture::new(true));
    let port = h.state().port.clone();
    let ids = sliders();
    for round in 0..3usize {
        for (k, id) in ids.iter().enumerate() {
            let name = id.desc().name;
            match (round + k) % 5 {
                0 => {
                    let (from, to) = slider_points(&h, name, 0.3, 0.8);
                    drag(&mut h, from, to);
                }
                1 => {
                    let at = h.get_by_role_and_label(Role::Slider, name).rect().center();
                    wheel(&mut h, at, k % 2 == 0);
                }
                2 => {
                    h.get_by_role_and_label(Role::Slider, name).focus();
                    h.run();
                    h.key_press(egui::Key::ArrowRight);
                    h.run();
                }
                3 => type_value(&mut h, name, &id.desc().format_plain(id.desc().to_plain(0.6))),
                _ => {
                    port.host_sets(*id, id.desc().to_plain(0.4));
                    h.run();
                }
            }
            if k % 6 == 5 {
                h.get_by_label(WARP_MODE_NAMES[(round + k) % 3]).click();
                h.run();
            }
        }
        h.get_by_label(">").click();
        h.run();
        port.host_restores(&FACTORY[round + 3].patch());
        h.run();
    }
    let events = port.take_events();
    assert!(well_formed(&events), "{events:?}");
    assert!(begins(&events) > 30, "the session really edited: {} gestures", begins(&events));
    for e in &events {
        if let PortEvent::Set(id, v) = e {
            assert!(id.desc().accepts_exact(*v), "{id:?} was sent {v}");
        }
    }
    assert!(values(&h).is_canonical());
}
