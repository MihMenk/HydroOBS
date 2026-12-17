//! INI configuration file parser, writer, and defaults store replacing `libobs/util/config-file.c`.

use core::ffi::{CStr, c_char, c_int};
use std::borrow::Cow;
use std::collections::HashMap;
use std::ffi::CString;
use std::fs::File;
use std::io::Write;
use std::sync::Mutex;

pub const CONFIG_SUCCESS: c_int = 0;
pub const CONFIG_FILENOTFOUND: c_int = -1;
pub const CONFIG_ERROR: c_int = -2;

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ConfigOpenType {
    OpenExisting = 0,
    OpenAlways = 1,
}

struct ConfigSection {
    name: String,
    name_c: CString,
    items: Vec<ConfigItem>,
    index: HashMap<String, usize>,
}

struct ConfigItem {
    name: String,
    value: CString,
}

#[derive(Default)]
struct SectionTable {
    sections: Vec<ConfigSection>,
    index: HashMap<String, usize>,
}

impl SectionTable {
    fn find(&self, section: &str, name: &str) -> Option<&CString> {
        let sec_idx = *self.index.get(section)?;
        let sec = &self.sections[sec_idx];
        let item_idx = *sec.index.get(name)?;
        Some(&sec.items[item_idx].value)
    }

    fn set(&mut self, section: &str, name: &str, value: &str) {
        let sec_idx = if let Some(&idx) = self.index.get(section) {
            idx
        } else {
            let idx = self.sections.len();
            self.index.insert(section.to_owned(), idx);
            self.sections.push(ConfigSection {
                name: section.to_owned(),
                name_c: to_cstring_lossy(section),
                items: Vec::new(),
                index: HashMap::new(),
            });
            idx
        };

        let sec = &mut self.sections[sec_idx];
        let value_c = to_cstring_lossy(value);
        if let Some(&item_idx) = sec.index.get(name) {
            sec.items[item_idx].value = value_c;
        } else {
            let item_idx = sec.items.len();
            sec.index.insert(name.to_owned(), item_idx);
            sec.items.push(ConfigItem {
                name: name.to_owned(),
                value: value_c,
            });
        }
    }

    fn remove(&mut self, section: &str, name: &str) -> bool {
        let Some(&sec_idx) = self.index.get(section) else {
            return false;
        };
        let sec = &mut self.sections[sec_idx];
        let Some(item_idx) = sec.index.remove(name) else {
            return false;
        };
        sec.items.remove(item_idx);
        for (i, item) in sec.items.iter().enumerate().skip(item_idx) {
            sec.index.insert(item.name.clone(), i);
        }
        true
    }
}

struct ConfigInner {
    file: Option<String>,
    sections: SectionTable,
    defaults: SectionTable,
}

pub struct ConfigData {
    inner: Mutex<ConfigInner>,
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

fn cstr_cow<'a>(ptr: *const c_char) -> Option<Cow<'a, str>> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: Caller passes a valid NUL-terminated C string.
    Some(unsafe { CStr::from_ptr(ptr) }.to_string_lossy())
}

fn unescape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.peek().copied() {
                Some('\\') => {
                    chars.next();
                    out.push('\\');
                }
                Some('r') => {
                    chars.next();
                    out.push('\r');
                }
                Some('n') => {
                    chars.next();
                    out.push('\n');
                }
                _ => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn escape(val: &str, out: &mut String) {
    for c in val.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\r' => out.push_str("\\r"),
            '\n' => out.push_str("\\n"),
            _ => out.push(c),
        }
    }
}

fn parse_ini_into(table: &mut SectionTable, input: &str) {
    let text = input.strip_prefix('\u{FEFF}').unwrap_or(input);
    let mut current_section: Option<String> = None;

    for raw_line in text.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let trimmed = line.trim_start_matches(|c: char| c == ' ' || c == '\t');
        if trimmed.is_empty() {
            continue;
        }

        if let Some(after_open) = trimmed.strip_prefix('[') {
            if let Some(close_idx) = after_open.find(']') {
                let sec_name = &after_open[..close_idx];
                if !sec_name.is_empty() {
                    current_section = Some(sec_name.to_owned());
                    if !table.index.contains_key(sec_name) {
                        let idx = table.sections.len();
                        table.index.insert(sec_name.to_owned(), idx);
                        table.sections.push(ConfigSection {
                            name: sec_name.to_owned(),
                            name_c: to_cstring_lossy(sec_name),
                            items: Vec::new(),
                            index: HashMap::new(),
                        });
                    }
                    continue;
                }
            }
            break;
        }

        let Some(sec) = current_section.as_deref() else {
            continue;
        };

        if trimmed.starts_with('#') {
            continue;
        }

        if let Some(eq_idx) = trimmed.find('=') {
            let key = &trimmed[..eq_idx];
            let raw_val = &trimmed[eq_idx + 1..];
            let val = unescape(raw_val);
            table.set(sec, key, &val);
        }
    }
}

fn read_config_file(path: &str, always_open: bool) -> Result<String, c_int> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(_) if always_open => match File::create(path) {
            Ok(_) => return Ok(String::new()),
            Err(_) => return Err(CONFIG_FILENOTFOUND),
        },
        Err(_) => return Err(CONFIG_FILENOTFOUND),
    };
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn save_to_path(inner: &ConfigInner, path: &str) -> c_int {
    let mut out = String::new();
    for (idx, sec) in inner.sections.sections.iter().enumerate() {
        if idx > 0 {
            out.push('\n');
        }
        out.push('[');
        out.push_str(&sec.name);
        out.push_str("]\n");

        for item in &sec.items {
            out.push_str(&item.name);
            out.push('=');
            escape(&item.value.to_string_lossy(), &mut out);
            out.push('\n');
        }
    }

    let Ok(mut f) = File::create(path) else {
        return CONFIG_FILENOTFOUND;
    };

    #[cfg(windows)]
    if f.write_all(b"\xEF\xBB\xBF").is_err() {
        return CONFIG_ERROR;
    }

    if f.write_all(out.as_bytes()).is_err() {
        return CONFIG_ERROR;
    }
    if f.flush().is_err() {
        return CONFIG_ERROR;
    }

    CONFIG_SUCCESS
}

fn make_ext_path(base: &str, ext: &str) -> String {
    if ext.starts_with('.') {
        format!("{base}{ext}")
    } else {
        format!("{base}.{ext}")
    }
}

fn str_to_int64(s: &str) -> i64 {
    let trimmed = s.trim_start();
    if trimmed.is_empty() {
        return 0;
    }
    if let Some(hex) = trimmed.strip_prefix("0x") {
        let digits: String = hex.chars().take_while(|c| c.is_ascii_hexdigit()).collect();
        i64::from_str_radix(&digits, 16).unwrap_or(0)
    } else {
        let mut chars = trimmed.chars().peekable();
        let mut num_str = String::new();
        if matches!(chars.peek(), Some('+' | '-')) {
            num_str.push(chars.next().unwrap());
        }
        num_str.extend(chars.take_while(|c| c.is_ascii_digit()));
        num_str.parse::<i64>().unwrap_or(0)
    }
}

fn str_to_uint64(s: &str) -> u64 {
    let trimmed = s.trim_start();
    if trimmed.is_empty() {
        return 0;
    }
    if let Some(hex) = trimmed.strip_prefix("0x") {
        let digits: String = hex.chars().take_while(|c| c.is_ascii_hexdigit()).collect();
        u64::from_str_radix(&digits, 16).unwrap_or(0)
    } else {
        let digits: String = trimmed.chars().take_while(|c| c.is_ascii_digit()).collect();
        digits.parse::<u64>().unwrap_or(0)
    }
}

fn str_to_f64(s: &str) -> f64 {
    let trimmed = s.trim_start();
    if trimmed.is_empty() {
        return 0.0;
    }
    if let Ok(v) = trimmed.trim_end().parse::<f64>() {
        return v;
    }
    // Match `strtod`: accept the longest valid floating-point prefix.
    let bytes = trimmed.as_bytes();
    let mut end = bytes.len();
    while end > 0 {
        if let Ok(sub) = core::str::from_utf8(&bytes[..end])
            && let Ok(v) = sub.parse::<f64>()
        {
            return v;
        }
        end -= 1;
    }
    0.0
}

fn get_string_ptr(config: *mut ConfigData, section: *const c_char, name: *const c_char) -> *const c_char {
    if config.is_null() {
        return core::ptr::null();
    }
    let Some(sec) = cstr_cow(section) else {
        return core::ptr::null();
    };
    let Some(key) = cstr_cow(name) else {
        return core::ptr::null();
    };
    // SAFETY: Caller guarantees `config` is a valid `ConfigData`.
    let inner = unsafe { &*config }
        .inner
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(v) = inner.sections.find(&sec, &key) {
        return v.as_ptr();
    }
    if let Some(v) = inner.defaults.find(&sec, &key) {
        return v.as_ptr();
    }
    core::ptr::null()
}

fn get_default_string_ptr(
    config: *mut ConfigData,
    section: *const c_char,
    name: *const c_char,
) -> *const c_char {
    if config.is_null() {
        return core::ptr::null();
    }
    let Some(sec) = cstr_cow(section) else {
        return core::ptr::null();
    };
    let Some(key) = cstr_cow(name) else {
        return core::ptr::null();
    };
    // SAFETY: Caller guarantees `config` is a valid `ConfigData`.
    let inner = unsafe { &*config }
        .inner
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    inner
        .defaults
        .find(&sec, &key)
        .map_or(core::ptr::null(), |v| v.as_ptr())
}

fn set_value_str(
    config: *mut ConfigData,
    section: *const c_char,
    name: *const c_char,
    value: &str,
) {
    if config.is_null() {
        return;
    }
    let Some(sec) = cstr_cow(section) else {
        return;
    };
    let Some(key) = cstr_cow(name) else {
        return;
    };
    // SAFETY: Caller guarantees `config` is valid.
    let mut inner = unsafe { &*config }
        .inner
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    inner.sections.set(&sec, &key, value);
}

fn set_default_str(
    config: *mut ConfigData,
    section: *const c_char,
    name: *const c_char,
    value: &str,
) {
    if config.is_null() {
        return;
    }
    let Some(sec) = cstr_cow(section) else {
        return;
    };
    let Some(key) = cstr_cow(name) else {
        return;
    };
    // SAFETY: Caller guarantees `config` is valid.
    let mut inner = unsafe { &*config }
        .inner
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    inner.defaults.set(&sec, &key, value);
    if inner.sections.find(&sec, &key).is_none() {
        inner.sections.set(&sec, &key, value);
    }
}

/// C-ABI replacement for `config_create`.
///
/// # Safety
/// `file` must be a valid NUL-terminated UTF-8 path.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn config_create(file: *const c_char) -> *mut ConfigData {
    let Some(path) = cstr_cow(file) else {
        return core::ptr::null_mut();
    };
    let path = path.into_owned();
    if File::create(&path).is_err() {
        return core::ptr::null_mut();
    }
    Box::into_raw(Box::new(ConfigData {
        inner: Mutex::new(ConfigInner {
            file: Some(path),
            sections: SectionTable::default(),
            defaults: SectionTable::default(),
        }),
    }))
}

/// C-ABI replacement for `config_open`.
///
/// # Safety
/// `config` must be writable and `file` must be a valid NUL-terminated path.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn config_open(
    config: *mut *mut ConfigData,
    file: *const c_char,
    open_type: ConfigOpenType,
) -> c_int {
    if config.is_null() {
        return CONFIG_ERROR;
    }
    let Some(path) = cstr_cow(file) else {
        return CONFIG_ERROR;
    };
    let path = path.into_owned();

    let always_open = open_type == ConfigOpenType::OpenAlways;
    let content = match read_config_file(&path, always_open) {
        Ok(c) => c,
        Err(code) => {
            unsafe {
                *config = core::ptr::null_mut();
            }
            return code;
        }
    };

    let mut sections = SectionTable::default();
    parse_ini_into(&mut sections, &content);

    let ptr = Box::into_raw(Box::new(ConfigData {
        inner: Mutex::new(ConfigInner {
            file: Some(path),
            sections,
            defaults: SectionTable::default(),
        }),
    }));
    unsafe {
        *config = ptr;
    }
    CONFIG_SUCCESS
}

/// C-ABI replacement for `config_open_string`.
///
/// # Safety
/// `config` must be writable and `str` must be a valid NUL-terminated string (or null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn config_open_string(
    config: *mut *mut ConfigData,
    str_ptr: *const c_char,
) -> c_int {
    if config.is_null() {
        return CONFIG_ERROR;
    }
    let mut sections = SectionTable::default();
    if let Some(s) = cstr_cow(str_ptr) {
        parse_ini_into(&mut sections, &s);
    }
    let ptr = Box::into_raw(Box::new(ConfigData {
        inner: Mutex::new(ConfigInner {
            file: None,
            sections,
            defaults: SectionTable::default(),
        }),
    }));
    unsafe {
        *config = ptr;
    }
    CONFIG_SUCCESS
}

/// C-ABI replacement for `config_open_defaults`.
///
/// # Safety
/// `config` must be valid and `file` must be a valid NUL-terminated path.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn config_open_defaults(
    config: *mut ConfigData,
    file: *const c_char,
) -> c_int {
    if config.is_null() {
        return CONFIG_ERROR;
    }
    let Some(path) = cstr_cow(file) else {
        return CONFIG_ERROR;
    };
    let content = match read_config_file(&path, false) {
        Ok(c) => c,
        Err(code) => return code,
    };
    let mut inner = unsafe { &*config }
        .inner
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    parse_ini_into(&mut inner.defaults, &content);
    CONFIG_SUCCESS
}

/// C-ABI replacement for `config_save`.
///
/// # Safety
/// `config` must be a valid `ConfigData` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn config_save(config: *mut ConfigData) -> c_int {
    if config.is_null() {
        return CONFIG_ERROR;
    }
    let inner = unsafe { &*config }
        .inner
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let Some(path) = inner.file.as_deref() else {
        return CONFIG_ERROR;
    };
    save_to_path(&inner, path)
}

/// C-ABI replacement for `config_save_safe`.
///
/// # Safety
/// `config` must be valid and `temp_ext`/`backup_ext` valid NUL-terminated strings (or null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn config_save_safe(
    config: *mut ConfigData,
    temp_ext: *const c_char,
    backup_ext: *const c_char,
) -> c_int {
    if config.is_null() {
        return CONFIG_ERROR;
    }
    let Some(temp_ext_s) = cstr_cow(temp_ext) else {
        return CONFIG_ERROR;
    };
    if temp_ext_s.is_empty() {
        return CONFIG_ERROR;
    }

    let inner = unsafe { &*config }
        .inner
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let Some(file_path) = inner.file.as_deref() else {
        return CONFIG_ERROR;
    };

    let temp_path = make_ext_path(file_path, &temp_ext_s);
    let ret = save_to_path(&inner, &temp_path);
    if ret != CONFIG_SUCCESS {
        return ret;
    }

    if let Some(backup_ext_s) = cstr_cow(backup_ext)
        && !backup_ext_s.is_empty()
    {
        let backup_path = make_ext_path(file_path, &backup_ext_s);
        let _ = std::fs::remove_file(&backup_path);
        if std::path::Path::new(file_path).exists() && std::fs::rename(file_path, &backup_path).is_err() {
            return CONFIG_ERROR;
        }
    } else if std::path::Path::new(file_path).exists() {
        let _ = std::fs::remove_file(file_path);
    }

    if std::fs::rename(&temp_path, file_path).is_err() {
        return CONFIG_ERROR;
    }
    CONFIG_SUCCESS
}

/// C-ABI replacement for `config_close`.
///
/// # Safety
/// `config` must be null or a pointer returned by `config_create` / `config_open*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn config_close(config: *mut ConfigData) {
    if !config.is_null() {
        unsafe {
            drop(Box::from_raw(config));
        }
    }
}

/// C-ABI replacement for `config_num_sections`.
///
/// # Safety
/// `config` must be a valid `ConfigData` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn config_num_sections(config: *mut ConfigData) -> usize {
    if config.is_null() {
        return 0;
    }
    unsafe { &*config }
        .inner
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .sections
        .sections
        .len()
}

/// C-ABI replacement for `config_get_section`.
///
/// # Safety
/// `config` must be a valid `ConfigData` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn config_get_section(
    config: *mut ConfigData,
    idx: usize,
) -> *const c_char {
    if config.is_null() {
        return core::ptr::null();
    }
    let inner = unsafe { &*config }
        .inner
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    inner
        .sections
        .sections
        .get(idx)
        .map_or(core::ptr::null(), |s| s.name_c.as_ptr())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn config_set_string(
    config: *mut ConfigData,
    section: *const c_char,
    name: *const c_char,
    value: *const c_char,
) {
    let val = cstr_cow(value).unwrap_or(Cow::Borrowed(""));
    set_value_str(config, section, name, &val);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn config_set_int(
    config: *mut ConfigData,
    section: *const c_char,
    name: *const c_char,
    value: i64,
) {
    set_value_str(config, section, name, &value.to_string());
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn config_set_uint(
    config: *mut ConfigData,
    section: *const c_char,
    name: *const c_char,
    value: u64,
) {
    set_value_str(config, section, name, &value.to_string());
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn config_set_bool(
    config: *mut ConfigData,
    section: *const c_char,
    name: *const c_char,
    value: bool,
) {
    set_value_str(config, section, name, if value { "true" } else { "false" });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn config_set_double(
    config: *mut ConfigData,
    section: *const c_char,
    name: *const c_char,
    value: f64,
) {
    set_value_str(config, section, name, &value.to_string());
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn config_get_string(
    config: *mut ConfigData,
    section: *const c_char,
    name: *const c_char,
) -> *const c_char {
    get_string_ptr(config, section, name)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn config_get_int(
    config: *mut ConfigData,
    section: *const c_char,
    name: *const c_char,
) -> i64 {
    let ptr = get_string_ptr(config, section, name);
    cstr_cow(ptr).map_or(0, |s| str_to_int64(&s))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn config_get_uint(
    config: *mut ConfigData,
    section: *const c_char,
    name: *const c_char,
) -> u64 {
    let ptr = get_string_ptr(config, section, name);
    cstr_cow(ptr).map_or(0, |s| str_to_uint64(&s))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn config_get_bool(
    config: *mut ConfigData,
    section: *const c_char,
    name: *const c_char,
) -> bool {
    let ptr = get_string_ptr(config, section, name);
    cstr_cow(ptr).is_some_and(|s| s.eq_ignore_ascii_case("true") || str_to_uint64(&s) != 0)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn config_get_double(
    config: *mut ConfigData,
    section: *const c_char,
    name: *const c_char,
) -> f64 {
    let ptr = get_string_ptr(config, section, name);
    cstr_cow(ptr).map_or(0.0, |s| str_to_f64(&s))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn config_remove_value(
    config: *mut ConfigData,
    section: *const c_char,
    name: *const c_char,
) -> bool {
    if config.is_null() {
        return false;
    }
    let Some(sec) = cstr_cow(section) else {
        return false;
    };
    let Some(key) = cstr_cow(name) else {
        return false;
    };
    unsafe { &*config }
        .inner
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .sections
        .remove(&sec, &key)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn config_set_default_string(
    config: *mut ConfigData,
    section: *const c_char,
    name: *const c_char,
    value: *const c_char,
) {
    let val = cstr_cow(value).unwrap_or(Cow::Borrowed(""));
    set_default_str(config, section, name, &val);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn config_set_default_int(
    config: *mut ConfigData,
    section: *const c_char,
    name: *const c_char,
    value: i64,
) {
    set_default_str(config, section, name, &value.to_string());
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn config_set_default_uint(
    config: *mut ConfigData,
    section: *const c_char,
    name: *const c_char,
    value: u64,
) {
    set_default_str(config, section, name, &value.to_string());
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn config_set_default_bool(
    config: *mut ConfigData,
    section: *const c_char,
    name: *const c_char,
    value: bool,
) {
    set_default_str(config, section, name, if value { "true" } else { "false" });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn config_set_default_double(
    config: *mut ConfigData,
    section: *const c_char,
    name: *const c_char,
    value: f64,
) {
    set_default_str(config, section, name, &value.to_string());
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn config_get_default_string(
    config: *mut ConfigData,
    section: *const c_char,
    name: *const c_char,
) -> *const c_char {
    get_default_string_ptr(config, section, name)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn config_get_default_int(
    config: *mut ConfigData,
    section: *const c_char,
    name: *const c_char,
) -> i64 {
    let ptr = get_default_string_ptr(config, section, name);
    cstr_cow(ptr).map_or(0, |s| str_to_int64(&s))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn config_get_default_uint(
    config: *mut ConfigData,
    section: *const c_char,
    name: *const c_char,
) -> u64 {
    let ptr = get_default_string_ptr(config, section, name);
    cstr_cow(ptr).map_or(0, |s| str_to_uint64(&s))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn config_get_default_bool(
    config: *mut ConfigData,
    section: *const c_char,
    name: *const c_char,
) -> bool {
    let ptr = get_default_string_ptr(config, section, name);
    cstr_cow(ptr).is_some_and(|s| s.eq_ignore_ascii_case("true") || str_to_uint64(&s) != 0)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn config_get_default_double(
    config: *mut ConfigData,
    section: *const c_char,
    name: *const c_char,
) -> f64 {
    let ptr = get_default_string_ptr(config, section, name);
    cstr_cow(ptr).map_or(0.0, |s| str_to_f64(&s))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn config_has_user_value(
    config: *mut ConfigData,
    section: *const c_char,
    name: *const c_char,
) -> bool {
    if config.is_null() {
        return false;
    }
    let Some(sec) = cstr_cow(section) else {
        return false;
    };
    let Some(key) = cstr_cow(name) else {
        return false;
    };
    unsafe { &*config }
        .inner
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .sections
        .find(&sec, &key)
        .is_some()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn config_has_default_value(
    config: *mut ConfigData,
    section: *const c_char,
    name: *const c_char,
) -> bool {
    if config.is_null() {
        return false;
    }
    let Some(sec) = cstr_cow(section) else {
        return false;
    };
    let Some(key) = cstr_cow(name) else {
        return false;
    };
    unsafe { &*config }
        .inner
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .defaults
        .find(&sec, &key)
        .is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_escapes_defaults_and_save_safe() {
        let mut path = std::env::temp_dir();
        path.push(format!("obs_rust_cfg_{}.ini", std::process::id()));
        let path_c = CString::new(path.to_string_lossy().as_bytes()).unwrap();

        let ini = CString::new(
            "\u{FEFF}[Video]\n# comment\nBaseCX=1920\nHex=0x10\nNote=line1\\nline2\\\\end\n[Audio]\nEnabled=TRUE\n",
        )
        .unwrap();

        let mut cfg: *mut ConfigData = core::ptr::null_mut();
        unsafe {
            assert_eq!(config_open_string(&mut cfg, ini.as_ptr()), CONFIG_SUCCESS);
            assert_eq!(config_num_sections(cfg), 2);
            assert_eq!(
                CStr::from_ptr(config_get_section(cfg, 0)).to_str().unwrap(),
                "Video"
            );
            assert_eq!(config_get_int(cfg, c"Video".as_ptr(), c"BaseCX".as_ptr()), 1920);
            assert_eq!(config_get_uint(cfg, c"Video".as_ptr(), c"Hex".as_ptr()), 16);
            assert_eq!(
                CStr::from_ptr(config_get_string(cfg, c"Video".as_ptr(), c"Note".as_ptr()))
                    .to_str()
                    .unwrap(),
                "line1\nline2\\end"
            );
            assert!(config_get_bool(cfg, c"Audio".as_ptr(), c"Enabled".as_ptr()));

            config_set_default_int(cfg, c"Video".as_ptr(), c"FPS".as_ptr(), 60);
            assert_eq!(config_get_int(cfg, c"Video".as_ptr(), c"FPS".as_ptr()), 60);
            assert!(config_has_default_value(cfg, c"Video".as_ptr(), c"FPS".as_ptr()));
            assert_eq!(config_get_default_int(cfg, c"Video".as_ptr(), c"FPS".as_ptr()), 60);

            config_close(cfg);

            let cfg2 = config_create(path_c.as_ptr());
            assert!(!cfg2.is_null());
            config_set_string(cfg2, c"General".as_ptr(), c"Greeting".as_ptr(), c"hi\nthere".as_ptr());
            config_set_double(cfg2, c"General".as_ptr(), c"Ratio".as_ptr(), 1.5);
            assert_eq!(
                config_save_safe(cfg2, c"tmp".as_ptr(), c"bak".as_ptr()),
                CONFIG_SUCCESS
            );
            config_close(cfg2);

            let mut cfg3: *mut ConfigData = core::ptr::null_mut();
            assert_eq!(
                config_open(&mut cfg3, path_c.as_ptr(), ConfigOpenType::OpenExisting),
                CONFIG_SUCCESS
            );
            assert_eq!(
                CStr::from_ptr(config_get_string(cfg3, c"General".as_ptr(), c"Greeting".as_ptr()))
                    .to_str()
                    .unwrap(),
                "hi\nthere"
            );
            assert!((config_get_double(cfg3, c"General".as_ptr(), c"Ratio".as_ptr()) - 1.5).abs() < 1e-9);
            assert!(config_remove_value(cfg3, c"General".as_ptr(), c"Ratio".as_ptr()));
            assert!(!config_has_user_value(cfg3, c"General".as_ptr(), c"Ratio".as_ptr()));
            config_close(cfg3);
        }

        let _ = std::fs::remove_file(&path);
        let mut bak = path.clone();
        bak.set_extension("ini.bak");
        let _ = std::fs::remove_file(&bak);
    }
}
