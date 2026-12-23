//! Small helpers for the VST3 C ABI: fixed-size strings, host streams and a
//! non-blocking cell for audio-thread state.

use std::cell::UnsafeCell;
use std::ffi::c_char;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicBool, Ordering};
use vst3::ComRef;
use vst3::Steinberg::Vst::TChar;
use vst3::Steinberg::{kResultOk, IBStream, IBStreamTrait};

/// Copies `src` into a fixed C string buffer, always NUL-terminated.
pub fn copy_cstring(src: &str, dst: &mut [c_char]) {
    let Some(room) = dst.len().checked_sub(1) else { return };
    let bytes = src.as_bytes();
    let n = bytes.len().min(room);
    for (d, s) in dst.iter_mut().zip(bytes[..n].iter()) {
        *d = *s as c_char;
    }
    dst[n] = 0;
}

/// Copies `src` into a fixed UTF-16 buffer, always NUL-terminated.
pub fn copy_wstring(src: &str, dst: &mut [TChar]) {
    let Some(room) = dst.len().checked_sub(1) else { return };
    let mut n = 0;
    for unit in src.encode_utf16().take(room) {
        dst[n] = unit;
        n += 1;
    }
    dst[n] = 0;
}

/// Reads a NUL-terminated UTF-16 string of at most `max` units.
///
/// # Safety
/// `ptr` must be null or point to a NUL-terminated UTF-16 string.
pub unsafe fn read_wstring(ptr: *const TChar, max: usize) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    let mut units = Vec::new();
    for i in 0..max {
        // SAFETY: the caller guarantees a NUL-terminated string; reading
        // stops at the terminator or at `max`.
        let u = unsafe { *ptr.add(i) };
        if u == 0 {
            return String::from_utf16(&units).ok();
        }
        units.push(u);
    }
    None
}

/// Compares a host-provided C string with an expected ASCII string.
///
/// # Safety
/// `ptr` must be null or point to a NUL-terminated C string.
pub unsafe fn cstr_eq(ptr: *const c_char, expected: &str) -> bool {
    if ptr.is_null() {
        return false;
    }
    // SAFETY: the caller guarantees a NUL-terminated string.
    unsafe { std::ffi::CStr::from_ptr(ptr) }.to_bytes() == expected.as_bytes()
}

/// Reads a whole host stream, refusing anything longer than `limit` bytes.
///
/// # Safety
/// `stream` must be null or a valid `IBStream` for the duration of the call.
pub unsafe fn read_stream(stream: *mut IBStream, limit: usize) -> Option<Vec<u8>> {
    // SAFETY: the caller guarantees the pointer is null or valid.
    let stream = unsafe { ComRef::from_raw(stream) }?;
    let mut out = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let mut got: i32 = 0;
        // SAFETY: `chunk` is a valid writable buffer of the stated length
        // and `got` a valid out-pointer.
        let result = unsafe { stream.read(chunk.as_mut_ptr().cast(), chunk.len() as i32, &mut got) };
        if got > 0 {
            out.extend_from_slice(&chunk[..(got as usize).min(chunk.len())]);
            if out.len() > limit {
                return None;
            }
        }
        // Hosts signal the end either with zero bytes or with an error.
        if got <= 0 || result != kResultOk {
            return Some(out);
        }
    }
}

/// Writes all of `bytes` to a host stream.
///
/// # Safety
/// `stream` must be null or a valid `IBStream` for the duration of the call.
pub unsafe fn write_stream(stream: *mut IBStream, bytes: &[u8]) -> bool {
    // SAFETY: the caller guarantees the pointer is null or valid.
    let Some(stream) = (unsafe { ComRef::from_raw(stream) }) else { return false };
    let mut done = 0usize;
    while done < bytes.len() {
        let want = (bytes.len() - done).min(1 << 20) as i32;
        let mut wrote: i32 = 0;
        // SAFETY: the slice is valid for `want` bytes; the host only reads it.
        let result = unsafe { stream.write(bytes[done..].as_ptr().cast_mut().cast(), want, &mut wrote) };
        if result != kResultOk || wrote <= 0 {
            return false;
        }
        done += wrote as usize;
    }
    true
}

/// A cell for state that the VST3 threading rules give to one thread at a
/// time (audio thread while processing, UI thread while not). Access is
/// claimed with an atomic flag instead of trusting the host: the audio
/// thread only ever *tries* (it never waits), so a host that breaks the
/// rules gets a skipped block, not a data race.
pub struct TryCell<T> {
    busy: AtomicBool,
    value: UnsafeCell<T>,
}

// SAFETY: access to `value` is serialized by `busy`; a guard is the only way
// to reach it.
unsafe impl<T: Send> Sync for TryCell<T> {}

pub struct Guard<'a, T> {
    cell: &'a TryCell<T>,
}

impl<T> TryCell<T> {
    pub fn new(value: T) -> Self {
        TryCell { busy: AtomicBool::new(false), value: UnsafeCell::new(value) }
    }

    /// Wait-free: `None` if another thread holds the cell.
    pub fn try_lock(&self) -> Option<Guard<'_, T>> {
        if self.busy.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_ok() {
            Some(Guard { cell: self })
        } else {
            None
        }
    }

    /// Waits for the cell. Never call on the audio thread.
    pub fn lock(&self) -> Guard<'_, T> {
        loop {
            if let Some(g) = self.try_lock() {
                return g;
            }
            std::thread::yield_now();
        }
    }
}

impl<T> Deref for Guard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: this guard holds the `busy` flag, so no other reference exists.
        unsafe { &*self.cell.value.get() }
    }
}

impl<T> DerefMut for Guard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: this guard holds the `busy` flag, so no other reference exists.
        unsafe { &mut *self.cell.value.get() }
    }
}

impl<T> Drop for Guard<'_, T> {
    fn drop(&mut self) {
        self.cell.busy.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strings_are_bounded_and_terminated() {
        let mut c = [1 as c_char; 8];
        copy_cstring("Mutation!", &mut c);
        assert_eq!(c[7], 0);
        assert_eq!(c[0] as u8, b'M');
        let mut w = [1u16; 4];
        copy_wstring("abcdef", &mut w);
        assert_eq!(w, [b'a' as u16, b'b' as u16, b'c' as u16, 0]);
        copy_wstring("", &mut w);
        assert_eq!(w[0], 0);
        let src: Vec<u16> = "12.5 s".encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `src` is NUL-terminated.
        assert_eq!(unsafe { read_wstring(src.as_ptr(), 64) }.as_deref(), Some("12.5 s"));
        // SAFETY: reading stops at `max` before leaving the buffer.
        assert_eq!(unsafe { read_wstring(src.as_ptr(), 3) }, None);
        // SAFETY: null is handled.
        assert_eq!(unsafe { read_wstring(std::ptr::null(), 3) }, None);
    }

    #[test]
    fn try_cell_never_gives_two_guards() {
        let cell = TryCell::new(5);
        let mut g = cell.try_lock().unwrap();
        assert!(cell.try_lock().is_none());
        *g += 1;
        drop(g);
        assert_eq!(*cell.lock(), 6);
    }
}
