//! Secrets in memory (design/runtime.md, section 8).
//!
//! The allocator of a program wipes every block of memory when the block is
//! freed. A block that grows or shrinks moves into a new block, and the old
//! one is wiped too. design/runtime.md asks for this for the memory that is
//! allocated while an expression that is not public is evaluated; the
//! runtime has no global and no thread-local state to hold such a flag, so
//! it wipes every block. This also covers the copies of a secret that are
//! made outside the evaluation of an expression, such as the environment of
//! a process or the input that a pipe takes. The cost is one write of zeros
//! for each freed byte.
//!
//! Locking memory against swapping is not done: it needs privileges that
//! an installer often does not have.

use std::alloc::{GlobalAlloc, Layout, System};

/// The allocator of the runtime: the one of the system, with freed memory
/// wiped.
pub struct Wiping;

#[global_allocator]
static ALLOCATOR: Wiping = Wiping;

/// Writes zeros over `len` bytes at `ptr` in a way that the compiler does
/// not remove, although the memory is freed next.
///
/// # Safety
///
/// `ptr` is valid for writes of `len` bytes.
unsafe fn zero(ptr: *mut u8, len: usize) {
    // SAFETY: by the contract of the function.
    unsafe { std::ptr::write_bytes(ptr, 0, len) };
    // The pointer escapes, so the writes before it cannot be dropped as
    // dead stores.
    std::hint::black_box(ptr);
}

// SAFETY: every block comes from `System` with the layout of the caller,
// and goes back to it with that layout.
unsafe impl GlobalAlloc for Wiping {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller keeps the contract of `GlobalAlloc::alloc`.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller keeps the contract of `GlobalAlloc::alloc_zeroed`.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the block at `ptr` has `layout.size()` bytes, and the
        // caller keeps the contract of `GlobalAlloc::dealloc`.
        unsafe {
            zero(ptr, layout.size());
            System.dealloc(ptr, layout);
        }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // The system may move the block and free the old one without
        // wiping it, so the block always moves here.
        // SAFETY: the caller keeps the contract of `GlobalAlloc::realloc`,
        // so the new layout is valid; both blocks are valid for the bytes
        // that are copied.
        unsafe {
            let new_layout = Layout::from_size_align_unchecked(new_size, layout.align());
            let new = System.alloc(new_layout);
            if !new.is_null() {
                std::ptr::copy_nonoverlapping(ptr, new, layout.size().min(new_size));
                self.dealloc(ptr, layout);
            }
            new
        }
    }
}

/// Turns off core dumps of the program, so that its memory does not reach
/// a file when it crashes. A program calls it when it loads its first
/// secret.
pub fn no_core_dumps() -> std::io::Result<()> {
    let limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: setrlimit(2) reads the structure, which lives for the call.
    if unsafe { libc::setrlimit(libc::RLIMIT_CORE, &raw const limit) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Writes zeros over a buffer that held a secret, such as the bytes that
/// were read from its source.
pub fn wipe(bytes: &mut [u8]) {
    // SAFETY: the slice is valid for writes of its length.
    unsafe { zero(bytes.as_mut_ptr(), bytes.len()) }
}

/// A buffer that is wiped when it is dropped, for the bytes of a secret on
/// their way from a source to a value.
#[derive(Default)]
pub struct Wiped(pub Vec<u8>);

impl Drop for Wiped {
    fn drop(&mut self) {
        // The spare capacity can hold bytes from a move of the buffer.
        let spare = self.0.capacity();
        self.0.resize(spare, 0);
        wipe(&mut self.0);
    }
}
