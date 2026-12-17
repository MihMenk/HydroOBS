//! UTF-8 <-> UTF-16 (`wchar_t`) conversion replacing `libobs/util/utf8.c` on Windows.

use core::ffi::{c_char, c_int};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn MultiByteToWideChar(
        code_page: u32,
        dw_flags: u32,
        lp_multi_byte_str: *const u8,
        cb_multi_byte: c_int,
        lp_wide_char_str: *mut u16,
        cch_wide_char: c_int,
    ) -> c_int;

    fn WideCharToMultiByte(
        code_page: u32,
        dw_flags: u32,
        lp_wide_char_str: *const u16,
        cch_wide_char: c_int,
        lp_multi_byte_str: *mut u8,
        cb_multi_byte: c_int,
        lp_default_char: *const u8,
        lp_used_default_char: *mut c_int,
    ) -> c_int;
}

const CP_UTF8: u32 = 65001;

#[inline]
unsafe fn c_strlen_bytes(mut p: *const u8) -> usize {
    let mut n = 0usize;
    while unsafe { *p } != 0 {
        p = unsafe { p.add(1) };
        n += 1;
    }
    n
}

#[inline]
unsafe fn w_strlen(mut p: *const u16) -> usize {
    let mut n = 0usize;
    while unsafe { *p } != 0 {
        p = unsafe { p.add(1) };
        n += 1;
    }
    n
}

#[inline]
unsafe fn has_utf8_bom(ptr: *const u8, len: i32) -> bool {
    !ptr.is_null()
        && len >= 3
        && unsafe { *ptr == 0xEF && *ptr.add(1) == 0xBB && *ptr.add(2) == 0xBF }
}

/// Converts a UTF-8 buffer to UTF-16 (`wchar_t`), stripping any leading UTF-8 BOM.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn utf8_to_wchar(
    in_ptr: *const c_char,
    insize: usize,
    out: *mut u16,
    outsize: usize,
    _flags: c_int,
) -> usize {
    if in_ptr.is_null() {
        return 0;
    }

    let mut ptr = in_ptr.cast::<u8>();
    let mut i_insize = if insize == 0 {
        unsafe { c_strlen_bytes(ptr) as i32 }
    } else {
        insize as i32
    };

    if i_insize == 0 {
        return 0;
    }

    if unsafe { has_utf8_bom(ptr, i_insize) } {
        ptr = unsafe { ptr.add(3) };
        i_insize -= 3;
        if i_insize == 0 {
            return 0;
        }
    }

    let ret = unsafe {
        MultiByteToWideChar(CP_UTF8, 0, ptr, i_insize, out, outsize as c_int)
    };
    if ret > 0 { ret as usize } else { 0 }
}

/// Converts a UTF-16 (`wchar_t`) buffer to UTF-8.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn wchar_to_utf8(
    in_ptr: *const u16,
    insize: usize,
    out: *mut c_char,
    outsize: usize,
    _flags: c_int,
) -> usize {
    if in_ptr.is_null() {
        return 0;
    }

    let i_insize = if insize == 0 {
        unsafe { w_strlen(in_ptr) as i32 }
    } else {
        insize as i32
    };

    if i_insize == 0 {
        return 0;
    }

    let ret = unsafe {
        WideCharToMultiByte(
            CP_UTF8,
            0,
            in_ptr,
            i_insize,
            out.cast::<u8>(),
            outsize as c_int,
            core::ptr::null(),
            core::ptr::null_mut(),
        )
    };
    if ret > 0 { ret as usize } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_utf8_and_bom() {
        let utf8 = b"\xEF\xBB\xBF\xD0\x9F\xD1\x80\xD0\xB8\xD0\xB2\xD0\xB5\xD1\x82 123\0";
        unsafe {
            let wlen = utf8_to_wchar(utf8.as_ptr().cast(), 0, core::ptr::null_mut(), 0, 0);
            assert!(wlen > 0);
            let mut wbuf = vec![0u16; wlen + 1];
            let written = utf8_to_wchar(utf8.as_ptr().cast(), 0, wbuf.as_mut_ptr(), wbuf.len(), 0);
            assert_eq!(written, wlen);

            let ulen = wchar_to_utf8(wbuf.as_ptr(), written, core::ptr::null_mut(), 0, 0);
            let mut ubuf = vec![0u8; ulen + 1];
            let uwritten = wchar_to_utf8(wbuf.as_ptr(), written, ubuf.as_mut_ptr().cast(), ubuf.len(), 0);
            assert_eq!(uwritten, ulen);
            assert_eq!(&ubuf[..uwritten], "Привет 123".as_bytes());
        }
    }
}
