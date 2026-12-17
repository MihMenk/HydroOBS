//! High-performance 32-byte aligned memory allocator replacing `libobs/util/bmem.c`.
//!
//! Backed by Microsoft `mimalloc` (`mi_malloc_aligned` / `mi_realloc_aligned` / `mi_free`)
//! for thread-local lock-free allocation, lower RSS fragmentation, and preserves OBS's
//! 32-byte alignment, `bnum_allocs()` leak counter, and fatal zero/OOM diagnostics.

#[cfg(not(test))]
use core::ffi::{c_char, c_ulong};
use core::ffi::{c_int, c_long, c_void};
use core::sync::atomic::{AtomicIsize, Ordering};

pub const ALIGNMENT: usize = 32;

static NUM_ALLOCS: AtomicIsize = AtomicIsize::new(0);

#[cfg(not(test))]
unsafe extern "C" {
    fn os_breakpoint();
    fn os_oom();
    fn bcrash(format: *const c_char, ...);
}

#[cold]
#[inline(never)]
unsafe fn fatal_zero_size(fn_name: &str) -> ! {
    #[cfg(not(test))]
    unsafe {
        os_breakpoint();
        if fn_name == "bmalloc" {
            bcrash(c"bmalloc: Allocating 0 bytes is broken behavior, please fix your code!".as_ptr());
        } else {
            bcrash(c"brealloc: Allocating 0 bytes is broken behavior, please fix your code!".as_ptr());
        }
    }
    #[cfg(test)]
    panic!("{fn_name}: Allocating 0 bytes is broken behavior");
    #[allow(unreachable_code)]
    {
        std::process::abort()
    }
}

#[cold]
#[inline(never)]
unsafe fn fatal_oom(size: usize) -> ! {
    #[cfg(not(test))]
    unsafe {
        os_oom();
        bcrash(
            c"Out of memory while trying to allocate %lu bytes".as_ptr(),
            size as c_ulong,
        );
    }
    #[cfg(test)]
    panic!("Out of memory while trying to allocate {size} bytes");
    #[allow(unreachable_code)]
    {
        std::process::abort()
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bmalloc(size: usize) -> *mut c_void {
    if size == 0 {
        unsafe { fatal_zero_size("bmalloc") };
    }

    let ptr = unsafe { libmimalloc_sys::mi_malloc_aligned(size, ALIGNMENT) };
    if ptr.is_null() {
        unsafe { fatal_oom(size) };
    }

    NUM_ALLOCS.fetch_add(1, Ordering::Relaxed);
    ptr
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn brealloc(ptr: *mut c_void, size: usize) -> *mut c_void {
    if ptr.is_null() {
        NUM_ALLOCS.fetch_add(1, Ordering::Relaxed);
    }

    if size == 0 {
        unsafe { fatal_zero_size("brealloc") };
    }

    let new_ptr = unsafe { libmimalloc_sys::mi_realloc_aligned(ptr, size, ALIGNMENT) };
    if new_ptr.is_null() {
        unsafe { fatal_oom(size) };
    }

    new_ptr
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bfree(ptr: *mut c_void) {
    if !ptr.is_null() {
        NUM_ALLOCS.fetch_sub(1, Ordering::Relaxed);
        unsafe { libmimalloc_sys::mi_free(ptr) };
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn bnum_allocs() -> c_long {
    NUM_ALLOCS.load(Ordering::Relaxed) as c_long
}

#[unsafe(no_mangle)]
pub extern "C" fn base_get_alignment() -> c_int {
    ALIGNMENT as c_int
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bmemdup(ptr: *const c_void, size: usize) -> *mut c_void {
    let out = unsafe { bmalloc(size) };
    if size > 0 && !ptr.is_null() {
        unsafe {
            core::ptr::copy_nonoverlapping(ptr.cast::<u8>(), out.cast::<u8>(), size);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aligned_alloc_realloc_memdup_and_counter() {
        unsafe {
            let p = bmalloc(17);
            assert!(!p.is_null());
            assert_eq!((p as usize) % ALIGNMENT, 0);
            core::ptr::write_bytes(p.cast::<u8>(), 0x5A, 17);

            let p2 = brealloc(p, 512);
            assert!(!p2.is_null());
            assert_eq!((p2 as usize) % ALIGNMENT, 0);
            assert_eq!(core::slice::from_raw_parts(p2.cast::<u8>(), 17), &[0x5A; 17]);

            let dup = bmemdup(p2, 17);
            assert!(!dup.is_null());
            assert_eq!((dup as usize) % ALIGNMENT, 0);
            assert_eq!(core::slice::from_raw_parts(dup.cast::<u8>(), 17), &[0x5A; 17]);

            bfree(dup);
            bfree(p2);
            bfree(core::ptr::null_mut());
            assert_eq!(base_get_alignment(), 32);
        }
    }
}
