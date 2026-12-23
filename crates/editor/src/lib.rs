//! Mutation's shared native editor.
//!
//! One implementation serves both plugin formats. The editor never touches
//! audio-owned state: it reads parameter values and real telemetry through
//! a [`HostPort`] and sends every edit back through it as
//! `begin / set / end`, which each adapter turns into that format's standard
//! host automation gesture.
//!
//! The window is a child of the host-provided parent (Win32 `HWND`, or an
//! X11 window on Linux, which is also what XWayland exposes). No top-level
//! application event loop is started: on Windows the child is driven by the
//! host's message pump; on X11 `baseview` services the child window's own
//! connection.
//!
//! * [`ui`]: the editor itself ([`EditorUi`]): header, spectrograms, transfer
//!   view, operator sections in pipeline order, read-outs, preset files.
//! * [`spectrogram`]: the bounded history of the frames the audio thread
//!   published, with its gap columns, and the mapping to rows and colours.
//! * [`transfer`]: the frequency map of the current values, evaluated with
//!   `mut_core`'s own warp function and route weights.
//! * [`views`]: the painters. [`port`]: the [`HostPort`] contract.
//!   [`window`]: the embedded window. [`library`]: preset files.

pub mod library;
pub mod port;
pub mod spectrogram;
pub mod theme;
pub mod transfer;
pub mod ui;
pub mod views;
pub mod window;

pub use port::{HostPort, LoopbackPort, PortEvent};
pub use ui::EditorUi;
pub use window::{EditorWindow, HostHooks, ParentWindow};

/// Initial logical size of the editor (TDD section 9).
pub const INITIAL_SIZE: (u32, u32) = (1100, 700);
/// Smallest logical size the layout is designed for.
pub const MIN_SIZE: (u32, u32) = (780, 520);
/// Largest logical size offered to hosts.
pub const MAX_SIZE: (u32, u32) = (2200, 1400);

/// Clamps a requested logical size to the supported range.
pub fn clamp_size(width: u32, height: u32) -> (u32, u32) {
    (width.clamp(MIN_SIZE.0, MAX_SIZE.0), height.clamp(MIN_SIZE.1, MAX_SIZE.1))
}
