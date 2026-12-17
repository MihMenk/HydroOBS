//! Procedure/signal calldata stack replacing `libobs/callback/calldata.c`.

use core::ffi::{CStr, c_char, c_void};

use crate::obs_ffi::{bmalloc, brealloc};

/// Exact C-ABI mirror of `struct calldata` in `libobs/callback/calldata.h`.
#[repr(C)]
pub struct Calldata {
    pub stack: *mut u8,
    pub size: usize,
    pub capacity: usize,
    pub fixed: bool,
}

const USIZE_SIZE: usize = core::mem::size_of::<usize>();

#[inline]
unsafe fn read_usize(pos: &mut *mut u8) -> usize {
    let mut val = 0usize;
    unsafe {
        core::ptr::copy_nonoverlapping(*pos, (&raw mut val).cast::<u8>(), USIZE_SIZE);
        *pos = (*pos).add(USIZE_SIZE);
    }
    val
}

#[inline]
unsafe fn write_usize(pos: &mut *mut u8, val: usize) {
    unsafe {
        core::ptr::copy_nonoverlapping((&raw const val).cast::<u8>(), *pos, USIZE_SIZE);
        *pos = (*pos).add(USIZE_SIZE);
    }
}

unsafe fn cd_getparam(data: &Calldata, name: &CStr, pos: &mut *mut u8) -> bool {
    if data.size == 0 || data.stack.is_null() {
        return false;
    }

    let mut cur = data.stack;
    let mut name_size = unsafe { read_usize(&mut cur) };
    while name_size != 0 {
        let param_name = unsafe { CStr::from_ptr(cur.cast::<c_char>()) };
        cur = unsafe { cur.add(name_size) };
        if param_name == name {
            *pos = cur;
            return true;
        }
        let param_size = unsafe { read_usize(&mut cur) };
        cur = unsafe { cur.add(param_size) };
        name_size = unsafe { read_usize(&mut cur) };
    }

    *pos = unsafe { cur.sub(USIZE_SIZE) };
    false
}

unsafe fn cd_copy_string(pos: &mut *mut u8, name: &CStr) {
    let bytes = name.to_bytes_with_nul();
    unsafe {
        write_usize(pos, bytes.len());
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), *pos, bytes.len());
        *pos = (*pos).add(bytes.len());
    }
}

unsafe fn cd_copy_data(pos: &mut *mut u8, input: *const c_void, size: usize) {
    unsafe {
        write_usize(pos, size);
        if size > 0 && !input.is_null() {
            core::ptr::copy_nonoverlapping(input.cast::<u8>(), *pos, size);
            *pos = (*pos).add(size);
        }
    }
}

unsafe fn cd_set_first_param(
    data: &mut Calldata,
    name: &CStr,
    input: *const c_void,
    size: usize,
) {
    let name_len = name.to_bytes_with_nul().len();
    let needed = USIZE_SIZE * 3 + name_len + size;
    data.size = needed;

    let capacity = needed.max(128);
    data.capacity = capacity;
    data.stack = unsafe { bmalloc(capacity) }.cast::<u8>();

    let mut pos = data.stack;
    unsafe {
        cd_copy_string(&mut pos, name);
        cd_copy_data(&mut pos, input, size);
        core::ptr::write_bytes(pos, 0, USIZE_SIZE);
    }
}

unsafe fn cd_ensure_capacity(data: &mut Calldata, pos: &mut *mut u8, new_size: usize) -> bool {
    if new_size < data.capacity {
        return true;
    }
    if data.fixed {
        return false;
    }

    let offset = unsafe { (*pos).offset_from(data.stack) } as usize;
    let new_capacity = (data.capacity * 2).max(new_size);

    data.stack = unsafe { brealloc(data.stack.cast::<c_void>(), new_capacity) }.cast::<u8>();
    data.capacity = new_capacity;
    *pos = unsafe { data.stack.add(offset) };
    true
}

/// C-ABI replacement for `calldata_get_data`.
///
/// # Safety
/// `data`, `name`, and `out` must be valid pointers (with `out` writable for `size` bytes).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn calldata_get_data(
    data: *const Calldata,
    name: *const c_char,
    out: *mut c_void,
    size: usize,
) -> bool {
    if data.is_null() || name.is_null() || out.is_null() {
        return false;
    }
    let name_c = unsafe { CStr::from_ptr(name) };
    if name_c.to_bytes().is_empty() {
        return false;
    }

    let data_ref = unsafe { &*data };
    let mut pos = core::ptr::null_mut();
    if !unsafe { cd_getparam(data_ref, name_c, &mut pos) } {
        return false;
    }

    let data_size = unsafe { read_usize(&mut pos) };
    if data_size != size {
        return false;
    }

    unsafe {
        core::ptr::copy_nonoverlapping(pos, out.cast::<u8>(), size);
    }
    true
}

/// C-ABI replacement for `calldata_set_data`.
///
/// # Safety
/// `data` and `name` must be valid pointers, and `in_ptr` must be readable for `size` bytes when `size > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn calldata_set_data(
    data: *mut Calldata,
    name: *const c_char,
    in_ptr: *const c_void,
    size: usize,
) {
    if data.is_null() || name.is_null() {
        return;
    }
    let name_c = unsafe { CStr::from_ptr(name) };
    if name_c.to_bytes().is_empty() {
        return;
    }

    let data_ref = unsafe { &mut *data };
    if !data_ref.fixed && data_ref.stack.is_null() {
        unsafe { cd_set_first_param(data_ref, name_c, in_ptr, size) };
        return;
    }

    let mut pos = core::ptr::null_mut();
    if unsafe { cd_getparam(data_ref, name_c, &mut pos) } {
        let mut cur_size = 0usize;
        unsafe {
            core::ptr::copy_nonoverlapping(pos, (&raw mut cur_size).cast::<u8>(), USIZE_SIZE);
        }

        if cur_size < size {
            let offset = size - cur_size;
            let bytes = data_ref.size;
            if !unsafe { cd_ensure_capacity(data_ref, &mut pos, bytes + offset) } {
                return;
            }
            let pos_off = unsafe { pos.offset_from(data_ref.stack) } as usize;
            unsafe {
                core::ptr::copy(pos, pos.add(offset), bytes - pos_off);
            }
            data_ref.size += offset;
        } else if cur_size > size {
            let offset = cur_size - size;
            let bytes = data_ref.size - offset;
            let pos_off = unsafe { pos.offset_from(data_ref.stack) } as usize;
            unsafe {
                core::ptr::copy(pos.add(offset), pos, bytes - pos_off);
            }
            data_ref.size -= offset;
        }

        unsafe { cd_copy_data(&mut pos, in_ptr, size) };
    } else {
        let name_len = name_c.to_bytes_with_nul().len();
        let offset = name_len + size + USIZE_SIZE * 2;
        if !unsafe { cd_ensure_capacity(data_ref, &mut pos, data_ref.size + offset) } {
            return;
        }
        data_ref.size += offset;

        unsafe {
            cd_copy_string(&mut pos, name_c);
            cd_copy_data(&mut pos, in_ptr, size);
            core::ptr::write_bytes(pos, 0, USIZE_SIZE);
        }
    }
}

/// C-ABI replacement for `calldata_get_string`.
///
/// # Safety
/// `data`, `name`, and `str_out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn calldata_get_string(
    data: *const Calldata,
    name: *const c_char,
    str_out: *mut *const c_char,
) -> bool {
    if data.is_null() || name.is_null() || str_out.is_null() {
        return false;
    }
    let name_c = unsafe { CStr::from_ptr(name) };
    if name_c.to_bytes().is_empty() {
        return false;
    }

    let data_ref = unsafe { &*data };
    let mut pos = core::ptr::null_mut();
    if !unsafe { cd_getparam(data_ref, name_c, &mut pos) } {
        return false;
    }

    let size = unsafe { read_usize(&mut pos) };
    unsafe {
        *str_out = if size != 0 {
            pos.cast::<c_char>()
        } else {
            core::ptr::null()
        };
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::obs_ffi::bfree;

    #[test]
    fn calldata_set_overwrite_and_get() {
        let mut cd = Calldata {
            stack: core::ptr::null_mut(),
            size: 0,
            capacity: 0,
            fixed: false,
        };

        unsafe {
            let v1: i64 = 42;
            calldata_set_data(
                &mut cd,
                c"count".as_ptr(),
                (&raw const v1).cast::<c_void>(),
                core::mem::size_of::<i64>(),
            );

            let msg = c"hello-obs";
            calldata_set_data(
                &mut cd,
                c"name".as_ptr(),
                msg.as_ptr().cast::<c_void>(),
                msg.to_bytes_with_nul().len(),
            );

            // Overwrite string with longer string, then shorter string
            let msg2 = c"hello-obs-rust-longer";
            calldata_set_data(
                &mut cd,
                c"name".as_ptr(),
                msg2.as_ptr().cast::<c_void>(),
                msg2.to_bytes_with_nul().len(),
            );

            let mut out_str: *const c_char = core::ptr::null();
            assert!(calldata_get_string(&cd, c"name".as_ptr(), &mut out_str));
            assert_eq!(CStr::from_ptr(out_str).to_str().unwrap(), "hello-obs-rust-longer");

            let mut out_i64: i64 = 0;
            assert!(calldata_get_data(
                &cd,
                c"count".as_ptr(),
                (&raw mut out_i64).cast::<c_void>(),
                core::mem::size_of::<i64>()
            ));
            assert_eq!(out_i64, 42);

            bfree(cd.stack.cast::<c_void>());
        }
    }
}
