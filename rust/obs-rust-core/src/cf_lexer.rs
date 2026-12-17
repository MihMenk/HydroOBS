//! C-family lexer and preprocessor replacing `libobs/util/cf-lexer.c`.
//!
//! Preserves exact C ABI (`cf-lexer.h`) for `struct cf_token`, `struct cf_lexer`,
//! `struct cf_def`, and `struct cf_preprocessor`.

use core::ffi::{CStr, c_char, c_int};

use crate::bmem::{bfree, bmalloc, bmemdup, brealloc};
use crate::dstr::{Dstr, dstr_free_inline, dstr_init_copy_strref, dstr_init_empty, dstr_mid, dstr_ncopy, dstr_insert_dstr, dstr_safe_printf, dstr_copy_strref};
use crate::lexer::{
    BaseToken, BaseTokenType, ErrorData, IgnoreWhitespace, LEX_ERROR, LEX_WARNING, Lexer, Strref,
    error_data_add, lexer_getbasetoken, lexer_getstroffset, strref_cmp, strref_cmp_strref,
};

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum CfTokenType {
    None = 0,
    Name = 1,
    Num = 2,
    SpaceTab = 3,
    Newline = 4,
    String = 5,
    Other = 6,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct CfToken {
    pub lex: *const CfLexer,
    pub str_ref: Strref,
    pub unmerged_str: Strref,
    pub token_type: CfTokenType,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct DArray<T> {
    pub array: *mut T,
    pub num: usize,
    pub capacity: usize,
}

impl<T> DArray<T> {
    #[inline]
    pub const fn empty() -> Self {
        Self {
            array: core::ptr::null_mut(),
            num: 0,
            capacity: 0,
        }
    }

    #[inline]
    pub unsafe fn free(&mut self) {
        unsafe { bfree(self.array.cast()) };
        self.array = core::ptr::null_mut();
        self.num = 0;
        self.capacity = 0;
    }

    #[inline]
    pub unsafe fn reserve(&mut self, new_cap: usize) {
        if new_cap <= self.capacity {
            return;
        }
        let old_bytes = self.capacity * core::mem::size_of::<T>();
        let new_bytes = new_cap * core::mem::size_of::<T>();
        let ptr = unsafe { brealloc(self.array.cast(), new_bytes).cast::<u8>() };
        if new_bytes > old_bytes {
            unsafe { core::ptr::write_bytes(ptr.add(old_bytes), 0, new_bytes - old_bytes) };
        }
        self.array = ptr.cast::<T>();
        self.capacity = new_cap;
    }

    #[inline]
    pub unsafe fn push_back(&mut self, val: &T) {
        if self.num == self.capacity {
            let next_cap = if self.capacity == 0 { 1 } else { self.capacity * 2 };
            unsafe { self.reserve(next_cap) };
        }
        unsafe {
            core::ptr::copy_nonoverlapping(val, self.array.add(self.num), 1);
        }
        self.num += 1;
    }

    #[inline]
    pub unsafe fn push_back_new(&mut self) -> *mut T {
        if self.num == self.capacity {
            let next_cap = if self.capacity == 0 { 1 } else { self.capacity * 2 };
            unsafe { self.reserve(next_cap) };
        }
        let slot = unsafe { self.array.add(self.num) };
        self.num += 1;
        slot
    }

    #[inline]
    pub unsafe fn erase(&mut self, idx: usize) {
        if idx >= self.num {
            return;
        }
        let rem = self.num - idx - 1;
        if rem > 0 {
            unsafe {
                core::ptr::copy(self.array.add(idx + 1), self.array.add(idx), rem);
            }
        }
        self.num -= 1;
    }
}

#[repr(C)]
pub struct CfLexer {
    pub file: *mut c_char,
    pub base_lexer: Lexer,
    pub reformatted: *mut c_char,
    pub write_offset: *mut c_char,
    pub tokens: DArray<CfToken>,
    pub unexpected_eof: bool,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct CfDef {
    pub name: CfToken,
    pub params: DArray<CfToken>,
    pub tokens: DArray<CfToken>,
    pub macro_: bool,
}

#[repr(C)]
pub struct CfPreprocessor {
    pub lex: *mut CfLexer,
    pub ed: *mut ErrorData,
    pub defines: DArray<CfDef>,
    pub sys_include_dirs: DArray<*mut c_char>,
    pub dependencies: DArray<CfLexer>,
    pub tokens: DArray<CfToken>,
    pub ignore_state: bool,
}

#[repr(C)]
struct MacroParam {
    name: CfToken,
    tokens: DArray<CfToken>,
}

#[repr(C)]
struct MacroParams {
    params: DArray<MacroParam>,
}

#[inline]
fn is_space_or_tab(ch: u8) -> bool {
    ch == b' ' || ch == b'\t'
}

#[inline]
fn is_newline(ch: u8) -> bool {
    ch == b'\r' || ch == b'\n'
}

#[inline]
fn is_newline_pair(a: u8, b: u8) -> bool {
    (a == b'\r' && b == b'\n') || (a == b'\n' && b == b'\r')
}

#[inline]
unsafe fn newline_size(ptr: *const c_char) -> usize {
    let a = unsafe { *ptr as u8 };
    let b = unsafe { *ptr.add(1) as u8 };
    if is_newline_pair(a, b) { 2 } else { 1 }
}

#[inline]
unsafe fn c_strlen(mut p: *const c_char) -> usize {
    if p.is_null() {
        return 0;
    }
    let mut n = 0usize;
    while unsafe { *p } != 0 {
        p = unsafe { p.add(1) };
        n += 1;
    }
    n
}

#[inline]
unsafe fn bstrdup_opt(s: *const c_char) -> *mut c_char {
    if s.is_null() {
        return core::ptr::null_mut();
    }
    let len = unsafe { c_strlen(s) };
    unsafe { bmemdup(s.cast(), len + 1).cast() }
}

#[inline]
fn cf_token_zero() -> CfToken {
    CfToken {
        lex: core::ptr::null(),
        str_ref: Strref {
            array: core::ptr::null(),
            len: 0,
        },
        unmerged_str: Strref {
            array: core::ptr::null(),
            len: 0,
        },
        token_type: CfTokenType::None,
    }
}

#[inline]
unsafe fn strref_add(dst: *mut Strref, add: *const Strref) {
    unsafe {
        if (*dst).array.is_null() {
            (*dst).array = (*add).array;
        }
        (*dst).len += (*add).len;
    }
}

#[inline]
fn strref_cstr(ref_ptr: &Strref, lit: &[u8]) -> i32 {
    unsafe { strref_cmp(ref_ptr, lit.as_ptr().cast()) }
}

#[inline]
fn cf_convert_from_escape_literal(dst: &mut Vec<u8>, src: &[u8], idx: &mut usize) {
    if *idx >= src.len() {
        return;
    }
    let ch = src[*idx];
    *idx += 1;
    match ch {
        b'\'' => dst.push(b'\''),
        b'"' => dst.push(b'"'),
        b'?' => dst.push(b'?'),
        b'\\' => dst.push(b'\\'),
        b'0' => dst.push(0),
        b'a' => dst.push(0x07),
        b'b' => dst.push(0x08),
        b'f' => dst.push(0x0C),
        b'n' => dst.push(b'\n'),
        b'r' => dst.push(b'\r'),
        b't' => dst.push(b'\t'),
        b'v' => dst.push(0x0B),
        b'X' | b'x' => {
            let mut val = 0u32;
            let mut p = *idx;
            while p < src.len() && src[p].is_ascii_hexdigit() {
                val = val
                    .wrapping_mul(16)
                    .wrapping_add(match src[p] {
                        b'0'..=b'9' => (src[p] - b'0') as u32,
                        b'a'..=b'f' => (src[p] - b'a' + 10) as u32,
                        b'A'..=b'F' => (src[p] - b'A' + 10) as u32,
                        _ => 0,
                    });
                p += 1;
            }
            dst.push((val & 0xFF) as u8);
            *idx = (*idx + 2).min(src.len());
        }
        other if other.is_ascii_digit() => {
            let mut val = 0u32;
            let mut p = *idx;
            while p < src.len() && (b'0'..=b'7').contains(&src[p]) {
                val = val.wrapping_mul(8).wrapping_add((src[p] - b'0') as u32);
                p += 1;
            }
            dst.push((val & 0xFF) as u8);
            *idx = (*idx + 3).min(src.len());
        }
        _ => {}
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cf_literal_to_str(literal: *const c_char, mut count: usize) -> *mut c_char {
    if literal.is_null() {
        return core::ptr::null_mut();
    }
    if count == 0 {
        count = unsafe { c_strlen(literal) };
    }
    if count < 2 {
        return core::ptr::null_mut();
    }
    let slice = unsafe { core::slice::from_raw_parts(literal.cast::<u8>(), count) };
    if slice[0] != slice[count - 1] || (slice[0] != b'"' && slice[0] != b'\'') {
        return core::ptr::null_mut();
    }

    let inner = &slice[1..count - 1];
    let mut out = Vec::with_capacity(count);
    let mut idx = 0usize;
    while idx < inner.len() && inner[idx] != 0 {
        if inner[idx] == b'\\' {
            idx += 1;
            cf_convert_from_escape_literal(&mut out, inner, &mut idx);
        } else {
            out.push(inner[idx]);
            idx += 1;
        }
    }
    out.push(0);

    let buf = unsafe { bmalloc(count).cast::<u8>() };
    unsafe {
        core::ptr::write_bytes(buf, 0, count);
        let copy_len = out.len().min(count);
        core::ptr::copy_nonoverlapping(out.as_ptr(), buf, copy_len);
    }
    buf.cast()
}

fn cf_is_token_break(start_token: &mut BaseToken, token: &BaseToken) -> bool {
    match start_token.token_type {
        BaseTokenType::Alpha => {
            if token.token_type == BaseTokenType::Other
                || token.token_type == BaseTokenType::Whitespace
            {
                return true;
            }
        }
        BaseTokenType::Digit => {
            if token.token_type == BaseTokenType::Whitespace
                || (token.token_type == BaseTokenType::Other
                    && unsafe { *token.text.array } != b'.' as c_char)
            {
                return true;
            }
        }
        BaseTokenType::Whitespace => {
            if is_space_or_tab(unsafe { *start_token.text.array as u8 })
                && is_space_or_tab(unsafe { *token.text.array as u8 })
            {
                return false;
            }
            return true;
        }
        BaseTokenType::Other => {
            if unsafe { *start_token.text.array } == b'.' as c_char
                && token.token_type == BaseTokenType::Digit
            {
                start_token.token_type = BaseTokenType::Digit;
                return false;
            }
            return true;
        }
        BaseTokenType::None => return true,
    }
    false
}

#[inline]
unsafe fn cf_is_splice(array: *const c_char) -> bool {
    unsafe { *array == b'\\' as c_char && is_newline(*array.add(1) as u8) }
}

#[inline]
unsafe fn cf_pass_any_splices(parray: &mut *const c_char) {
    while unsafe { cf_is_splice(*parray) } {
        let step = 1 + unsafe { newline_size((*parray).add(1)) };
        *parray = unsafe { (*parray).add(step) };
    }
}

#[inline]
unsafe fn cf_is_comment(array: *const c_char) -> bool {
    let mut offset = array;
    if unsafe { *offset } == b'/' as c_char {
        offset = unsafe { offset.add(1) };
        unsafe { cf_pass_any_splices(&mut offset) };
        let ch = unsafe { *offset as u8 };
        return ch == b'*' || ch == b'/';
    }
    false
}

unsafe fn cf_lexer_process_comment(lex: &mut CfLexer, out_token: &mut CfToken) -> bool {
    if !unsafe { cf_is_comment(out_token.unmerged_str.array) } {
        return false;
    }

    let mut offset = lex.base_lexer.offset;
    unsafe { cf_pass_any_splices(&mut offset) };

    unsafe {
        *lex.write_offset = b' ' as c_char;
        *lex.write_offset.add(1) = 0;
        lex.write_offset = lex.write_offset.add(1);
    }
    out_token.str_ref.len = 1;

    if unsafe { *offset } == b'/' as c_char {
        loop {
            offset = unsafe { offset.add(1) };
            let ch = unsafe { *offset as u8 };
            if ch == 0 || is_newline(ch) {
                break;
            }
            unsafe { cf_pass_any_splices(&mut offset) };
        }
    } else if unsafe { *offset } == b'*' as c_char {
        let mut was_star = false;
        lex.unexpected_eof = true;

        loop {
            offset = unsafe { offset.add(1) };
            if unsafe { *offset } == 0 {
                break;
            }
            unsafe { cf_pass_any_splices(&mut offset) };
            if was_star && unsafe { *offset } == b'/' as c_char {
                offset = unsafe { offset.add(1) };
                lex.unexpected_eof = false;
                break;
            } else {
                was_star = unsafe { *offset } == b'*' as c_char;
            }
        }
    }

    out_token.unmerged_str.len += (offset as usize) - (out_token.unmerged_str.array as usize);
    out_token.token_type = CfTokenType::SpaceTab;
    lex.base_lexer.offset = offset;
    true
}

#[inline]
unsafe fn cf_lexer_write_strref(lex: &mut CfLexer, ref_val: &Strref) {
    unsafe {
        if ref_val.len > 0 {
            core::ptr::copy_nonoverlapping(ref_val.array, lex.write_offset, ref_val.len);
        }
        *lex.write_offset.add(ref_val.len) = 0;
        lex.write_offset = lex.write_offset.add(ref_val.len);
    }
}

unsafe fn cf_lexer_is_include(lex: &CfLexer) -> bool {
    let mut found_include_import = false;
    let mut found_preprocessor = false;

    let mut i = lex.tokens.num;
    while i > 0 {
        i -= 1;
        let token = unsafe { &*lex.tokens.array.add(i) };
        let first = unsafe { *token.str_ref.array as u8 };

        if is_space_or_tab(first) {
            continue;
        }
        if !found_include_import {
            if strref_cstr(&token.str_ref, b"include\0") != 0
                && strref_cstr(&token.str_ref, b"import\0") != 0
            {
                break;
            }
            found_include_import = true;
        } else if !found_preprocessor {
            if first != b'#' {
                break;
            }
            found_preprocessor = true;
        } else {
            return is_newline(first);
        }
    }

    found_preprocessor && found_include_import
}

unsafe fn cf_lexer_getstrtoken(
    lex: &mut CfLexer,
    out_token: &mut CfToken,
    delimiter: u8,
    allow_escaped_delimiters: bool,
) {
    let mut offset = lex.base_lexer.offset;
    let mut escaped = false;

    out_token.unmerged_str.len += 1;
    out_token.str_ref.len += 1;
    unsafe { cf_lexer_write_strref(lex, &out_token.unmerged_str) };

    while unsafe { *offset } != 0 {
        unsafe { cf_pass_any_splices(&mut offset) };
        let ch = unsafe { *offset as u8 };
        if ch == delimiter {
            if !escaped {
                unsafe {
                    *lex.write_offset = ch as c_char;
                    lex.write_offset = lex.write_offset.add(1);
                }
                out_token.str_ref.len += 1;
                offset = unsafe { offset.add(1) };
                break;
            }
        } else if is_newline(ch) {
            break;
        }

        unsafe {
            *lex.write_offset = ch as c_char;
            lex.write_offset = lex.write_offset.add(1);
        }
        out_token.str_ref.len += 1;

        escaped = allow_escaped_delimiters && ch == b'\\';
        offset = unsafe { offset.add(1) };
    }

    unsafe { *lex.write_offset = 0 };
    out_token.unmerged_str.len += (offset as usize) - (out_token.unmerged_str.array as usize);
    out_token.token_type = CfTokenType::String;
    lex.base_lexer.offset = offset;
}

unsafe fn cf_lexer_process_string(lex: &mut CfLexer, out_token: &mut CfToken) -> bool {
    let ch = unsafe { *out_token.unmerged_str.array as u8 };
    if ch == b'<' && unsafe { cf_lexer_is_include(lex) } {
        unsafe { cf_lexer_getstrtoken(lex, out_token, b'>', false) };
        return true;
    } else if ch == b'"' || ch == b'\'' {
        let allow_esc = !unsafe { cf_lexer_is_include(lex) };
        unsafe { cf_lexer_getstrtoken(lex, out_token, ch, allow_esc) };
        return true;
    }
    false
}

#[inline]
unsafe fn cf_get_token_type(token: &CfToken, start_token: &BaseToken) -> CfTokenType {
    match start_token.token_type {
        BaseTokenType::Alpha => CfTokenType::Name,
        BaseTokenType::Digit => CfTokenType::Num,
        BaseTokenType::Whitespace => {
            if is_newline(unsafe { *token.str_ref.array as u8 }) {
                CfTokenType::Newline
            } else {
                CfTokenType::SpaceTab
            }
        }
        BaseTokenType::None | BaseTokenType::Other => CfTokenType::Other,
    }
}

unsafe fn cf_lexer_nexttoken(lex: &mut CfLexer, out_token: &mut CfToken) -> bool {
    let mut token = BaseToken {
        text: Strref {
            array: core::ptr::null(),
            len: 0,
        },
        token_type: BaseTokenType::None,
        passed_whitespace: false,
    };
    let mut start_token = token;
    let mut wrote_data = false;
    *out_token = cf_token_zero();

    while unsafe {
        lexer_getbasetoken(&mut lex.base_lexer, &mut token, IgnoreWhitespace::ParseWhitespace)
    } {
        if unsafe { *token.text.array } == b'_' as c_char {
            token.token_type = BaseTokenType::Alpha;
        }

        if unsafe { cf_is_splice(token.text.array) } {
            let nl = unsafe { newline_size(token.text.array.add(1)) };
            lex.base_lexer.offset = unsafe { lex.base_lexer.offset.add(nl) };
            continue;
        }

        if !wrote_data {
            out_token.unmerged_str.array = token.text.array;
            out_token.str_ref.array = lex.write_offset;

            if unsafe { cf_lexer_process_comment(lex, out_token) } {
                return true;
            }
            if unsafe { cf_lexer_process_string(lex, out_token) } {
                return true;
            }

            start_token = token;
            wrote_data = true;
        } else if cf_is_token_break(&mut start_token, &token) {
            lex.base_lexer.offset = unsafe { lex.base_lexer.offset.sub(token.text.len) };
            break;
        }

        unsafe { cf_lexer_write_strref(lex, &token.text) };
        out_token.str_ref.len += token.text.len;
    }

    if wrote_data {
        out_token.unmerged_str.len =
            (lex.base_lexer.offset as usize) - (out_token.unmerged_str.array as usize);
        out_token.token_type = unsafe { cf_get_token_type(out_token, &start_token) };
    }

    wrote_data
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cf_lexer_init(lex: *mut CfLexer) {
    if lex.is_null() {
        return;
    }
    let l = unsafe { &mut *lex };
    l.base_lexer.text = core::ptr::null_mut();
    l.base_lexer.offset = core::ptr::null();
    l.tokens = DArray::empty();
    l.file = core::ptr::null_mut();
    l.reformatted = core::ptr::null_mut();
    l.write_offset = core::ptr::null_mut();
    l.unexpected_eof = false;
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cf_lexer_free(lex: *mut CfLexer) {
    if lex.is_null() {
        return;
    }
    let l = unsafe { &mut *lex };
    unsafe {
        bfree(l.file.cast());
        bfree(l.reformatted.cast());
        bfree(l.base_lexer.text.cast());
        l.base_lexer.text = core::ptr::null_mut();
        l.base_lexer.offset = core::ptr::null();
        l.tokens.free();
    }
    l.file = core::ptr::null_mut();
    l.reformatted = core::ptr::null_mut();
    l.write_offset = core::ptr::null_mut();
    l.unexpected_eof = false;
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cf_lexer_lex(
    lex: *mut CfLexer,
    str_ptr: *const c_char,
    file: *const c_char,
) -> bool {
    if lex.is_null() {
        return false;
    }
    unsafe { cf_lexer_free(lex) };
    if str_ptr.is_null() || unsafe { *str_ptr } == 0 {
        return false;
    }

    let l = unsafe { &mut *lex };
    if !file.is_null() {
        l.file = unsafe { bstrdup_opt(file) };
    }

    let str_len = unsafe { c_strlen(str_ptr) };
    l.base_lexer.text = unsafe { bmemdup(str_ptr.cast(), str_len + 1).cast() };
    l.base_lexer.offset = l.base_lexer.text;

    l.reformatted = unsafe { bmalloc(str_len + 1).cast() };
    unsafe { *l.reformatted = 0 };
    l.write_offset = l.reformatted;

    let mut token = cf_token_zero();
    let mut last_token: *mut CfToken = core::ptr::null_mut();

    while unsafe { cf_lexer_nexttoken(l, &mut token) } {
        if !last_token.is_null()
            && is_space_or_tab(unsafe { *(*last_token).str_ref.array as u8 })
            && is_space_or_tab(unsafe { *token.str_ref.array as u8 })
        {
            unsafe {
                strref_add(&mut (*last_token).str_ref, &token.str_ref);
                strref_add(&mut (*last_token).unmerged_str, &token.unmerged_str);
            }
            continue;
        }

        token.lex = lex;
        last_token = unsafe { l.tokens.push_back_new() };
        unsafe { *last_token = token };
    }

    token = cf_token_zero();
    token.str_ref.array = l.write_offset;
    token.unmerged_str.array = l.base_lexer.offset;
    token.lex = lex;
    unsafe { l.tokens.push_back(&token) };

    !l.unexpected_eof
}

#[inline]
unsafe fn cf_def_init(def: &mut CfDef) {
    def.name = cf_token_zero();
    def.params = DArray::empty();
    def.tokens = DArray::empty();
    def.macro_ = false;
}

#[inline]
unsafe fn cf_def_free(def: &mut CfDef) {
    def.name = cf_token_zero();
    unsafe {
        def.params.free();
        def.tokens.free();
    }
}

#[inline]
unsafe fn macro_params_free(params: &mut MacroParams) {
    unsafe {
        for i in 0..params.params.num {
            (*params.params.array.add(i)).tokens.free();
        }
        params.params.free();
    }
}

unsafe fn get_macro_param<'a>(params: *const MacroParams, name: &Strref) -> *mut MacroParam {
    if params.is_null() {
        return core::ptr::null_mut();
    }
    let p = unsafe { &*params };
    for i in 0..p.params.num {
        let param = unsafe { p.params.array.add(i) };
        if unsafe { strref_cmp_strref(&(*param).name.str_ref, name) } == 0 {
            return param;
        }
    }
    core::ptr::null_mut()
}

#[inline]
unsafe fn go_to_newline(p_cur_token: &mut *mut CfToken) -> bool {
    let mut cur = *p_cur_token;
    while unsafe {
        (*cur).token_type != CfTokenType::Newline && (*cur).token_type != CfTokenType::None
    } {
        cur = unsafe { cur.add(1) };
    }
    *p_cur_token = cur;
    unsafe { (*cur).token_type != CfTokenType::None }
}

#[inline]
unsafe fn next_token(p_cur_token: &mut *mut CfToken, preprocessor: bool) -> bool {
    let mut cur = *p_cur_token;
    if unsafe { (*cur).token_type != CfTokenType::None } {
        cur = unsafe { cur.add(1) };
    }
    while unsafe {
        (*cur).token_type == CfTokenType::SpaceTab
            && (preprocessor || (*cur).token_type == CfTokenType::Newline)
    } {
        cur = unsafe { cur.add(1) };
    }
    *p_cur_token = cur;
    unsafe { (*cur).token_type != CfTokenType::None }
}

unsafe fn cf_addew(
    pp: &mut CfPreprocessor,
    token: *const CfToken,
    message: *const c_char,
    error_level: c_int,
    val1: *const c_char,
    val2: *const c_char,
    val3: *const c_char,
) {
    let mut row = 0u32;
    let mut col = 0u32;
    unsafe {
        lexer_getstroffset(
            &(*pp.lex).base_lexer,
            (*token).unmerged_str.array,
            &mut row,
            &mut col,
        );
        let file = (*(*token).lex).file;
        if val1.is_null() && val2.is_null() && val3.is_null() {
            error_data_add(pp.ed, file, row, col, message, error_level);
        } else {
            let mut formatted = Dstr {
                array: core::ptr::null_mut(),
                len: 0,
                capacity: 0,
            };
            dstr_init_empty(&mut formatted);
            dstr_safe_printf(&mut formatted, message, val1, val2, val3, core::ptr::null());
            error_data_add(pp.ed, file, row, col, formatted.array, error_level);
            dstr_free_inline(&mut formatted);
        }
    }
}

#[inline]
unsafe fn cf_adderror(
    pp: &mut CfPreprocessor,
    token: *const CfToken,
    msg: &[u8],
    val1: *const c_char,
    val2: *const c_char,
    val3: *const c_char,
) {
    unsafe { cf_addew(pp, token, msg.as_ptr().cast(), LEX_ERROR, val1, val2, val3) };
}

#[inline]
unsafe fn cf_addwarning(
    pp: &mut CfPreprocessor,
    token: *const CfToken,
    msg: &[u8],
    val1: *const c_char,
    val2: *const c_char,
    val3: *const c_char,
) {
    unsafe { cf_addew(pp, token, msg.as_ptr().cast(), LEX_WARNING, val1, val2, val3) };
}

#[inline]
unsafe fn cf_adderror_expecting(pp: &mut CfPreprocessor, token: *const CfToken, expecting: &[u8]) {
    unsafe {
        cf_adderror(
            pp,
            token,
            b"Expected $1\0",
            expecting.as_ptr().cast(),
            core::ptr::null(),
            core::ptr::null(),
        );
    }
}

unsafe fn insert_path(pp: &CfPreprocessor, str_file: &mut Dstr) {
    if !pp.lex.is_null() && unsafe { !(*pp.lex).file.is_null() } {
        let file = unsafe { (*pp.lex).file };
        let len = unsafe { c_strlen(file) };
        let bytes = unsafe { core::slice::from_raw_parts(file.cast::<u8>(), len) };
        if let Some(slash_pos) = bytes.iter().rposition(|&b| b == b'/') {
            let mut path = Dstr {
                array: core::ptr::null_mut(),
                len: 0,
                capacity: 0,
            };
            unsafe {
                dstr_ncopy(&mut path, file, slash_pos + 1);
                dstr_insert_dstr(str_file, 0, &path);
                dstr_free_inline(&mut path);
            }
        }
    }
}

unsafe fn cf_include_file(pp: &mut CfPreprocessor, file_token: *const CfToken) {
    let mut str_file = Dstr {
        array: core::ptr::null_mut(),
        len: 0,
        capacity: 0,
    };
    unsafe {
        dstr_init_empty(&mut str_file);
        dstr_copy_strref(&mut str_file, &(*file_token).str_ref);
        if str_file.len >= 2 {
            dstr_mid(&mut str_file, &str_file, 1, str_file.len - 2);
        }
        insert_path(pp, &mut str_file);
    }

    let path_bytes = if str_file.array.is_null() {
        &[][..]
    } else {
        unsafe { core::slice::from_raw_parts(str_file.array.cast::<u8>(), str_file.len) }
    };

    for i in 0..pp.dependencies.num {
        let dep = unsafe { &mut *pp.dependencies.array.add(i) };
        if !dep.file.is_null() {
            let dep_len = unsafe { c_strlen(dep.file) };
            let dep_bytes = unsafe { core::slice::from_raw_parts(dep.file.cast::<u8>(), dep_len) };
            if dep_bytes == path_bytes {
                let mut tokens = dep.tokens.array;
                unsafe { cf_preprocess_tokens(pp, false, &mut tokens) };
                unsafe { dstr_free_inline(&mut str_file) };
                return;
            }
        }
    }

    let path_str = core::str::from_utf8(path_bytes).unwrap_or("");
    let Ok(mut raw) = std::fs::read(path_str) else {
        unsafe {
            cf_adderror(
                pp,
                file_token,
                b"Could not open file '$1'\0",
                (*file_token).str_ref.array,
                core::ptr::null(),
                core::ptr::null(),
            );
            dstr_free_inline(&mut str_file);
        }
        return;
    };

    if raw.starts_with(&[0xEF, 0xBB, 0xBF]) {
        raw.drain(..3);
    }
    raw.push(0);

    let mut new_lex = CfLexer {
        file: core::ptr::null_mut(),
        base_lexer: Lexer {
            text: core::ptr::null_mut(),
            offset: core::ptr::null(),
        },
        reformatted: core::ptr::null_mut(),
        write_offset: core::ptr::null_mut(),
        tokens: DArray::empty(),
        unexpected_eof: false,
    };
    unsafe {
        cf_lexer_init(&mut new_lex);
        cf_lexer_lex(&mut new_lex, raw.as_ptr().cast(), str_file.array);
        let mut tokens = new_lex.tokens.array;
        cf_preprocess_tokens(pp, false, &mut tokens);
        pp.dependencies.push_back(&new_lex);
        dstr_free_inline(&mut str_file);
    }
}

#[inline]
unsafe fn is_sys_include(ref_val: &Strref) -> bool {
    ref_val.len >= 2
        && unsafe {
            *ref_val.array == b'<' as c_char && *ref_val.array.add(ref_val.len - 1) == b'>' as c_char
        }
}

#[inline]
unsafe fn is_loc_include(ref_val: &Strref) -> bool {
    ref_val.len >= 2
        && unsafe {
            *ref_val.array == b'"' as c_char && *ref_val.array.add(ref_val.len - 1) == b'"' as c_char
        }
}

unsafe fn cf_preprocess_include(pp: &mut CfPreprocessor, p_cur_token: &mut *mut CfToken) {
    if pp.ignore_state {
        unsafe { go_to_newline(p_cur_token) };
        return;
    }

    let mut cur = *p_cur_token;
    unsafe { next_token(&mut cur, true) };

    if unsafe { (*cur).token_type != CfTokenType::String } {
        unsafe {
            cf_adderror_expecting(pp, cur, b"string\0");
            go_to_newline(&mut cur);
        }
        *p_cur_token = cur;
        return;
    }

    if unsafe { is_sys_include(&(*cur).str_ref) } {
        // Not implemented in upstream cf-lexer.c
    } else if unsafe { is_loc_include(&(*cur).str_ref) } {
        if !pp.ignore_state {
            unsafe { cf_include_file(pp, cur) };
        }
    } else {
        unsafe {
            cf_adderror(
                pp,
                cur,
                b"Invalid or incomplete string\0",
                core::ptr::null(),
                core::ptr::null(),
                core::ptr::null(),
            );
            go_to_newline(&mut cur);
        }
        *p_cur_token = cur;
        return;
    }

    cur = unsafe { cur.add(1) };
    *p_cur_token = cur;
}

unsafe fn cf_preprocess_macro_params(
    pp: &mut CfPreprocessor,
    def: &mut CfDef,
    p_cur_token: &mut *mut CfToken,
) -> bool {
    let mut cur = *p_cur_token;
    def.macro_ = true;

    loop {
        unsafe { next_token(&mut cur, true) };
        if unsafe { (*cur).token_type != CfTokenType::Name } {
            unsafe {
                cf_adderror_expecting(pp, cur, b"identifier\0");
                go_to_newline(&mut cur);
            }
            *p_cur_token = cur;
            return false;
        }

        unsafe { def.params.push_back(&*cur) };

        unsafe { next_token(&mut cur, true) };
        let ch = unsafe { *(*cur).str_ref.array as u8 };
        if unsafe { (*cur).token_type != CfTokenType::Other } || (ch != b',' && ch != b')') {
            unsafe {
                cf_adderror_expecting(pp, cur, b"',' or ')'\0");
                go_to_newline(&mut cur);
            }
            *p_cur_token = cur;
            return false;
        }
        if ch == b')' {
            break;
        }
    }

    unsafe { next_token(&mut cur, true) };
    *p_cur_token = cur;
    true
}

const INVALID_INDEX: usize = usize::MAX;

unsafe fn cf_preprocess_get_def_idx(pp: &CfPreprocessor, def_name: &Strref) -> usize {
    for i in 0..pp.defines.num {
        let cur_def = unsafe { &*pp.defines.array.add(i) };
        if unsafe { strref_cmp_strref(&cur_def.name.str_ref, def_name) } == 0 {
            return i;
        }
    }
    INVALID_INDEX
}

unsafe fn cf_preprocess_get_def(pp: &CfPreprocessor, def_name: &Strref) -> *mut CfDef {
    let idx = unsafe { cf_preprocess_get_def_idx(pp, def_name) };
    if idx == INVALID_INDEX {
        core::ptr::null_mut()
    } else {
        unsafe { pp.defines.array.add(idx) }
    }
}

fn parse_c_int_prefix(ptr: *const c_char) -> Option<i32> {
    if ptr.is_null() {
        return None;
    }
    let s = unsafe { CStr::from_ptr(ptr) }.to_bytes();
    let mut i = 0usize;
    while i < s.len() && (s[i] as u8).is_ascii_whitespace() {
        i += 1;
    }
    if i >= s.len() {
        return None;
    }
    let mut neg = false;
    if s[i] == b'-' {
        neg = true;
        i += 1;
    } else if s[i] == b'+' {
        i += 1;
    }
    if i >= s.len() {
        return None;
    }
    let radix = if i + 1 < s.len() && s[i] == b'0' && (s[i + 1] == b'x' || s[i + 1] == b'X') {
        i += 2;
        16
    } else if s[i] == b'0' {
        8
    } else {
        10
    };
    let start = i;
    let mut acc: i64 = 0;
    while i < s.len() {
        let b = s[i];
        let d = match b {
            b'0'..=b'9' => (b - b'0') as i64,
            b'a'..=b'f' if radix == 16 => (b - b'a' + 10) as i64,
            b'A'..=b'F' if radix == 16 => (b - b'A' + 10) as i64,
            _ => break,
        };
        if d >= radix {
            break;
        }
        acc = acc.wrapping_mul(radix).wrapping_add(d);
        i += 1;
    }
    if i == start {
        return None;
    }
    let val = if neg { acc.wrapping_neg() } else { acc };
    Some(val as i32)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cf_preprocess_get_def_value(
    pp: *mut CfPreprocessor,
    def_name: *const Strref,
    value: *mut c_int,
) -> bool {
    if pp.is_null() || def_name.is_null() || value.is_null() {
        return false;
    }
    let pp_ref = unsafe { &*pp };
    let def = unsafe { cf_preprocess_get_def(pp_ref, &*def_name) };
    if def.is_null() || unsafe { (*def).macro_ } {
        return false;
    }
    let d = unsafe { &*def };
    for i in 0..d.tokens.num {
        let tok = unsafe { &*d.tokens.array.add(i) };
        if tok.token_type == CfTokenType::SpaceTab {
            continue;
        }
        if tok.token_type == CfTokenType::Num
            && let Some(v) = parse_c_int_prefix(tok.str_ref.array)
        {
            unsafe { *value = v };
            return true;
        }
        if tok.token_type == CfTokenType::Name
            && unsafe { cf_preprocess_get_def_value(pp, &tok.str_ref, value) }
        {
            return true;
        }
        return false;
    }
    false
}

static SPACE_FILLER: [c_char; 2] = [b' ' as c_char, 0];

unsafe fn append_space(
    pp: &CfPreprocessor,
    tokens: &mut DArray<CfToken>,
    base: *const CfToken,
) {
    let mut token = cf_token_zero();
    token.str_ref = Strref {
        array: SPACE_FILLER.as_ptr(),
        len: 1,
    };
    token.token_type = CfTokenType::SpaceTab;
    if !base.is_null() {
        let b = unsafe { &*base };
        token.lex = b.lex;
        token.unmerged_str = b.unmerged_str;
    } else {
        token.lex = pp.lex;
        token.unmerged_str = token.str_ref;
    }
    unsafe { tokens.push_back(&token) };
}

unsafe fn append_end_token(tokens: &mut DArray<CfToken>) {
    let end = cf_token_zero();
    unsafe { tokens.push_back(&end) };
}

unsafe fn cf_preprocess_define(pp: &mut CfPreprocessor, p_cur_token: &mut *mut CfToken) {
    if pp.ignore_state {
        unsafe { go_to_newline(p_cur_token) };
        return;
    }

    let mut cur = *p_cur_token;
    let mut def = CfDef {
        name: cf_token_zero(),
        params: DArray::empty(),
        tokens: DArray::empty(),
        macro_: false,
    };
    unsafe { cf_def_init(&mut def) };

    unsafe { next_token(&mut cur, true) };
    if unsafe { (*cur).token_type != CfTokenType::Name } {
        unsafe {
            cf_adderror_expecting(pp, cur, b"identifier\0");
            go_to_newline(&mut cur);
        }
        *p_cur_token = cur;
        return;
    }

    unsafe { append_space(pp, &mut def.tokens, core::ptr::null()) };
    def.name = unsafe { *cur };

    if unsafe { next_token(&mut cur, true) } {
        if unsafe { *(*cur).str_ref.array } == b'(' as c_char {
            if !unsafe { cf_preprocess_macro_params(pp, &mut def, &mut cur) } {
                unsafe { cf_def_free(&mut def) };
                *p_cur_token = cur;
                return;
            }
        }
        while unsafe {
            (*cur).token_type != CfTokenType::Newline && (*cur).token_type != CfTokenType::None
        } {
            unsafe {
                def.tokens.push_back(&*cur);
                cur = cur.add(1);
            }
        }
    }

    unsafe {
        append_end_token(&mut def.tokens);
        append_space(pp, &mut def.tokens, core::ptr::null());
        pp.defines.push_back(&def);
    }
    *p_cur_token = cur;
}

unsafe fn cf_preprocess_remove_def_strref(pp: &mut CfPreprocessor, ref_val: &Strref) {
    let def_idx = unsafe { cf_preprocess_get_def_idx(pp, ref_val) };
    if def_idx != INVALID_INDEX {
        unsafe {
            cf_def_free(&mut *pp.defines.array.add(def_idx));
            pp.defines.erase(def_idx);
        }
    }
}

unsafe fn cf_preprocess_undef(pp: &mut CfPreprocessor, p_cur_token: &mut *mut CfToken) {
    if pp.ignore_state {
        unsafe { go_to_newline(p_cur_token) };
        return;
    }
    let mut cur = *p_cur_token;
    unsafe { next_token(&mut cur, true) };
    if unsafe { (*cur).token_type != CfTokenType::Name } {
        unsafe {
            cf_adderror_expecting(pp, cur, b"identifier\0");
            go_to_newline(&mut cur);
        }
        *p_cur_token = cur;
        return;
    }
    unsafe {
        cf_preprocess_remove_def_strref(pp, &(*cur).str_ref);
        cur = cur.add(1);
    }
    *p_cur_token = cur;
}

unsafe fn cf_preprocess_subblock(
    pp: &mut CfPreprocessor,
    ignore: bool,
    p_cur_token: &mut *mut CfToken,
) -> bool {
    if !unsafe { next_token(p_cur_token, true) } {
        return false;
    }

    if !pp.ignore_state {
        pp.ignore_state = ignore;
        unsafe { cf_preprocess_tokens(pp, true, p_cur_token) };
        pp.ignore_state = false;
    } else {
        unsafe { cf_preprocess_tokens(pp, true, p_cur_token) };
    }

    let eof = unsafe { (**p_cur_token).token_type == CfTokenType::None };
    if eof {
        unsafe {
            cf_adderror(
                pp,
                *p_cur_token,
                b"Unexpected end of file before #endif\0",
                core::ptr::null(),
                core::ptr::null(),
                core::ptr::null(),
            );
        }
    }
    !eof
}

unsafe fn cf_preprocess_if(pp: &mut CfPreprocessor, p_cur_token: &mut *mut CfToken) {
    let mut cur = *p_cur_token;
    let mut value_a: c_int = 0;
    let mut value_b: c_int = 0;

    unsafe { next_token(&mut cur, true) };
    let ok_a = unsafe {
        ((*cur).token_type == CfTokenType::Name
            && cf_preprocess_get_def_value(pp, &(*cur).str_ref, &mut value_a))
            || ((*cur).token_type == CfTokenType::Num
                && match parse_c_int_prefix((*cur).str_ref.array) {
                    Some(v) => {
                        value_a = v;
                        true
                    }
                    None => false,
                })
    };
    if !ok_a {
        unsafe {
            cf_adderror_expecting(pp, cur, b"identifier or number\0");
            go_to_newline(&mut cur);
        }
        *p_cur_token = cur;
        return;
    }

    unsafe { next_token(&mut cur, true) };
    let is_true: bool;
    if unsafe { (*cur).token_type == CfTokenType::Newline } {
        is_true = value_a != 0;
        cur = unsafe { cur.sub(1) };
    } else {
        if unsafe { (*cur).token_type != CfTokenType::Other } {
            unsafe {
                cf_adderror_expecting(pp, cur, b"comparator\0");
                go_to_newline(&mut cur);
            }
            *p_cur_token = cur;
            return;
        }
        let mut comparator = unsafe { (*cur).str_ref };
        cur = unsafe { cur.add(1) };
        while unsafe { (*cur).token_type == CfTokenType::Other } {
            comparator.len += unsafe { (*cur).str_ref.len };
            cur = unsafe { cur.add(1) };
        }
        cur = unsafe { cur.sub(1) };
        unsafe { next_token(&mut cur, true) };

        let ok_b = unsafe {
            ((*cur).token_type == CfTokenType::Name
                && cf_preprocess_get_def_value(pp, &(*cur).str_ref, &mut value_b))
                || ((*cur).token_type == CfTokenType::Num
                    && match parse_c_int_prefix((*cur).str_ref.array) {
                        Some(v) => {
                            value_b = v;
                            true
                        }
                        None => false,
                    })
        };
        if !ok_b {
            unsafe {
                cf_adderror_expecting(pp, cur, b"identifier or number\0");
                go_to_newline(&mut cur);
            }
            *p_cur_token = cur;
            return;
        }

        is_true = if strref_cstr(&comparator, b"==\0") == 0 {
            value_a == value_b
        } else if strref_cstr(&comparator, b">=\0") == 0 {
            value_a >= value_b
        } else if strref_cstr(&comparator, b"<=\0") == 0 {
            value_a <= value_b
        } else if strref_cstr(&comparator, b"!=\0") == 0 {
            value_a != value_b
        } else if strref_cstr(&comparator, b"<\0") == 0 {
            value_a < value_b
        } else if strref_cstr(&comparator, b">\0") == 0 {
            value_a > value_b
        } else {
            unsafe {
                cf_adderror_expecting(pp, cur, b"comparator\0");
                go_to_newline(&mut cur);
            }
            *p_cur_token = cur;
            return;
        };
    }

    if !unsafe { cf_preprocess_subblock(pp, !is_true, &mut cur) } {
        *p_cur_token = cur;
        return;
    }

    if unsafe { strref_cstr(&(*cur).str_ref, b"else\0") } == 0 {
        if !unsafe { cf_preprocess_subblock(pp, is_true, &mut cur) } {
            *p_cur_token = cur;
            return;
        }
    } else if unsafe { strref_cstr(&(*cur).str_ref, b"elif\0") } == 0 {
        if is_true {
            if !unsafe { cf_preprocess_subblock(pp, is_true, &mut cur) } {
                *p_cur_token = cur;
                return;
            }
        } else {
            unsafe { cf_preprocess_if(pp, &mut cur) };
            *p_cur_token = cur;
            return;
        }
    }

    cur = unsafe { cur.add(1) };
    *p_cur_token = cur;
}

unsafe fn cf_preprocess_ifdef(
    pp: &mut CfPreprocessor,
    ifnot: bool,
    p_cur_token: &mut *mut CfToken,
) {
    let mut cur = *p_cur_token;
    unsafe { next_token(&mut cur, true) };
    if unsafe { (*cur).token_type != CfTokenType::Name } {
        unsafe {
            cf_adderror_expecting(pp, cur, b"identifier\0");
            go_to_newline(&mut cur);
        }
        *p_cur_token = cur;
        return;
    }

    let def = unsafe { cf_preprocess_get_def(pp, &(*cur).str_ref) };
    let is_true = def.is_null() == ifnot;

    if !unsafe { cf_preprocess_subblock(pp, !is_true, &mut cur) } {
        *p_cur_token = cur;
        return;
    }

    if unsafe { strref_cstr(&(*cur).str_ref, b"else\0") } == 0 {
        if !unsafe { cf_preprocess_subblock(pp, is_true, &mut cur) } {
            *p_cur_token = cur;
            return;
        }
    } else if unsafe { strref_cstr(&(*cur).str_ref, b"elif\0") } == 0 {
        if is_true {
            if !unsafe { cf_preprocess_subblock(pp, is_true, &mut cur) } {
                *p_cur_token = cur;
                return;
            }
        } else {
            unsafe { cf_preprocess_if(pp, &mut cur) };
            *p_cur_token = cur;
            return;
        }
    }

    cur = unsafe { cur.add(1) };
    *p_cur_token = cur;
}

unsafe fn cf_preprocessor_directive(
    pp: &mut CfPreprocessor,
    if_block: bool,
    p_cur_token: &mut *mut CfToken,
) -> bool {
    let cur = *p_cur_token;
    let sr = unsafe { &(*cur).str_ref };

    if strref_cstr(sr, b"include\0") == 0 {
        unsafe { cf_preprocess_include(pp, p_cur_token) };
    } else if strref_cstr(sr, b"define\0") == 0 {
        unsafe { cf_preprocess_define(pp, p_cur_token) };
    } else if strref_cstr(sr, b"undef\0") == 0 {
        unsafe { cf_preprocess_undef(pp, p_cur_token) };
    } else if strref_cstr(sr, b"ifdef\0") == 0 {
        unsafe { cf_preprocess_ifdef(pp, false, p_cur_token) };
    } else if strref_cstr(sr, b"ifndef\0") == 0 {
        unsafe { cf_preprocess_ifdef(pp, true, p_cur_token) };
    } else if strref_cstr(sr, b"if\0") == 0 {
        unsafe { cf_preprocess_if(pp, p_cur_token) };
    } else if strref_cstr(sr, b"else\0") == 0
        || strref_cstr(sr, b"elif\0") == 0
        || strref_cstr(sr, b"endif\0") == 0
    {
        if !if_block {
            let mut name = Dstr {
                array: core::ptr::null_mut(),
                len: 0,
                capacity: 0,
            };
            unsafe {
                dstr_init_copy_strref(&mut name, sr);
                cf_adderror(
                    pp,
                    cur,
                    b"#$1 outside of #if/#ifdef/#ifndef block\0",
                    name.array,
                    core::ptr::null(),
                    core::ptr::null(),
                );
                dstr_free_inline(&mut name);
                *p_cur_token = (*p_cur_token).add(1);
            }
            return true;
        }
        return false;
    } else if unsafe {
        (*cur).token_type != CfTokenType::Newline && (*cur).token_type != CfTokenType::None
    } {
        *p_cur_token = unsafe { (*p_cur_token).add(1) };
    }

    true
}

unsafe fn cf_preprocess_save_macro_param(
    pp: &mut CfPreprocessor,
    p_cur_token: &mut *mut CfToken,
    param: &mut MacroParam,
    base: *const CfToken,
    cur_params: *const MacroParams,
) {
    let mut cur = *p_cur_token;
    let mut brace_count = 0i32;

    unsafe { append_space(pp, &mut param.tokens, base) };

    while unsafe { (*cur).token_type != CfTokenType::None } {
        let ch = unsafe { *(*cur).str_ref.array as u8 };
        if ch == b'(' {
            brace_count += 1;
        } else if ch == b')' {
            if brace_count > 0 {
                brace_count -= 1;
            } else {
                break;
            }
        } else if ch == b',' && brace_count == 0 {
            break;
        }

        unsafe { cf_preprocess_addtoken(pp, &mut param.tokens, &mut cur, base, cur_params) };
    }

    if unsafe { (*cur).token_type == CfTokenType::None } {
        unsafe {
            cf_adderror(
                pp,
                cur,
                b"Unexpected end of file\0",
                core::ptr::null(),
                core::ptr::null(),
                core::ptr::null(),
            );
        }
    }

    unsafe {
        append_space(pp, &mut param.tokens, base);
        append_end_token(&mut param.tokens);
    }

    *p_cur_token = cur;
}

fn param_is_whitespace(param: &MacroParam) -> bool {
    for i in 0..param.tokens.num {
        let t = unsafe { &*param.tokens.array.add(i) };
        if t.token_type != CfTokenType::None
            && t.token_type != CfTokenType::SpaceTab
            && t.token_type != CfTokenType::Newline
        {
            return false;
        }
    }
    true
}

unsafe fn cf_preprocess_save_macro_params(
    pp: &mut CfPreprocessor,
    p_cur_token: &mut *mut CfToken,
    def: &CfDef,
    base: *const CfToken,
    cur_params: *const MacroParams,
    dst: &mut MacroParams,
) {
    let mut cur = *p_cur_token;
    let mut count = 0usize;

    unsafe { next_token(&mut cur, false) };
    if unsafe {
        (*cur).token_type != CfTokenType::Other || *(*cur).str_ref.array != b'(' as c_char
    } {
        unsafe { cf_adderror_expecting(pp, cur, b"'('\0") };
        *p_cur_token = cur;
        return;
    }

    loop {
        let mut param = MacroParam {
            name: cf_token_zero(),
            tokens: DArray::empty(),
        };
        cur = unsafe { cur.add(1) };
        count += 1;

        unsafe { cf_preprocess_save_macro_param(pp, &mut cur, &mut param, base, cur_params) };
        let ch = unsafe { *(*cur).str_ref.array as u8 };
        if unsafe { (*cur).token_type != CfTokenType::Other } || (ch != b',' && ch != b')') {
            unsafe {
                param.tokens.free();
                cf_adderror_expecting(pp, cur, b"',' or ')'\0");
            }
            *p_cur_token = cur;
            return;
        }

        if param_is_whitespace(&param) && count == 1 && def.params.num == 0 && ch == b')' {
            unsafe { param.tokens.free() };
            break;
        }

        if count <= def.params.num {
            param.name = unsafe { *def.params.array.add(count - 1) };
            unsafe { dst.params.push_back(&param) };
        } else {
            unsafe { param.tokens.free() };
        }

        if ch == b')' {
            break;
        }
    }

    if count != def.params.num {
        unsafe {
            cf_adderror(
                pp,
                cur,
                b"Mismatching number of macro parameters\0",
                core::ptr::null(),
                core::ptr::null(),
                core::ptr::null(),
            );
        }
    }

    *p_cur_token = cur;
}

unsafe fn cf_preprocess_unwrap_param(
    pp: &mut CfPreprocessor,
    dst: &mut DArray<CfToken>,
    p_cur_token: &mut *mut CfToken,
    base: *const CfToken,
    param: &MacroParam,
) {
    let mut cur_param_token = param.tokens.array;
    while unsafe { (*cur_param_token).token_type != CfTokenType::None } {
        unsafe { cf_preprocess_addtoken(pp, dst, &mut cur_param_token, base, core::ptr::null()) };
    }
    *p_cur_token = unsafe { (*p_cur_token).add(1) };
}

unsafe fn cf_preprocess_unwrap_define(
    pp: &mut CfPreprocessor,
    dst: &mut DArray<CfToken>,
    p_cur_token: &mut *mut CfToken,
    base: *const CfToken,
    def: *const CfDef,
    cur_params: *const MacroParams,
) {
    let mut cur = *p_cur_token;
    let mut new_params = MacroParams {
        params: DArray::empty(),
    };

    if unsafe { (*def).macro_ } {
        unsafe {
            cf_preprocess_save_macro_params(pp, &mut cur, &*def, base, cur_params, &mut new_params);
        }
    }

    let mut cur_def_token = unsafe { (*def).tokens.array };
    while unsafe { (*cur_def_token).token_type != CfTokenType::None } {
        unsafe { cf_preprocess_addtoken(pp, dst, &mut cur_def_token, base, &new_params) };
    }

    unsafe { macro_params_free(&mut new_params) };
    *p_cur_token = unsafe { cur.add(1) };
}

unsafe fn cf_preprocess_addtoken(
    pp: &mut CfPreprocessor,
    dst: &mut DArray<CfToken>,
    p_cur_token: &mut *mut CfToken,
    mut base: *const CfToken,
    params: *const MacroParams,
) {
    let mut cur = *p_cur_token;

    if !pp.ignore_state {
        if base.is_null() {
            base = cur;
        }
        if unsafe { (*cur).token_type == CfTokenType::Name } {
            let param = unsafe { get_macro_param(params, &(*cur).str_ref) };
            if !param.is_null() {
                unsafe { cf_preprocess_unwrap_param(pp, dst, &mut cur, base, &*param) };
                *p_cur_token = cur;
                return;
            }
            let def = unsafe { cf_preprocess_get_def(pp, &(*cur).str_ref) };
            if !def.is_null() {
                unsafe { cf_preprocess_unwrap_define(pp, dst, &mut cur, base, def, params) };
                *p_cur_token = cur;
                return;
            }
        }
        unsafe { dst.push_back(&*cur) };
    }

    *p_cur_token = unsafe { cur.add(1) };
}

unsafe fn cf_preprocess_tokens(
    pp: &mut CfPreprocessor,
    if_block: bool,
    p_cur_token: &mut *mut CfToken,
) {
    let mut newline = true;
    let mut preprocessor_line = if_block;
    let mut cur = *p_cur_token;

    while unsafe { (*cur).token_type != CfTokenType::None } {
        let t = unsafe { (*cur).token_type };
        if t != CfTokenType::SpaceTab && t != CfTokenType::Newline {
            if preprocessor_line {
                unsafe {
                    cf_adderror(
                        pp,
                        cur,
                        b"Unexpected token after preprocessor, expected newline\0",
                        core::ptr::null(),
                        core::ptr::null(),
                        core::ptr::null(),
                    );
                }
                if !unsafe { go_to_newline(&mut cur) } {
                    break;
                }
            }

            if newline && unsafe { *(*cur).str_ref.array } == b'#' as c_char {
                unsafe { next_token(&mut cur, true) };
                preprocessor_line = true;
                if !unsafe { cf_preprocessor_directive(pp, if_block, &mut cur) } {
                    break;
                }
                continue;
            }

            newline = false;
        }

        let t2 = unsafe { (*cur).token_type };
        if t2 == CfTokenType::Newline {
            newline = true;
            preprocessor_line = false;
        } else if t2 == CfTokenType::None {
            break;
        }

        let dst_ptr: *mut DArray<CfToken> = &mut pp.tokens;
        unsafe { cf_preprocess_addtoken(pp, &mut *dst_ptr, &mut cur, core::ptr::null(), core::ptr::null()) };
    }

    *p_cur_token = cur;
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cf_preprocessor_init(pp: *mut CfPreprocessor) {
    if pp.is_null() {
        return;
    }
    let p = unsafe { &mut *pp };
    p.defines = DArray::empty();
    p.sys_include_dirs = DArray::empty();
    p.dependencies = DArray::empty();
    p.tokens = DArray::empty();
    p.lex = core::ptr::null_mut();
    p.ed = core::ptr::null_mut();
    p.ignore_state = false;
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cf_preprocessor_free(pp: *mut CfPreprocessor) {
    if pp.is_null() {
        return;
    }
    let p = unsafe { &mut *pp };
    unsafe {
        for i in 0..p.defines.num {
            cf_def_free(&mut *p.defines.array.add(i));
        }
        for i in 0..p.sys_include_dirs.num {
            bfree((*p.sys_include_dirs.array.add(i)).cast());
        }
        for i in 0..p.dependencies.num {
            cf_lexer_free(p.dependencies.array.add(i));
        }
        p.defines.free();
        p.sys_include_dirs.free();
        p.dependencies.free();
        p.tokens.free();
    }
    p.lex = core::ptr::null_mut();
    p.ed = core::ptr::null_mut();
    p.ignore_state = false;
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cf_preprocess(
    pp: *mut CfPreprocessor,
    lex: *mut CfLexer,
    ed: *mut ErrorData,
) -> bool {
    if pp.is_null() || lex.is_null() {
        return false;
    }
    let p = unsafe { &mut *pp };
    let mut token = unsafe { (*lex).tokens.array };
    if token.is_null() {
        return false;
    }

    p.ed = ed;
    p.lex = lex;
    unsafe {
        cf_preprocess_tokens(p, false, &mut token);
        p.tokens.push_back(&*token);
        !(*lex).unexpected_eof
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cf_preprocessor_add_def(pp: *mut CfPreprocessor, def: *mut CfDef) {
    if pp.is_null() || def.is_null() {
        return;
    }
    let p = unsafe { &mut *pp };
    let d = unsafe { &*def };
    let existing = unsafe { cf_preprocess_get_def(p, &d.name.str_ref) };
    if !existing.is_null() {
        let mut name = Dstr {
            array: core::ptr::null_mut(),
            len: 0,
            capacity: 0,
        };
        unsafe {
            dstr_init_copy_strref(&mut name, &d.name.str_ref);
            cf_addwarning(
                p,
                &d.name,
                b"Token $1 already defined\0",
                name.array,
                core::ptr::null(),
                core::ptr::null(),
            );
            cf_addwarning(
                p,
                &(*existing).name,
                b"Previous definition of $1 is here\0",
                name.array,
                core::ptr::null(),
                core::ptr::null(),
            );
            dstr_free_inline(&mut name);
            cf_def_free(&mut *existing);
            *existing = *d;
        }
    } else {
        unsafe { p.defines.push_back(d) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cf_preprocessor_remove_def(
    pp: *mut CfPreprocessor,
    def_name: *const c_char,
) {
    if pp.is_null() || def_name.is_null() {
        return;
    }
    let ref_val = Strref {
        array: def_name,
        len: unsafe { c_strlen(def_name) },
    };
    unsafe { cf_preprocess_remove_def_strref(&mut *pp, &ref_val) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lexer::{ErrorDArray, error_data_buildstring};

    #[test]
    fn lex_and_preprocess_define_ifdef_and_macros() {
        let mut lex = CfLexer {
            file: core::ptr::null_mut(),
            base_lexer: Lexer {
                text: core::ptr::null_mut(),
                offset: core::ptr::null(),
            },
            reformatted: core::ptr::null_mut(),
            write_offset: core::ptr::null_mut(),
            tokens: DArray::empty(),
            unexpected_eof: false,
        };
        let mut pp = CfPreprocessor {
            lex: core::ptr::null_mut(),
            ed: core::ptr::null_mut(),
            defines: DArray::empty(),
            sys_include_dirs: DArray::empty(),
            dependencies: DArray::empty(),
            tokens: DArray::empty(),
            ignore_state: false,
        };
        let mut ed = ErrorData {
            errors: ErrorDArray {
                array: core::ptr::null_mut(),
                num: 0,
                capacity: 0,
            },
        };

        let code = c"#define FLAG 1\n#if FLAG == 1\nfloat x = 1.5; /* comment */\n#else\nint dead = 0;\n#endif\n";
        unsafe {
            cf_lexer_init(&mut lex);
            cf_preprocessor_init(&mut pp);
            assert!(cf_lexer_lex(&mut lex, code.as_ptr(), c"test.effect".as_ptr()));
            assert!(cf_preprocess(&mut pp, &mut lex, &mut ed));
            assert_eq!(ed.errors.num, 0);
            assert!(error_data_buildstring(&mut ed).is_null());

            let mut found_float = false;
            let mut found_dead = false;
            for i in 0..pp.tokens.num {
                let t = &*pp.tokens.array.add(i);
                if t.token_type == CfTokenType::Name {
                    if strref_cmp(&t.str_ref, c"float".as_ptr()) == 0 {
                        found_float = true;
                    }
                    if strref_cmp(&t.str_ref, c"dead".as_ptr()) == 0 {
                        found_dead = true;
                    }
                }
            }
            assert!(found_float);
            assert!(!found_dead);

            let lit = cf_literal_to_str(c"\"hi\\n\"".as_ptr(), 0);
            assert_eq!(CStr::from_ptr(lit).to_bytes(), b"hi\n");
            bfree(lit.cast());

            cf_preprocessor_free(&mut pp);
            cf_lexer_free(&mut lex);
        }
    }
}
