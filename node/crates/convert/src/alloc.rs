//! A counting global allocator with a ceiling, for the worker process.
//!
//! The binary that runs [`crate::worker::run`] installs it:
//!
//! ```ignore
//! #[global_allocator]
//! static ALLOC: convert::alloc::Limited = convert::alloc::Limited::new();
//! ```
//!
//! and the worker sets the ceiling from the request. Over the ceiling an
//! allocation returns null, so Rust's allocation-error handler prints
//! `memory allocation of N bytes failed` and aborts the worker; the parent
//! reads that line and records `memory_ceiling`. This works the same on
//! Linux, macOS and Windows, unlike `RLIMIT_AS` (not enforced on macOS) or
//! job objects (Windows only). It counts heap only: thread stacks and
//! memory-mapped files are outside it, and the converters map nothing.
//!
//! The cost is one relaxed atomic add per allocation and per free.
//!
//! This module is the crate's only `unsafe`: `GlobalAlloc` is an unsafe
//! trait. Each method forwards to `System` with the caller's arguments
//! unchanged; the only addition is the counter.
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

/// The allocator.
pub struct Limited {
    used: AtomicUsize,
    limit: AtomicUsize,
    peak: AtomicUsize,
}

impl Limited {
    /// No ceiling until [`Limited::set_limit`].
    pub const fn new() -> Self {
        Limited { used: AtomicUsize::new(0), limit: AtomicUsize::new(usize::MAX), peak: AtomicUsize::new(0) }
    }

    /// Sets the ceiling in bytes of live heap.
    pub fn set_limit(&self, bytes: u64) {
        self.limit.store(usize::try_from(bytes).unwrap_or(usize::MAX), Ordering::Relaxed);
    }

    /// Live heap bytes.
    pub fn used(&self) -> usize {
        self.used.load(Ordering::Relaxed)
    }

    /// Highest live heap seen.
    pub fn peak(&self) -> usize {
        self.peak.load(Ordering::Relaxed)
    }

    fn reserve(&self, n: usize) -> bool {
        let before = self.used.fetch_add(n, Ordering::Relaxed);
        let after = before.saturating_add(n);
        if after > self.limit.load(Ordering::Relaxed) {
            self.used.fetch_sub(n, Ordering::Relaxed);
            return false;
        }
        self.peak.fetch_max(after, Ordering::Relaxed);
        true
    }

    fn release(&self, n: usize) {
        self.used.fetch_sub(n, Ordering::Relaxed);
    }
}

impl Default for Limited {
    fn default() -> Self {
        Self::new()
    }
}

// SAFETY: every method forwards to `System` with the same layout and
// pointer; the counter never affects which memory is returned.
unsafe impl GlobalAlloc for Limited {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if !self.reserve(layout.size()) {
            return std::ptr::null_mut();
        }
        // SAFETY: same contract as the caller's.
        let p = unsafe { System.alloc(layout) };
        if p.is_null() {
            self.release(layout.size());
        }
        p
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if !self.reserve(layout.size()) {
            return std::ptr::null_mut();
        }
        // SAFETY: same contract as the caller's.
        let p = unsafe { System.alloc_zeroed(layout) };
        if p.is_null() {
            self.release(layout.size());
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` was returned by `System` for `layout`.
        unsafe { System.dealloc(ptr, layout) };
        self.release(layout.size());
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let old = layout.size();
        if new_size > old && !self.reserve(new_size - old) {
            return std::ptr::null_mut();
        }
        // SAFETY: same contract as the caller's.
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if p.is_null() {
            if new_size > old {
                self.release(new_size - old);
            }
        } else if new_size < old {
            self.release(old - new_size);
        }
        p
    }
}
