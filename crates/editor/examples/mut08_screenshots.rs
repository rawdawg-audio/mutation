//! MUT-08 evidence: screenshots of the real editor, embedded in a real X11
//! window, showing real telemetry.
//!
//! The pinned test crates cannot render egui to an image: that needs
//! `egui_kittest`'s `wgpu` and `snapshot` features, which pull in `wgpu` and
//! `image`. So this opens the production `EditorWindow` as a child of a
//! native window, feeds it from the production engine running a built-in
//! stimulus in real time, and asks the X server for the window's pixels with
//! ImageMagick's `import`. The checks on the way (a visible child of the
//! size asked for, no edit sent, no value changed, no frames asked for after
//! closing) end the program with a failure.
//!
//! It is an example and not a test target because it needs a display, an
//! OpenGL driver and `import`, and writes files: `cargo test` builds it and
//! does not run it.
//!
//! ```text
//! LIBGL_ALWAYS_SOFTWARE=1 cargo run -p mutation-editor --example mut08_screenshots -- docs/verification/screenshots
//! ```
//!
//! A second argument takes only the screenshots whose file name contains it.

#[cfg(not(target_os = "linux"))]
fn main() {
    println!("MUT-08 screenshots: NOT RUN (they are taken through X11, on Linux only)");
}

#[cfg(target_os = "linux")]
#[path = "../tests/common/mod.rs"]
mod common;
#[cfg(target_os = "linux")]
#[path = "../../../test-support/host_window.rs"]
mod host_window;

#[cfg(target_os = "linux")]
fn main() {
    linux::main();
}

#[cfg(target_os = "linux")]
mod linux {
    use crate::common::{Rig, BLOCK};
    use crate::host_window::Watchdog;
    use mut_core::presets;
    use mut_editor::{EditorWindow, HostHooks, LoopbackPort, ParentWindow};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::Ordering;
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{ConnectionExt, CreateWindowAux, MapState, WindowClass};
    use x11rb::rust_connection::RustConnection;

    /// The parent window the editor is embedded in: a plain X11 window at
    /// the top left corner of the screen that the window manager leaves
    /// alone (override-redirect), so that a 1560 x 1040 editor fits a
    /// 1920 x 1080 screen whole. `test-support/host_window.rs` opens its
    /// window at (40, 40) under the window manager, which puts the bottom of
    /// that size off screen, where the X server has no pixels to give.
    ///
    /// The desktop's real pointer may rest anywhere, and an editor under it
    /// shows the tooltip of whatever it is over. An input-only window of the
    /// same place and size, above the parent, takes the pointer instead: it
    /// draws nothing, and the picture is the editor alone.
    struct Parent {
        conn: RustConnection,
        window: u32,
        shield: u32,
        screen: (u16, u16),
    }

    impl Parent {
        fn open(width: u16, height: u16) -> Result<Parent, String> {
            let (conn, screen_num) = x11rb::connect(None).map_err(|e| format!("no X display: {e}"))?;
            let screen = &conn.setup().roots[screen_num];
            let size = (screen.width_in_pixels, screen.height_in_pixels);
            let window = conn.generate_id().map_err(|e| e.to_string())?;
            let aux = CreateWindowAux::new().background_pixel(screen.black_pixel).override_redirect(1);
            conn.create_window(
                x11rb::COPY_DEPTH_FROM_PARENT,
                window,
                screen.root,
                0,
                0,
                width,
                height,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &aux,
            )
            .map_err(|e| e.to_string())?;
            // Created after the parent, so above it in the stacking order.
            let shield = conn.generate_id().map_err(|e| e.to_string())?;
            conn.create_window(
                0,
                shield,
                screen.root,
                0,
                0,
                width,
                height,
                0,
                WindowClass::INPUT_ONLY,
                0,
                &CreateWindowAux::new().override_redirect(1),
            )
            .map_err(|e| e.to_string())?;
            conn.map_window(shield).map_err(|e| e.to_string())?;
            conn.map_window(window).map_err(|e| e.to_string())?;
            conn.flush().map_err(|e| e.to_string())?;
            Ok(Parent { conn, window, shield, screen: size })
        }

        fn child(&self) -> Option<u32> {
            self.conn.query_tree(self.window).ok()?.reply().ok()?.children.first().copied()
        }

        fn child_size(&self) -> Option<(u32, u32)> {
            let g = self.conn.get_geometry(self.child()?).ok()?.reply().ok()?;
            Some((g.width as u32, g.height as u32))
        }

        fn child_visible(&self) -> bool {
            let attributes = self.child().and_then(|c| self.conn.get_window_attributes(c).ok()?.reply().ok());
            attributes.is_some_and(|a| a.map_state == MapState::VIEWABLE)
        }

        /// Runs `pump` until `done` holds or the time is up.
        fn wait(&self, timeout: Duration, mut pump: impl FnMut(), done: impl Fn(&Parent) -> bool) -> bool {
            let start = Instant::now();
            loop {
                pump();
                if done(self) {
                    return true;
                }
                if start.elapsed() > timeout {
                    return false;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    impl Drop for Parent {
        fn drop(&mut self) {
            let _ = self.conn.destroy_window(self.shield);
            let _ = self.conn.destroy_window(self.window);
            let _ = self.conn.flush();
        }
    }

    /// What one screenshot shows.
    struct Shot {
        file: &'static str,
        /// Logical size.
        size: (u32, u32),
        scale: f64,
        preset: &'static str,
        source: &'static str,
        /// Frames to withhold from the editor after two seconds (a real gap).
        gap: usize,
        /// Stop the audio this long before the capture.
        stopped: Duration,
    }

    const fn shot(file: &'static str, size: (u32, u32), scale: f64, preset: &'static str, source: &'static str) -> Shot {
        Shot { file, size, scale, preset, source, gap: 0, stopped: Duration::ZERO }
    }

    /// Runs the engine in real time for `time`, publishing to the port.
    fn play(rig: &mut Rig, port: &LoopbackPort, host: &Parent, window: &EditorWindow, time: Duration, rate: f64) {
        let start = Instant::now();
        let mut done = 0usize;
        host.wait(
            time,
            || {
                window.host_main_thread_callback();
                let due = (start.elapsed().as_secs_f64() * rate) as usize;
                while done + BLOCK <= due {
                    rig.block(port, &[]);
                    done += BLOCK;
                }
            },
            |_| false,
        );
    }

    fn take(shot: &Shot, dir: &Path) -> Result<(), String> {
        let dog = Watchdog::start("mut08_screenshots", Duration::from_secs(60));
        let rate = 48_000.0;
        let physical = ((shot.size.0 as f64 * shot.scale) as u32, (shot.size.1 as f64 * shot.scale) as u32);
        dog.stage(format!("{}: parent window", shot.file));
        let host = Parent::open(physical.0 as u16, physical.1 as u16)?;
        let patch = presets::find(shot.preset).expect("a factory preset").patch();
        let port = Arc::new(LoopbackPort::new(&patch, true));
        port.sample_rate.store(rate as u32, Ordering::Relaxed);
        let mut rig = Rig::new(&patch, rate, shot.source);
        dog.stage(format!("{}: open the editor", shot.file));
        let window =
            EditorWindow::open(ParentWindow::X11(host.window), physical, true, Some(shot.scale), port.clone(), HostHooks::default())
                .map_err(|e| format!("the editor did not open: {e}"))?;
        assert!(
            host.wait(Duration::from_secs(10), || window.host_main_thread_callback(), |h| h.child_visible()),
            "no visible child window"
        );
        assert_eq!(host.child_size(), Some(physical));
        assert!((window.scale() - shot.scale).abs() < 1e-9, "the window is drawn at {} instead of {}", window.scale(), shot.scale);
        dog.stage(format!("{}: play", shot.file));
        play(&mut rig, &port, &host, &window, Duration::from_millis(2000), rate);
        rig.withhold = shot.gap;
        play(&mut rig, &port, &host, &window, Duration::from_millis(1700), rate);
        if !shot.stopped.is_zero() {
            // The audio thread stops: nothing is published any more.
            host.wait(shot.stopped, || window.host_main_thread_callback(), |_| false);
        }
        dog.stage(format!("{}: capture", shot.file));
        let path = dir.join(shot.file);
        let id = host.child().expect("the editor's window");
        let whole = physical.0 <= host.screen.0 as u32 && physical.1 <= host.screen.1 as u32;
        let status = std::process::Command::new("import").arg("-window").arg(format!("0x{id:x}")).arg(&path).status();
        println!(
            "MUT-08 screenshot {} ({}x{} logical at {:.0} %, preset {}, source {}{}): import {status:?}",
            path.display(),
            shot.size.0,
            shot.size.1,
            shot.scale * 100.0,
            shot.preset,
            shot.source,
            if whole { "" } else { ", CROPPED by the screen" }
        );
        assert!(status.is_ok_and(|s| s.success()), "ImageMagick `import` did not capture the window");
        assert!(port.take_events().is_empty(), "showing the editor sent no edit");
        assert!(port.loads.lock().unwrap().is_empty(), "and loaded no patch");
        assert_eq!(port.params.snapshot(), patch, "and changed no value");
        dog.stage(format!("{}: close", shot.file));
        window.close();
        assert!(!port.telemetry.as_ref().unwrap().is_enabled(), "a closed editor asks for no frames");
        Ok(())
    }

    pub fn main() {
        let Some(dir) = std::env::args_os().nth(1).map(PathBuf::from) else {
            eprintln!("usage: mut08_screenshots <directory> [part of a file name]");
            std::process::exit(2);
        };
        std::fs::create_dir_all(&dir).expect("the screenshot directory");
        let shots = [
            shot("editor-1100x700-alien-orchestra-chord.png", (1100, 700), 1.0, "Alien Orchestra", "chord"),
            shot("editor-780x520-hollow-signal-voice.png", (780, 520), 1.0, "Hollow Signal", "voice"),
            shot("editor-780x520-at-200-percent-shattered-glass-guitar.png", (780, 520), 2.0, "Shattered Glass", "guitar"),
            shot("editor-1100x700-at-150-percent-mirror-world-chirp.png", (1100, 700), 1.5, "Mirror World", "chirp"),
            Shot {
                gap: 12,
                stopped: Duration::from_millis(1600),
                ..shot("editor-1100x700-reference-drums-gap-then-audio-stopped.png", (1100, 700), 1.0, presets::REFERENCE, "drums")
            },
        ];
        let only = std::env::args().nth(2);
        for shot in shots.iter().filter(|s| only.as_deref().is_none_or(|o| s.file.contains(o))) {
            if let Err(e) = take(shot, &dir) {
                println!("MUT-08 screenshots: NOT RUN ({e})");
                std::process::exit(1);
            }
        }
    }
}
