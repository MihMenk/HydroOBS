//! Fast ASCII/slice lexer and `strref` helpers replacing `libobs/util/lexer.c`.

use core::ffi::{CStr, c_char, c_int};
use std::fmt::Write as _;

use crate::bmem::{bfree, bmalloc, bmemdup, brealloc};

pub const LEX_ERROR: c_int = 0;
pub const LEX_WARNING: c_int = 1;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct Strref {
    pub array: *const c_char,
    pub len: usize,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum BaseTokenType {
    None = 0,
    Alpha = 1,
    Digit = 2,
    Whitespace = 3,
    Other = 4,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct BaseToken {
    pub text: Strref,
    pub token_type: BaseTokenType,
    pub passed_whitespace: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct Lexer {
    pub text: *mut c_char,
    pub offset: *const c_char,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum IgnoreWhitespace {
    ParseWhitespace = 0,
    IgnoreWhitespace = 1,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct ErrorItem {
    pub error: *mut c_char,
    pub file: *const c_char,
    pub row: u32,
    pub column: u32,
    pub level: c_int,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct ErrorDArray {
    pub array: *mut ErrorItem,
    pub num: usize,
    pub capacity: usize,
}

#[repr(C)]
pub struct ErrorData {
    pub errors: ErrorDArray,
}

#[inline]
fn strref_is_empty(s: *const Strref) -> bool {
    if s.is_null() {
        return true;
    }
    let s = unsafe { &*s };
    s.array.is_null() || s.len == 0 || unsafe { *s.array } == 0
}

#[inline]
unsafe fn strref_bytes<'a>(s: *const Strref) -> &'a [u8] {
    if s.is_null() {
        return &[];
    }
    let s = unsafe { &*s };
    if s.array.is_null() || s.len == 0 {
        return &[];
    }
    unsafe { core::slice::from_raw_parts(s.array.cast::<u8>(), s.len) }
}

#[inline]
fn cmp_slices_with(a: &[u8], b: &[u8], case_insensitive: bool) -> c_int {
    let min_len = a.len().min(b.len());
    for i in 0..min_len {
        let ca = if case_insensitive {
            a[i].to_ascii_uppercase() as i8 as c_int
        } else {
            a[i] as i8 as c_int
        };
        let cb = if case_insensitive {
            b[i].to_ascii_uppercase() as i8 as c_int
        } else {
            b[i] as i8 as c_int
        };
        if ca < cb {
            return -1;
        }
        if ca > cb {
            return 1;
        }
    }
    if a.len() < b.len() {
        -1
    } else if a.len() > b.len() {
        1
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strref_cmp(str1: *const Strref, str2: *const c_char) -> c_int {
    if strref_is_empty(str1) {
        return if str2.is_null() || unsafe { *str2 } == 0 {
            0
        } else {
            -1
        };
    }
    let a = unsafe { strref_bytes(str1) };
    let b = if str2.is_null() {
        &[]
    } else {
        unsafe { CStr::from_ptr(str2) }.to_bytes()
    };
    cmp_slices_with(a, b, false)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strref_cmpi(str1: *const Strref, str2: *const c_char) -> c_int {
    if strref_is_empty(str1) {
        return if str2.is_null() || unsafe { *str2 } == 0 {
            0
        } else {
            -1
        };
    }
    let a = unsafe { strref_bytes(str1) };
    let b = if str2.is_null() {
        &[]
    } else {
        unsafe { CStr::from_ptr(str2) }.to_bytes()
    };
    cmp_slices_with(a, b, true)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strref_cmp_strref(str1: *const Strref, str2: *const Strref) -> c_int {
    if strref_is_empty(str1) {
        return if strref_is_empty(str2) { 0 } else { -1 };
    }
    if strref_is_empty(str2) {
        return -1;
    }
    cmp_slices_with(
        unsafe { strref_bytes(str1) },
        unsafe { strref_bytes(str2) },
        false,
    )
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn strref_cmpi_strref(str1: *const Strref, str2: *const Strref) -> c_int {
    if strref_is_empty(str1) {
        return if strref_is_empty(str2) { 0 } else { -1 };
    }
    if strref_is_empty(str2) {
        return -1;
    }
    cmp_slices_with(
        unsafe { strref_bytes(str1) },
        unsafe { strref_bytes(str2) },
        true,
    )
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn valid_int_str(str_ptr: *const c_char, mut n: usize) -> bool {
    if str_ptr.is_null() {
        return false;
    }
    if unsafe { *str_ptr } == 0 {
        return false;
    }
    let mut ptr = str_ptr.cast::<u8>();
    if n == 0 {
        n = unsafe { CStr::from_ptr(str_ptr) }.to_bytes().len();
    }
    unsafe {
        if *ptr == b'-' || *ptr == b'+' {
            ptr = ptr.add(1);
        }
        loop {
            let b = *ptr;
            if !b.is_ascii_digit() {
                return false;
            }
            ptr = ptr.add(1);
            n = n.saturating_sub(1);
            if *ptr == 0 || n == 0 {
                break;
            }
        }
        true
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn valid_float_str(str_ptr: *const c_char, mut n: usize) -> bool {
    if str_ptr.is_null() {
        return false;
    }
    if unsafe { *str_ptr } == 0 {
        return false;
    }
    let mut ptr = str_ptr.cast::<u8>();
    if n == 0 {
        n = unsafe { CStr::from_ptr(str_ptr) }.to_bytes().len();
    }
    unsafe {
        if *ptr == b'-' || *ptr == b'+' {
            ptr = ptr.add(1);
        }
        let mut found_num = false;
        let mut found_exp = false;
        let mut found_dec = false;
        loop {
            match *ptr {
                b'.' => {
                    if found_dec || found_exp || !found_num {
                        return false;
                    }
                    found_dec = true;
                }
                b'e' => {
                    if found_exp || !found_num {
                        return false;
                    }
                    found_exp = true;
                    found_num = false;
                }
                b'-' | b'+' => {
                    if !found_exp || !found_num {
                        return false;
                    }
                }
                b'0'..=b'9' => {
                    found_num = true;
                }
                _ => return false,
            }
            ptr = ptr.add(1);
            n = n.saturating_sub(1);
            if *ptr == 0 || n == 0 {
                break;
            }
        }
        found_num
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn error_data_add(
    data: *mut ErrorData,
    file: *const c_char,
    row: u32,
    column: u32,
    msg: *const c_char,
    level: c_int,
) {
    if data.is_null() {
        return;
    }
    let err_dup = if msg.is_null() {
        core::ptr::null_mut()
    } else {
        let len = unsafe { CStr::from_ptr(msg) }.to_bytes_with_nul().len();
        unsafe { bmemdup(msg.cast(), len).cast::<c_char>() }
    };

    let ed = unsafe { &mut *data };
    if ed.errors.num == ed.errors.capacity {
        let new_cap = (ed.errors.capacity * 2).max(4);
        let bytes = new_cap * core::mem::size_of::<ErrorItem>();
        ed.errors.array = unsafe { brealloc(ed.errors.array.cast(), bytes).cast() };
        ed.errors.capacity = new_cap;
    }
    let idx = ed.errors.num;
    ed.errors.num += 1;
    unsafe {
        ed.errors.array.add(idx).write(ErrorItem {
            error: err_dup,
            file,
            row,
            column,
            level,
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn error_data_buildstring(ed: *mut ErrorData) -> *mut c_char {
    if ed.is_null() {
        return core::ptr::null_mut();
    }
    let ed = unsafe { &*ed };
    if ed.errors.num == 0 || ed.errors.array.is_null() {
        return core::ptr::null_mut();
    }
    let mut out = String::with_capacity(ed.errors.num * 64 + 1);
    let items = unsafe { core::slice::from_raw_parts(ed.errors.array, ed.errors.num) };
    for item in items {
        let file = if item.file.is_null() {
            "(null)"
        } else {
            &unsafe { CStr::from_ptr(item.file) }.to_string_lossy()
        };
        let err = if item.error.is_null() {
            ""
        } else {
            &unsafe { CStr::from_ptr(item.error) }.to_string_lossy()
        };
        let _ = writeln!(out, "{file} ({}, {}): {err}", item.row, item.column);
    }
    let bytes = out.as_bytes();
    let ptr = unsafe { bmalloc(bytes.len() + 1).cast::<u8>() };
    if !bytes.is_empty() {
        unsafe { core::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len()) };
    }
    unsafe { *ptr.add(bytes.len()) = 0 };
    ptr.cast()
}

#[inline(always)]
const fn is_ws(ch: u8) -> bool {
    matches!(ch, b' ' | b'\r' | b'\t' | b'\n')
}

#[inline(always)]
const fn is_nl(ch: u8) -> bool {
    matches!(ch, b'\r' | b'\n')
}

#[inline(always)]
const fn is_nl_pair(a: u8, b: u8) -> bool {
    (a == b'\r' && b == b'\n') || (a == b'\n' && b == b'\r')
}

#[inline(always)]
const fn char_token_type(ch: u8) -> BaseTokenType {
    if is_ws(ch) {
        BaseTokenType::Whitespace
    } else if ch >= b'0' && ch <= b'9' {
        BaseTokenType::Digit
    } else if (ch >= b'a' && ch <= b'z') || (ch >= b'A' && ch <= b'Z') {
        BaseTokenType::Alpha
    } else {
        BaseTokenType::Other
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn lexer_getbasetoken(
    lex: *mut Lexer,
    token: *mut BaseToken,
    iws: IgnoreWhitespace,
) -> bool {
    if lex.is_null() || token.is_null() {
        return false;
    }
    let lex = unsafe { &mut *lex };
    let mut offset = lex.offset.cast::<u8>();
    if offset.is_null() {
        return false;
    }

    let ignore_ws = iws == IgnoreWhitespace::IgnoreWhitespace;
    let mut token_start: *const u8 = core::ptr::null();
    let mut cur_type = BaseTokenType::None;

    unsafe {
        while *offset != 0 {
            let ch = *offset;
            offset = offset.add(1);
            let new_type = char_token_type(ch);

            if cur_type == BaseTokenType::None {
                if new_type == BaseTokenType::Whitespace && ignore_ws {
                    continue;
                }
                token_start = offset.sub(1);
                cur_type = new_type;

                if cur_type != BaseTokenType::Digit && cur_type != BaseTokenType::Alpha {
                    if is_nl(ch) && is_nl_pair(ch, *offset) {
                        offset = offset.add(1);
                    }
                    break;
                }
            } else if cur_type != new_type {
                offset = offset.sub(1);
                break;
            }
        }
    }

    lex.offset = offset.cast();
    if !token_start.is_null() && offset > token_start {
        let len = (offset as usize) - (token_start as usize);
        let tok = unsafe { &mut *token };
        tok.text = Strref {
            array: token_start.cast(),
            len,
        };
        tok.token_type = cur_type;
        true
    } else {
        false
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn lexer_getstroffset(
    lex: *const Lexer,
    str_ptr: *const c_char,
    row: *mut u32,
    col: *mut u32,
) {
    if lex.is_null() || str_ptr.is_null() {
        return;
    }
    let lex = unsafe { &*lex };
    if lex.text.is_null() || (str_ptr as usize) < (lex.text as usize) {
        return;
    }

    let slice = unsafe {
        core::slice::from_raw_parts(
            lex.text.cast::<u8>(),
            (str_ptr as usize) - (lex.text as usize),
        )
    };

    let mut cur_row = 1u32;
    let mut cur_col = 1u32;
    let mut i = 0usize;
    while i < slice.len() {
        let b = slice[i];
        if is_nl(b) {
            if i + 1 < slice.len() && is_nl_pair(b, slice[i + 1]) {
                i += 1;
            }
            cur_col = 1;
            cur_row += 1;
        } else {
            cur_col += 1;
        }
        i += 1;
    }

    if !row.is_null() {
        unsafe { *row = cur_row };
    }
    if !col.is_null() {
        unsafe { *col = cur_col };
    }
}

#[allow(dead_code)]
fn _keep_bfree_linked(p: *mut core::ffi::c_void) {
    unsafe { bfree(p) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    #[test]
    fn basetoken_and_line_offsets_work() {
        let src = CString::new("float x = 1.5;\nint y2 = x;").unwrap();
        let mut lex = Lexer {
            text: src.as_ptr().cast_mut(),
            offset: src.as_ptr(),
        };
        let mut tok = BaseToken {
            text: Strref {
                array: core::ptr::null(),
                len: 0,
            },
            token_type: BaseTokenType::None,
            passed_whitespace: false,
        };
        unsafe {
            assert!(lexer_getbasetoken(&mut lex, &mut tok, IgnoreWhitespace::IgnoreWhitespace));
            assert_eq!(tok.token_type, BaseTokenType::Alpha);
            assert_eq!(strref_cmp(&tok.text, c"float".as_ptr()), 0);
            assert_eq!(strref_cmpi(&tok.text, c"FLOAT".as_ptr()), 0);

            assert!(lexer_getbasetoken(&mut lex, &mut tok, IgnoreWhitespace::IgnoreWhitespace));
            assert_eq!(strref_cmp(&tok.text, c"x".as_ptr()), 0);

            let mut row = 0u32;
            let mut col = 0u32;
            let line2 = src.as_ptr().add("float x = 1.5;\n".len());
            lexer_getstroffset(&lex, line2, &mut row, &mut col);
            assert_eq!((row, col), (2, 1));

            assert!(valid_int_str(c"-42".as_ptr(), 0));
            assert!(!valid_int_str(c"12a".as_ptr(), 0));
            assert!(valid_float_str(c"-3.14e2".as_ptr(), 0));
            assert!(valid_float_str(c"0.25".as_ptr(), 0));
            assert!(!valid_float_str(c"1.2.3".as_ptr(), 0));
        }
    }
}
