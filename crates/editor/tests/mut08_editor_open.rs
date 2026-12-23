//! MUT-08: an editor that cannot open must fail cleanly and leave the
//! process alive.
//!
//! Regression test for a crash found while the VST3 view was being tested:
//! opening the editor in an X11 parent that does not exist returned an error
//! and the process then died with SIGSEGV when the next thread exited,
//! because the failed creation had loaded the GL stack and unloaded it again
//! with its per-thread destructors still registered (`window.rs`,
//! `pin::Watch`). A host calls `attached` with whatever window it has; a
//! refusal must cost it nothing.

use mut_core::Patch;
use mut_editor::{EditorWindow, HostHooks, LoopbackPort, ParentWindow};
use std::sync::Arc;

fn port() -> Arc<LoopbackPort> {
    Arc::new(LoopbackPort::new(&Patch::default(), true))
}

#[test]
fn unsupported_parents_are_refused_without_touching_the_window_system() {
    assert!(EditorWindow::open(ParentWindow::X11(0), (1100, 700), true, None, port(), HostHooks::default()).is_err());
    assert!(EditorWindow::open(ParentWindow::Win32(0), (1100, 700), true, None, port(), HostHooks::default()).is_err());
    #[cfg(target_os = "linux")]
    assert!(EditorWindow::open(ParentWindow::Win32(0x1234), (1100, 700), true, None, port(), HostHooks::default()).is_err());
    #[cfg(target_os = "windows")]
    assert!(EditorWindow::open(ParentWindow::X11(0x1234), (1100, 700), true, None, port(), HostHooks::default()).is_err());
}

#[cfg(target_os = "linux")]
#[test]
fn a_failed_open_on_a_missing_x11_parent_leaves_the_process_alive() {
    if std::env::var_os("DISPLAY").map(|d| d.is_empty()).unwrap_or(true) {
        if std::env::var_os("MUT_REQUIRE_DISPLAY").is_some() {
            panic!("MUT_REQUIRE_DISPLAY is set but there is no display");
        }
        println!("NOT RUN: no display (a_failed_open_on_a_missing_x11_parent_leaves_the_process_alive)");
        return;
    }
    for round in 0..3 {
        // A window ID nothing on the server has.
        let result = EditorWindow::open(ParentWindow::X11(0x00ff_fff0 + round), (1100, 700), true, None, port(), HostHooks::default());
        assert!(result.is_err(), "round {round}: a window was opened in a parent that does not exist");
        drop(result);
        // The crash came when a thread exited after the failed open: let
        // several start and end, here and after a pause.
        for _ in 0..4 {
            std::thread::spawn(|| std::hint::black_box(1 + 1)).join().unwrap();
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
        std::thread::spawn(|| std::hint::black_box(2 + 2)).join().unwrap();
    }
}
