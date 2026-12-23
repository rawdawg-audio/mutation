//! MUT-09 (GUI): the CLAP editor embedded in a real native parent window
//! (X11 on Linux, an `HWND` on Windows): API negotiation, create, parent,
//! show, resize, a parent smaller than the editor, hide, destroy, repeated
//! open/close, destroy with a main-thread callback still pending, teardown
//! with the editor open, and (Linux) a control held with real pointer input
//! while the host destroys the editor. Every host function CLAP reserves
//! for the main thread is checked for the thread it was called on.
//!
//! Needs a display (on Linux a real X server, XWayland or Xvfb). Without
//! one the test reports NOT RUN and returns; with `MUT_REQUIRE_DISPLAY` set
//! it fails.
#![allow(clippy::unnecessary_mut_passed)] // host extension wrappers differ in which calls take `&mut`
#![cfg(any(target_os = "linux", target_os = "windows"))]

use clack_extensions::gui::{GuiApiType, GuiConfiguration, GuiSize, HostGui, HostGuiImpl, PluginGui, Window};
use clack_extensions::params::{
    HostParams, HostParamsImplMainThread, HostParamsImplShared, ParamClearFlags, ParamRescanFlags, PluginParams,
};
use clack_extensions::state::{HostState, HostStateImpl};
use clack_extensions::timer::{HostTimer, HostTimerImpl, PluginTimer, TimerId};
use clack_host::events::io::EventBuffer;
use clack_host::events::spaces::CoreEventSpace;
use clack_host::prelude::*;
use clack_host::utils::ClapId;
use std::ffi::CString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::ThreadId;
use std::time::Duration;

#[path = "../../../test-support/host_window.rs"]
mod host_window;
use host_window::HostWindow;

/// The embedding API of this platform and the other platform's (which must
/// be refused).
#[cfg(target_os = "linux")]
const NATIVE: (GuiApiType<'static>, GuiApiType<'static>) = (GuiApiType::X11, GuiApiType::WIN32);
#[cfg(target_os = "windows")]
const NATIVE: (GuiApiType<'static>, GuiApiType<'static>) = (GuiApiType::WIN32, GuiApiType::X11);

fn parent_of(host: &HostWindow) -> Window<'static, '_> {
    #[cfg(target_os = "linux")]
    {
        Window::from_x11_handle(host.id() as _)
    }
    #[cfg(target_os = "windows")]
    {
        Window::from_generic_ptr(GuiApiType::WIN32, host.id() as *mut std::ffi::c_void)
    }
}

/// What the plugin asked of the host, and from which thread.
struct Log {
    main: ThreadId,
    callbacks: AtomicU32,
    flushes: AtomicU32,
    resize_requests: AtomicU32,
    rescans: AtomicU32,
    dirty: AtomicU32,
    next_timer: AtomicU32,
    /// Timers registered and not unregistered.
    timers: Mutex<Vec<u32>>,
    registered: AtomicU32,
    /// Host functions CLAP reserves for the main thread that were called from another one.
    off_thread: Mutex<Vec<&'static str>>,
    /// What the plugin reported in the flushes it asked for: `begin 116`, `value 116`, `end 116`.
    edits: Mutex<Vec<String>>,
}

impl Log {
    fn new() -> Log {
        Log {
            main: std::thread::current().id(),
            callbacks: AtomicU32::new(0),
            flushes: AtomicU32::new(0),
            resize_requests: AtomicU32::new(0),
            rescans: AtomicU32::new(0),
            dirty: AtomicU32::new(0),
            next_timer: AtomicU32::new(1),
            timers: Mutex::new(Vec::new()),
            registered: AtomicU32::new(0),
            off_thread: Mutex::new(Vec::new()),
            edits: Mutex::new(Vec::new()),
        }
    }

    fn main_only(&self, what: &'static str) {
        if std::thread::current().id() != self.main {
            self.off_thread.lock().unwrap().push(what);
        }
    }

    fn edits(&self) -> Vec<String> {
        self.edits.lock().unwrap().clone()
    }

    fn off_thread(&self) -> Vec<&'static str> {
        self.off_thread.lock().unwrap().clone()
    }
}

struct Shared(Arc<Log>);

impl<'a> SharedHandler<'a> for Shared {
    fn request_restart(&self) {}
    fn request_process(&self) {}
    // Thread-safe in CLAP: the editor's thread may call these three.
    fn request_callback(&self) {
        self.0.callbacks.fetch_add(1, Ordering::Relaxed);
    }
}

impl HostParamsImplShared for Shared {
    fn request_flush(&self) {
        self.0.flushes.fetch_add(1, Ordering::Relaxed);
    }
}

impl HostGuiImpl for Shared {
    fn resize_hints_changed(&self) {}
    fn request_resize(&self, _new_size: GuiSize) -> Result<(), HostError> {
        self.0.resize_requests.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
    fn request_show(&self) -> Result<(), HostError> {
        Ok(())
    }
    fn request_hide(&self) -> Result<(), HostError> {
        Ok(())
    }
    fn closed(&self, _was_destroyed: bool) {}
}

struct Main(Arc<Log>);

impl<'a> MainThreadHandler<'a> for Main {}

impl HostParamsImplMainThread for Main {
    fn rescan(&self, _flags: ParamRescanFlags) {
        self.0.main_only("params.rescan");
        self.0.rescans.fetch_add(1, Ordering::Relaxed);
    }
    fn clear(&self, _param_id: ClapId, _flags: ParamClearFlags) {
        self.0.main_only("params.clear");
    }
}

impl HostStateImpl for Main {
    fn mark_dirty(&self) {
        self.0.main_only("state.mark_dirty");
        self.0.dirty.fetch_add(1, Ordering::Relaxed);
    }
}

impl HostTimerImpl for Main {
    fn register_timer(&self, period_ms: u32) -> Result<TimerId, HostError> {
        self.0.main_only("timer.register_timer");
        assert!((10..=100).contains(&period_ms), "a service timer of {period_ms} ms");
        let id = self.0.next_timer.fetch_add(1, Ordering::Relaxed);
        self.0.timers.lock().unwrap().push(id);
        self.0.registered.fetch_add(1, Ordering::Relaxed);
        Ok(TimerId(id))
    }
    fn unregister_timer(&self, timer_id: TimerId) -> Result<(), HostError> {
        self.0.main_only("timer.unregister_timer");
        let mut timers = self.0.timers.lock().unwrap();
        let before = timers.len();
        timers.retain(|id| *id != timer_id.0);
        if timers.len() == before {
            return Err(HostError::Message("no such timer"));
        }
        Ok(())
    }
}

struct GuiHost;

impl HostHandlers for GuiHost {
    type Shared<'a> = Shared;
    type MainThread<'a> = Main;
    type AudioProcessor<'a> = ();

    fn declare_extensions(builder: &mut HostExtensions<Self>, _shared: &Self::Shared<'_>) {
        builder.register::<HostGui>().register::<HostParams>().register::<HostState>().register::<HostTimer>();
    }
}

fn library_path() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let path = exe.parent().unwrap().join(if cfg!(windows) { "mutation_clap.dll" } else { "libmutation_clap.so" });
    assert!(path.is_file(), "plugin library not found at {}", path.display());
    path
}

/// What a host does on its main thread between two looks at its windows:
/// the callback the plugin asked for, the timers it registered, and the
/// parameter flush it requested (the plugin is not active here, so the
/// flush runs on the main thread), whose output events are logged.
fn service(plugin: &mut PluginInstance<GuiHost>, log: &Log) {
    if log.callbacks.swap(0, Ordering::Relaxed) > 0 {
        plugin.call_on_main_thread_callback();
    }
    let timers = log.timers.lock().unwrap().clone();
    if !timers.is_empty() {
        let mut handle = plugin.plugin_handle();
        let ext = handle.get_extension::<PluginTimer>().expect("timer extension");
        for id in timers {
            ext.on_timer(&mut handle, TimerId(id));
        }
    }
    if log.flushes.swap(0, Ordering::Relaxed) > 0 {
        let mut handle = plugin.inactive_plugin_handle().expect("the plugin is not active in this test");
        let params = handle.get_extension::<PluginParams>().expect("params extension");
        let mut out = EventBuffer::new();
        params.flush(&mut handle, &InputEvents::empty(), &mut OutputEvents::from_buffer(&mut out));
        let mut edits = log.edits.lock().unwrap();
        for e in out.iter() {
            match e.as_core_event() {
                Some(CoreEventSpace::ParamGestureBegin(g)) => edits.push(format!("begin {}", g.param_id().unwrap().get())),
                Some(CoreEventSpace::ParamGestureEnd(g)) => edits.push(format!("end {}", g.param_id().unwrap().get())),
                Some(CoreEventSpace::ParamValue(v)) => edits.push(format!("value {}", v.param_id().unwrap().get())),
                other => panic!("the plugin sent an event it does not declare: {other:?}"),
            }
        }
    }
}

/// `true` if `edits` are whole gestures: every value inside a begin/end
/// pair of its parameter, no pair nested or left open.
fn well_formed(edits: &[String]) -> bool {
    let mut open: Option<&str> = None;
    for edit in edits {
        let mut words = edit.split(' ');
        let (what, id) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
        match (what, open) {
            ("begin", None) => open = Some(id),
            ("value", Some(o)) if o == id => {}
            ("end", Some(o)) if o == id => open = None,
            _ => return false,
        }
    }
    open.is_none()
}

/// Fake pointer input through the XTEST extension.
///
/// On a developer's desktop this is the desktop's own pointer. A button is
/// pressed only if this test's window is the one under the pointer (another
/// window may cover it, and the click must not land there), never while a
/// button is already down, and the pointer goes back where it was afterwards.
/// Every fake event waits for the server's answer: an event that is still
/// in the socket when the connection closes is lost, and a lost release
/// leaves the button down for every X client.
#[cfg(target_os = "linux")]
mod input {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{ConnectionExt as _, KeyButMask};
    use x11rb::protocol::xtest::ConnectionExt as _;
    use x11rb::rust_connection::RustConnection;

    const PRESS: u8 = 4;
    const RELEASE: u8 = 5;
    const MOTION: u8 = 6;

    /// A connection for fake input; releases the button and puts the pointer back when dropped.
    pub struct Input {
        conn: RustConnection,
        root: u32,
        home: (i16, i16),
        down: bool,
    }

    fn text<E: std::fmt::Display>(e: E) -> String {
        e.to_string()
    }

    impl Input {
        /// Opens a connection for fake input. The pointer is shared with
        /// whoever else uses this display: if a button is down, waits up to
        /// ten seconds for it to come up.
        pub fn open() -> Result<Input, String> {
            let (conn, screen) = x11rb::connect(None).map_err(text)?;
            let root = conn.setup().roots[screen].root;
            let buttons = u16::from(KeyButMask::BUTTON1 | KeyButMask::BUTTON2 | KeyButMask::BUTTON3);
            for _ in 0..100 {
                let now = conn.query_pointer(root).map_err(text)?.reply().map_err(text)?;
                if u16::from(now.mask) & buttons == 0 {
                    return Ok(Input { conn, root, home: (now.root_x, now.root_y), down: false });
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Err("a mouse button stayed down for ten seconds (someone is using the pointer)".into())
        }

        fn fake(&self, kind: u8, detail: u8, x: i16, y: i16) -> Result<(), String> {
            self.conn.xtest_fake_input(kind, detail, 0, self.root, x, y, 0).map_err(text)?.check().map_err(text)
        }

        /// The windows under the pointer, from the top-level one down to the deepest.
        fn under_pointer(&self) -> Result<Vec<u32>, String> {
            let mut chain = Vec::new();
            let mut at = self.root;
            loop {
                let reply = self.conn.query_pointer(at).map_err(text)?.reply().map_err(text)?;
                if reply.child == x11rb::NONE || chain.len() > 32 {
                    return Ok(chain);
                }
                chain.push(reply.child);
                at = reply.child;
            }
        }

        /// Moves the pointer to `(x, y)` of `window`, arriving from the left
        /// (a pointer that already rests on the spot produces no motion event).
        pub fn move_to(&self, window: u32, x: i16, y: i16) -> Result<(), String> {
            let at = self.conn.translate_coordinates(window, self.root, x, y).map_err(text)?.reply().map_err(text)?;
            self.fake(MOTION, 0, at.dst_x - 6, at.dst_y)?;
            self.fake(MOTION, 0, at.dst_x, at.dst_y)
        }

        /// Presses the left button at `(x, y)` of `window`, if the pointer is
        /// still exactly there (after [`move_to`](Self::move_to)), `window`
        /// is what it is over and no button is down. `Ok(false)`: not now
        /// (another window covers the spot, or someone else moved or is
        /// using the pointer); nothing was pressed.
        pub fn press(&mut self, window: u32, x: i16, y: i16) -> Result<bool, String> {
            let at = self.conn.translate_coordinates(window, self.root, x, y).map_err(text)?.reply().map_err(text)?;
            let now = self.conn.query_pointer(self.root).map_err(text)?.reply().map_err(text)?;
            let buttons = u16::from(KeyButMask::BUTTON1 | KeyButMask::BUTTON2 | KeyButMask::BUTTON3);
            if (now.root_x, now.root_y) != (at.dst_x, at.dst_y)
                || u16::from(now.mask) & buttons != 0
                || !self.under_pointer()?.contains(&window)
            {
                return Ok(false);
            }
            self.fake(PRESS, 1, 0, 0)?;
            self.down = true;
            Ok(true)
        }

        pub fn release(&mut self) -> Result<(), String> {
            if std::mem::take(&mut self.down) {
                self.fake(RELEASE, 1, 0, 0)?;
            }
            Ok(())
        }
    }

    impl Drop for Input {
        fn drop(&mut self) {
            let _ = self.release();
            let _ = self.fake(MOTION, 0, self.home.0, self.home.1);
        }
    }
}

/// Moves the pointer to `at` of `window` and presses there once the spot
/// is free: the display is shared, so another client's window may cover it
/// for a moment, or someone may move the pointer between the move and the
/// press. Tries for up to five seconds; `Ok(false)` if the spot never was free.
#[cfg(target_os = "linux")]
fn press_at(input: &mut input::Input, window: u32, at: (i16, i16), host: &HostWindow, pump: &mut dyn FnMut()) -> Result<bool, String> {
    for _ in 0..25 {
        input.move_to(window, at.0, at.1)?;
        // The editor draws a frame with the pointer there first.
        host.wait(Duration::from_millis(50), &mut *pump, |_| false);
        if input.press(window, at.0, at.1)? {
            return Ok(true);
        }
        host.wait(Duration::from_millis(150), &mut *pump, |_| false);
    }
    Ok(false)
}

/// The parameter of a gesture the host saw begin and not end.
#[cfg(target_os = "linux")]
fn open_gesture(log: &Log) -> Option<String> {
    let edits = log.edits();
    let begins: Vec<&String> = edits.iter().filter(|l| l.starts_with("begin ")).collect();
    let last = begins.last()?.split(' ').nth(1)?.to_owned();
    (!edits.iter().any(|l| *l == format!("end {last}"))).then_some(last)
}

/// The points the search presses, in order: a coarse grid over the whole
/// window first (a control is normally found within a few dozen presses,
/// wherever the layout puts its controls), then a fine one.
#[cfg(target_os = "linux")]
fn candidates(size: (i32, i32)) -> Vec<(i16, i16)> {
    let mut points: Vec<(i16, i16)> = Vec::new();
    for (start, step) in [((70, 55), (110, 70)), ((20, 30), (40, 20))] {
        for y in (start.1..size.1 - 12).step_by(step.1) {
            points.extend((start.0..size.0 - 12).step_by(step.0).map(|x| (x as i16, y as i16)));
        }
    }
    points
}

/// Finds a control of the editor that takes a drag, by pressing on points
/// of the editor's window (and moving a little, for controls that tell a
/// drag from a click by the movement) until the host has been told that a
/// gesture began and has not been told that it ended. Returns with the
/// button still held on that control, the parameter ID it edits and where
/// the pointer went down.
///
/// Controls that act on a click (a button, a preset) answer the press with
/// nothing, or with gestures that are already complete; those are let go.
/// A point that is covered or disturbed by another user of the display is
/// passed over, not an error: only finding no control at all is.
#[cfg(target_os = "linux")]
fn hold_a_control(
    window: u32,
    size: (i32, i32),
    log: &Log,
    host: &HostWindow,
    dog: &host_window::Watchdog,
    pump: &mut dyn FnMut(),
) -> Result<(input::Input, String, (i16, i16)), String> {
    let mut input = input::Input::open()?;
    let started = std::time::Instant::now();
    let (mut presses, mut passed_over) = (0, 0);
    for at in candidates(size) {
        if started.elapsed() > Duration::from_secs(150) {
            break;
        }
        dog.stage(format!("looking for a control: press {presses} at {at:?}"));
        if !press_at(&mut input, window, at, host, pump)? {
            passed_over += 1;
            continue;
        }
        presses += 1;
        let mut held = host.wait(Duration::from_millis(160), &mut *pump, |_| open_gesture(log).is_some());
        if !held {
            input.move_to(window, at.0 + 8, at.1 - 8)?;
            held = host.wait(Duration::from_millis(220), &mut *pump, |_| open_gesture(log).is_some());
        }
        if held {
            let id = open_gesture(log).unwrap_or_default();
            println!("MUT-09 CLAP GUI: press {presses} at {at:?} holds the control of parameter {id} ({passed_over} points passed over)");
            return Ok((input, id, at));
        }
        input.release()?;
        // Whatever a click did there (a button, a preset load) is finished and forgotten before the next press.
        host.wait(Duration::from_millis(80), &mut *pump, |_| false);
        let edits = log.edits();
        assert!(well_formed(&edits), "a click at {at:?} left a gesture open: {edits:?}");
        assert!(log.off_thread().is_empty(), "a click at {at:?} made the plugin call the host off its main thread: {:?}", log.off_thread());
        log.edits.lock().unwrap().clear();
    }
    Err(format!(
        "no control of the editor took a drag: {presses} presses in {:?}, {passed_over} points covered or disturbed by another user of the display",
        started.elapsed()
    ))
}

const WAIT: Duration = Duration::from_secs(8);
const INITIAL: (u32, u32) = mut_editor::INITIAL_SIZE;
const BIGGER: (u16, u16) = (1280, 800);

#[test]
fn editor_embeds_resizes_and_tears_down_in_a_native_parent() {
    let dog = host_window::Watchdog::start("mut09_clap_gui", Duration::from_secs(90));
    dog.stage("open the host window");
    // Clicks on the editor must never reach the user's own preset folder.
    let data = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("mut09_clap_gui_data");
    std::fs::create_dir_all(&data).expect("scratch data folder");
    #[cfg(target_os = "linux")]
    std::env::set_var("XDG_DATA_HOME", &data);
    assert_eq!((INITIAL, mut_editor::MIN_SIZE), ((1100, 700), (780, 520)));
    let Some(host) = HostWindow::open(INITIAL.0 as u16, INITIAL.1 as u16) else {
        println!("NOT RUN: no display available (set MUT_REQUIRE_DISPLAY to make this a failure)");
        return;
    };
    dog.stage("load the plugin library");
    // SAFETY: loads this repository's own freshly built CLAP library.
    let entry = unsafe { PluginEntry::load(library_path()) }.expect("clap_entry");
    let log = Arc::new(Log::new());
    let info = HostInfo::new("mut-gui-test", "mutation", "https://example.invalid", "0").unwrap();
    let id = CString::new(mut_core::CLAP_ID).unwrap();
    let (l1, l2) = (log.clone(), log.clone());
    let mut plugin = PluginInstance::<GuiHost>::new(move |_| Shared(l1), move |_| Main(l2), &entry, &id, &info).expect("create plugin");

    let gui = plugin.plugin_handle().get_extension::<PluginGui>().expect("gui extension");
    let native = GuiConfiguration { api_type: NATIVE.0, is_floating: false };
    {
        let mut h = plugin.plugin_handle();
        assert!(gui.is_api_supported(&mut h, native), "embedding in the platform's native window must be supported");
        assert!(!gui.is_api_supported(&mut h, GuiConfiguration { api_type: NATIVE.0, is_floating: true }), "floating is not offered");
        assert!(
            !gui.is_api_supported(&mut h, GuiConfiguration { api_type: GuiApiType::WAYLAND, is_floating: false }),
            "native Wayland embedding is not offered"
        );
        assert!(!gui.is_api_supported(&mut h, GuiConfiguration { api_type: NATIVE.1, is_floating: false }));
        assert_eq!(gui.get_preferred_api(&mut h).map(|c| (c.api_type, c.is_floating)), Some((NATIVE.0, false)));
        // Not created yet: nothing to size, parent or show.
        assert!(gui.get_size(&mut h).is_none());
        assert!(gui.show(&mut h).is_err());
        assert!(
            gui.create(&mut h, GuiConfiguration { api_type: NATIVE.0, is_floating: true }).is_err(),
            "a floating editor cannot be created"
        );
    }
    let initial = GuiSize { width: INITIAL.0, height: INITIAL.1 };
    let bigger = GuiSize { width: BIGGER.0 as u32, height: BIGGER.1 as u32 };

    for round in 0..3 {
        let mut h = plugin.plugin_handle();
        dog.stage(format!("round {round}: gui.create"));
        gui.create(&mut h, native).expect("gui.create");
        assert!(gui.create(&mut h, native).is_err(), "double create must fail");
        assert_eq!(log.timers.lock().unwrap().len(), 1, "one service timer while the editor exists");
        gui.set_scale(&mut h, 1.0).expect("set_scale");
        assert!(gui.set_scale(&mut h, 0.0).is_err() && gui.set_scale(&mut h, f64::NAN).is_err());
        assert_eq!(gui.get_size(&mut h), Some(initial), "initial size");
        assert!(gui.can_resize(&mut h));
        assert_eq!(gui.adjust_size(&mut h, GuiSize { width: 100, height: 100 }), Some(GuiSize { width: 780, height: 520 }), "minimum size");
        assert_eq!(gui.adjust_size(&mut h, bigger), Some(bigger));
        assert_eq!(
            gui.adjust_size(&mut h, GuiSize { width: 90_000, height: 90_000 }),
            Some(GuiSize { width: mut_editor::MAX_SIZE.0, height: mut_editor::MAX_SIZE.1 }),
            "maximum size"
        );
        dog.stage(format!("round {round}: gui.set_parent (the child window and its OpenGL context are created here)"));
        // SAFETY: the host window outlives the plugin's use of it (destroyed after gui.destroy).
        unsafe { gui.set_parent(&mut h, parent_of(&host)) }.expect("set_parent");
        // SAFETY: as above.
        assert!(unsafe { gui.set_parent(&mut h, parent_of(&host)) }.is_err(), "a second parent must be refused");
        dog.stage(format!("round {round}: gui.show"));
        gui.show(&mut h).expect("show");
        dog.stage(format!("round {round}: wait for the child window"));

        // A real child window appears inside the host window, visible, at the editor size.
        let appeared = host.wait(WAIT, || service(&mut plugin, &log), |hst| hst.child_visible() && hst.child_size() == Some(INITIAL));
        assert!(
            appeared,
            "round {round}: no visible {INITIAL:?} child in the host window (children {}, size {:?}, visible {})",
            host.child_count(),
            host.child_size(),
            host.child_visible()
        );
        assert_eq!(host.child_count(), 1, "exactly one child window");
        assert!(log.edits().is_empty(), "opening the editor is not an edit: {:?}", log.edits());

        // Optional evidence: MUT_EDITOR_SNAPSHOT=<file.png> saves what the X
        // server shows in the embedded editor (needs ImageMagick `import`).
        #[cfg(target_os = "linux")]
        if let (0, Some(path), Some(id)) = (round, std::env::var_os("MUT_EDITOR_SNAPSHOT"), host.child_id()) {
            host.wait(Duration::from_millis(1500), || service(&mut plugin, &log), |_| false);
            let status = std::process::Command::new("import").arg("-window").arg(format!("0x{id:x}")).arg(&path).status();
            println!("MUT-09 CLAP GUI: editor snapshot -> {:?} ({status:?})", path);
        }

        // Linux, first round: hold a control with real pointer input and keep
        // holding while the host destroys the editor. The host has to see the
        // gesture end, exactly once, and nothing that belongs to its main
        // thread may be called from the editor's (the editor draws on a
        // thread of its own there).
        #[cfg(target_os = "linux")]
        let held = if round == 0 {
            host.wait(Duration::from_millis(400), || service(&mut plugin, &log), |_| false);
            let child = host.child_id().expect("child window") as u32;
            let mut pump = || service(&mut plugin, &log);
            match hold_a_control(child, (INITIAL.0 as i32, INITIAL.1 as i32), &log, &host, &dog, &mut pump) {
                Ok((mut input, id, at)) => {
                    dog.stage("round 0: drag the held control, release, press again");
                    // Drag: values arrive inside the gesture, which stays open.
                    for step in 1..=6i16 {
                        input.move_to(child, at.0 + 5 * step, at.1 - 5 * step).expect("pointer motion");
                        host.wait(Duration::from_millis(40), &mut pump, |_| false);
                    }
                    // The editor draws on its own thread and may get to the motion late on a
                    // busy machine: wait for the first value (bounded), not for a fixed time.
                    host.wait(Duration::from_secs(5), &mut pump, |_| log.edits().len() > 1);
                    host.wait(Duration::from_millis(250), &mut pump, |_| false);
                    let edits = log.edits();
                    assert_eq!(edits.iter().filter(|l| l.starts_with("begin ")).count(), 1, "one press is one gesture: {edits:?}");
                    assert_eq!(edits[0], format!("begin {id}"));
                    assert!(edits[1..].iter().all(|l| *l == format!("value {id}")), "{edits:?}");
                    assert!(edits.len() > 1, "dragging the held control changed no value: {edits:?}");
                    // Released and pressed again: a second whole gesture, then held for the destroy below.
                    input.release().expect("release");
                    assert!(host.wait(Duration::from_secs(2), &mut pump, |_| log.edits().iter().any(|l| *l == format!("end {id}"))));
                    let edits = log.edits();
                    assert!(well_formed(&edits) && edits.iter().filter(|l| l.starts_with("end ")).count() == 1, "{edits:?}");
                    log.edits.lock().unwrap().clear();
                    assert!(press_at(&mut input, child, at, &host, &mut pump).expect("second press"), "the control's spot stayed covered");
                    if !host.wait(Duration::from_millis(300), &mut pump, |_| open_gesture(&log).is_some()) {
                        input.move_to(child, at.0 + 8, at.1 - 8).expect("pointer motion");
                    }
                    assert!(
                        host.wait(Duration::from_secs(2), &mut pump, |_| open_gesture(&log).is_some()),
                        "the second press started no gesture"
                    );
                    Some(input)
                }
                Err(why) => {
                    assert!(!host_window::display_required(), "holding a control failed: {why}; edits: {:?}", log.edits());
                    println!("NOT RUN: holding a control of the editor with the pointer: {why}");
                    log.edits.lock().unwrap().clear();
                    None
                }
            }
        } else {
            None
        };

        // Host-driven resize.
        dog.stage(format!("round {round}: resize"));
        host.resize(BIGGER.0, BIGGER.1);
        let mut h = plugin.plugin_handle();
        gui.set_size(&mut h, bigger).expect("set_size");
        assert!(gui.set_size(&mut h, GuiSize { width: 10, height: 10 }).is_err(), "a size below the minimum must be refused");
        assert!(
            host.wait(WAIT, || service(&mut plugin, &log), |hst| hst.child_size() == Some((bigger.width, bigger.height))),
            "round {round}: child did not follow the resize: {:?}",
            host.child_size()
        );
        let mut h = plugin.plugin_handle();
        assert_eq!(gui.get_size(&mut h), Some(bigger));

        // A host window smaller than the editor (a small screen, a host that does not grow): the
        // editor is clipped, keeps its size, and must not flood the host's message loop. Not in
        // the round that holds a control with the pointer.
        if round > 0 {
            dog.stage(format!("round {round}: host window smaller than the editor"));
            let flood = host.clip_child_for(Duration::from_millis(600), (640, 400), BIGGER, || service(&mut plugin, &log));
            assert!(
                flood < host_window::CLIPPED_MESSAGES_PER_SECOND * 6 / 10,
                "round {round}: the clipped editor made the host dispatch {flood} messages in 0.6 s"
            );
            assert_eq!(host.child_size(), Some((bigger.width, bigger.height)), "round {round}: clipping changed the editor's size");

            // Hide and show again.
            dog.stage(format!("round {round}: hide and show"));
            let mut h = plugin.plugin_handle();
            gui.hide(&mut h).expect("hide");
            assert!(
                host.wait(WAIT, || service(&mut plugin, &log), |hst| !hst.child_visible()),
                "round {round}: child still visible after hide"
            );
            let mut h = plugin.plugin_handle();
            gui.show(&mut h).expect("show again");
            assert!(host.wait(WAIT, || service(&mut plugin, &log), |hst| hst.child_visible()), "round {round}: child did not come back");
        }

        // Let it draw a few frames, then destroy: the child is gone.
        host.wait(Duration::from_millis(300), || service(&mut plugin, &log), |_| false);
        let mut h = plugin.plugin_handle();
        dog.stage(format!("round {round}: gui.destroy"));
        gui.destroy(&mut h);
        assert!(log.timers.lock().unwrap().is_empty(), "the service timer was not unregistered");
        dog.stage(format!("round {round}: wait for the child window to go"));
        assert!(
            host.wait(WAIT, || service(&mut plugin, &log), |hst| hst.child_count() == 0),
            "round {round}: child window survived gui.destroy"
        );
        #[cfg(target_os = "linux")]
        if let Some(held) = held {
            // The editor ended the held gesture when it was closed; the host learns it from the flush the plugin asks for.
            let ended =
                host.wait(Duration::from_secs(3), || service(&mut plugin, &log), |_| log.edits().iter().any(|l| l.starts_with("end ")));
            drop(held);
            host.wait(Duration::from_millis(200), || service(&mut plugin, &log), |_| false);
            let edits = log.edits();
            assert!(ended, "the gesture held while the editor was destroyed was never ended: {edits:?}");
            let (begins, ends) =
                (edits.iter().filter(|l| l.starts_with("begin ")).count(), edits.iter().filter(|l| l.starts_with("end ")).count());
            assert_eq!((begins, ends), (1, 1), "the gesture held while the editor was destroyed must be ended once: {edits:?}");
            assert!(edits.last().unwrap().starts_with("end ") && well_formed(&edits), "{edits:?}");
            println!("MUT-09 CLAP GUI: a control held during gui.destroy: {edits:?}");
            log.edits.lock().unwrap().clear();
        }
        assert!(
            log.off_thread().is_empty(),
            "round {round}: main-thread host functions called from another thread: {:?}",
            log.off_thread()
        );
        let mut h = plugin.plugin_handle();
        assert!(gui.show(&mut h).is_err() && gui.get_size(&mut h).is_none(), "destroyed: nothing to show or size");
        host.resize(INITIAL.0 as u16, INITIAL.1 as u16);
        let more = if round > 0 { ", clipped, hidden, shown" } else { "" };
        println!("MUT-09 CLAP GUI round {round}: embedded, resized to {BIGGER:?}{more}, destroyed");
        dog.stage(format!("after round {round}"));
    }

    // Destroy while a main-thread callback the window asked for is still pending: the host
    // delivers it after the editor is gone, and nothing is left for it to touch.
    let mut pending = false;
    for round in 0..5 {
        dog.stage(format!("unserviced round {round}: create, parent, show"));
        let mut h = plugin.plugin_handle();
        gui.create(&mut h, native).unwrap();
        // SAFETY: as above.
        unsafe { gui.set_parent(&mut h, parent_of(&host)) }.unwrap();
        gui.show(&mut h).unwrap();
        // Wait for the child, then a little longer, without servicing any callback request.
        assert!(host.wait(WAIT, || {}, |hst| hst.child_count() > 0), "no child window");
        host.wait(Duration::from_millis(200), || {}, |_| false);
        pending |= log.callbacks.load(Ordering::Relaxed) > 0;
        dog.stage(format!("unserviced round {round}: gui.destroy"));
        let mut h = plugin.plugin_handle();
        gui.destroy(&mut h);
        dog.stage(format!("unserviced round {round}: late callback and wait for the child window to go"));
        // Whether or not the window had asked, the host now delivers a main-thread callback
        // for an editor that no longer exists (a late one is always possible).
        log.callbacks.store(0, Ordering::Relaxed);
        plugin.call_on_main_thread_callback();
        assert!(host.wait(WAIT, || service(&mut plugin, &log), |hst| hst.child_count() == 0), "child window survived gui.destroy");
    }
    println!(
        "MUT-09 CLAP GUI: destroyed five times without servicing callbacks, then a late callback each time (the window had a request pending at a destroy: {pending}); harmless"
    );

    // Teardown with the editor still open: destroying the plugin closes it.
    dog.stage("teardown: create, parent, show");
    let mut h = plugin.plugin_handle();
    gui.create(&mut h, native).unwrap();
    // SAFETY: as above.
    unsafe { gui.set_parent(&mut h, parent_of(&host)) }.unwrap();
    gui.show(&mut h).unwrap();
    assert!(host.wait(WAIT, || service(&mut plugin, &log), |hst| hst.child_count() > 0));
    assert_eq!(log.registered.load(Ordering::Relaxed), 9, "one timer per created editor");
    dog.stage("teardown: destroy the plugin with the editor open");
    drop(plugin);
    dog.stage("teardown: wait for the child window to go");
    assert!(host.wait(WAIT, || {}, |hst| hst.child_count() == 0), "child window survived plugin destruction");
    assert!(log.timers.lock().unwrap().is_empty(), "destroying the plugin unregistered its timer");
    assert!(log.off_thread().is_empty(), "main-thread host functions called from another thread: {:?}", log.off_thread());
    assert!(well_formed(&log.edits()), "{:?}", log.edits());
    println!(
        "MUT-09 CLAP GUI: plugin destroyed with the editor open; child window removed; {} resize requests, {} rescans, {} dirty marks from the editor's own controls",
        log.resize_requests.load(Ordering::Relaxed),
        log.rescans.load(Ordering::Relaxed),
        log.dirty.load(Ordering::Relaxed)
    );
    dog.stage("unload the plugin library and close the host window");
}
