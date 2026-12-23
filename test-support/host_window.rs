//! A minimal native "host window" for editor embedding tests: a visible
//! top-level window (X11 on Linux, Win32 on Windows) plus the queries needed
//! to observe the plugin's child window inside it.
#![allow(dead_code)]

use std::time::{Duration, Instant};

/// `true` when the environment demands a display (CI): a missing display is
/// then a failure instead of a skip.
pub fn display_required() -> bool {
    std::env::var_os("MUT_REQUIRE_DISPLAY").is_some()
}

#[cfg(target_os = "linux")]
mod imp {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{ConfigureWindowAux, ConnectionExt, CreateWindowAux, EventMask, MapState, WindowClass};
    use x11rb::rust_connection::RustConnection;

    pub struct HostWindow {
        conn: RustConnection,
        window: u32,
    }

    impl HostWindow {
        pub fn open(width: u16, height: u16) -> Option<HostWindow> {
            let (conn, screen_num) = match x11rb::connect(None) {
                Ok(c) => c,
                Err(e) => {
                    assert!(!super::display_required(), "MUT_REQUIRE_DISPLAY is set but no X display is available: {e}");
                    return None;
                }
            };
            let screen = &conn.setup().roots[screen_num];
            let window = conn.generate_id().ok()?;
            let aux = CreateWindowAux::new()
                .background_pixel(screen.black_pixel)
                .event_mask(EventMask::STRUCTURE_NOTIFY | EventMask::SUBSTRUCTURE_NOTIFY);
            conn.create_window(
                x11rb::COPY_DEPTH_FROM_PARENT,
                window,
                screen.root,
                40,
                40,
                width,
                height,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &aux,
            )
            .ok()?;
            conn.map_window(window).ok()?;
            conn.flush().ok()?;
            Some(HostWindow { conn, window })
        }

        /// Native handle: the X11 window ID.
        pub fn id(&self) -> usize {
            self.window as usize
        }

        fn children(&self) -> Vec<u32> {
            self.conn.query_tree(self.window).ok().and_then(|c| c.reply().ok()).map(|r| r.children).unwrap_or_default()
        }

        pub fn child_count(&self) -> usize {
            self.children().len()
        }

        /// X11 ID of the first child (for screenshots).
        pub fn child_id(&self) -> Option<usize> {
            self.children().first().map(|c| *c as usize)
        }

        pub fn child_size(&self) -> Option<(u32, u32)> {
            let child = *self.children().first()?;
            let g = self.conn.get_geometry(child).ok()?.reply().ok()?;
            Some((g.width as u32, g.height as u32))
        }

        pub fn child_visible(&self) -> bool {
            let Some(child) = self.children().first().copied() else { return false };
            self.conn
                .get_window_attributes(child)
                .ok()
                .and_then(|c| c.reply().ok())
                .map(|a| a.map_state == MapState::VIEWABLE)
                .unwrap_or(false)
        }

        pub fn resize(&self, width: u16, height: u16) {
            let _ = self.conn.configure_window(self.window, &ConfigureWindowAux::new().width(width as u32).height(height as u32));
            let _ = self.conn.flush();
        }

        pub fn pump_os(&self) {
            let _ = self.conn.flush();
        }

        /// Messages the host's loop has dispatched: none on X11, where the
        /// editor has its own connection and nothing arrives through the host.
        pub fn messages_dispatched(&self) -> u64 {
            0
        }
    }

    impl Drop for HostWindow {
        fn drop(&mut self) {
            let _ = self.conn.destroy_window(self.window);
            let _ = self.conn.flush();
        }
    }
}

#[cfg(target_os = "windows")]
mod imp {
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetWindow, IsWindowVisible, PeekMessageW,
        RegisterClassW, SetWindowPos, ShowWindow, TranslateMessage, GW_CHILD, GW_HWNDNEXT, MSG, PM_REMOVE, SWP_NOACTIVATE, SWP_NOMOVE,
        SWP_NOZORDER, SW_SHOWNOACTIVATE, WNDCLASSW, WS_CLIPCHILDREN, WS_OVERLAPPEDWINDOW,
    };

    pub struct HostWindow {
        hwnd: HWND,
        dispatched: std::cell::Cell<u64>,
    }

    /// Most messages one call of `pump_os` dispatches. A window that asks to
    /// be painted without pause would otherwise keep the loop from ever
    /// returning, and a wait from ever timing out.
    const PUMP_LIMIT: u32 = 2_000;

    unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        // SAFETY: forwarding the unchanged arguments of a window procedure.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    impl HostWindow {
        pub fn open(width: u16, height: u16) -> Option<HostWindow> {
            let class = wide("MutationTestHost");
            let title = wide("Mutation embedding test");
            // SAFETY: standard window class registration and window creation
            // with valid, NUL-terminated strings that outlive the calls.
            let hwnd = unsafe {
                let instance = GetModuleHandleW(std::ptr::null());
                let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: instance, lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
                RegisterClassW(&wc); // fails harmlessly if already registered
                let hwnd = CreateWindowExW(
                    0,
                    class.as_ptr(),
                    title.as_ptr(),
                    WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                    60,
                    60,
                    width as i32 + 16,
                    height as i32 + 39,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    instance,
                    std::ptr::null(),
                );
                if hwnd.is_null() {
                    assert!(!super::display_required(), "MUT_REQUIRE_DISPLAY is set but no window could be created");
                    return None;
                }
                ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                hwnd
            };
            Some(HostWindow { hwnd, dispatched: std::cell::Cell::new(0) })
        }

        /// Native handle: the `HWND`.
        pub fn id(&self) -> usize {
            self.hwnd as usize
        }

        fn first_child(&self) -> HWND {
            // SAFETY: `hwnd` is a live window owned by this object.
            unsafe { GetWindow(self.hwnd, GW_CHILD) }
        }

        pub fn child_count(&self) -> usize {
            let mut n = 0;
            let mut c = self.first_child();
            while !c.is_null() {
                n += 1;
                // SAFETY: `c` is a live child window handle just returned by the system.
                c = unsafe { GetWindow(c, GW_HWNDNEXT) };
            }
            n
        }

        pub fn child_size(&self) -> Option<(u32, u32)> {
            let c = self.first_child();
            if c.is_null() {
                return None;
            }
            let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
            // SAFETY: valid window handle and a valid out-pointer.
            if unsafe { GetClientRect(c, &mut r) } == 0 {
                return None;
            }
            Some(((r.right - r.left) as u32, (r.bottom - r.top) as u32))
        }

        pub fn child_visible(&self) -> bool {
            let c = self.first_child();
            // SAFETY: valid window handle.
            !c.is_null() && unsafe { IsWindowVisible(c) } != 0
        }

        pub fn resize(&self, width: u16, height: u16) {
            // SAFETY: valid window handle; no pointers involved.
            unsafe {
                SetWindowPos(
                    self.hwnd,
                    std::ptr::null_mut(),
                    0,
                    0,
                    width as i32 + 16,
                    height as i32 + 39,
                    SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                )
            };
        }

        /// The host's message loop: the embedded editor is driven by it.
        /// Returns when the queue is empty or after `PUMP_LIMIT` messages.
        pub fn pump_os(&self) {
            // SAFETY: standard message pump on the thread that owns the windows.
            unsafe {
                let mut msg: MSG = std::mem::zeroed();
                let mut n = 0;
                while n < PUMP_LIMIT && PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                    n += 1;
                }
                self.dispatched.set(self.dispatched.get() + u64::from(n));
            }
        }

        /// Messages the host's loop has dispatched so far.
        pub fn messages_dispatched(&self) -> u64 {
            self.dispatched.get()
        }

        pub fn as_ptr(&self) -> *mut c_void {
            self.hwnd
        }
    }

    impl Drop for HostWindow {
        fn drop(&mut self) {
            // SAFETY: destroying the window this object created.
            unsafe { DestroyWindow(self.hwnd) };
        }
    }
}

pub use imp::HostWindow;

impl HostWindow {
    /// Runs `pump` (the host's servicing of the plugin) and the OS message
    /// handling until `done` holds or the timeout expires.
    pub fn wait(&self, timeout: Duration, mut pump: impl FnMut(), done: impl Fn(&HostWindow) -> bool) -> bool {
        let start = Instant::now();
        loop {
            pump();
            self.pump_os();
            if done(self) {
                return true;
            }
            if start.elapsed() > timeout {
                return false;
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    /// Makes the host window smaller than the editor inside it for `time`,
    /// as a host does that cannot or will not give the editor the room it
    /// asked for, runs the host's loop meanwhile, and returns how many
    /// messages the loop had to dispatch. The size is restored afterwards.
    ///
    /// On Windows an editor that leaves part of its window invalid is asked
    /// to paint without pause while it is clipped (hundreds of thousands of
    /// messages a second, and no timer message, so it never draws again);
    /// an editor that behaves gets its timer and paint messages, a few
    /// hundred a second at most.
    pub fn clip_child_for(&self, time: Duration, small: (u16, u16), restore: (u16, u16), pump: impl FnMut()) -> u64 {
        self.resize(small.0, small.1);
        let before = self.messages_dispatched();
        self.wait(time, pump, |_| false);
        let dispatched = self.messages_dispatched() - before;
        self.resize(restore.0, restore.1);
        dispatched
    }
}

/// Most messages the host's loop may dispatch in [`HostWindow::clip_child_for`]
/// per second of clipping before the editor counts as flooding it.
pub const CLIPPED_MESSAGES_PER_SECOND: u64 = 3_000;

/// Fails the test process if a test stops making progress.
///
/// The embedding tests call into windowing and OpenGL code that can block
/// inside the operating system (it did, for a whole CI job, on a GitHub
/// Windows runner with software OpenGL). Every wait of the tests themselves
/// is bounded; this bounds the calls in between. When no stage was entered
/// for `limit`, the process writes the stages it went through and the one
/// it is stuck in to the real standard error (the test harness captures the
/// print macros, and a process that exits never shows what was captured),
/// on Windows asks the system debugger for the stacks of every thread when
/// one is installed, and exits with a failure instead of holding the job
/// until its timeout.
pub struct Watchdog {
    stages: std::sync::Arc<std::sync::Mutex<Vec<(String, std::time::Instant)>>>,
    done: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Watchdog {
    pub fn start(test: &'static str, limit: Duration) -> Watchdog {
        let stages = std::sync::Arc::new(std::sync::Mutex::new(vec![("start".to_owned(), std::time::Instant::now())]));
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (s, d) = (stages.clone(), done.clone());
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_millis(250));
            if d.load(std::sync::atomic::Ordering::Relaxed) {
                return;
            }
            let history = s.lock().map(|g| g.clone()).unwrap_or_else(|e| e.into_inner().clone());
            let (current, since) = history.last().expect("never empty");
            if since.elapsed() > limit {
                use std::io::Write;
                let mut err = std::io::stderr();
                let began = history[0].1;
                let _ = writeln!(err, "\nWATCHDOG: {test} has been in stage `{current}` for more than {limit:?}: a call did not return.");
                for (name, at) in &history {
                    let _ = writeln!(err, "WATCHDOG:   {:8.3} s  {name}", at.duration_since(began).as_secs_f64());
                }
                let _ = err.flush();
                thread_stacks();
                std::process::exit(101);
            }
        });
        Watchdog { stages, done }
    }

    /// Names what the test is about to do and restarts the clock.
    pub fn stage(&self, name: impl Into<String>) {
        if let Ok(mut g) = self.stages.lock() {
            g.push((name.into(), std::time::Instant::now()));
        }
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        self.done.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Best effort, Windows only: the stacks of every thread of this process,
/// printed by the Windows SDK's console debugger attached without
/// interfering (`-pv`). Nothing is printed but a note when the debugger is
/// not installed; it gets a minute and is then killed.
fn thread_stacks() {
    #[cfg(target_os = "windows")]
    {
        use std::io::Write;
        let candidates =
            [r"C:\Program Files (x86)\Windows Kits\10\Debuggers\x64\cdb.exe", r"C:\Program Files\Windows Kits\10\Debuggers\x64\cdb.exe"];
        let mut err = std::io::stderr();
        let Some(cdb) = candidates.iter().find(|p| std::path::Path::new(p).is_file()) else {
            let _ = writeln!(err, "WATCHDOG: no console debugger (cdb.exe) installed; thread stacks not available");
            return;
        };
        let _ = writeln!(err, "WATCHDOG: thread stacks from {cdb}:");
        let _ = err.flush();
        let pid = std::process::id().to_string();
        let spawned = std::process::Command::new(cdb)
            .args(["-pv", "-p", &pid, "-lines", "-c", "~*kn 40;qd"])
            .stdin(std::process::Stdio::null())
            .spawn();
        match spawned {
            Ok(mut child) => {
                let until = std::time::Instant::now() + Duration::from_secs(60);
                while matches!(child.try_wait(), Ok(None)) {
                    if std::time::Instant::now() > until {
                        let _ = child.kill();
                        let _ = writeln!(err, "WATCHDOG: the debugger did not finish in a minute and was stopped");
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
            Err(e) => {
                let _ = writeln!(err, "WATCHDOG: the debugger could not be started: {e}");
            }
        }
    }
}
