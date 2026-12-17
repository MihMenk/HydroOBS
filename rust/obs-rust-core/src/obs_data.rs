//! `obs_data_t` settings storage and pure-Rust RFC 8259 JSON parser/serializer
//! replacing `libobs/obs-data.c` (eliminating `uthash` and `jansson` C overhead).
//!
//! Preserves 100% opaque C ABI (`obs-data.h`), atomic refcounting across `obs_data`,
//! `obs_data_item`, and `obs_data_array`, `user -> default -> autoselect` value fallback,
//! and insertion-ordered item iteration.

use core::ffi::{CStr, c_char, c_int, c_longlong, c_void};
use core::sync::atomic::{AtomicI32, Ordering};
use std::collections::HashMap;
use std::ffi::CString;
use std::fmt::Write as _;

use crate::bmem::{bfree, bmalloc};
use crate::math::{Quat, Vec2, Vec3, Vec4};

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ObsDataType {
    Null = 0,
    String = 1,
    Number = 2,
    Boolean = 3,
    Object = 4,
    Array = 5,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ObsDataNumberType {
    Invalid = 0,
    Int = 1,
    Double = 2,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct MediaFramesPerSecond {
    pub numerator: u32,
    pub denominator: u32,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum SlotKind {
    User,
    Default,
    Autoselect,
}

#[derive(Clone)]
enum SlotValue {
    String(CString),
    Int(i64),
    Double(f64),
    Bool(bool),
    Object(*mut ObsData),
    Array(*mut ObsDataArray),
}

impl SlotValue {
    fn addref(&self) {
        match *self {
            SlotValue::Object(obj) if !obj.is_null() => unsafe { obs_data_addref(obj) },
            SlotValue::Array(arr) if !arr.is_null() => unsafe { obs_data_array_addref(arr) },
            _ => {}
        }
    }

    fn release(&self) {
        match *self {
            SlotValue::Object(obj) if !obj.is_null() => unsafe { obs_data_release(obj) },
            SlotValue::Array(arr) if !arr.is_null() => unsafe { obs_data_array_release(arr) },
            _ => {}
        }
    }
}

pub struct ObsDataItem {
    ref_count: AtomicI32,
    name: CString,
    parent: *mut ObsData,
    prev: *mut ObsDataItem,
    next: *mut ObsDataItem,
    item_type: ObsDataType,
    user: Option<SlotValue>,
    default: Option<SlotValue>,
    autoselect: Option<SlotValue>,
}

impl ObsDataItem {
    #[inline]
    fn slot(&self, kind: SlotKind) -> Option<&SlotValue> {
        match kind {
            SlotKind::User => self.user.as_ref(),
            SlotKind::Default => self.default.as_ref(),
            SlotKind::Autoselect => self.autoselect.as_ref(),
        }
    }

    #[inline]
    fn effective(&self) -> Option<&SlotValue> {
        self.user
            .as_ref()
            .or(self.default.as_ref())
            .or(self.autoselect.as_ref())
    }

    fn set_slot(&mut self, kind: SlotKind, val: Option<SlotValue>, ty: ObsDataType) {
        if kind == SlotKind::User && self.item_type != ty {
            // If user overwrites item with a different type, clear mismatched defaults cleanly.
            if let Some(v) = self.default.take() {
                v.release();
            }
            if let Some(v) = self.autoselect.take() {
                v.release();
            }
        }
        self.item_type = ty;
        if let Some(ref v) = val {
            v.addref();
        }
        let target = match kind {
            SlotKind::User => &mut self.user,
            SlotKind::Default => &mut self.default,
            SlotKind::Autoselect => &mut self.autoselect,
        };
        if let Some(old) = target.take() {
            old.release();
        }
        *target = val;
    }

    fn clear_slot(&mut self, kind: SlotKind) {
        let target = match kind {
            SlotKind::User => &mut self.user,
            SlotKind::Default => &mut self.default,
            SlotKind::Autoselect => &mut self.autoselect,
        };
        if let Some(old) = target.take() {
            old.release();
        }
    }
}

pub struct ObsData {
    ref_count: AtomicI32,
    last_json: Option<CString>,
    head: *mut ObsDataItem,
    tail: *mut ObsDataItem,
    index: HashMap<String, *mut ObsDataItem>,
}

pub struct ObsDataArray {
    ref_count: AtomicI32,
    objects: Vec<*mut ObsData>,
}

#[cfg(not(test))]
unsafe extern "C" {
    fn os_quick_read_utf8_file(path: *const c_char) -> *mut c_char;
    fn os_quick_write_utf8_file(
        path: *const c_char,
        str_ptr: *const c_char,
        len: usize,
        marker: bool,
    ) -> bool;
    fn os_quick_write_utf8_file_safe(
        path: *const c_char,
        str_ptr: *const c_char,
        len: usize,
        marker: bool,
        temp_ext: *const c_char,
        backup_ext: *const c_char,
    ) -> bool;
    fn os_file_exists(path: *const c_char) -> bool;
    fn os_rename(old_path: *const c_char, new_path: *const c_char) -> c_int;
    fn blog(log_level: c_int, format: *const c_char, ...);
}

#[cfg(test)]
mod test_shims {
    use super::*;
    use crate::bmem::bmemdup;
    use std::fs;

    pub(super) unsafe fn os_quick_read_utf8_file(path: *const c_char) -> *mut c_char {
        if path.is_null() {
            return core::ptr::null_mut();
        }
        let Ok(p) = unsafe { CStr::from_ptr(path) }.to_str() else {
            return core::ptr::null_mut();
        };
        let Ok(mut bytes) = fs::read(p) else {
            return core::ptr::null_mut();
        };
        if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
            bytes.drain(..3);
        }
        bytes.push(0);
        unsafe { bmemdup(bytes.as_ptr().cast(), bytes.len()).cast() }
    }

    pub(super) unsafe fn os_quick_write_utf8_file(
        path: *const c_char,
        str_ptr: *const c_char,
        len: usize,
        _marker: bool,
    ) -> bool {
        if path.is_null() || str_ptr.is_null() {
            return false;
        }
        let Ok(p) = unsafe { CStr::from_ptr(path) }.to_str() else {
            return false;
        };
        let slice = unsafe { core::slice::from_raw_parts(str_ptr.cast::<u8>(), len) };
        fs::write(p, slice).is_ok()
    }

    pub(super) unsafe fn os_quick_write_utf8_file_safe(
        path: *const c_char,
        str_ptr: *const c_char,
        len: usize,
        marker: bool,
        _temp_ext: *const c_char,
        _backup_ext: *const c_char,
    ) -> bool {
        unsafe { os_quick_write_utf8_file(path, str_ptr, len, marker) }
    }

    pub(super) unsafe fn os_file_exists(path: *const c_char) -> bool {
        if path.is_null() {
            return false;
        }
        unsafe { CStr::from_ptr(path) }
            .to_str()
            .is_ok_and(|p| std::path::Path::new(p).exists())
    }

    pub(super) unsafe fn os_rename(old_path: *const c_char, new_path: *const c_char) -> c_int {
        let Ok(old_s) = unsafe { CStr::from_ptr(old_path) }.to_str() else {
            return -1;
        };
        let Ok(new_s) = unsafe { CStr::from_ptr(new_path) }.to_str() else {
            return -1;
        };
        if fs::rename(old_s, new_s).is_ok() { 0 } else { -1 }
    }
}

#[cfg(test)]
use test_shims::{
    os_file_exists, os_quick_read_utf8_file, os_quick_write_utf8_file,
    os_quick_write_utf8_file_safe, os_rename,
};

#[inline]
unsafe fn cstr_to_string(ptr: *const c_char) -> String {
    if ptr.is_null() {
        String::new()
    } else {
        unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned()
    }
}

#[inline]
unsafe fn cstr_to_cstring_lossy(ptr: *const c_char) -> CString {
    if ptr.is_null() {
        CString::default()
    } else {
        CString::new(unsafe { CStr::from_ptr(ptr) }.to_bytes()).unwrap_or_default()
    }
}

unsafe fn detach_item(item: *mut ObsDataItem) {
    if item.is_null() {
        return;
    }
    let item_ref = unsafe { &mut *item };
    if item_ref.parent.is_null() {
        return;
    }
    let parent = unsafe { &mut *item_ref.parent };
    let key = item_ref.name.to_string_lossy();
    parent.index.remove(key.as_ref());

    if !item_ref.prev.is_null() {
        unsafe { (*item_ref.prev).next = item_ref.next };
    } else {
        parent.head = item_ref.next;
    }
    if !item_ref.next.is_null() {
        unsafe { (*item_ref.next).prev = item_ref.prev };
    } else {
        parent.tail = item_ref.prev;
    }

    item_ref.prev = core::ptr::null_mut();
    item_ref.next = core::ptr::null_mut();
    item_ref.parent = core::ptr::null_mut();
}

unsafe fn attach_item(parent: *mut ObsData, item: *mut ObsDataItem) {
    if parent.is_null() || item.is_null() {
        return;
    }
    let p = unsafe { &mut *parent };
    let it = unsafe { &mut *item };
    it.parent = parent;
    it.prev = p.tail;
    it.next = core::ptr::null_mut();
    if !p.tail.is_null() {
        unsafe { (*p.tail).next = item };
    } else {
        p.head = item;
    }
    p.tail = item;
    p.index.insert(it.name.to_string_lossy().into_owned(), item);
}

unsafe fn destroy_item(item: *mut ObsDataItem) {
    unsafe { detach_item(item) };
    let mut boxed = unsafe { Box::from_raw(item) };
    if let Some(v) = boxed.user.take() {
        v.release();
    }
    if let Some(v) = boxed.default.take() {
        v.release();
    }
    if let Some(v) = boxed.autoselect.take() {
        v.release();
    }
}

unsafe fn release_item_ptr(item: *mut *mut ObsDataItem) {
    if item.is_null() {
        return;
    }
    let ptr = unsafe { *item };
    if ptr.is_null() {
        return;
    }
    if unsafe { (*ptr).ref_count.fetch_sub(1, Ordering::AcqRel) } == 1 {
        unsafe {
            destroy_item(ptr);
            *item = core::ptr::null_mut();
        }
    }
}

#[inline]
unsafe fn get_item(data: *mut ObsData, name: *const c_char) -> *mut ObsDataItem {
    if data.is_null() || name.is_null() {
        return core::ptr::null_mut();
    }
    let d = unsafe { &*data };
    let Ok(key) = unsafe { CStr::from_ptr(name) }.to_str() else {
        let lossy = unsafe { cstr_to_string(name) };
        return d.index.get(&lossy).copied().unwrap_or(core::ptr::null_mut());
    };
    d.index.get(key).copied().unwrap_or(core::ptr::null_mut())
}

unsafe fn set_slot_for(
    data: *mut ObsData,
    item_pp: *mut *mut ObsDataItem,
    name: *const c_char,
    kind: SlotKind,
    ty: ObsDataType,
    val: Option<SlotValue>,
) {
    if data.is_null() && item_pp.is_null() {
        return;
    }

    let existing = if !item_pp.is_null() {
        unsafe { *item_pp }
    } else {
        unsafe { get_item(data, name) }
    };

    if existing.is_null() {
        if data.is_null() {
            return;
        }
        let item_name = unsafe { cstr_to_cstring_lossy(name) };
        let mut item = Box::new(ObsDataItem {
            ref_count: AtomicI32::new(1),
            name: item_name,
            parent: core::ptr::null_mut(),
            prev: core::ptr::null_mut(),
            next: core::ptr::null_mut(),
            item_type: ty,
            user: None,
            default: None,
            autoselect: None,
        });
        item.set_slot(kind, val, ty);
        let raw = Box::into_raw(item);
        unsafe { attach_item(data, raw) };
        if !item_pp.is_null() {
            unsafe { *item_pp = raw };
        }
        return;
    }

    let it = unsafe { &mut *existing };
    if kind == SlotKind::Default && it.item_type != ty {
        return;
    }
    it.set_slot(kind, val, ty);
}

// ---------------------------------------------------------------------------
// Fast RFC 8259 JSON parser + serializer
// ---------------------------------------------------------------------------

struct JsonParser<'a> {
    src: &'a [u8],
    pos: usize,
    line: usize,
}

impl<'a> JsonParser<'a> {
    fn new(src: &'a [u8]) -> Self {
        let pos = if src.starts_with(&[0xEF, 0xBB, 0xBF]) { 3 } else { 0 };
        Self { src, pos, line: 1 }
    }

    #[inline]
    fn skip_ws(&mut self) {
        while self.pos < self.src.len() {
            match self.src[self.pos] {
                b' ' | b'\t' | b'\r' => self.pos += 1,
                b'\n' => {
                    self.pos += 1;
                    self.line += 1;
                }
                _ => break,
            }
        }
    }

    #[inline]
    fn peek(&self) -> Option<u8> {
        self.src.get(self.pos).copied()
    }

    #[inline]
    fn next(&mut self) -> Option<u8> {
        let b = self.src.get(self.pos).copied()?;
        self.pos += 1;
        if b == b'\n' {
            self.line += 1;
        }
        Some(b)
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        let mut v = 0u16;
        for _ in 0..4 {
            let b = self.next().ok_or_else(|| "unexpected EOF in \\u escape".to_string())?;
            let d = match b {
                b'0'..=b'9' => (b - b'0') as u16,
                b'a'..=b'f' => (b - b'a' + 10) as u16,
                b'A'..=b'F' => (b - b'A' + 10) as u16,
                _ => return Err("invalid hex in \\u escape".to_string()),
            };
            v = (v << 4) | d;
        }
        Ok(v)
    }

    fn parse_string_bytes(&mut self) -> Result<Vec<u8>, String> {
        if self.next() != Some(b'"') {
            return Err("expected '\"'".to_string());
        }
        let start = self.pos;
        // Fast path: scan unescaped ASCII slice first
        let mut scan = start;
        while scan < self.src.len() {
            let b = self.src[scan];
            if b == b'"' {
                self.pos = scan + 1;
                return Ok(self.src[start..scan].to_vec());
            }
            if b == b'\\' || b < 0x20 {
                break;
            }
            scan += 1;
        }

        let mut out = self.src[start..scan].to_vec();
        self.pos = scan;
        loop {
            let b = self.next().ok_or_else(|| "unterminated string".to_string())?;
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    let esc = self.next().ok_or_else(|| "unterminated escape".to_string())?;
                    match esc {
                        b'"' => out.push(b'"'),
                        b'\\' => out.push(b'\\'),
                        b'/' => out.push(b'/'),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0C),
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'u' => {
                            let code1 = self.parse_hex4()?;
                            let cp = if (0xD800..=0xDBFF).contains(&code1) {
                                if self.peek() == Some(b'\\')
                                    && self.src.get(self.pos + 1) == Some(&b'u')
                                {
                                    self.pos += 2;
                                    let code2 = self.parse_hex4()?;
                                    if (0xDC00..=0xDFFF).contains(&code2) {
                                        let combined = 0x10000
                                            + (((code1 as u32 - 0xD800) << 10)
                                                | (code2 as u32 - 0xDC00));
                                        char::from_u32(combined).unwrap_or('\u{FFFD}')
                                    } else {
                                        '\u{FFFD}'
                                    }
                                } else {
                                    '\u{FFFD}'
                                }
                            } else {
                                char::from_u32(code1 as u32).unwrap_or('\u{FFFD}')
                            };
                            let mut buf = [0u8; 4];
                            let s = cp.encode_utf8(&mut buf);
                            out.extend_from_slice(s.as_bytes());
                        }
                        _ => return Err("invalid escape sequence".to_string()),
                    }
                }
                c if c < 0x20 => return Err("control char in string".to_string()),
                c => out.push(c),
            }
        }
    }

    fn parse_number(&mut self) -> Result<SlotValue, String> {
        let start = self.pos;
        let mut is_float = false;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err("invalid number".to_string()),
        }
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err("expected digit after '.'".to_string());
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err("expected exponent digit".to_string());
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
        }

        let s = core::str::from_utf8(&self.src[start..self.pos])
            .map_err(|_| "invalid utf8 number".to_string())?;
        if !is_float && let Ok(i) = s.parse::<i64>() {
            return Ok(SlotValue::Int(i));
        }
        let f = s.parse::<f64>().map_err(|_| "invalid float".to_string())?;
        Ok(SlotValue::Double(f))
    }

    fn skip_non_obj_array_value(&mut self) -> Result<(), String> {
        self.skip_ws();
        match self.peek() {
            Some(b'"') => {
                let _ = self.parse_string_bytes()?;
                Ok(())
            }
            Some(b'{') => {
                let obj = unsafe { obs_data_create() };
                let r = self.parse_object_into(obj);
                unsafe { obs_data_release(obj) };
                r
            }
            Some(b'[') => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    return Ok(());
                }
                loop {
                    self.skip_non_obj_array_value()?;
                    self.skip_ws();
                    match self.next() {
                        Some(b',') => continue,
                        Some(b']') => return Ok(()),
                        _ => return Err("expected ',' or ']'".to_string()),
                    }
                }
            }
            Some(b't') if self.src[self.pos..].starts_with(b"true") => {
                self.pos += 4;
                Ok(())
            }
            Some(b'f') if self.src[self.pos..].starts_with(b"false") => {
                self.pos += 5;
                Ok(())
            }
            Some(b'n') if self.src[self.pos..].starts_with(b"null") => {
                self.pos += 4;
                Ok(())
            }
            Some(b'-' | b'0'..=b'9') => {
                let _ = self.parse_number()?;
                Ok(())
            }
            _ => Err("unexpected token in array".to_string()),
        }
    }

    fn parse_item_value(&mut self, target: *mut ObsData, key: &CStr) -> Result<(), String> {
        self.skip_ws();
        match self.peek() {
            Some(b'{') => {
                let sub = unsafe { obs_data_create() };
                if let Err(e) = self.parse_object_into(sub) {
                    unsafe { obs_data_release(sub) };
                    return Err(e);
                }
                unsafe {
                    obs_data_set_obj(target, key.as_ptr(), sub);
                    obs_data_release(sub);
                }
                Ok(())
            }
            Some(b'[') => {
                self.pos += 1;
                let arr = unsafe { obs_data_array_create() };
                self.skip_ws();
                if self.peek() != Some(b']') {
                    loop {
                        self.skip_ws();
                        if self.peek() == Some(b'{') {
                            let elem = unsafe { obs_data_create() };
                            if let Err(e) = self.parse_object_into(elem) {
                                unsafe {
                                    obs_data_release(elem);
                                    obs_data_array_release(arr);
                                }
                                return Err(e);
                            }
                            unsafe {
                                obs_data_array_push_back(arr, elem);
                                obs_data_release(elem);
                            }
                        } else if let Err(e) = self.skip_non_obj_array_value() {
                            unsafe { obs_data_array_release(arr) };
                            return Err(e);
                        }
                        self.skip_ws();
                        match self.next() {
                            Some(b',') => continue,
                            Some(b']') => break,
                            _ => {
                                unsafe { obs_data_array_release(arr) };
                                return Err("expected ',' or ']' in array".to_string());
                            }
                        }
                    }
                } else {
                    self.pos += 1;
                }
                unsafe {
                    obs_data_set_array(target, key.as_ptr(), arr);
                    obs_data_array_release(arr);
                }
                Ok(())
            }
            Some(b'"') => {
                let s = self.parse_string_bytes()?;
                let cval = CString::new(s).unwrap_or_default();
                unsafe { obs_data_set_string(target, key.as_ptr(), cval.as_ptr()) };
                Ok(())
            }
            Some(b't') if self.src[self.pos..].starts_with(b"true") => {
                self.pos += 4;
                unsafe { obs_data_set_bool(target, key.as_ptr(), true) };
                Ok(())
            }
            Some(b'f') if self.src[self.pos..].starts_with(b"false") => {
                self.pos += 5;
                unsafe { obs_data_set_bool(target, key.as_ptr(), false) };
                Ok(())
            }
            Some(b'n') if self.src[self.pos..].starts_with(b"null") => {
                self.pos += 4;
                unsafe { obs_data_set_obj(target, key.as_ptr(), core::ptr::null_mut()) };
                Ok(())
            }
            Some(b'-' | b'0'..=b'9') => {
                match self.parse_number()? {
                    SlotValue::Int(i) => unsafe { obs_data_set_int(target, key.as_ptr(), i) },
                    SlotValue::Double(f) => unsafe { obs_data_set_double(target, key.as_ptr(), f) },
                    _ => {}
                }
                Ok(())
            }
            _ => Err("expected JSON value".to_string()),
        }
    }

    fn parse_object_into(&mut self, target: *mut ObsData) -> Result<(), String> {
        self.skip_ws();
        if self.next() != Some(b'{') {
            return Err("expected '{'".to_string());
        }
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(());
        }
        loop {
            self.skip_ws();
            let key_bytes = self.parse_string_bytes()?;
            let key_c = CString::new(key_bytes).unwrap_or_default();
            if unsafe { !get_item(target, key_c.as_ptr()).is_null() } {
                return Err("duplicate object key".to_string());
            }
            self.skip_ws();
            if self.next() != Some(b':') {
                return Err("expected ':'".to_string());
            }
            self.parse_item_value(target, &key_c)?;
            self.skip_ws();
            match self.next() {
                Some(b',') => continue,
                Some(b'}') => return Ok(()),
                _ => return Err("expected ',' or '}'".to_string()),
            }
        }
    }
}

fn push_json_escaped(out: &mut String, bytes: &[u8]) {
    out.push('"');
    for &b in bytes {
        match b {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            0x08 => out.push_str("\\b"),
            0x0C => out.push_str("\\f"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            c if c < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c);
            }
            c if c < 0x80 => out.push(c as char),
            _ => {
                // Handled below via valid UTF-8 chunks when possible
                out.push(b as char);
            }
        }
    }
    out.push('"');
}

fn push_json_str(out: &mut String, bytes: &[u8]) {
    if let Ok(s) = core::str::from_utf8(bytes) {
        out.push('"');
        for ch in s.chars() {
            match ch {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\x08' => out.push_str("\\b"),
                '\x0c' => out.push_str("\\f"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if (c as u32) < 0x20 => {
                    let _ = write!(out, "\\u{:04x}", c as u32);
                }
                c => out.push(c),
            }
        }
        out.push('"');
    } else {
        push_json_escaped(out, bytes);
    }
}

fn write_indent(out: &mut String, pretty: bool, depth: usize) {
    if pretty {
        for _ in 0..depth {
            out.push_str("    ");
        }
    }
}

unsafe fn serialize_obs_data(
    data: *mut ObsData,
    out: &mut String,
    pretty: bool,
    with_defaults: bool,
    depth: usize,
) {
    if data.is_null() {
        out.push_str("null");
        return;
    }

    let d = unsafe { &*data };
    let mut keys_written = 0usize;
    out.push('{');

    let mut cur = d.head;
    while !cur.is_null() {
        let item = unsafe { &*cur };
        cur = item.next;

        if !with_defaults && item.user.is_none() {
            continue;
        }
        if item.item_type == ObsDataType::Null {
            continue;
        }

        if keys_written > 0 {
            out.push(',');
        }
        if pretty {
            out.push('\n');
            write_indent(out, true, depth + 1);
        } else if keys_written > 0 {
            out.push(' ');
        }

        push_json_str(out, item.name.as_bytes());
        out.push_str(": ");

        match item.item_type {
            ObsDataType::String => match item.effective() {
                Some(SlotValue::String(cs)) => push_json_str(out, cs.as_bytes()),
                _ => out.push_str("\"\""),
            },
            ObsDataType::Number => match item.effective() {
                Some(SlotValue::Int(i)) => {
                    let _ = write!(out, "{}", i);
                }
                Some(SlotValue::Double(f)) => {
                    if f.is_finite() {
                        let start = out.len();
                        let _ = write!(out, "{}", f);
                        // Jansson serializes whole reals with `.0` when typed as Double
                        if !out[start..].contains(['.', 'e', 'E']) {
                            out.push_str(".0");
                        }
                    } else {
                        out.push_str("0.0");
                    }
                }
                _ => out.push('0'),
            },
            ObsDataType::Boolean => match item.effective() {
                Some(SlotValue::Bool(true)) => out.push_str("true"),
                _ => out.push_str("false"),
            },
            ObsDataType::Object => match item.effective() {
                Some(SlotValue::Object(obj)) => {
                    unsafe { serialize_obs_data(*obj, out, pretty, with_defaults, depth + 1) };
                }
                _ => out.push_str("null"),
            },
            ObsDataType::Array => match item.effective() {
                Some(SlotValue::Array(arr)) if !arr.is_null() => {
                    let a = unsafe { &*(*arr) };
                    out.push('[');
                    for (idx, &elem) in a.objects.iter().enumerate() {
                        if idx > 0 {
                            out.push(',');
                        }
                        if pretty {
                            out.push('\n');
                            write_indent(out, true, depth + 2);
                        } else if idx > 0 {
                            out.push(' ');
                        }
                        unsafe { serialize_obs_data(elem, out, pretty, with_defaults, depth + 2) };
                    }
                    if pretty && !a.objects.is_empty() {
                        out.push('\n');
                        write_indent(out, true, depth + 1);
                    }
                    out.push(']');
                }
                _ => out.push_str("[]"),
            },
            ObsDataType::Null => out.push_str("null"),
        }

        keys_written += 1;
    }

    if pretty && keys_written > 0 {
        out.push('\n');
        write_indent(out, true, depth);
    }
    out.push('}');
}

// ---------------------------------------------------------------------------
// Public C ABI exports matching `obs-data.h`
// ---------------------------------------------------------------------------

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_create() -> *mut ObsData {
    Box::into_raw(Box::new(ObsData {
        ref_count: AtomicI32::new(1),
        last_json: None,
        head: core::ptr::null_mut(),
        tail: core::ptr::null_mut(),
        index: HashMap::new(),
    }))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_create_from_json(json_string: *const c_char) -> *mut ObsData {
    if json_string.is_null() {
        return core::ptr::null_mut();
    }
    let data = unsafe { obs_data_create() };
    let bytes = unsafe { CStr::from_ptr(json_string) }.to_bytes();
    let mut parser = JsonParser::new(bytes);
    if let Err(err) = parser.parse_object_into(data) {
        #[cfg(not(test))]
        if let Ok(err_c) = CString::new(err) {
            unsafe {
                blog(
                    100,
                    c"obs-data.c: [obs_data_create_from_json] Failed reading json string (%d): %s"
                        .as_ptr(),
                    parser.line as c_int,
                    err_c.as_ptr(),
                );
            }
        }
        #[cfg(test)]
        let _ = err;
        unsafe { obs_data_release(data) };
        return core::ptr::null_mut();
    }
    parser.skip_ws();
    if parser.pos < parser.src.len() {
        #[cfg(not(test))]
        unsafe {
            blog(
                100,
                c"obs-data.c: [obs_data_create_from_json] Failed reading json string (%d): trailing data"
                    .as_ptr(),
                parser.line as c_int,
            );
        }
        unsafe { obs_data_release(data) };
        return core::ptr::null_mut();
    }
    data
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_create_from_json_file(
    json_file: *const c_char,
) -> *mut ObsData {
    let file_data = unsafe { os_quick_read_utf8_file(json_file) };
    if file_data.is_null() {
        return core::ptr::null_mut();
    }
    let data = unsafe { obs_data_create_from_json(file_data) };
    unsafe { bfree(file_data.cast()) };
    data
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_create_from_json_file_safe(
    json_file: *const c_char,
    backup_ext: *const c_char,
) -> *mut ObsData {
    let mut file_data = unsafe { obs_data_create_from_json_file(json_file) };
    if file_data.is_null() && !backup_ext.is_null() && unsafe { *backup_ext } != 0 && !json_file.is_null() {
        let base = unsafe { CStr::from_ptr(json_file) }.to_bytes();
        let ext = unsafe { CStr::from_ptr(backup_ext) }.to_bytes();
        let mut backup = Vec::with_capacity(base.len() + ext.len() + 2);
        backup.extend_from_slice(base);
        if !ext.starts_with(b".") {
            backup.push(b'.');
        }
        backup.extend_from_slice(ext);
        if let Ok(backup_c) = CString::new(backup)
            && unsafe { os_file_exists(backup_c.as_ptr()) }
        {
            #[cfg(not(test))]
            unsafe {
                blog(
                    200,
                    c"obs-data.c: [obs_data_create_from_json_file_safe] attempting backup file"
                        .as_ptr(),
                );
            }
            unsafe {
                os_rename(backup_c.as_ptr(), json_file);
                file_data = obs_data_create_from_json_file(json_file);
            }
        }
    }
    file_data
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_addref(data: *mut ObsData) {
    if !data.is_null() {
        unsafe { (*data).ref_count.fetch_add(1, Ordering::Relaxed) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_release(data: *mut ObsData) {
    if data.is_null() {
        return;
    }
    if unsafe { (*data).ref_count.fetch_sub(1, Ordering::AcqRel) } == 1 {
        let mut boxed = unsafe { Box::from_raw(data) };
        let mut cur = boxed.head;
        while !cur.is_null() {
            let next = unsafe { (*cur).next };
            let mut item_ptr = cur;
            unsafe {
                detach_item(item_ptr);
                release_item_ptr(&mut item_ptr);
            }
            cur = next;
        }
        boxed.index.clear();
        boxed.last_json.take();
    }
}

unsafe fn obs_data_get_json_internal(
    data: *mut ObsData,
    pretty: bool,
    with_defaults: bool,
) -> *const c_char {
    if data.is_null() {
        return core::ptr::null();
    }
    let mut s = String::with_capacity(256);
    unsafe { serialize_obs_data(data, &mut s, pretty, with_defaults, 0) };
    let cs = CString::new(s).unwrap_or_default();
    let ptr = cs.as_ptr();
    unsafe { (*data).last_json = Some(cs) };
    ptr
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_json(data: *mut ObsData) -> *const c_char {
    unsafe { obs_data_get_json_internal(data, false, false) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_json_with_defaults(data: *mut ObsData) -> *const c_char {
    unsafe { obs_data_get_json_internal(data, false, true) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_json_pretty(data: *mut ObsData) -> *const c_char {
    unsafe { obs_data_get_json_internal(data, true, false) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_json_pretty_with_defaults(
    data: *mut ObsData,
) -> *const c_char {
    unsafe { obs_data_get_json_internal(data, true, true) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_last_json(data: *mut ObsData) -> *const c_char {
    if data.is_null() {
        core::ptr::null()
    } else {
        unsafe { (*data).last_json.as_ref().map_or(core::ptr::null(), |s| s.as_ptr()) }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_save_json(data: *mut ObsData, file: *const c_char) -> bool {
    let json = unsafe { obs_data_get_json(data) };
    if !json.is_null() && unsafe { *json } != 0 {
        let len = unsafe { CStr::from_ptr(json) }.to_bytes().len();
        return unsafe { os_quick_write_utf8_file(file, json, len, false) };
    }
    false
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_save_json_safe(
    data: *mut ObsData,
    file: *const c_char,
    temp_ext: *const c_char,
    backup_ext: *const c_char,
) -> bool {
    let json = unsafe { obs_data_get_json(data) };
    if !json.is_null() && unsafe { *json } != 0 {
        let len = unsafe { CStr::from_ptr(json) }.to_bytes().len();
        return unsafe {
            os_quick_write_utf8_file_safe(file, json, len, false, temp_ext, backup_ext)
        };
    }
    false
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_save_json_pretty_safe(
    data: *mut ObsData,
    file: *const c_char,
    temp_ext: *const c_char,
    backup_ext: *const c_char,
) -> bool {
    let json = unsafe { obs_data_get_json_pretty(data) };
    if !json.is_null() && unsafe { *json } != 0 {
        let len = unsafe { CStr::from_ptr(json) }.to_bytes().len();
        return unsafe {
            os_quick_write_utf8_file_safe(file, json, len, false, temp_ext, backup_ext)
        };
    }
    false
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_apply(target: *mut ObsData, apply_data: *mut ObsData) {
    if target.is_null() || apply_data.is_null() || target == apply_data {
        return;
    }
    let mut cur = unsafe { (*apply_data).head };
    while !cur.is_null() {
        let item = unsafe { &*cur };
        cur = item.next;
        let name = item.name.as_ptr();
        match &item.user {
            Some(SlotValue::String(cs)) => unsafe {
                obs_data_set_string(target, name, cs.as_ptr());
            },
            Some(SlotValue::Int(i)) => unsafe { obs_data_set_int(target, name, *i) },
            Some(SlotValue::Double(f)) => unsafe { obs_data_set_double(target, name, *f) },
            Some(SlotValue::Bool(b)) => unsafe { obs_data_set_bool(target, name, *b) },
            Some(SlotValue::Object(obj)) if !obj.is_null() => unsafe {
                let new_obj = obs_data_create();
                obs_data_apply(new_obj, *obj);
                obs_data_set_obj(target, name, new_obj);
                obs_data_release(new_obj);
            },
            Some(SlotValue::Array(arr)) if !arr.is_null() => unsafe {
                let new_arr = obs_data_array_create();
                for &elem in &(*(*arr)).objects {
                    let cloned = obs_data_create();
                    obs_data_apply(cloned, elem);
                    obs_data_array_push_back(new_arr, cloned);
                    obs_data_release(cloned);
                }
                obs_data_set_array(target, name, new_arr);
                obs_data_array_release(new_arr);
            },
            _ => {}
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_erase(data: *mut ObsData, name: *const c_char) {
    let mut item = unsafe { get_item(data, name) };
    if !item.is_null() {
        unsafe {
            detach_item(item);
            release_item_ptr(&mut item);
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_clear(data: *mut ObsData) {
    if data.is_null() {
        return;
    }
    let mut cur = unsafe { (*data).head };
    while !cur.is_null() {
        unsafe {
            (*cur).clear_slot(SlotKind::User);
            cur = (*cur).next;
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_defaults(data: *mut ObsData) -> *mut ObsData {
    let defaults = unsafe { obs_data_create() };
    if data.is_null() {
        return defaults;
    }
    let mut cur = unsafe { (*data).head };
    while !cur.is_null() {
        let cur_item = cur;
        let item = unsafe { &*cur_item };
        cur = item.next;
        let name = item.name.as_ptr();
        match item.item_type {
            ObsDataType::Null => {}
            ObsDataType::String => unsafe {
                obs_data_set_string(defaults, name, obs_data_get_default_string(data, name));
            },
            ObsDataType::Number => match unsafe { obs_data_item_numtype(cur_item) } {
                ObsDataNumberType::Double => unsafe {
                    obs_data_set_double(defaults, name, obs_data_get_default_double(data, name));
                },
                ObsDataNumberType::Int => unsafe {
                    obs_data_set_int(defaults, name, obs_data_get_default_int(data, name));
                },
                ObsDataNumberType::Invalid => {}
            },
            ObsDataType::Boolean => unsafe {
                obs_data_set_bool(defaults, name, obs_data_get_default_bool(data, name));
            },
            ObsDataType::Object => unsafe {
                let val = obs_data_get_default_obj(data, name);
                let defs = obs_data_get_defaults(val);
                obs_data_set_obj(defaults, name, defs);
                obs_data_release(defs);
                obs_data_release(val);
            },
            ObsDataType::Array => unsafe {
                let arr = obs_data_get_default_array(data, name);
                let defs = obs_data_array_create();
                if !arr.is_null() {
                    for &elem in &(*arr).objects {
                        let d = obs_data_get_defaults(elem);
                        obs_data_array_push_back(defs, d);
                        obs_data_release(d);
                    }
                }
                obs_data_set_array(defaults, name, defs);
                obs_data_array_release(defs);
                obs_data_array_release(arr);
            },
        }
    }
    defaults
}

// --- Setters ---

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_set_string(
    data: *mut ObsData,
    name: *const c_char,
    val: *const c_char,
) {
    let cs = unsafe { cstr_to_cstring_lossy(val) };
    unsafe {
        set_slot_for(
            data,
            core::ptr::null_mut(),
            name,
            SlotKind::User,
            ObsDataType::String,
            Some(SlotValue::String(cs)),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_set_int(
    data: *mut ObsData,
    name: *const c_char,
    val: c_longlong,
) {
    unsafe {
        set_slot_for(
            data,
            core::ptr::null_mut(),
            name,
            SlotKind::User,
            ObsDataType::Number,
            Some(SlotValue::Int(val)),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_set_double(
    data: *mut ObsData,
    name: *const c_char,
    val: f64,
) {
    unsafe {
        set_slot_for(
            data,
            core::ptr::null_mut(),
            name,
            SlotKind::User,
            ObsDataType::Number,
            Some(SlotValue::Double(val)),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_set_bool(data: *mut ObsData, name: *const c_char, val: bool) {
    unsafe {
        set_slot_for(
            data,
            core::ptr::null_mut(),
            name,
            SlotKind::User,
            ObsDataType::Boolean,
            Some(SlotValue::Bool(val)),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_set_obj(
    data: *mut ObsData,
    name: *const c_char,
    obj: *mut ObsData,
) {
    unsafe {
        set_slot_for(
            data,
            core::ptr::null_mut(),
            name,
            SlotKind::User,
            ObsDataType::Object,
            Some(SlotValue::Object(obj)),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_set_array(
    data: *mut ObsData,
    name: *const c_char,
    array: *mut ObsDataArray,
) {
    unsafe {
        set_slot_for(
            data,
            core::ptr::null_mut(),
            name,
            SlotKind::User,
            ObsDataType::Array,
            Some(SlotValue::Array(array)),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_set_default_string(
    data: *mut ObsData,
    name: *const c_char,
    val: *const c_char,
) {
    let cs = unsafe { cstr_to_cstring_lossy(val) };
    unsafe {
        set_slot_for(
            data,
            core::ptr::null_mut(),
            name,
            SlotKind::Default,
            ObsDataType::String,
            Some(SlotValue::String(cs)),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_set_default_int(
    data: *mut ObsData,
    name: *const c_char,
    val: c_longlong,
) {
    unsafe {
        set_slot_for(
            data,
            core::ptr::null_mut(),
            name,
            SlotKind::Default,
            ObsDataType::Number,
            Some(SlotValue::Int(val)),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_set_default_double(
    data: *mut ObsData,
    name: *const c_char,
    val: f64,
) {
    unsafe {
        set_slot_for(
            data,
            core::ptr::null_mut(),
            name,
            SlotKind::Default,
            ObsDataType::Number,
            Some(SlotValue::Double(val)),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_set_default_bool(
    data: *mut ObsData,
    name: *const c_char,
    val: bool,
) {
    unsafe {
        set_slot_for(
            data,
            core::ptr::null_mut(),
            name,
            SlotKind::Default,
            ObsDataType::Boolean,
            Some(SlotValue::Bool(val)),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_set_default_obj(
    data: *mut ObsData,
    name: *const c_char,
    obj: *mut ObsData,
) {
    unsafe {
        set_slot_for(
            data,
            core::ptr::null_mut(),
            name,
            SlotKind::Default,
            ObsDataType::Object,
            Some(SlotValue::Object(obj)),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_set_default_array(
    data: *mut ObsData,
    name: *const c_char,
    arr: *mut ObsDataArray,
) {
    unsafe {
        set_slot_for(
            data,
            core::ptr::null_mut(),
            name,
            SlotKind::Default,
            ObsDataType::Array,
            Some(SlotValue::Array(arr)),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_set_autoselect_string(
    data: *mut ObsData,
    name: *const c_char,
    val: *const c_char,
) {
    let cs = unsafe { cstr_to_cstring_lossy(val) };
    unsafe {
        set_slot_for(
            data,
            core::ptr::null_mut(),
            name,
            SlotKind::Autoselect,
            ObsDataType::String,
            Some(SlotValue::String(cs)),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_set_autoselect_int(
    data: *mut ObsData,
    name: *const c_char,
    val: c_longlong,
) {
    unsafe {
        set_slot_for(
            data,
            core::ptr::null_mut(),
            name,
            SlotKind::Autoselect,
            ObsDataType::Number,
            Some(SlotValue::Int(val)),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_set_autoselect_double(
    data: *mut ObsData,
    name: *const c_char,
    val: f64,
) {
    unsafe {
        set_slot_for(
            data,
            core::ptr::null_mut(),
            name,
            SlotKind::Autoselect,
            ObsDataType::Number,
            Some(SlotValue::Double(val)),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_set_autoselect_bool(
    data: *mut ObsData,
    name: *const c_char,
    val: bool,
) {
    unsafe {
        set_slot_for(
            data,
            core::ptr::null_mut(),
            name,
            SlotKind::Autoselect,
            ObsDataType::Boolean,
            Some(SlotValue::Bool(val)),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_set_autoselect_obj(
    data: *mut ObsData,
    name: *const c_char,
    obj: *mut ObsData,
) {
    unsafe {
        set_slot_for(
            data,
            core::ptr::null_mut(),
            name,
            SlotKind::Autoselect,
            ObsDataType::Object,
            Some(SlotValue::Object(obj)),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_set_autoselect_array(
    data: *mut ObsData,
    name: *const c_char,
    arr: *mut ObsDataArray,
) {
    unsafe {
        set_slot_for(
            data,
            core::ptr::null_mut(),
            name,
            SlotKind::Autoselect,
            ObsDataType::Array,
            Some(SlotValue::Array(arr)),
        );
    }
}

// --- Getters ---

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_string(
    data: *mut ObsData,
    name: *const c_char,
) -> *const c_char {
    unsafe { obs_data_item_get_string(get_item(data, name)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_int(data: *mut ObsData, name: *const c_char) -> c_longlong {
    unsafe { obs_data_item_get_int(get_item(data, name)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_double(data: *mut ObsData, name: *const c_char) -> f64 {
    unsafe { obs_data_item_get_double(get_item(data, name)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_bool(data: *mut ObsData, name: *const c_char) -> bool {
    unsafe { obs_data_item_get_bool(get_item(data, name)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_obj(data: *mut ObsData, name: *const c_char) -> *mut ObsData {
    unsafe { obs_data_item_get_obj(get_item(data, name)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_array(
    data: *mut ObsData,
    name: *const c_char,
) -> *mut ObsDataArray {
    unsafe { obs_data_item_get_array(get_item(data, name)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_default_string(
    data: *mut ObsData,
    name: *const c_char,
) -> *const c_char {
    unsafe { obs_data_item_get_default_string(get_item(data, name)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_default_int(
    data: *mut ObsData,
    name: *const c_char,
) -> c_longlong {
    unsafe { obs_data_item_get_default_int(get_item(data, name)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_default_double(
    data: *mut ObsData,
    name: *const c_char,
) -> f64 {
    unsafe { obs_data_item_get_default_double(get_item(data, name)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_default_bool(
    data: *mut ObsData,
    name: *const c_char,
) -> bool {
    unsafe { obs_data_item_get_default_bool(get_item(data, name)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_default_obj(
    data: *mut ObsData,
    name: *const c_char,
) -> *mut ObsData {
    unsafe { obs_data_item_get_default_obj(get_item(data, name)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_default_array(
    data: *mut ObsData,
    name: *const c_char,
) -> *mut ObsDataArray {
    unsafe { obs_data_item_get_default_array(get_item(data, name)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_autoselect_string(
    data: *mut ObsData,
    name: *const c_char,
) -> *const c_char {
    unsafe { obs_data_item_get_autoselect_string(get_item(data, name)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_autoselect_int(
    data: *mut ObsData,
    name: *const c_char,
) -> c_longlong {
    unsafe { obs_data_item_get_autoselect_int(get_item(data, name)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_autoselect_double(
    data: *mut ObsData,
    name: *const c_char,
) -> f64 {
    unsafe { obs_data_item_get_autoselect_double(get_item(data, name)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_autoselect_bool(
    data: *mut ObsData,
    name: *const c_char,
) -> bool {
    unsafe { obs_data_item_get_autoselect_bool(get_item(data, name)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_autoselect_obj(
    data: *mut ObsData,
    name: *const c_char,
) -> *mut ObsData {
    unsafe { obs_data_item_get_autoselect_obj(get_item(data, name)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_autoselect_array(
    data: *mut ObsData,
    name: *const c_char,
) -> *mut ObsDataArray {
    unsafe { obs_data_item_get_autoselect_array(get_item(data, name)) }
}

// --- Arrays ---

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_array_create() -> *mut ObsDataArray {
    Box::into_raw(Box::new(ObsDataArray {
        ref_count: AtomicI32::new(1),
        objects: Vec::new(),
    }))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_array_addref(array: *mut ObsDataArray) {
    if !array.is_null() {
        unsafe { (*array).ref_count.fetch_add(1, Ordering::Relaxed) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_array_release(array: *mut ObsDataArray) {
    if array.is_null() {
        return;
    }
    if unsafe { (*array).ref_count.fetch_sub(1, Ordering::AcqRel) } == 1 {
        let boxed = unsafe { Box::from_raw(array) };
        for obj in boxed.objects {
            unsafe { obs_data_release(obj) };
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_array_count(array: *mut ObsDataArray) -> usize {
    if array.is_null() {
        0
    } else {
        unsafe { (*array).objects.len() }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_array_item(
    array: *mut ObsDataArray,
    idx: usize,
) -> *mut ObsData {
    if array.is_null() {
        return core::ptr::null_mut();
    }
    let a = unsafe { &*array };
    if idx < a.objects.len() {
        let obj = a.objects[idx];
        unsafe { obs_data_addref(obj) };
        obj
    } else {
        core::ptr::null_mut()
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_array_push_back(
    array: *mut ObsDataArray,
    obj: *mut ObsData,
) -> usize {
    if array.is_null() || obj.is_null() {
        return 0;
    }
    unsafe { obs_data_addref(obj) };
    let a = unsafe { &mut *array };
    let idx = a.objects.len();
    a.objects.push(obj);
    idx
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_array_insert(
    array: *mut ObsDataArray,
    idx: usize,
    obj: *mut ObsData,
) {
    if array.is_null() || obj.is_null() {
        return;
    }
    unsafe { obs_data_addref(obj) };
    let a = unsafe { &mut *array };
    let pos = idx.min(a.objects.len());
    a.objects.insert(pos, obj);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_array_push_back_array(
    array: *mut ObsDataArray,
    array2: *mut ObsDataArray,
) {
    if array.is_null() || array2.is_null() {
        return;
    }
    let objs2 = unsafe { &(*array2).objects };
    for &obj in objs2 {
        unsafe { obs_data_addref(obj) };
    }
    let a = unsafe { &mut *array };
    a.objects.extend_from_slice(objs2);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_array_erase(array: *mut ObsDataArray, idx: usize) {
    if !array.is_null() {
        let a = unsafe { &mut *array };
        if idx < a.objects.len() {
            let obj = a.objects.remove(idx);
            unsafe { obs_data_release(obj) };
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_array_enum(
    array: *mut ObsDataArray,
    cb: Option<unsafe extern "C" fn(data: *mut ObsData, param: *mut c_void)>,
    param: *mut c_void,
) {
    if let (false, Some(func)) = (array.is_null(), cb) {
        let objs = unsafe { &(*array).objects };
        for &obj in objs {
            unsafe { func(obj, param) };
        }
    }
}

// --- Status inspection & clearing ---

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_has_user_value(
    data: *mut ObsData,
    name: *const c_char,
) -> bool {
    !data.is_null() && unsafe { obs_data_item_has_user_value(get_item(data, name)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_has_default_value(
    data: *mut ObsData,
    name: *const c_char,
) -> bool {
    !data.is_null() && unsafe { obs_data_item_has_default_value(get_item(data, name)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_has_autoselect_value(
    data: *mut ObsData,
    name: *const c_char,
) -> bool {
    !data.is_null() && unsafe { obs_data_item_has_autoselect_value(get_item(data, name)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_has_user_value(item: *mut ObsDataItem) -> bool {
    !item.is_null() && unsafe { (*item).user.is_some() }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_has_default_value(item: *mut ObsDataItem) -> bool {
    !item.is_null() && unsafe { (*item).default.is_some() }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_has_autoselect_value(item: *mut ObsDataItem) -> bool {
    !item.is_null() && unsafe { (*item).autoselect.is_some() }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_unset_user_value(data: *mut ObsData, name: *const c_char) {
    unsafe { obs_data_item_unset_user_value(get_item(data, name)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_unset_default_value(data: *mut ObsData, name: *const c_char) {
    unsafe { obs_data_item_unset_default_value(get_item(data, name)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_unset_autoselect_value(data: *mut ObsData, name: *const c_char) {
    unsafe { obs_data_item_unset_autoselect_value(get_item(data, name)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_unset_user_value(item: *mut ObsDataItem) {
    if !item.is_null() {
        unsafe { (*item).clear_slot(SlotKind::User) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_unset_default_value(item: *mut ObsDataItem) {
    if !item.is_null() {
        unsafe { (*item).clear_slot(SlotKind::Default) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_unset_autoselect_value(item: *mut ObsDataItem) {
    if !item.is_null() {
        unsafe { (*item).clear_slot(SlotKind::Autoselect) };
    }
}

// --- Iteration ---

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_first(data: *mut ObsData) -> *mut ObsDataItem {
    if data.is_null() {
        return core::ptr::null_mut();
    }
    let head = unsafe { (*data).head };
    if !head.is_null() {
        unsafe { (*head).ref_count.fetch_add(1, Ordering::Relaxed) };
    }
    head
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_byname(
    data: *mut ObsData,
    name: *const c_char,
) -> *mut ObsDataItem {
    if data.is_null() {
        return core::ptr::null_mut();
    }
    let item = unsafe { get_item(data, name) };
    if !item.is_null() {
        unsafe { (*item).ref_count.fetch_add(1, Ordering::Relaxed) };
    }
    item
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_next(item: *mut *mut ObsDataItem) -> bool {
    if !item.is_null() && !unsafe { *item }.is_null() {
        let next = unsafe { (**item).next };
        unsafe { release_item_ptr(item) };
        unsafe { *item = next };
        if !next.is_null() {
            unsafe { (*next).ref_count.fetch_add(1, Ordering::Relaxed) };
            return true;
        }
    }
    false
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_release(item: *mut *mut ObsDataItem) {
    unsafe { release_item_ptr(item) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_remove(item: *mut *mut ObsDataItem) {
    if !item.is_null() && !unsafe { *item }.is_null() {
        unsafe {
            detach_item(*item);
            release_item_ptr(item);
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_gettype(item: *mut ObsDataItem) -> ObsDataType {
    if item.is_null() {
        ObsDataType::Null
    } else {
        unsafe { (*item).item_type }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_numtype(item: *mut ObsDataItem) -> ObsDataNumberType {
    if item.is_null() || unsafe { (*item).item_type != ObsDataType::Number } {
        return ObsDataNumberType::Invalid;
    }
    match unsafe { (*item).effective() } {
        Some(SlotValue::Int(_)) => ObsDataNumberType::Int,
        Some(SlotValue::Double(_)) => ObsDataNumberType::Double,
        _ => ObsDataNumberType::Invalid,
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_get_name(item: *mut ObsDataItem) -> *const c_char {
    if item.is_null() {
        core::ptr::null()
    } else {
        unsafe { (*item).name.as_ptr() }
    }
}

// --- Item setters ---

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_set_string(
    item: *mut *mut ObsDataItem,
    val: *const c_char,
) {
    let cs = unsafe { cstr_to_cstring_lossy(val) };
    unsafe {
        set_slot_for(
            core::ptr::null_mut(),
            item,
            core::ptr::null(),
            SlotKind::User,
            ObsDataType::String,
            Some(SlotValue::String(cs)),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_set_int(item: *mut *mut ObsDataItem, val: c_longlong) {
    unsafe {
        set_slot_for(
            core::ptr::null_mut(),
            item,
            core::ptr::null(),
            SlotKind::User,
            ObsDataType::Number,
            Some(SlotValue::Int(val)),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_set_double(item: *mut *mut ObsDataItem, val: f64) {
    unsafe {
        set_slot_for(
            core::ptr::null_mut(),
            item,
            core::ptr::null(),
            SlotKind::User,
            ObsDataType::Number,
            Some(SlotValue::Double(val)),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_set_bool(item: *mut *mut ObsDataItem, val: bool) {
    unsafe {
        set_slot_for(
            core::ptr::null_mut(),
            item,
            core::ptr::null(),
            SlotKind::User,
            ObsDataType::Boolean,
            Some(SlotValue::Bool(val)),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_set_obj(
    item: *mut *mut ObsDataItem,
    val: *mut ObsData,
) {
    unsafe {
        set_slot_for(
            core::ptr::null_mut(),
            item,
            core::ptr::null(),
            SlotKind::User,
            ObsDataType::Object,
            Some(SlotValue::Object(val)),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_set_array(
    item: *mut *mut ObsDataItem,
    val: *mut ObsDataArray,
) {
    unsafe {
        set_slot_for(
            core::ptr::null_mut(),
            item,
            core::ptr::null(),
            SlotKind::User,
            ObsDataType::Array,
            Some(SlotValue::Array(val)),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_set_default_string(
    item: *mut *mut ObsDataItem,
    val: *const c_char,
) {
    let cs = unsafe { cstr_to_cstring_lossy(val) };
    unsafe {
        set_slot_for(
            core::ptr::null_mut(),
            item,
            core::ptr::null(),
            SlotKind::Default,
            ObsDataType::String,
            Some(SlotValue::String(cs)),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_set_default_int(
    item: *mut *mut ObsDataItem,
    val: c_longlong,
) {
    unsafe {
        set_slot_for(
            core::ptr::null_mut(),
            item,
            core::ptr::null(),
            SlotKind::Default,
            ObsDataType::Number,
            Some(SlotValue::Int(val)),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_set_default_double(item: *mut *mut ObsDataItem, val: f64) {
    unsafe {
        set_slot_for(
            core::ptr::null_mut(),
            item,
            core::ptr::null(),
            SlotKind::Default,
            ObsDataType::Number,
            Some(SlotValue::Double(val)),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_set_default_bool(item: *mut *mut ObsDataItem, val: bool) {
    unsafe {
        set_slot_for(
            core::ptr::null_mut(),
            item,
            core::ptr::null(),
            SlotKind::Default,
            ObsDataType::Boolean,
            Some(SlotValue::Bool(val)),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_set_default_obj(
    item: *mut *mut ObsDataItem,
    val: *mut ObsData,
) {
    unsafe {
        set_slot_for(
            core::ptr::null_mut(),
            item,
            core::ptr::null(),
            SlotKind::Default,
            ObsDataType::Object,
            Some(SlotValue::Object(val)),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_set_default_array(
    item: *mut *mut ObsDataItem,
    val: *mut ObsDataArray,
) {
    unsafe {
        set_slot_for(
            core::ptr::null_mut(),
            item,
            core::ptr::null(),
            SlotKind::Default,
            ObsDataType::Array,
            Some(SlotValue::Array(val)),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_set_autoselect_string(
    item: *mut *mut ObsDataItem,
    val: *const c_char,
) {
    let cs = unsafe { cstr_to_cstring_lossy(val) };
    unsafe {
        set_slot_for(
            core::ptr::null_mut(),
            item,
            core::ptr::null(),
            SlotKind::Autoselect,
            ObsDataType::String,
            Some(SlotValue::String(cs)),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_set_autoselect_int(
    item: *mut *mut ObsDataItem,
    val: c_longlong,
) {
    unsafe {
        set_slot_for(
            core::ptr::null_mut(),
            item,
            core::ptr::null(),
            SlotKind::Autoselect,
            ObsDataType::Number,
            Some(SlotValue::Int(val)),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_set_autoselect_double(
    item: *mut *mut ObsDataItem,
    val: f64,
) {
    unsafe {
        set_slot_for(
            core::ptr::null_mut(),
            item,
            core::ptr::null(),
            SlotKind::Autoselect,
            ObsDataType::Number,
            Some(SlotValue::Double(val)),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_set_autoselect_bool(
    item: *mut *mut ObsDataItem,
    val: bool,
) {
    unsafe {
        set_slot_for(
            core::ptr::null_mut(),
            item,
            core::ptr::null(),
            SlotKind::Autoselect,
            ObsDataType::Boolean,
            Some(SlotValue::Bool(val)),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_set_autoselect_obj(
    item: *mut *mut ObsDataItem,
    val: *mut ObsData,
) {
    unsafe {
        set_slot_for(
            core::ptr::null_mut(),
            item,
            core::ptr::null(),
            SlotKind::Autoselect,
            ObsDataType::Object,
            Some(SlotValue::Object(val)),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_set_autoselect_array(
    item: *mut *mut ObsDataItem,
    val: *mut ObsDataArray,
) {
    unsafe {
        set_slot_for(
            core::ptr::null_mut(),
            item,
            core::ptr::null(),
            SlotKind::Autoselect,
            ObsDataType::Array,
            Some(SlotValue::Array(val)),
        );
    }
}

// --- Item getters ---

#[inline]
unsafe fn get_slot_val<'a>(
    item: *mut ObsDataItem,
    ty: ObsDataType,
    which: Option<SlotKind>,
) -> Option<&'a SlotValue> {
    if item.is_null() {
        return None;
    }
    let it = unsafe { &*item };
    if it.item_type != ty {
        return None;
    }
    match which {
        None => it.effective(),
        Some(k) => it.slot(k),
    }
}

#[inline]
unsafe fn item_str(item: *mut ObsDataItem, which: Option<SlotKind>) -> *const c_char {
    match unsafe { get_slot_val(item, ObsDataType::String, which) } {
        Some(SlotValue::String(cs)) => cs.as_ptr(),
        _ => c"".as_ptr(),
    }
}

#[inline]
unsafe fn item_int(item: *mut ObsDataItem, which: Option<SlotKind>) -> c_longlong {
    match unsafe { get_slot_val(item, ObsDataType::Number, which) } {
        Some(SlotValue::Int(i)) => *i,
        Some(SlotValue::Double(f)) => *f as c_longlong,
        _ => 0,
    }
}

#[inline]
unsafe fn item_double(item: *mut ObsDataItem, which: Option<SlotKind>) -> f64 {
    match unsafe { get_slot_val(item, ObsDataType::Number, which) } {
        Some(SlotValue::Int(i)) => *i as f64,
        Some(SlotValue::Double(f)) => *f,
        _ => 0.0,
    }
}

#[inline]
unsafe fn item_bool(item: *mut ObsDataItem, which: Option<SlotKind>) -> bool {
    match unsafe { get_slot_val(item, ObsDataType::Boolean, which) } {
        Some(SlotValue::Bool(b)) => *b,
        _ => false,
    }
}

#[inline]
unsafe fn item_obj(item: *mut ObsDataItem, which: Option<SlotKind>) -> *mut ObsData {
    match unsafe { get_slot_val(item, ObsDataType::Object, which) } {
        Some(SlotValue::Object(obj)) if !obj.is_null() => {
            unsafe { obs_data_addref(*obj) };
            *obj
        }
        _ => core::ptr::null_mut(),
    }
}

#[inline]
unsafe fn item_array(item: *mut ObsDataItem, which: Option<SlotKind>) -> *mut ObsDataArray {
    match unsafe { get_slot_val(item, ObsDataType::Array, which) } {
        Some(SlotValue::Array(arr)) if !arr.is_null() => {
            unsafe { obs_data_array_addref(*arr) };
            *arr
        }
        _ => core::ptr::null_mut(),
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_get_string(item: *mut ObsDataItem) -> *const c_char {
    unsafe { item_str(item, None) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_get_int(item: *mut ObsDataItem) -> c_longlong {
    unsafe { item_int(item, None) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_get_double(item: *mut ObsDataItem) -> f64 {
    unsafe { item_double(item, None) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_get_bool(item: *mut ObsDataItem) -> bool {
    unsafe { item_bool(item, None) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_get_obj(item: *mut ObsDataItem) -> *mut ObsData {
    unsafe { item_obj(item, None) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_get_array(item: *mut ObsDataItem) -> *mut ObsDataArray {
    unsafe { item_array(item, None) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_get_default_string(
    item: *mut ObsDataItem,
) -> *const c_char {
    unsafe { item_str(item, Some(SlotKind::Default)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_get_default_int(item: *mut ObsDataItem) -> c_longlong {
    unsafe { item_int(item, Some(SlotKind::Default)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_get_default_double(item: *mut ObsDataItem) -> f64 {
    unsafe { item_double(item, Some(SlotKind::Default)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_get_default_bool(item: *mut ObsDataItem) -> bool {
    unsafe { item_bool(item, Some(SlotKind::Default)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_get_default_obj(item: *mut ObsDataItem) -> *mut ObsData {
    unsafe { item_obj(item, Some(SlotKind::Default)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_get_default_array(
    item: *mut ObsDataItem,
) -> *mut ObsDataArray {
    unsafe { item_array(item, Some(SlotKind::Default)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_get_autoselect_string(
    item: *mut ObsDataItem,
) -> *const c_char {
    unsafe { item_str(item, Some(SlotKind::Autoselect)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_get_autoselect_int(item: *mut ObsDataItem) -> c_longlong {
    unsafe { item_int(item, Some(SlotKind::Autoselect)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_get_autoselect_double(item: *mut ObsDataItem) -> f64 {
    unsafe { item_double(item, Some(SlotKind::Autoselect)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_get_autoselect_bool(item: *mut ObsDataItem) -> bool {
    unsafe { item_bool(item, Some(SlotKind::Autoselect)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_get_autoselect_obj(
    item: *mut ObsDataItem,
) -> *mut ObsData {
    unsafe { item_obj(item, Some(SlotKind::Autoselect)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_get_autoselect_array(
    item: *mut ObsDataItem,
) -> *mut ObsDataArray {
    unsafe { item_array(item, Some(SlotKind::Autoselect)) }
}

// --- Vec2 / Vec3 / Vec4 / Quat helpers ---

#[inline]
unsafe fn set_xyzw(
    data: *mut ObsData,
    name: *const c_char,
    kind: SlotKind,
    vals: &[(&CStr, f64)],
) {
    unsafe {
        let obj = obs_data_create();
        for &(k, v) in vals {
            obs_data_set_double(obj, k.as_ptr(), v);
        }
        set_slot_for(
            data,
            core::ptr::null_mut(),
            name,
            kind,
            ObsDataType::Object,
            Some(SlotValue::Object(obj)),
        );
        obs_data_release(obj);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_set_vec2(
    data: *mut ObsData,
    name: *const c_char,
    val: *const Vec2,
) {
    if !val.is_null() {
        let v = unsafe { &*val };
        unsafe { set_xyzw(data, name, SlotKind::User, &[(c"x", v.x as f64), (c"y", v.y as f64)]) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_set_vec3(
    data: *mut ObsData,
    name: *const c_char,
    val: *const Vec3,
) {
    if !val.is_null() {
        let v = unsafe { &*val };
        unsafe {
            set_xyzw(
                data,
                name,
                SlotKind::User,
                &[(c"x", v.x as f64), (c"y", v.y as f64), (c"z", v.z as f64)],
            );
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_set_vec4(
    data: *mut ObsData,
    name: *const c_char,
    val: *const Vec4,
) {
    if !val.is_null() {
        let v = unsafe { &*val };
        unsafe {
            set_xyzw(
                data,
                name,
                SlotKind::User,
                &[
                    (c"x", v.x as f64),
                    (c"y", v.y as f64),
                    (c"z", v.z as f64),
                    (c"w", v.w as f64),
                ],
            );
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_set_quat(
    data: *mut ObsData,
    name: *const c_char,
    val: *const Quat,
) {
    if !val.is_null() {
        let v = unsafe { &*val };
        unsafe {
            set_xyzw(
                data,
                name,
                SlotKind::User,
                &[
                    (c"x", v.x as f64),
                    (c"y", v.y as f64),
                    (c"z", v.z as f64),
                    (c"w", v.w as f64),
                ],
            );
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_set_default_vec2(
    data: *mut ObsData,
    name: *const c_char,
    val: *const Vec2,
) {
    if !val.is_null() {
        let v = unsafe { &*val };
        unsafe {
            set_xyzw(data, name, SlotKind::Default, &[(c"x", v.x as f64), (c"y", v.y as f64)]);
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_set_default_vec3(
    data: *mut ObsData,
    name: *const c_char,
    val: *const Vec3,
) {
    if !val.is_null() {
        let v = unsafe { &*val };
        unsafe {
            set_xyzw(
                data,
                name,
                SlotKind::Default,
                &[(c"x", v.x as f64), (c"y", v.y as f64), (c"z", v.z as f64)],
            );
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_set_default_vec4(
    data: *mut ObsData,
    name: *const c_char,
    val: *const Vec4,
) {
    if !val.is_null() {
        let v = unsafe { &*val };
        unsafe {
            set_xyzw(
                data,
                name,
                SlotKind::Default,
                &[
                    (c"x", v.x as f64),
                    (c"y", v.y as f64),
                    (c"z", v.z as f64),
                    (c"w", v.w as f64),
                ],
            );
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_set_default_quat(
    data: *mut ObsData,
    name: *const c_char,
    val: *const Quat,
) {
    if !val.is_null() {
        let v = unsafe { &*val };
        unsafe {
            set_xyzw(
                data,
                name,
                SlotKind::Default,
                &[
                    (c"x", v.x as f64),
                    (c"y", v.y as f64),
                    (c"z", v.z as f64),
                    (c"w", v.w as f64),
                ],
            );
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_set_autoselect_vec2(
    data: *mut ObsData,
    name: *const c_char,
    val: *const Vec2,
) {
    if !val.is_null() {
        let v = unsafe { &*val };
        unsafe {
            set_xyzw(data, name, SlotKind::Autoselect, &[(c"x", v.x as f64), (c"y", v.y as f64)]);
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_set_autoselect_vec3(
    data: *mut ObsData,
    name: *const c_char,
    val: *const Vec3,
) {
    if !val.is_null() {
        let v = unsafe { &*val };
        unsafe {
            set_xyzw(
                data,
                name,
                SlotKind::Autoselect,
                &[(c"x", v.x as f64), (c"y", v.y as f64), (c"z", v.z as f64)],
            );
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_set_autoselect_vec4(
    data: *mut ObsData,
    name: *const c_char,
    val: *const Vec4,
) {
    if !val.is_null() {
        let v = unsafe { &*val };
        unsafe {
            set_xyzw(
                data,
                name,
                SlotKind::Autoselect,
                &[
                    (c"x", v.x as f64),
                    (c"y", v.y as f64),
                    (c"z", v.z as f64),
                    (c"w", v.w as f64),
                ],
            );
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_set_autoselect_quat(
    data: *mut ObsData,
    name: *const c_char,
    val: *const Quat,
) {
    if !val.is_null() {
        let v = unsafe { &*val };
        unsafe {
            set_xyzw(
                data,
                name,
                SlotKind::Autoselect,
                &[
                    (c"x", v.x as f64),
                    (c"y", v.y as f64),
                    (c"z", v.z as f64),
                    (c"w", v.w as f64),
                ],
            );
        }
    }
}

#[inline]
unsafe fn read_vec2(obj: *mut ObsData, val: *mut Vec2) {
    if !obj.is_null() && !val.is_null() {
        unsafe {
            (*val).x = obs_data_get_double(obj, c"x".as_ptr()) as f32;
            (*val).y = obs_data_get_double(obj, c"y".as_ptr()) as f32;
            obs_data_release(obj);
        }
    } else if !obj.is_null() {
        unsafe { obs_data_release(obj) };
    }
}

#[inline]
unsafe fn read_vec3(obj: *mut ObsData, val: *mut Vec3) {
    if !obj.is_null() && !val.is_null() {
        unsafe {
            (*val).x = obs_data_get_double(obj, c"x".as_ptr()) as f32;
            (*val).y = obs_data_get_double(obj, c"y".as_ptr()) as f32;
            (*val).z = obs_data_get_double(obj, c"z".as_ptr()) as f32;
            obs_data_release(obj);
        }
    } else if !obj.is_null() {
        unsafe { obs_data_release(obj) };
    }
}

#[inline]
unsafe fn read_vec4(obj: *mut ObsData, val: *mut Vec4) {
    if !obj.is_null() && !val.is_null() {
        unsafe {
            (*val).x = obs_data_get_double(obj, c"x".as_ptr()) as f32;
            (*val).y = obs_data_get_double(obj, c"y".as_ptr()) as f32;
            (*val).z = obs_data_get_double(obj, c"z".as_ptr()) as f32;
            (*val).w = obs_data_get_double(obj, c"w".as_ptr()) as f32;
            obs_data_release(obj);
        }
    } else if !obj.is_null() {
        unsafe { obs_data_release(obj) };
    }
}

#[inline]
unsafe fn read_quat(obj: *mut ObsData, val: *mut Quat) {
    if !obj.is_null() && !val.is_null() {
        unsafe {
            (*val).x = obs_data_get_double(obj, c"x".as_ptr()) as f32;
            (*val).y = obs_data_get_double(obj, c"y".as_ptr()) as f32;
            (*val).z = obs_data_get_double(obj, c"z".as_ptr()) as f32;
            (*val).w = obs_data_get_double(obj, c"w".as_ptr()) as f32;
            obs_data_release(obj);
        }
    } else if !obj.is_null() {
        unsafe { obs_data_release(obj) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_vec2(
    data: *mut ObsData,
    name: *const c_char,
    val: *mut Vec2,
) {
    unsafe { read_vec2(obs_data_get_obj(data, name), val) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_vec3(
    data: *mut ObsData,
    name: *const c_char,
    val: *mut Vec3,
) {
    unsafe { read_vec3(obs_data_get_obj(data, name), val) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_vec4(
    data: *mut ObsData,
    name: *const c_char,
    val: *mut Vec4,
) {
    unsafe { read_vec4(obs_data_get_obj(data, name), val) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_quat(
    data: *mut ObsData,
    name: *const c_char,
    val: *mut Quat,
) {
    unsafe { read_quat(obs_data_get_obj(data, name), val) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_default_vec2(
    data: *mut ObsData,
    name: *const c_char,
    val: *mut Vec2,
) {
    unsafe { read_vec2(obs_data_get_default_obj(data, name), val) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_default_vec3(
    data: *mut ObsData,
    name: *const c_char,
    val: *mut Vec3,
) {
    unsafe { read_vec3(obs_data_get_default_obj(data, name), val) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_default_vec4(
    data: *mut ObsData,
    name: *const c_char,
    val: *mut Vec4,
) {
    unsafe { read_vec4(obs_data_get_default_obj(data, name), val) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_default_quat(
    data: *mut ObsData,
    name: *const c_char,
    val: *mut Quat,
) {
    unsafe { read_quat(obs_data_get_default_obj(data, name), val) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_autoselect_vec2(
    data: *mut ObsData,
    name: *const c_char,
    val: *mut Vec2,
) {
    unsafe { read_vec2(obs_data_get_autoselect_obj(data, name), val) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_autoselect_vec3(
    data: *mut ObsData,
    name: *const c_char,
    val: *mut Vec3,
) {
    unsafe { read_vec3(obs_data_get_autoselect_obj(data, name), val) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_autoselect_vec4(
    data: *mut ObsData,
    name: *const c_char,
    val: *mut Vec4,
) {
    unsafe { read_vec4(obs_data_get_autoselect_obj(data, name), val) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_autoselect_quat(
    data: *mut ObsData,
    name: *const c_char,
    val: *mut Quat,
) {
    unsafe { read_quat(obs_data_get_autoselect_obj(data, name), val) };
}

// --- Frames per second helpers ---

unsafe fn make_frames_per_second(
    fps: MediaFramesPerSecond,
    option: *const c_char,
) -> *mut ObsData {
    let obj = unsafe { obs_data_create() };
    if option.is_null() {
        unsafe {
            obs_data_set_double(obj, c"numerator".as_ptr(), fps.numerator as f64);
            obs_data_set_double(obj, c"denominator".as_ptr(), fps.denominator as f64);
        }
    } else {
        unsafe { obs_data_set_string(obj, c"option".as_ptr(), option) };
    }
    obj
}

unsafe fn parse_frames_per_second(
    data: *mut ObsData,
    fps: *mut MediaFramesPerSecond,
    option: *mut *const c_char,
) -> bool {
    if data.is_null() {
        return false;
    }
    if !option.is_null() {
        let mut opt = unsafe { obs_data_item_byname(data, c"option".as_ptr()) };
        if !opt.is_null() {
            unsafe {
                *option = obs_data_item_get_string(opt);
                obs_data_item_release(&mut opt);
                obs_data_release(data);
            }
            return true;
        }
    }
    if fps.is_null() {
        unsafe { obs_data_release(data) };
        return false;
    }
    let mut num = unsafe { obs_data_item_byname(data, c"numerator".as_ptr()) };
    let mut den = unsafe { obs_data_item_byname(data, c"denominator".as_ptr()) };
    if num.is_null() || den.is_null() {
        unsafe {
            obs_data_item_release(&mut num);
            obs_data_item_release(&mut den);
            obs_data_release(data);
        }
        return false;
    }
    let n = unsafe { obs_data_item_get_int(num) }.clamp(0, u32::MAX as c_longlong) as u32;
    let d = unsafe { obs_data_item_get_int(den) }.clamp(0, u32::MAX as c_longlong) as u32;
    unsafe {
        (*fps).numerator = n;
        (*fps).denominator = d;
        obs_data_item_release(&mut num);
        obs_data_item_release(&mut den);
        obs_data_release(data);
    }
    n != 0 && d != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_set_frames_per_second(
    data: *mut ObsData,
    name: *const c_char,
    fps: MediaFramesPerSecond,
    option: *const c_char,
) {
    unsafe {
        let obj = make_frames_per_second(fps, option);
        obs_data_set_obj(data, name, obj);
        obs_data_release(obj);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_set_default_frames_per_second(
    data: *mut ObsData,
    name: *const c_char,
    fps: MediaFramesPerSecond,
    option: *const c_char,
) {
    unsafe {
        let obj = make_frames_per_second(fps, option);
        obs_data_set_default_obj(data, name, obj);
        obs_data_release(obj);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_set_autoselect_frames_per_second(
    data: *mut ObsData,
    name: *const c_char,
    fps: MediaFramesPerSecond,
    option: *const c_char,
) {
    unsafe {
        let obj = make_frames_per_second(fps, option);
        obs_data_set_autoselect_obj(data, name, obj);
        obs_data_release(obj);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_frames_per_second(
    data: *mut ObsData,
    name: *const c_char,
    fps: *mut MediaFramesPerSecond,
    option: *mut *const c_char,
) -> bool {
    unsafe { parse_frames_per_second(obs_data_get_obj(data, name), fps, option) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_default_frames_per_second(
    data: *mut ObsData,
    name: *const c_char,
    fps: *mut MediaFramesPerSecond,
    option: *mut *const c_char,
) -> bool {
    unsafe { parse_frames_per_second(obs_data_get_default_obj(data, name), fps, option) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_get_autoselect_frames_per_second(
    data: *mut ObsData,
    name: *const c_char,
    fps: *mut MediaFramesPerSecond,
    option: *mut *const c_char,
) -> bool {
    unsafe { parse_frames_per_second(obs_data_get_autoselect_obj(data, name), fps, option) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_set_frames_per_second(
    item: *mut *mut ObsDataItem,
    fps: MediaFramesPerSecond,
    option: *const c_char,
) {
    unsafe {
        let obj = make_frames_per_second(fps, option);
        obs_data_item_set_obj(item, obj);
        obs_data_release(obj);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_set_default_frames_per_second(
    item: *mut *mut ObsDataItem,
    fps: MediaFramesPerSecond,
    option: *const c_char,
) {
    unsafe {
        let obj = make_frames_per_second(fps, option);
        obs_data_item_set_default_obj(item, obj);
        obs_data_release(obj);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_set_autoselect_frames_per_second(
    item: *mut *mut ObsDataItem,
    fps: MediaFramesPerSecond,
    option: *const c_char,
) {
    unsafe {
        let obj = make_frames_per_second(fps, option);
        obs_data_item_set_autoselect_obj(item, obj);
        obs_data_release(obj);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_get_frames_per_second(
    item: *mut ObsDataItem,
    fps: *mut MediaFramesPerSecond,
    option: *mut *const c_char,
) -> bool {
    unsafe { parse_frames_per_second(obs_data_item_get_obj(item), fps, option) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_get_default_frames_per_second(
    item: *mut ObsDataItem,
    fps: *mut MediaFramesPerSecond,
    option: *mut *const c_char,
) -> bool {
    unsafe { parse_frames_per_second(obs_data_item_get_default_obj(item), fps, option) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_data_item_get_autoselect_frames_per_second(
    item: *mut ObsDataItem,
    fps: *mut MediaFramesPerSecond,
    option: *mut *const c_char,
) -> bool {
    unsafe { parse_frames_per_second(obs_data_item_get_autoselect_obj(item), fps, option) }
}

#[allow(dead_code)]
fn _keep_bmem_linked() {
    let _ = bmalloc;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_roundtrip_defaults_fallback_iteration_and_vectors() {
        let json = c"{\"name\":\"OBS \\\"Rust\\\" \\u041f\\u0440\\u0438\\u0432\\u0435\\u0442\",\"count\":42,\"ratio\":1.5,\"enabled\":true,\"items\":[{\"id\":\"scene1\"},{\"id\":\"scene2\"}]}";
        unsafe {
            let d = obs_data_create_from_json(json.as_ptr());
            assert!(!d.is_null());
            assert_eq!(
                CStr::from_ptr(obs_data_get_string(d, c"name".as_ptr())).to_str().unwrap(),
                "OBS \"Rust\" Привет"
            );
            assert_eq!(obs_data_get_int(d, c"count".as_ptr()), 42);
            assert!((obs_data_get_double(d, c"ratio".as_ptr()) - 1.5).abs() < 1e-9);
            assert!(obs_data_get_bool(d, c"enabled".as_ptr()));

            // Default + autoselect priority fallback: user -> default -> autoselect
            obs_data_set_default_int(d, c"def_only".as_ptr(), 77);
            assert_eq!(obs_data_get_int(d, c"def_only".as_ptr()), 77);
            assert!(!obs_data_has_user_value(d, c"def_only".as_ptr()));
            obs_data_set_autoselect_int(d, c"auto_only".as_ptr(), 99);
            assert_eq!(obs_data_get_int(d, c"auto_only".as_ptr()), 99);

            // Vector + FPS helpers
            let v = Vec2 { x: 12.5, y: -3.25 };
            obs_data_set_vec2(d, c"pos".as_ptr(), &v);
            let mut v_out = Vec2 { x: 0.0, y: 0.0 };
            obs_data_get_vec2(d, c"pos".as_ptr(), &mut v_out);
            assert!((v_out.x - 12.5).abs() < 1e-5 && (v_out.y + 3.25).abs() < 1e-5);

            obs_data_set_frames_per_second(
                d,
                c"fps".as_ptr(),
                MediaFramesPerSecond {
                    numerator: 60,
                    denominator: 1,
                },
                core::ptr::null(),
            );
            let mut fps_out = MediaFramesPerSecond {
                numerator: 0,
                denominator: 0,
            };
            assert!(obs_data_get_frames_per_second(
                d,
                c"fps".as_ptr(),
                &mut fps_out,
                core::ptr::null_mut()
            ));
            assert_eq!((fps_out.numerator, fps_out.denominator), (60, 1));

            // Re-serialize without defaults and parse again
            let out_cstr = CStr::from_ptr(obs_data_get_json_pretty(d));
            let d2 = obs_data_create_from_json(out_cstr.as_ptr());
            assert!(!d2.is_null());
            assert_eq!(obs_data_get_int(d2, c"count".as_ptr()), 42);
            assert!(!obs_data_has_user_value(d2, c"def_only".as_ptr()));

            // Item iteration & remove
            let mut item = obs_data_first(d);
            let mut seen = 0;
            while !item.is_null() {
                seen += 1;
                if !obs_data_item_next(&mut item) {
                    break;
                }
            }
            assert!(seen >= 7);

            obs_data_release(d2);
            obs_data_release(d);
        }
    }
}
