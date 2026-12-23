//! MUT-10 (GUI): the VST3 editor view embedded in a real native parent
//! window (X11 on Linux, an `HWND` on Windows) through `IPlugView`. On Linux
//! the host `IPlugFrame` offers `IRunLoop`, as VST3 requires there.
//!
//! Needs a display. Without one the test reports NOT RUN and returns; with
//! `MUT_REQUIRE_DISPLAY` set it fails.
//!
//! The pointer part does not know the editor's layout: it finds a control
//! by pressing on a grid of points inside the editor until the host's
//! `IComponentHandler` is told that a gesture began and is still open.
//!
//! The component is created, connected to the controller and activated as
//! a host does it, so the editor runs with its telemetry link in place.
//! Ported from Attractor's `at10_vst3_gui` (ADR 0001).
#![allow(clippy::unnecessary_cast)] // binding integer types differ per platform
#![cfg(any(target_os = "linux", target_os = "windows"))]
#![allow(non_snake_case)]

use std::cell::RefCell;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use vst3::Steinberg::Linux::{IEventHandler, IRunLoop, IRunLoopTrait, ITimerHandler, ITimerHandlerTrait, TimerInterval};
use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::{Class, ComPtr, ComRef, ComWrapper, Interface};

#[path = "../../../test-support/host_window.rs"]
mod host_window;
use host_window::HostWindow;

/// Host frame: accepts resize requests and offers a run loop whose timers
/// the test fires by hand (as a host's UI loop would).
struct Frame {
    timers: RefCell<Vec<ComPtr<ITimerHandler>>>,
    log: Arc<Mutex<Vec<String>>>,
}

impl Class for Frame {
    type Interfaces = (IPlugFrame, IRunLoop);
}

impl IPlugFrameTrait for Frame {
    unsafe fn resizeView(&self, _view: *mut IPlugView, _newSize: *mut ViewRect) -> tresult {
        self.log.lock().unwrap().push("resizeView".into());
        kResultOk
    }
}

impl IRunLoopTrait for Frame {
    unsafe fn registerEventHandler(&self, _handler: *mut IEventHandler, _fd: i32) -> tresult {
        kNotImplemented
    }
    unsafe fn unregisterEventHandler(&self, _handler: *mut IEventHandler) -> tresult {
        kNotImplemented
    }
    unsafe fn registerTimer(&self, handler: *mut ITimerHandler, milliseconds: TimerInterval) -> tresult {
        // SAFETY: the plugin passes a valid handler; the host keeps a reference.
        let Some(h) = (unsafe { ComRef::from_raw(handler) }) else { return kInvalidArgument };
        self.timers.borrow_mut().push(h.to_com_ptr());
        self.log.lock().unwrap().push(format!("registerTimer {milliseconds}"));
        kResultOk
    }
    unsafe fn unregisterTimer(&self, handler: *mut ITimerHandler) -> tresult {
        let before = self.timers.borrow().len();
        self.timers.borrow_mut().retain(|t| t.as_ptr() != handler);
        self.log.lock().unwrap().push("unregisterTimer".into());
        if self.timers.borrow().len() < before {
            kResultOk
        } else {
            kResultFalse
        }
    }
}

struct Handler {
    log: Arc<Mutex<Vec<String>>>,
    /// The host's UI thread: the only thread a handler may be called on.
    ui: std::thread::ThreadId,
}

impl Handler {
    fn note(&self, what: String) {
        let off = if std::thread::current().id() == self.ui { "" } else { " OFF-THREAD" };
        self.log.lock().unwrap().push(format!("{what}{off}"));
    }
}

/// Real pointer and keyboard input (the XTEST extension).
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
    use x11rb::protocol::xproto::{ConnectionExt as _, InputFocus, KeyButMask};
    use x11rb::protocol::xtest::ConnectionExt as _;
    use x11rb::rust_connection::RustConnection;

    const KEY_PRESS: u8 = 2;
    const KEY_RELEASE: u8 = 3;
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

        /// The keycode that produces `keysym`, if the keyboard has one.
        fn keycode(&self, keysym: u32) -> Result<Option<u8>, String> {
            let setup = self.conn.setup();
            let (min, max) = (setup.min_keycode, setup.max_keycode);
            let map = self.conn.get_keyboard_mapping(min, max - min + 1).map_err(text)?.reply().map_err(text)?;
            let per = map.keysyms_per_keycode as usize;
            Ok(map.keysyms.chunks(per.max(1)).position(|syms| syms.first() == Some(&keysym)).map(|i| min + i as u8))
        }

        /// Types `keysyms` (press and release each) with the keyboard focus on
        /// `window`, then gives the focus back. Returns how many keys were sent.
        pub fn type_into(&self, window: u32, keysyms: &[u32]) -> Result<usize, String> {
            let before = self.conn.get_input_focus().map_err(text)?.reply().map_err(text)?;
            self.conn.set_input_focus(InputFocus::PARENT, window, x11rb::CURRENT_TIME).map_err(text)?.check().map_err(text)?;
            let mut sent = 0;
            for keysym in keysyms {
                if let Some(code) = self.keycode(*keysym)? {
                    self.fake(KEY_PRESS, code, 0, 0)?;
                    self.fake(KEY_RELEASE, code, 0, 0)?;
                    sent += 1;
                    std::thread::sleep(std::time::Duration::from_millis(30));
                }
            }
            let _ = self.conn.set_input_focus(before.revert_to, before.focus, x11rb::CURRENT_TIME).map(|c| c.check());
            Ok(sent)
        }
    }

    impl Drop for Input {
        fn drop(&mut self) {
            let _ = self.release();
            let _ = self.fake(MOTION, 0, self.home.0, self.home.1);
        }
    }
}

impl Class for Handler {
    type Interfaces = (IComponentHandler,);
}

impl IComponentHandlerTrait for Handler {
    unsafe fn beginEdit(&self, id: ParamID) -> tresult {
        self.note(format!("begin {id}"));
        kResultOk
    }
    unsafe fn performEdit(&self, id: ParamID, _valueNormalized: ParamValue) -> tresult {
        self.note(format!("perform {id}"));
        kResultOk
    }
    unsafe fn endEdit(&self, id: ParamID) -> tresult {
        self.note(format!("end {id}"));
        kResultOk
    }
    unsafe fn restartComponent(&self, _flags: int32) -> tresult {
        kResultOk
    }
}

fn library_path() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let path = exe.parent().unwrap().join(if cfg!(windows) { "mutation_vst3.dll" } else { "libmutation_vst3.so" });
    assert!(path.is_file(), "plugin module not found at {}", path.display());
    path
}

const WAIT: Duration = Duration::from_secs(8);
/// This platform's VST3 window type and the other platform's (refused).
#[cfg(target_os = "linux")]
const TYPES: (&std::ffi::CStr, &std::ffi::CStr) = (c"X11EmbedWindowID", c"HWND");
#[cfg(target_os = "windows")]
const TYPES: (&std::ffi::CStr, &std::ffi::CStr) = (c"HWND", c"X11EmbedWindowID");

const INITIAL: (i32, i32) = (mut_editor::INITIAL_SIZE.0 as i32, mut_editor::INITIAL_SIZE.1 as i32);
const MINIMUM: (i32, i32) = (mut_editor::MIN_SIZE.0 as i32, mut_editor::MIN_SIZE.1 as i32);
const MAXIMUM: (i32, i32) = (mut_editor::MAX_SIZE.0 as i32, mut_editor::MAX_SIZE.1 as i32);
const BIGGER: (u16, u16) = (1200, 800);

/// The host handler's calls, without the run-loop bookkeeping.
fn handler_calls(log: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
    log.lock().unwrap().iter().filter(|l| !l.contains("Timer") && !l.contains("resizeView")).cloned().collect()
}

/// `true` if `calls` are whole gestures: every `perform` inside a
/// `begin`/`end` pair of its parameter, no pair nested or left open, and
/// every call made on the host's UI thread.
fn well_formed(calls: &[String]) -> bool {
    let mut open: Option<&str> = None;
    for call in calls {
        if call.contains("OFF-THREAD") {
            return false;
        }
        let mut words = call.split(' ');
        let (what, id) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
        match (what, open) {
            ("begin", None) => open = Some(id),
            ("perform", Some(o)) if o == id => {}
            ("end", Some(o)) if o == id => open = None,
            _ => return false,
        }
    }
    open.is_none()
}

/// Moves the pointer to `at` of `window` and presses there once the spot
/// is free: the display is shared, so another client's window may cover it
/// for a moment, or someone may move the pointer between the move and the
/// press. Tries for up to five seconds; `Ok(false)` if the spot never was free.
#[cfg(target_os = "linux")]
fn press_at(input: &mut input::Input, window: u32, at: (i16, i16), host: &HostWindow, pump: &dyn Fn()) -> Result<bool, String> {
    for _ in 0..25 {
        input.move_to(window, at.0, at.1)?;
        // The editor draws a frame with the pointer there first.
        host.wait(Duration::from_millis(50), pump, |_| false);
        if input.press(window, at.0, at.1)? {
            return Ok(true);
        }
        host.wait(Duration::from_millis(150), pump, |_| false);
    }
    Ok(false)
}

/// The points the search presses, in order: a few vertical lines where a
/// control panel usually is (so a control is normally found within a few
/// presses), then every point of a 40 by 20 grid over the whole window.
#[cfg(target_os = "linux")]
fn candidates(size: (i32, i32)) -> Vec<(i16, i16)> {
    let rows = || (30..size.1 - 12).step_by(20);
    let mut points: Vec<(i16, i16)> = Vec::new();
    for twelfths in [8, 10, 6, 4, 2, 11] {
        points.extend(rows().map(|y| ((size.0 * twelfths / 12) as i16, y as i16)));
    }
    for y in rows() {
        points.extend((20..size.0 - 12).step_by(40).map(|x| (x as i16, y as i16)));
    }
    points
}

/// Finds a control of the editor that takes a drag, by pressing on points
/// of the editor's window until the host's handler has been told that a
/// gesture began and has not been told that it ended. Returns with the
/// button still held on that control, and the parameter ID it edits.
///
/// Controls that act on a click (a button, a preset) answer the press with
/// nothing, or with gestures that are already complete; those are let go.
/// A point that is covered or disturbed by another user of the display is
/// passed over, not an error: only finding no control at all is.
#[cfg(target_os = "linux")]
fn hold_a_control(
    window: u32,
    size: (i32, i32),
    log: &Arc<Mutex<Vec<String>>>,
    host: &HostWindow,
    pump: &dyn Fn(),
) -> Result<(input::Input, String, (i16, i16)), String> {
    let mut input = input::Input::open()?;
    let open_gesture = || -> Option<String> {
        let calls = handler_calls(log);
        let begins: Vec<&String> = calls.iter().filter(|l| l.starts_with("begin ")).collect();
        let last = begins.last()?.split(' ').nth(1)?.to_owned();
        (!calls.iter().any(|l| *l == format!("end {last}"))).then_some(last)
    };
    let started = std::time::Instant::now();
    let (mut presses, mut passed_over) = (0, 0);
    for at in candidates(size) {
        if started.elapsed() > Duration::from_secs(240) {
            break;
        }
        if !press_at(&mut input, window, at, host, pump)? {
            passed_over += 1;
            continue;
        }
        presses += 1;
        if host.wait(Duration::from_millis(220), pump, |_| open_gesture().is_some()) {
            let id = open_gesture().unwrap_or_default();
            println!("MUT-10 VST3 GUI: press {presses} at {at:?} holds the control of parameter {id} ({passed_over} points passed over)");
            return Ok((input, id, at));
        }
        input.release()?;
        // Whatever a click did there (a button, a preset load) is finished and forgotten before the next press.
        host.wait(Duration::from_millis(60), pump, |_| false);
        let calls = handler_calls(log);
        assert!(well_formed(&calls), "a click at {at:?} left a gesture open or called the host off its thread: {calls:?}");
        log.lock().unwrap().retain(|l| l.contains("Timer"));
    }
    Err(format!(
        "no control of the editor took a drag: {presses} presses in {:?}, {passed_over} points covered or disturbed by another user of the display",
        started.elapsed()
    ))
}

#[test]
fn view_embeds_resizes_and_tears_down_in_a_native_parent() {
    let dog = host_window::Watchdog::start("mut10_vst3_gui", Duration::from_secs(120));
    dog.stage("open the host window and load the plugin");
    // Anything the editor would write (user presets) goes to a scratch directory of this test.
    let scratch = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("mut10-vst3-gui-data");
    std::fs::create_dir_all(&scratch).unwrap();
    std::env::set_var("XDG_DATA_HOME", &scratch);
    std::env::set_var("APPDATA", &scratch);
    let Some(host) = HostWindow::open(INITIAL.0 as u16, INITIAL.1 as u16) else {
        println!("NOT RUN: no display available (set MUT_REQUIRE_DISPLAY to make this a failure)");
        return;
    };
    // SAFETY: loads this repository's own freshly built VST3 module and
    // calls its documented entry points.
    let (lib, factory) = unsafe {
        let lib = libloading::Library::new(library_path()).expect("module must load");
        #[cfg(target_os = "linux")]
        {
            let entry: libloading::Symbol<unsafe extern "system" fn(*mut c_void) -> bool> = lib.get(b"ModuleEntry\0").unwrap();
            assert!(entry(std::ptr::null_mut()));
        }
        #[cfg(target_os = "windows")]
        {
            let entry: libloading::Symbol<unsafe extern "system" fn() -> bool> = lib.get(b"InitDll\0").unwrap();
            assert!(entry());
        }
        let get: libloading::Symbol<unsafe extern "system" fn() -> *mut IPluginFactory> = lib.get(b"GetPluginFactory\0").unwrap();
        let factory = ComPtr::from_raw(get()).expect("factory");
        (lib, factory)
    };
    let mut obj: *mut c_void = std::ptr::null_mut();
    // SAFETY: valid IDs and out-pointer; on success `obj` is an owned reference.
    let controller = unsafe {
        let iid = std::ptr::from_ref(&IEditController::IID).cast();
        assert_eq!(factory.createInstance(mutation_vst3::CONTROLLER_CID.as_ptr(), iid, &mut obj), kResultOk);
        ComPtr::from_raw(obj as *mut IEditController).unwrap()
    };
    // The audio component of the same instance, connected and active (no audio is run here).
    let mut obj: *mut c_void = std::ptr::null_mut();
    // SAFETY: valid IDs and out-pointer; on success `obj` is an owned reference.
    let component = unsafe {
        let iid = std::ptr::from_ref(&IComponent::IID).cast();
        assert_eq!(factory.createInstance(mutation_vst3::PROCESSOR_CID.as_ptr(), iid, &mut obj), kResultOk);
        ComPtr::from_raw(obj as *mut IComponent).unwrap()
    };
    let processor = component.cast::<IAudioProcessor>().expect("IAudioProcessor");
    let points = (component.cast::<IConnectionPoint>().unwrap(), controller.cast::<IConnectionPoint>().unwrap());
    let log = Arc::new(Mutex::new(Vec::new()));
    let handler = ComWrapper::new(Handler { log: log.clone(), ui: std::thread::current().id() }).to_com_ptr::<IComponentHandler>().unwrap();
    let frame_obj = ComWrapper::new(Frame { timers: RefCell::new(Vec::new()), log: log.clone() });
    let frame = frame_obj.to_com_ptr::<IPlugFrame>().unwrap();
    // The host's UI loop: fire every registered timer.
    let pump = || {
        let timers: Vec<ComPtr<ITimerHandler>> = frame_obj.timers.borrow().clone();
        for t in timers {
            // SAFETY: valid timer handlers registered by the plugin.
            unsafe { t.onTimer() };
        }
    };

    // SAFETY: all calls follow the IPlugView contract with valid pointers.
    unsafe {
        assert_eq!(component.initialize(std::ptr::null_mut()), kResultOk);
        assert_eq!(controller.initialize(std::ptr::null_mut()), kResultOk);
        assert_eq!(points.0.connect(points.1.as_ptr()), kResultOk);
        assert_eq!(points.1.connect(points.0.as_ptr()), kResultOk);
        let mut setup = ProcessSetup {
            processMode: ProcessModes_::kRealtime as i32,
            symbolicSampleSize: SymbolicSampleSizes_::kSample32 as i32,
            maxSamplesPerBlock: 512,
            sampleRate: 48_000.0,
        };
        assert_eq!(processor.setupProcessing(&mut setup), kResultOk);
        assert_eq!(component.setActive(1), kResultOk);
        assert_eq!(controller.setComponentHandler(handler.as_ptr()), kResultOk);
        assert!(controller.createView(c"not-an-editor".as_ptr()).is_null(), "only the editor view exists");
        assert!(controller.createView(std::ptr::null()).is_null());

        for round in 0..3 {
            dog.stage(format!("round {round}: create the view and probe it"));
            let view = ComPtr::from_raw(controller.createView(c"editor".as_ptr())).expect("createView editor");
            assert_eq!(view.isPlatformTypeSupported(TYPES.0.as_ptr()), kResultTrue);
            assert_eq!(view.isPlatformTypeSupported(TYPES.1.as_ptr()), kResultFalse);
            assert_eq!(view.isPlatformTypeSupported(c"NSView".as_ptr()), kResultFalse);
            assert_eq!(view.isPlatformTypeSupported(std::ptr::null()), kResultFalse);
            assert_eq!(view.setFrame(frame.as_ptr()), kResultOk);
            let mut rect = ViewRect { left: 0, top: 0, right: 0, bottom: 0 };
            assert_eq!(view.getSize(&mut rect), kResultOk);
            assert_eq!((rect.right - rect.left, rect.bottom - rect.top), INITIAL, "initial size");
            assert_eq!(view.canResize(), kResultTrue);
            let mut small = ViewRect { left: 0, top: 0, right: 50, bottom: 50 };
            assert_eq!(view.checkSizeConstraint(&mut small), kResultOk);
            assert_eq!((small.right, small.bottom), MINIMUM, "minimum size");
            let mut huge = ViewRect { left: 10, top: 20, right: 30_000, bottom: 30_000 };
            assert_eq!(view.checkSizeConstraint(&mut huge), kResultOk);
            assert_eq!((huge.right - huge.left, huge.bottom - huge.top), MAXIMUM, "maximum size");
            assert_ne!(view.getSize(std::ptr::null_mut()), kResultOk);
            assert_ne!(view.onSize(std::ptr::null_mut()), kResultOk);

            // Wrong platform type or null parent: refused, nothing created.
            assert_ne!(view.attached(host.id() as *mut c_void, TYPES.1.as_ptr()), kResultOk);
            assert_ne!(view.attached(std::ptr::null_mut(), TYPES.0.as_ptr()), kResultOk);
            assert_eq!(host.child_count(), 0);
            #[cfg(target_os = "linux")]
            {
                // A handle that is not an X11 window ID (they have 32 bits) is refused as it is,
                // not cut down to the ID of some other window; nothing is registered for it.
                assert_ne!(view.attached(0x1_0000_0000usize as *mut c_void, TYPES.0.as_ptr()), kResultOk, "not an X11 window ID");
                assert_ne!(view.attached((0x1_0000_0000usize + host.id()) as *mut c_void, TYPES.0.as_ptr()), kResultOk);
                assert!(frame_obj.timers.borrow().is_empty(), "a refused attach registered a run-loop timer");
                assert_eq!(host.child_count(), 0);
            }
            // A view that could not open leaves the parameters to the host's own list.
            assert_eq!(controller.getParameterCount(), 19);
            assert_eq!(controller.setParamNormalized(116, 1.0), kResultOk);
            assert_eq!(controller.getParamNormalized(116), 1.0);

            dog.stage(format!("round {round}: attached (the child window and its OpenGL context are created here)"));
            assert_eq!(view.attached(host.id() as *mut c_void, TYPES.0.as_ptr()), kResultOk);
            dog.stage(format!("round {round}: wait for the child window"));
            if cfg!(target_os = "linux") {
                assert!(log.lock().unwrap().iter().any(|l| l == "registerTimer 30"), "the view did not use the host run loop");
            }
            assert_ne!(view.attached(host.id() as *mut c_void, TYPES.0.as_ptr()), kResultOk, "double attach must fail");
            let expected = Some((INITIAL.0 as u32, INITIAL.1 as u32));
            let appeared = host.wait(WAIT, &pump, |h| h.child_visible() && h.child_size() == expected);
            assert!(appeared, "round {round}: no visible {INITIAL:?} child in the host window (size {:?})", host.child_size());
            assert!(handler_calls(&log).is_empty(), "opening the editor is not an edit: {:?}", handler_calls(&log));
            dog.stage(format!("round {round}: pointer and keyboard input (Linux only)"));

            // Linux, first round: hold a control with real pointer input and
            // keep holding while the host removes the view. The gesture has
            // to be ended, exactly once, and every call to the host's handler
            // has to come from this (the UI) thread: the editor draws on a
            // thread of its own there, and VST3 forbids handler calls from it.
            #[cfg(target_os = "linux")]
            let held = if round == 0 {
                host.wait(Duration::from_millis(400), &pump, |_| false);
                match hold_a_control(host.child_id().expect("child window") as u32, INITIAL, &log, &host, &pump) {
                    Ok((mut input, id, at)) => {
                        // Drag: values arrive inside the gesture, which stays open.
                        let child = host.child_id().expect("child window") as u32;
                        for step in 1..=6i16 {
                            input.move_to(child, at.0 + 4 * step, at.1).expect("pointer motion");
                            host.wait(Duration::from_millis(40), &pump, |_| false);
                        }
                        // The editor draws on its own thread and may get to the motion late on a
                        // busy machine: wait for the first edit (bounded), not for a fixed time.
                        host.wait(Duration::from_secs(5), &pump, |_| handler_calls(&log).len() > 1);
                        host.wait(Duration::from_millis(200), &pump, |_| false);
                        let calls = handler_calls(&log);
                        assert_eq!(calls.iter().filter(|l| l.starts_with("begin ")).count(), 1, "one press is one gesture: {calls:?}");
                        assert_eq!(calls[0], format!("begin {id}"));
                        assert!(calls[1..].iter().all(|l| *l == format!("perform {id}")), "{calls:?}");
                        assert!(calls.len() > 1, "dragging the held control performed no edit: {calls:?}");
                        // Released and pressed again: a second whole gesture, then held for the removal below.
                        input.release().expect("release");
                        assert!(host.wait(Duration::from_secs(2), &pump, |_| handler_calls(&log).iter().any(|l| *l == format!("end {id}"))));
                        let calls = handler_calls(&log);
                        assert!(well_formed(&calls) && calls.iter().filter(|l| l.starts_with("end ")).count() == 1, "{calls:?}");
                        log.lock().unwrap().retain(|l| l.contains("Timer"));
                        assert!(press_at(&mut input, child, at, &host, &pump).expect("second press"), "the control's spot stayed covered");
                        let began =
                            host.wait(Duration::from_secs(2), &pump, |_| handler_calls(&log).iter().any(|l| l.starts_with("begin ")));
                        // Copied first: a guard alive while this panics would poison the mutex for the teardown.
                        let calls = handler_calls(&log);
                        assert!(began, "the second press at {at:?} started no gesture; host calls since the first one ended: {calls:?}");
                        Some(input)
                    }
                    Err(why) => {
                        // The log is copied first: a guard that is alive while this panics would poison the
                        // mutex, and the teardown (which logs) would then panic a second time and abort.
                        let calls = log.lock().unwrap().clone();
                        assert!(!host_window::display_required(), "holding a control failed: {why}; host calls: {calls:?}");
                        println!("NOT RUN: holding a control of the editor with the pointer: {why}");
                        log.lock().unwrap().retain(|l| l.contains("Timer"));
                        None
                    }
                }
            } else {
                None
            };
            // Linux, second round: keys typed into the editor. Whatever the
            // editor makes of them, the host sees only whole gestures, from
            // its own thread.
            #[cfg(target_os = "linux")]
            if round == 1 {
                const TAB: u32 = 0xFF09;
                const RIGHT: u32 = 0xFF53;
                const LEFT: u32 = 0xFF51;
                let typed = input::Input::open()
                    .and_then(|i| i.type_into(host.child_id().expect("child window") as u32, &[TAB, RIGHT, RIGHT, LEFT, TAB, RIGHT]));
                host.wait(Duration::from_millis(400), &pump, |_| false);
                let calls = handler_calls(&log);
                assert!(well_formed(&calls), "keys left a gesture open or reached the host off its thread: {calls:?}");
                match typed {
                    Ok(sent) => println!("MUT-10 VST3 GUI: {sent} keys typed into the editor; host calls: {calls:?}"),
                    Err(why) => {
                        assert!(!host_window::display_required(), "typing into the editor failed: {why}");
                        println!("NOT RUN: typing into the editor: {why}");
                    }
                }
                log.lock().unwrap().retain(|l| l.contains("Timer"));
            }

            dog.stage(format!("round {round}: resize"));
            host.resize(BIGGER.0, BIGGER.1);
            let mut bigger = ViewRect { left: 0, top: 0, right: BIGGER.0 as i32, bottom: BIGGER.1 as i32 };
            assert_eq!(view.onSize(&mut bigger), kResultOk);
            assert!(
                host.wait(WAIT, &pump, |h| h.child_size() == Some((BIGGER.0 as u32, BIGGER.1 as u32))),
                "round {round}: child did not follow onSize: {:?}",
                host.child_size()
            );
            assert_eq!(view.getSize(&mut rect), kResultOk);
            assert_eq!((rect.right, rect.bottom), (BIGGER.0 as i32, BIGGER.1 as i32));
            let mut empty = ViewRect { left: 0, top: 0, right: 0, bottom: 0 };
            assert_ne!(view.onSize(&mut empty), kResultOk, "an empty rectangle is not a size");

            host.wait(Duration::from_millis(300), &pump, |_| false);
            // A host window smaller than the view (a small screen, a host that does not grow): the
            // editor is clipped, keeps its size, and must not flood the host's message loop. Not in
            // the round that holds a control with the pointer.
            if round > 0 {
                dog.stage(format!("round {round}: host window smaller than the view"));
                let flood = host.clip_child_for(Duration::from_millis(600), (640, 400), BIGGER, &pump);
                assert!(
                    flood < host_window::CLIPPED_MESSAGES_PER_SECOND * 6 / 10,
                    "round {round}: the clipped editor made the host dispatch {flood} messages in 0.6 s"
                );
                assert_eq!(host.child_size(), Some((BIGGER.0 as u32, BIGGER.1 as u32)), "round {round}: clipping changed the view's size");
            }
            dog.stage(format!("round {round}: removed"));
            assert_eq!(view.removed(), kResultOk);
            dog.stage(format!("round {round}: after removed, wait for the child window to go"));
            if cfg!(target_os = "linux") {
                assert!(log.lock().unwrap().iter().any(|l| l == "unregisterTimer"), "the timer was not unregistered");
            }
            #[cfg(target_os = "linux")]
            if let Some(held) = held {
                drop(held);
                let calls = handler_calls(&log);
                let ends = calls.iter().filter(|l| l.starts_with("end ")).count();
                let begins = calls.iter().filter(|l| l.starts_with("begin ")).count();
                assert_eq!((begins, ends), (1, 1), "the gesture held while the view was removed must be ended once: {calls:?}");
                assert!(calls.last().unwrap().starts_with("end "), "{calls:?}");
                assert!(well_formed(&calls), "the host's handler was called from another thread, or out of order: {calls:?}");
                log.lock().unwrap().retain(|l| l.contains("Timer"));
            }
            assert!(frame_obj.timers.borrow().is_empty());
            assert!(host.wait(WAIT, &pump, |h| h.child_count() == 0), "round {round}: child window survived removed()");
            assert_eq!(view.removed(), kResultOk, "removing twice is harmless");
            // Attached again after removal: the same view object opens a new window.
            if round == 2 {
                dog.stage("round 2: attach again after removal, then remove");
                assert_eq!(view.attached(host.id() as *mut c_void, TYPES.0.as_ptr()), kResultOk, "attach after remove");
                assert!(host.wait(WAIT, &pump, |h| h.child_visible()), "the view did not come back");
                assert_eq!(view.removed(), kResultOk);
                assert!(host.wait(WAIT, &pump, |h| h.child_count() == 0));
            }
            dog.stage(format!("round {round}: release the view"));
            assert_eq!(view.setFrame(std::ptr::null_mut()), kResultOk);
            drop(view);
            host.resize(INITIAL.0 as u16, INITIAL.1 as u16);
            assert!(well_formed(&handler_calls(&log)), "{:?}", handler_calls(&log));
            log.lock().unwrap().clear();
            println!("MUT-10 VST3 GUI round {round}: attached, resized to {BIGGER:?}, removed");
        }

        // Releasing the view while attached closes the editor too, and a
        // timer the host had already queued may still fire afterwards.
        dog.stage("release while attached: create and attach");
        let view = ComPtr::from_raw(controller.createView(c"editor".as_ptr())).unwrap();
        assert_eq!(view.setFrame(frame.as_ptr()), kResultOk);
        assert_eq!(view.attached(host.id() as *mut c_void, TYPES.0.as_ptr()), kResultOk);
        assert!(host.wait(WAIT, &pump, |h| h.child_count() > 0));
        let pending: Vec<ComPtr<ITimerHandler>> = frame_obj.timers.borrow().clone();
        assert_eq!(pending.len(), usize::from(cfg!(target_os = "linux")), "one run-loop timer on Linux");
        dog.stage("release while attached: release the view");
        drop(view);
        dog.stage("release while attached: late timers, wait for the child window to go");
        assert!(frame_obj.timers.borrow().is_empty(), "the released view unregistered its timer");
        for timer in pending.iter() {
            timer.onTimer();
        }
        assert!(host.wait(WAIT, &pump, |h| h.child_count() == 0), "child window survived the release of the view");
        println!("MUT-10 VST3 GUI: view released while attached; child window removed; a late timer was harmless");
        dog.stage("terminate the controller");
        assert_eq!(component.setActive(0), kResultOk);
        points.0.disconnect(points.1.as_ptr());
        points.1.disconnect(points.0.as_ptr());
        assert_eq!(controller.terminate(), kResultOk);
        assert_eq!(component.terminate(), kResultOk);
        for timer in pending.iter() {
            timer.onTimer();
        }
        drop(pending);
        assert!(handler_calls(&log).is_empty(), "{:?}", handler_calls(&log));
    }
    dog.stage("release the controller and the factory, unload the library, close the host window");
    drop((points, processor, component));
    drop(controller);
    drop(factory);
    drop(lib);
}
