//! Localization string lookup table replacing `libobs/util/text-lookup.c`.

use core::ffi::{CStr, c_char};
use std::borrow::Cow;
use std::collections::HashMap;
use std::ffi::CString;

pub struct TextLookup {
    items: HashMap<String, CString>,
}

fn cstr_cow<'a>(ptr: *const c_char) -> Option<Cow<'a, str>> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: Caller passes a valid NUL-terminated C string.
    Some(unsafe { CStr::from_ptr(ptr) }.to_string_lossy())
}

fn to_cstring_lossy(s: &str) -> CString {
    match CString::new(s) {
        Ok(c) => c,
        Err(_) => {
            let clean: String = s.chars().filter(|&c| c != '\0').collect();
            CString::new(clean).unwrap_or_default()
        }
    }
}

fn convert_string(s: &str) -> String {
    s.replace("\\n", "\n")
        .replace("\\t", "\t")
        .replace("\\r", "\r")
        .replace("\\\"", "\"")
}

fn next_token<'a>(bytes: &'a [u8], pos: &mut usize) -> Option<&'a str> {
    while *pos < bytes.len() {
        let b = bytes[*pos];
        if b == b'#' {
            while *pos < bytes.len() && bytes[*pos] != b'\n' {
                *pos += 1;
            }
            continue;
        }
        if b == b' ' || b == b'\t' {
            *pos += 1;
            continue;
        }
        if b == b'\n' {
            *pos += 1;
            return Some("\n");
        }
        if b == b'=' {
            *pos += 1;
            return Some("=");
        }
        if b == b'"' {
            *pos += 1;
            let start = *pos;
            let mut escaped = false;
            while *pos < bytes.len() && bytes[*pos] != b'\n' {
                let cur = bytes[*pos];
                if !escaped {
                    if cur == b'\\' {
                        escaped = true;
                    } else if cur == b'"' {
                        let end = *pos;
                        *pos += 1;
                        return core::str::from_utf8(&bytes[start..end]).ok();
                    }
                } else {
                    escaped = false;
                }
                *pos += 1;
            }
            return core::str::from_utf8(&bytes[start..*pos]).ok();
        }

        let start = *pos;
        while *pos < bytes.len() {
            let cur = bytes[*pos];
            if matches!(cur, b' ' | b'\t' | b'\n' | b'=' | b'#') {
                break;
            }
            *pos += 1;
        }
        return core::str::from_utf8(&bytes[start..*pos]).ok();
    }
    None
}

fn parse_lookup_data(items: &mut HashMap<String, CString>, raw: &str) {
    let normalized = raw.strip_prefix('\u{FEFF}').unwrap_or(raw).replace('\r', " ");
    let bytes = normalized.as_bytes();
    let mut pos = 0usize;

    while let Some(name) = next_token(bytes, &mut pos) {
        if name == "\n" {
            continue;
        }
        if name == "=" {
            // Skip stray '=' line
            while let Some(t) = next_token(bytes, &mut pos) {
                if t == "\n" {
                    break;
                }
            }
            continue;
        }

        let mut got_eq = false;
        let val = loop {
            let Some(tok) = next_token(bytes, &mut pos) else {
                return;
            };
            if tok == "\n" {
                break None;
            }
            if !got_eq && tok == "=" {
                got_eq = true;
                continue;
            }
            break Some(tok);
        };

        if let Some(v) = val {
            items.insert(name.to_owned(), to_cstring_lossy(&convert_string(v)));
            while let Some(t) = next_token(bytes, &mut pos) {
                if t == "\n" {
                    break;
                }
            }
        }
    }
}

/// C-ABI replacement for `text_lookup_create`.
///
/// # Safety
/// `path` must be a valid NUL-terminated UTF-8 file path.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn text_lookup_create(path: *const c_char) -> *mut TextLookup {
    let lookup = Box::into_raw(Box::new(TextLookup {
        items: HashMap::new(),
    }));
    if !unsafe { text_lookup_add(lookup, path) } {
        unsafe { text_lookup_destroy(lookup) };
        return core::ptr::null_mut();
    }
    lookup
}

/// C-ABI replacement for `text_lookup_add`.
///
/// # Safety
/// `lookup` must be valid and `path` must be a valid NUL-terminated UTF-8 file path.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn text_lookup_add(
    lookup: *mut TextLookup,
    path: *const c_char,
) -> bool {
    if lookup.is_null() {
        return false;
    }
    let Some(path_str) = cstr_cow(path) else {
        return false;
    };
    let Ok(bytes) = std::fs::read(path_str.as_ref()) else {
        return false;
    };
    let content = String::from_utf8_lossy(&bytes);
    // SAFETY: Caller guarantees `lookup` is valid.
    parse_lookup_data(&mut unsafe { &mut *lookup }.items, &content);
    true
}

/// C-ABI replacement for `text_lookup_destroy`.
///
/// # Safety
/// `lookup` must be null or returned by `text_lookup_create`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn text_lookup_destroy(lookup: *mut TextLookup) {
    if !lookup.is_null() {
        unsafe {
            drop(Box::from_raw(lookup));
        }
    }
}

/// C-ABI replacement for `text_lookup_getstr`.
///
/// # Safety
/// `lookup` must be valid (or null), `lookup_val` valid NUL-terminated C string, and `out` writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn text_lookup_getstr(
    lookup: *mut TextLookup,
    lookup_val: *const c_char,
    out: *mut *const c_char,
) -> bool {
    if lookup.is_null() || out.is_null() {
        return false;
    }
    let Some(key) = cstr_cow(lookup_val) else {
        return false;
    };
    // SAFETY: Caller guarantees `lookup` and `out` are valid.
    if let Some(val) = unsafe { &*lookup }.items.get(key.as_ref()) {
        unsafe {
            *out = val.as_ptr();
        }
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_obs_locale_file_and_escapes() {
        let mut path = std::env::temp_dir();
        path.push(format!("obs_rust_lookup_{}.ini", std::process::id()));
        std::fs::write(
            &path,
            "\u{FEFF}# comment\nOK=\"Okay\"\nMulti=\"Line1\\nLine2\\t\\\"Q\\\"\"\nBare=Value # trailing\n",
        )
        .unwrap();

        let path_c = CString::new(path.to_string_lossy().as_bytes()).unwrap();
        unsafe {
            let lk = text_lookup_create(path_c.as_ptr());
            assert!(!lk.is_null());

            let mut out: *const c_char = core::ptr::null();
            assert!(text_lookup_getstr(lk, c"OK".as_ptr(), &mut out));
            assert_eq!(CStr::from_ptr(out).to_str().unwrap(), "Okay");

            assert!(text_lookup_getstr(lk, c"Multi".as_ptr(), &mut out));
            assert_eq!(CStr::from_ptr(out).to_str().unwrap(), "Line1\nLine2\t\"Q\"");

            assert!(text_lookup_getstr(lk, c"Bare".as_ptr(), &mut out));
            assert_eq!(CStr::from_ptr(out).to_str().unwrap(), "Value");

            assert!(!text_lookup_getstr(lk, c"Missing".as_ptr(), &mut out));
            text_lookup_destroy(lk);
        }

        let _ = std::fs::remove_file(&path);
    }
}
