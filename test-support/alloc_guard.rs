//! Counting global allocator for real-time guard tests.
//!
//! Include with `#[path = ...] mod alloc_guard;` and install with
//! `#[global_allocator] static A: alloc_guard::Counting = alloc_guard::Counting;`.
//! [`guarded`] runs a closure and returns how many allocations, frees and
//! reallocations the *current thread* performed inside it. Other threads
//! (the test harness, other tests) are not counted.
#![allow(dead_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

thread_local! {
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
    static ALLOCS: Cell<u64> = const { Cell::new(0) };
    static FREES: Cell<u64> = const { Cell::new(0) };
}

/// Allocator that forwards to the system allocator and counts calls made
/// while the current thread is inside [`guarded`].
pub struct Counting;

fn bump(counter: &'static std::thread::LocalKey<Cell<u64>>) {
    // `try_with` so allocation during thread teardown never panics.
    let _ = ACTIVE.try_with(|a| {
        if a.get() {
            let _ = counter.try_with(|c| c.set(c.get() + 1));
        }
    });
}

// SAFETY: every method forwards to `System` with the caller's arguments
// unchanged; the only addition is thread-local counting, which does not
// allocate (the thread-locals are `const`-initialized `Cell`s).
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        bump(&ALLOCS);
        // SAFETY: forwarded unchanged; the caller upholds `GlobalAlloc::alloc`'s contract.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        bump(&FREES);
        // SAFETY: forwarded unchanged; `ptr` came from this allocator, i.e. from `System`.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        bump(&ALLOCS);
        // SAFETY: forwarded unchanged.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        bump(&ALLOCS);
        bump(&FREES);
        // SAFETY: forwarded unchanged; `ptr` came from `System`.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

/// Heap activity of the current thread inside a guarded region.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HeapUse {
    pub allocs: u64,
    pub frees: u64,
}

impl HeapUse {
    pub const NONE: HeapUse = HeapUse { allocs: 0, frees: 0 };
}

/// Runs `f` and reports the current thread's heap activity inside it.
pub fn guarded<R>(f: impl FnOnce() -> R) -> (R, HeapUse) {
    ALLOCS.with(|c| c.set(0));
    FREES.with(|c| c.set(0));
    ACTIVE.with(|a| a.set(true));
    let r = f();
    ACTIVE.with(|a| a.set(false));
    (r, HeapUse { allocs: ALLOCS.with(|c| c.get()), frees: FREES.with(|c| c.get()) })
}
