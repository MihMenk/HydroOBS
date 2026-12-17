//! Dynamic string (`struct dstr`) and string helpers replacing `libobs/util/dstr.c`.
//!
//! Preserves exact C ABI (`dstr.h`), matches `bmem` ownership (`bfree`/`brealloc`), and keeps
//! zero-allocation fast paths for ASCII case transforms and in-place slicing.

use core::ffi::{c_char, c_int};

use crate::bmem::{bfree, bmalloc, bmemdup, brealloc};
use crate::lexer::Strref;
use crate::utf8::wchar_to_utf8;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct Dstr {
    pub array: *mut c_char,
    pub len: usize,
    pub capacity: usize,
}

#[cfg(not(test))]
unsafe extern "C" {
    fn os_utf8_to_wcs_ptr(str_ptr: *const c_char, len: usize, pstr: *mut *mut u16) -> usize;
    fn os_mbs_to_utf8_ptr(str_ptr: *const c_char, len: usize, pstr: *mut *mut c_char) -> usize;
}

#[cfg(test)]
mod test_shims {
    use super::*;
    use crate::utf8::utf8_to_wchar;

    pub(super) unsafe fn os_utf8_to_wcs_ptr(
        str_ptr: *const c_char,
        len: usize,
        pstr: *mut *mut u16,
    ) -> usize {
        if str_ptr.is_null() || pstr.is_null() {
            return 0;
        }
        let wlen = unsafe { utf8_to_wchar(str_ptr, len, core::ptr::null_mut(), 0, 0) };
        let out = unsafe { bmalloc((wlen + 1) * core::mem::size_of::<u16>()).cast::<u16>() };
        if wlen > 0 {
            unsafe { utf8_to_wchar(str_ptr, len, out, wlen + 1, 0) };
        }
        unsafe {
            *out.add(wlen) = 0;
            *pstr = out;
        }
        wlen
    }

    pub(super) unsafe fn os_mbs_to_utf8_ptr(
        str_ptr: *const c_char,
        len: usize,
        pstr: *mut *mut c_char,
    ) -> usize {
        if str_ptr.is_null() || pstr.is_null() {
            return 0;
        }
        let actual_len = if len == 0 {
            unsafe { c_strlen(str_ptr) }
        } else {
            len
        };
        let out = unsafe { bmalloc(actual_len + 1).cast::<c_char>() };
        if actual_len > 0 {
            unsafe { core::ptr::copy_nonoverlapping(str_ptr, out, actual_len) };
        }
        unsafe {
            *out.add(actual_len) = 0;
            *pstr = out;
        }
        actual_len
    }
}

#[cfg(test)]
use test_shims::{os_mbs_to_utf8_ptr, os_utf8_to_wcs_ptr};

#[inline]
unsafe fn c_strlen(s: *const c_char) -> usize {
    if s.is_null() {
        return 0;
    }
    let mut n = 0usize;
    while unsafe { *s.add(n) } != 0 {
        n += 1;
    }
    n
}

#[inline]
unsafe fn w_strlen(s: *const u16) -> usize {
    if s.is_null() {
        return 0;
    }
    let mut n = 0usize;
    while unsafe { *s.add(n) } != 0 {
        n += 1;
    }
    n
}

#[inline]
fn ascii_toupper_i8(b: u8) -> i8 {
    b.to_ascii_uppercase() as i8
}

#[inline]
fn w_ascii_toupper(w: u16) -> u16 {
    if w >= b'a' as u16 && w <= b'z' as u16 {
        w - 32
    } else {
        w
    }
}

#[inline]
fn w_ascii_tolower(w: u16) -> u16 {
    if w >= b'A' as u16 && w <= b'Z' as u16 {
        w + 32
    } else {
        w
    }
}

#[inline]
fn is_padding_byte(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | b'\r')
}

#[inline]
pub(crate) unsafe fn dstr_init_empty(dst: *mut Dstr) {
    if !dst.is_null() {
        unsafe {
            (*dst).array = core::ptr::null_mut();
            (*dst).len = 0;
            (*dst).capacity = 0;
        }
    }
}

#[inline]
pub(crate) unsafe fn dstr_free_inline(dst: *mut Dstr) {
    if !dst.is_null() {
        unsafe {
            bfree((*dst).array.cast());
            (*dst).array = core::ptr::null_mut();
            (*dst).len = 0;
            (*dst).capacity = 0;
        }
    }
}

#[inline]
pub(crate) unsafe fn dstr_is_empty_inline(s: *const Dstr) -> bool {
    if s.is_null() {
        return true;
    }
    let s = unsafe { &*s };
    s.array.is_null() || s.len == 0 || unsafe { *s.array } == 0
}

#[inline]
pub(crate) unsafe fn dstr_ensure_capacity(dst: *mut Dstr, new_size: usize) {
    let d = unsafe { &mut *dst };
    if new_size <= d.capacity {
        return;
    }
    let mut new_cap = if d.capacity == 0 {
        new_size
    } else {
        d.capacity.saturating_mul(2)
    };
    if new_size > new_cap {
        new_cap = new_size;
    }
    d.array = unsafe { brealloc(d.array.cast(), new_cap).cast() };
    d.capacity = new_cap;
}

#[inline]
unsafe fn dstr_resize_inline(dst: *mut Dstr, num: usize) {
    if num == 0 {
        unsafe { dstr_free_inline(dst) };
        return;
    }
    unsafe {
        dstr_ensure_capacity(dst, num + 1);
        *(*dst).array.add(num) = 0;
        (*dst).len = num;
    }
}

#[inline]
unsafe fn dstr_cat_cstr_inline(dst: *mut Dstr, s: *const c_char) {
    if s.is_null() || unsafe { *s } == 0 {
        return;
    }
    let len = unsafe { c_strlen(s) };
    unsafe { dstr_ncat(dst, s, len) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn astrcmpi(mut str1: *const c_char, mut str2: *const c_char) -> c_int {
    static BLANK: [c_char; 1] = [0];
    if str1.is_null() {
        str1 = BLANK.as_ptr();
    }
    if str2.is_null() {
        str2 = BLANK.as_ptr();
    }

    loop {
        let b1 = unsafe { *str1 as u8 };
        let b2 = unsafe { *str2 as u8 };
        let ch1 = ascii_toupper_i8(b1);
        let ch2 = ascii_toupper_i8(b2);
        if ch1 < ch2 {
            return -1;
        }
        if ch1 > ch2 {
            return 1;
        }
        if b1 == 0 || b2 == 0 {
            return 0;
        }
        str1 = unsafe { str1.add(1) };
        str2 = unsafe { str2.add(1) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn wstrcmpi(mut str1: *const u16, mut str2: *const u16) -> c_int {
    static BLANK: [u16; 1] = [0];
    if str1.is_null() {
        str1 = BLANK.as_ptr();
    }
    if str2.is_null() {
        str2 = BLANK.as_ptr();
    }

    loop {
        let raw1 = unsafe { *str1 };
        let raw2 = unsafe { *str2 };
        let ch1 = w_ascii_toupper(raw1);
        let ch2 = w_ascii_toupper(raw2);
        if ch1 < ch2 {
            return -1;
        }
        if ch1 > ch2 {
            return 1;
        }
        if raw1 == 0 || raw2 == 0 {
            return 0;
        }
        str1 = unsafe { str1.add(1) };
        str2 = unsafe { str2.add(1) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn astrcmp_n(
    mut str1: *const c_char,
    mut str2: *const c_char,
    mut n: usize,
) -> c_int {
    static BLANK: [c_char; 1] = [0];
    if n == 0 {
        return 0;
    }
    if str1.is_null() {
        str1 = BLANK.as_ptr();
    }
    if str2.is_null() {
        str2 = BLANK.as_ptr();
    }

    loop {
        let ch1 = unsafe { *str1 };
        let ch2 = unsafe { *str2 };
        if ch1 < ch2 {
            return -1;
        }
        if ch1 > ch2 {
            return 1;
        }
        n -= 1;
        if ch1 == 0 || ch2 == 0 || n == 0 {
            return 0;
        }
        str1 = unsafe { str1.add(1) };
        str2 = unsafe { str2.add(1) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn wstrcmp_n(
    mut str1: *const u16,
    mut str2: *const u16,
    mut n: usize,
) -> c_int {
    static BLANK: [u16; 1] = [0];
    if n == 0 {
        return 0;
    }
    if str1.is_null() {
        str1 = BLANK.as_ptr();
    }
    if str2.is_null() {
        str2 = BLANK.as_ptr();
    }

    loop {
        let ch1 = unsafe { *str1 };
        let ch2 = unsafe { *str2 };
        if ch1 < ch2 {
            return -1;
        }
        if ch1 > ch2 {
            return 1;
        }
        n -= 1;
        if ch1 == 0 || ch2 == 0 || n == 0 {
            return 0;
        }
        str1 = unsafe { str1.add(1) };
        str2 = unsafe { str2.add(1) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn astrcmpi_n(
    mut str1: *const c_char,
    mut str2: *const c_char,
    mut n: usize,
) -> c_int {
    static BLANK: [c_char; 1] = [0];
    if n == 0 {
        return 0;
    }
    if str1.is_null() {
        str1 = BLANK.as_ptr();
    }
    if str2.is_null() {
        str2 = BLANK.as_ptr();
    }

    loop {
        let b1 = unsafe { *str1 as u8 };
        let b2 = unsafe { *str2 as u8 };
        let ch1 = ascii_toupper_i8(b1);
        let ch2 = ascii_toupper_i8(b2);
        if ch1 < ch2 {
            return -1;
        }
        if ch1 > ch2 {
            return 1;
        }
        n -= 1;
        if b1 == 0 || b2 == 0 || n == 0 {
            return 0;
        }
        str1 = unsafe { str1.add(1) };
        str2 = unsafe { str2.add(1) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn wstrcmpi_n(
    mut str1: *const u16,
    mut str2: *const u16,
    mut n: usize,
) -> c_int {
    static BLANK: [u16; 1] = [0];
    if n == 0 {
        return 0;
    }
    if str1.is_null() {
        str1 = BLANK.as_ptr();
    }
    if str2.is_null() {
        str2 = BLANK.as_ptr();
    }

    loop {
        let raw1 = unsafe { *str1 };
        let raw2 = unsafe { *str2 };
        let ch1 = w_ascii_toupper(raw1);
        let ch2 = w_ascii_toupper(raw2);
        if ch1 < ch2 {
            return -1;
        }
        if ch1 > ch2 {
            return 1;
        }
        n -= 1;
        if raw1 == 0 || raw2 == 0 || n == 0 {
            return 0;
        }
        str1 = unsafe { str1.add(1) };
        str2 = unsafe { str2.add(1) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn astrstri(mut str_ptr: *const c_char, find: *const c_char) -> *mut c_char {
    if str_ptr.is_null() || find.is_null() {
        return core::ptr::null_mut();
    }
    let len = unsafe { c_strlen(find) };
    loop {
        if unsafe { astrcmpi_n(str_ptr, find, len) } == 0 {
            return str_ptr.cast_mut();
        }
        if unsafe { *str_ptr } == 0 {
            break;
        }
        str_ptr = unsafe { str_ptr.add(1) };
    }
    core::ptr::null_mut()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn wstrstri(mut str_ptr: *const u16, find: *const u16) -> *mut u16 {
    if str_ptr.is_null() || find.is_null() {
        return core::ptr::null_mut();
    }
    let len = unsafe { w_strlen(find) };
    loop {
        if unsafe { wstrcmpi_n(str_ptr, find, len) } == 0 {
            return str_ptr.cast_mut();
        }
        if unsafe { *str_ptr } == 0 {
            break;
        }
        str_ptr = unsafe { str_ptr.add(1) };
    }
    core::ptr::null_mut()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strdepad(str_ptr: *mut c_char) -> *mut c_char {
    if str_ptr.is_null() || unsafe { *str_ptr } == 0 {
        return str_ptr;
    }

    let mut temp = str_ptr;
    while is_padding_byte(unsafe { *temp as u8 }) {
        temp = unsafe { temp.add(1) };
    }

    let len = unsafe { c_strlen(temp) };
    if temp != str_ptr {
        unsafe { core::ptr::copy(temp, str_ptr, len + 1) };
    }

    if len > 0 {
        let mut end = unsafe { str_ptr.add(len - 1) };
        while end >= str_ptr && is_padding_byte(unsafe { *end as u8 }) {
            unsafe { *end = 0 };
            if end == str_ptr {
                break;
            }
            end = unsafe { end.sub(1) };
        }
    }

    str_ptr
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn wcsdepad(str_ptr: *mut u16) -> *mut u16 {
    if str_ptr.is_null() || unsafe { *str_ptr } == 0 {
        return str_ptr;
    }

    let mut temp = str_ptr;
    loop {
        let c = unsafe { *temp };
        if c == b' ' as u16 || c == b'\t' as u16 || c == b'\n' as u16 || c == b'\r' as u16 {
            temp = unsafe { temp.add(1) };
        } else {
            break;
        }
    }

    let len = unsafe { w_strlen(temp) };
    if temp != str_ptr {
        unsafe { core::ptr::copy(temp, str_ptr, len + 1) };
    }

    if len > 0 {
        let mut end = unsafe { str_ptr.add(len - 1) };
        while end >= str_ptr {
            let c = unsafe { *end };
            if c == b' ' as u16 || c == b'\t' as u16 || c == b'\n' as u16 || c == b'\r' as u16 {
                unsafe { *end = 0 };
                if end == str_ptr {
                    break;
                }
                end = unsafe { end.sub(1) };
            } else {
                break;
            }
        }
    }

    str_ptr
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strlist_split(
    str_ptr: *const c_char,
    split_ch: c_char,
    include_empty: bool,
) -> *mut *mut c_char {
    if str_ptr.is_null() {
        return core::ptr::null_mut();
    }

    let total_in_len = unsafe { c_strlen(str_ptr) };
    let bytes = unsafe { core::slice::from_raw_parts(str_ptr.cast::<u8>(), total_in_len) };
    let sep = split_ch as u8;

    let mut count = 0usize;
    let mut payload_bytes = 0usize;
    let mut start = 0usize;

    for (idx, &b) in bytes.iter().enumerate() {
        if b == sep {
            let size = idx - start;
            if size > 0 || include_empty {
                count += 1;
                payload_bytes += size + 1;
            }
            start = idx + 1;
        }
    }

    let tail = bytes.len() - start;
    if tail > 0 || include_empty {
        count += 1;
        payload_bytes += tail + 1;
    }

    let ptr_table_bytes = (count + 1) * core::mem::size_of::<*mut c_char>();
    let out = unsafe { bmalloc(ptr_table_bytes + payload_bytes).cast::<u8>() };
    let table = out.cast::<*mut c_char>();
    let mut offset = unsafe { out.add(ptr_table_bytes) };
    let mut cur_idx = 0usize;
    let mut cur_start = 0usize;

    for (idx, &b) in bytes.iter().enumerate() {
        if b == sep {
            let size = idx - cur_start;
            if size > 0 || include_empty {
                unsafe {
                    *table.add(cur_idx) = offset.cast();
                    if size > 0 {
                        core::ptr::copy_nonoverlapping(bytes[cur_start..].as_ptr(), offset, size);
                    }
                    *offset.add(size) = 0;
                    offset = offset.add(size + 1);
                }
                cur_idx += 1;
            }
            cur_start = idx + 1;
        }
    }

    let tail = bytes.len() - cur_start;
    if tail > 0 || include_empty {
        unsafe {
            *table.add(cur_idx) = offset.cast();
            if tail > 0 {
                core::ptr::copy_nonoverlapping(bytes[cur_start..].as_ptr(), offset, tail);
            }
            *offset.add(tail) = 0;
        }
        cur_idx += 1;
    }

    unsafe { *table.add(cur_idx) = core::ptr::null_mut() };
    table
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strlist_free(strlist: *mut *mut c_char) {
    unsafe { bfree(strlist.cast()) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dstr_init_copy_strref(dst: *mut Dstr, src: *const Strref) {
    unsafe {
        dstr_init_empty(dst);
        dstr_copy_strref(dst, src);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dstr_copy(dst: *mut Dstr, array: *const c_char) {
    if dst.is_null() {
        return;
    }
    if array.is_null() || unsafe { *array } == 0 {
        unsafe { dstr_free_inline(dst) };
        return;
    }

    let len = unsafe { c_strlen(array) };
    unsafe {
        dstr_ensure_capacity(dst, len + 1);
        core::ptr::copy(array, (*dst).array, len + 1);
        (*dst).len = len;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dstr_copy_strref(dst: *mut Dstr, src: *const Strref) {
    if dst.is_null() {
        return;
    }
    unsafe {
        if !(*dst).array.is_null() {
            dstr_free_inline(dst);
        }
        if !src.is_null() {
            dstr_ncopy(dst, (*src).array, (*src).len);
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dstr_ncopy(dst: *mut Dstr, array: *const c_char, len: usize) {
    if dst.is_null() {
        return;
    }
    unsafe {
        if !(*dst).array.is_null() {
            dstr_free_inline(dst);
        }
        if len == 0 || array.is_null() {
            return;
        }
        let buf = bmemdup(array.cast(), len + 1).cast::<c_char>();
        *buf.add(len) = 0;
        (*dst).array = buf;
        (*dst).len = len;
        (*dst).capacity = len + 1;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dstr_ncopy_dstr(dst: *mut Dstr, str_ptr: *const Dstr, len: usize) {
    if dst.is_null() {
        return;
    }
    unsafe {
        if str_ptr.is_null() || len == 0 || (*str_ptr).array.is_null() {
            dstr_free_inline(dst);
            return;
        }
        let newlen = len.min((*str_ptr).len);
        if dst.cast_const() == str_ptr {
            *(*dst).array.add(newlen) = 0;
            (*dst).len = newlen;
            return;
        }
        if !(*dst).array.is_null() {
            dstr_free_inline(dst);
        }
        if newlen == 0 {
            return;
        }
        let buf = bmemdup((*str_ptr).array.cast(), newlen + 1).cast::<c_char>();
        *buf.add(newlen) = 0;
        (*dst).array = buf;
        (*dst).len = newlen;
        (*dst).capacity = newlen + 1;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dstr_cat_dstr(dst: *mut Dstr, str_ptr: *const Dstr) {
    if dst.is_null() || str_ptr.is_null() {
        return;
    }
    let add_len = unsafe { (*str_ptr).len };
    if add_len == 0 {
        return;
    }
    let old_len = unsafe { (*dst).len };
    let new_len = old_len + add_len;
    unsafe {
        dstr_ensure_capacity(dst, new_len + 1);
        core::ptr::copy((*str_ptr).array, (*dst).array.add(old_len), add_len + 1);
        (*dst).len = new_len;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dstr_cat_strref(dst: *mut Dstr, str_ptr: *const Strref) {
    if !str_ptr.is_null() {
        unsafe { dstr_ncat(dst, (*str_ptr).array, (*str_ptr).len) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dstr_ncat(dst: *mut Dstr, array: *const c_char, len: usize) {
    if dst.is_null() || array.is_null() || unsafe { *array } == 0 || len == 0 {
        return;
    }
    let old_len = unsafe { (*dst).len };
    let new_len = old_len + len;
    unsafe {
        dstr_ensure_capacity(dst, new_len + 1);
        core::ptr::copy(array, (*dst).array.add(old_len), len);
        *(*dst).array.add(new_len) = 0;
        (*dst).len = new_len;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dstr_ncat_dstr(dst: *mut Dstr, str_ptr: *const Dstr, len: usize) {
    if dst.is_null() || str_ptr.is_null() || unsafe { (*str_ptr).array.is_null() || *(*str_ptr).array == 0 } || len == 0 {
        return;
    }
    let in_len = len.min(unsafe { (*str_ptr).len });
    if in_len == 0 {
        return;
    }
    let old_len = unsafe { (*dst).len };
    let new_len = old_len + in_len;
    unsafe {
        dstr_ensure_capacity(dst, new_len + 1);
        core::ptr::copy((*str_ptr).array, (*dst).array.add(old_len), in_len);
        *(*dst).array.add(new_len) = 0;
        (*dst).len = new_len;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dstr_insert(dst: *mut Dstr, idx: usize, array: *const c_char) {
    if dst.is_null() || array.is_null() || unsafe { *array } == 0 {
        return;
    }
    let old_len = unsafe { (*dst).len };
    if idx == old_len {
        unsafe { dstr_cat_cstr_inline(dst, array) };
        return;
    }
    let len = unsafe { c_strlen(array) };
    let new_len = old_len + len;
    unsafe {
        dstr_ensure_capacity(dst, new_len + 1);
        core::ptr::copy((*dst).array.add(idx), (*dst).array.add(idx + len), old_len - idx + 1);
        core::ptr::copy_nonoverlapping(array, (*dst).array.add(idx), len);
        (*dst).len = new_len;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dstr_insert_dstr(dst: *mut Dstr, idx: usize, str_ptr: *const Dstr) {
    if dst.is_null() || str_ptr.is_null() || unsafe { (*str_ptr).len } == 0 {
        return;
    }
    let old_len = unsafe { (*dst).len };
    if idx == old_len {
        unsafe { dstr_cat_dstr(dst, str_ptr) };
        return;
    }
    let add_len = unsafe { (*str_ptr).len };
    let new_len = old_len + add_len;
    unsafe {
        dstr_ensure_capacity(dst, new_len + 1);
        core::ptr::copy(
            (*dst).array.add(idx),
            (*dst).array.add(idx + add_len),
            old_len - idx + 1,
        );
        core::ptr::copy((*str_ptr).array, (*dst).array.add(idx), add_len);
        (*dst).len = new_len;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dstr_insert_ch(dst: *mut Dstr, idx: usize, ch: c_char) {
    if dst.is_null() {
        return;
    }
    let old_len = unsafe { (*dst).len };
    unsafe {
        dstr_ensure_capacity(dst, old_len + 2);
        if idx == old_len {
            *(*dst).array.add(old_len) = ch;
            *(*dst).array.add(old_len + 1) = 0;
        } else {
            core::ptr::copy(
                (*dst).array.add(idx),
                (*dst).array.add(idx + 1),
                old_len - idx + 1,
            );
            *(*dst).array.add(idx) = ch;
        }
        (*dst).len = old_len + 1;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dstr_remove(dst: *mut Dstr, idx: usize, count: usize) {
    if dst.is_null() || count == 0 {
        return;
    }
    let old_len = unsafe { (*dst).len };
    if count == old_len {
        unsafe { dstr_free_inline(dst) };
        return;
    }
    let end = idx + count;
    unsafe {
        if end == old_len {
            *(*dst).array.add(idx) = 0;
        } else {
            core::ptr::copy((*dst).array.add(end), (*dst).array.add(idx), old_len - end + 1);
        }
        (*dst).len -= count;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dstr_safe_printf(
    dst: *mut Dstr,
    format: *const c_char,
    val1: *const c_char,
    val2: *const c_char,
    val3: *const c_char,
    val4: *const c_char,
) {
    unsafe {
        dstr_copy(dst, format);
        if !val1.is_null() {
            dstr_replace(dst, c"$1".as_ptr(), val1);
        }
        if !val2.is_null() {
            dstr_replace(dst, c"$2".as_ptr(), val2);
        }
        if !val3.is_null() {
            dstr_replace(dst, c"$3".as_ptr(), val3);
        }
        if !val4.is_null() {
            dstr_replace(dst, c"$4".as_ptr(), val4);
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dstr_replace(
    str_ptr: *mut Dstr,
    find: *const c_char,
    mut replace: *const c_char,
) {
    if unsafe { dstr_is_empty_inline(str_ptr) } || find.is_null() {
        return;
    }
    if replace.is_null() {
        replace = c"".as_ptr();
    }

    let find_len = unsafe { c_strlen(find) };
    if find_len == 0 {
        return;
    }
    let replace_len = unsafe { c_strlen(replace) };

    let d = unsafe { &mut *str_ptr };
    let hay = unsafe { core::slice::from_raw_parts(d.array.cast::<u8>(), d.len) };
    let needle = unsafe { core::slice::from_raw_parts(find.cast::<u8>(), find_len) };
    let rep = unsafe { core::slice::from_raw_parts(replace.cast::<u8>(), replace_len) };

    // Single-pass scan + exact allocation when replacements exist
    let mut positions = Vec::new();
    let mut pos = 0usize;
    while pos + find_len <= hay.len() {
        if let Some(rel) = hay[pos..].windows(find_len).position(|w| w == needle) {
            let match_idx = pos + rel;
            positions.push(match_idx);
            pos = match_idx + find_len;
        } else {
            break;
        }
    }

    if positions.is_empty() {
        return;
    }

    if replace_len == find_len {
        for idx in positions {
            unsafe {
                core::ptr::copy_nonoverlapping(rep.as_ptr(), d.array.add(idx).cast::<u8>(), replace_len);
            }
        }
        return;
    }

    let new_len = hay.len() - positions.len() * find_len + positions.len() * replace_len;
    let mut out = Vec::with_capacity(new_len + 1);
    let mut last = 0usize;
    for idx in positions {
        out.extend_from_slice(&hay[last..idx]);
        out.extend_from_slice(rep);
        last = idx + find_len;
    }
    out.extend_from_slice(&hay[last..]);

    unsafe {
        dstr_ensure_capacity(str_ptr, new_len + 1);
        core::ptr::copy_nonoverlapping(out.as_ptr(), (*str_ptr).array.cast::<u8>(), new_len);
        *(*str_ptr).array.add(new_len) = 0;
        (*str_ptr).len = new_len;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dstr_depad(dst: *mut Dstr) {
    if dst.is_null() {
        return;
    }
    let d = unsafe { &mut *dst };
    if !d.array.is_null() {
        d.array = unsafe { strdepad(d.array) };
        if unsafe { *d.array } != 0 {
            d.len = unsafe { c_strlen(d.array) };
        } else {
            unsafe { dstr_free_inline(dst) };
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dstr_left(dst: *mut Dstr, str_ptr: *const Dstr, pos: usize) {
    if dst.is_null() || str_ptr.is_null() {
        return;
    }
    unsafe {
        dstr_resize_inline(dst, pos);
        if dst.cast_const() != str_ptr && pos > 0 && !(*str_ptr).array.is_null() {
            core::ptr::copy_nonoverlapping((*str_ptr).array, (*dst).array, pos);
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dstr_mid(
    dst: *mut Dstr,
    str_ptr: *const Dstr,
    start: usize,
    count: usize,
) {
    if dst.is_null() || str_ptr.is_null() {
        return;
    }
    if count == 0 {
        unsafe { dstr_free_inline(dst) };
        return;
    }
    unsafe {
        if dst.cast_const() == str_ptr {
            core::ptr::copy((*dst).array.add(start), (*dst).array, count);
            *(*dst).array.add(count) = 0;
            (*dst).len = count;
        } else {
            dstr_ncopy(dst, (*str_ptr).array.add(start), count);
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dstr_right(dst: *mut Dstr, str_ptr: *const Dstr, pos: usize) {
    if dst.is_null() || str_ptr.is_null() {
        return;
    }
    let count = unsafe { (*str_ptr).len.saturating_sub(pos) };
    unsafe { dstr_mid(dst, str_ptr, pos, count) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dstr_from_mbs(dst: *mut Dstr, mbstr: *const c_char) {
    if dst.is_null() {
        return;
    }
    unsafe {
        dstr_free_inline(dst);
        let len = os_mbs_to_utf8_ptr(mbstr, 0, &mut (*dst).array);
        (*dst).len = len;
        if !(*dst).array.is_null() {
            (*dst).capacity = len + 1;
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dstr_to_mbs(str_ptr: *const Dstr) -> *mut c_char {
    if str_ptr.is_null() {
        return core::ptr::null_mut();
    }
    let mut dst = core::ptr::null_mut();
    unsafe { os_mbs_to_utf8_ptr((*str_ptr).array, (*str_ptr).len, &mut dst) };
    dst
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dstr_to_wcs(str_ptr: *const Dstr) -> *mut u16 {
    if str_ptr.is_null() {
        return core::ptr::null_mut();
    }
    let mut dst = core::ptr::null_mut();
    unsafe { os_utf8_to_wcs_ptr((*str_ptr).array, (*str_ptr).len, &mut dst) };
    dst
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dstr_from_wcs(dst: *mut Dstr, wstr: *const u16) {
    if dst.is_null() || wstr.is_null() {
        if !dst.is_null() {
            unsafe { dstr_free_inline(dst) };
        }
        return;
    }
    let len = unsafe { wchar_to_utf8(wstr, 0, core::ptr::null_mut(), 0, 0) };
    if len > 0 {
        unsafe {
            dstr_resize_inline(dst, len);
            wchar_to_utf8(wstr, 0, (*dst).array, len + 1, 0);
        }
    } else {
        unsafe { dstr_free_inline(dst) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dstr_to_upper(str_ptr: *mut Dstr) {
    if unsafe { dstr_is_empty_inline(str_ptr) } {
        return;
    }
    let d = unsafe { &mut *str_ptr };
    let bytes = unsafe { core::slice::from_raw_parts_mut(d.array.cast::<u8>(), d.len) };
    if bytes.iter().all(|&b| b < 0x80) {
        bytes.make_ascii_uppercase();
        return;
    }

    if let Ok(s) = core::str::from_utf8(bytes) {
        let upper = s.to_uppercase();
        unsafe { dstr_ncopy(str_ptr, upper.as_ptr().cast(), upper.len()) };
        return;
    }

    let wstr = unsafe { dstr_to_wcs(str_ptr) };
    if wstr.is_null() {
        return;
    }
    let mut p = wstr;
    unsafe {
        while *p != 0 {
            *p = w_ascii_toupper(*p);
            p = p.add(1);
        }
        dstr_from_wcs(str_ptr, wstr);
        bfree(wstr.cast());
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn dstr_to_lower(str_ptr: *mut Dstr) {
    if unsafe { dstr_is_empty_inline(str_ptr) } {
        return;
    }
    let d = unsafe { &mut *str_ptr };
    let bytes = unsafe { core::slice::from_raw_parts_mut(d.array.cast::<u8>(), d.len) };
    if bytes.iter().all(|&b| b < 0x80) {
        bytes.make_ascii_lowercase();
        return;
    }

    if let Ok(s) = core::str::from_utf8(bytes) {
        let lower = s.to_lowercase();
        unsafe { dstr_ncopy(str_ptr, lower.as_ptr().cast(), lower.len()) };
        return;
    }

    let wstr = unsafe { dstr_to_wcs(str_ptr) };
    if wstr.is_null() {
        return;
    }
    let mut p = wstr;
    unsafe {
        while *p != 0 {
            *p = w_ascii_tolower(*p);
            p = p.add(1);
        }
        dstr_from_wcs(str_ptr, wstr);
        bfree(wstr.cast());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::ffi::CStr;

    #[test]
    fn dstr_ops_and_unicode_case() {
        let mut s = Dstr {
            array: core::ptr::null_mut(),
            len: 0,
            capacity: 0,
        };
        unsafe {
            dstr_copy(&mut s, c"hello $1 $2".as_ptr());
            dstr_replace(&mut s, c"$1".as_ptr(), c"world".as_ptr());
            dstr_replace(&mut s, c"$2".as_ptr(), c"OBS".as_ptr());
            assert_eq!(CStr::from_ptr(s.array).to_str().unwrap(), "hello world OBS");

            dstr_mid(&mut s, &s, 6, 5);
            assert_eq!(CStr::from_ptr(s.array).to_str().unwrap(), "world");

            dstr_insert(&mut s, 5, c"!".as_ptr());
            dstr_to_upper(&mut s);
            assert_eq!(CStr::from_ptr(s.array).to_str().unwrap(), "WORLD!");

            dstr_free_inline(&mut s);
        }
    }

    #[test]
    fn cmp_and_split_match_c() {
        unsafe {
            assert_eq!(astrcmpi(c"AbC".as_ptr(), c"abc".as_ptr()), 0);
            assert_eq!(astrcmp_n(c"abcdef".as_ptr(), c"abcxyz".as_ptr(), 3), 0);
            assert!(!astrstri(c"Hello World".as_ptr(), c"WORLD".as_ptr()).is_null());

            let list = strlist_split(c"a,,b,c".as_ptr(), b',' as c_char, false);
            assert_eq!(CStr::from_ptr(*list).to_str().unwrap(), "a");
            assert_eq!(CStr::from_ptr(*list.add(1)).to_str().unwrap(), "b");
            assert_eq!(CStr::from_ptr(*list.add(2)).to_str().unwrap(), "c");
            assert!((*list.add(3)).is_null());
            strlist_free(list);
        }
    }
}
