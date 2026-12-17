//! Buffered file input/output serializers replacing `libobs/util/file-serializer.c`.

use core::ffi::{CStr, c_char, c_void};
use std::borrow::Cow;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};

use crate::array_serializer::{SerializeSeekType, Serializer};

struct FileOutputData {
    file: Option<BufWriter<File>>,
    temp_name: Option<String>,
    file_name: Option<String>,
}

fn to_seek_from(offset: i64, seek_type: SerializeSeekType) -> Option<SeekFrom> {
    match seek_type {
        SerializeSeekType::Start => u64::try_from(offset).ok().map(SeekFrom::Start),
        SerializeSeekType::Current => Some(SeekFrom::Current(offset)),
        SerializeSeekType::End => Some(SeekFrom::End(offset)),
    }
}

fn cstr_cow<'a>(ptr: *const c_char) -> Option<Cow<'a, str>> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: Caller passes a valid NUL-terminated C string.
    Some(unsafe { CStr::from_ptr(ptr) }.to_string_lossy())
}

unsafe extern "C" fn file_input_read(
    file_ptr: *mut c_void,
    data: *mut c_void,
    size: usize,
) -> usize {
    if file_ptr.is_null() || data.is_null() || size == 0 {
        return 0;
    }
    // SAFETY: `file_ptr` is a `Box<BufReader<File>>` created by `file_input_serializer_init`.
    let file = unsafe { &mut *file_ptr.cast::<BufReader<File>>() };
    let buf = unsafe { core::slice::from_raw_parts_mut(data.cast::<u8>(), size) };
    let mut read_total = 0usize;
    while read_total < buf.len() {
        match file.read(&mut buf[read_total..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => read_total += n,
        }
    }
    read_total
}

unsafe extern "C" fn file_input_seek(
    file_ptr: *mut c_void,
    offset: i64,
    seek_type: SerializeSeekType,
) -> i64 {
    if file_ptr.is_null() {
        return -1;
    }
    let Some(pos) = to_seek_from(offset, seek_type) else {
        return -1;
    };
    // SAFETY: `file_ptr` is a `Box<BufReader<File>>` created by `file_input_serializer_init`.
    let file = unsafe { &mut *file_ptr.cast::<BufReader<File>>() };
    file.seek(pos).map(|p| p as i64).unwrap_or(-1)
}

unsafe extern "C" fn file_input_get_pos(file_ptr: *mut c_void) -> i64 {
    if file_ptr.is_null() {
        return -1;
    }
    // SAFETY: `file_ptr` is a `Box<BufReader<File>>` created by `file_input_serializer_init`.
    let file = unsafe { &mut *file_ptr.cast::<BufReader<File>>() };
    file.stream_position().map(|p| p as i64).unwrap_or(-1)
}

/// C-ABI replacement for `file_input_serializer_init`.
///
/// # Safety
/// `s` must be writable and `path` must be a valid NUL-terminated UTF-8 path string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn file_input_serializer_init(
    s: *mut Serializer,
    path: *const c_char,
) -> bool {
    if s.is_null() {
        return false;
    }
    let Some(path_str) = cstr_cow(path) else {
        return false;
    };
    let Ok(file) = File::open(path_str.as_ref()) else {
        return false;
    };

    let boxed = Box::into_raw(Box::new(BufReader::new(file)));
    // SAFETY: Caller guarantees `s` is writable.
    unsafe {
        *s = Serializer {
            data: boxed.cast::<c_void>(),
            read: Some(file_input_read),
            write: None,
            seek: Some(file_input_seek),
            get_pos: Some(file_input_get_pos),
        };
    }
    true
}

/// C-ABI replacement for `file_input_serializer_free`.
///
/// # Safety
/// `s` must be null or have been initialized by `file_input_serializer_init`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn file_input_serializer_free(s: *mut Serializer) {
    if s.is_null() {
        return;
    }
    // SAFETY: Caller guarantees `s` is valid and `s.data` came from `Box::into_raw`.
    unsafe {
        let data = (*s).data;
        if !data.is_null() {
            drop(Box::from_raw(data.cast::<BufReader<File>>()));
            (*s).data = core::ptr::null_mut();
        }
    }
}

unsafe extern "C" fn file_output_write(
    sdata: *mut c_void,
    data: *const c_void,
    size: usize,
) -> usize {
    if sdata.is_null() || data.is_null() || size == 0 {
        return 0;
    }
    // SAFETY: `sdata` is a `Box<FileOutputData>` created by `file_output_serializer_init*`.
    let out = unsafe { &mut *sdata.cast::<FileOutputData>() };
    let Some(file) = out.file.as_mut() else {
        return 0;
    };
    let buf = unsafe { core::slice::from_raw_parts(data.cast::<u8>(), size) };
    match file.write_all(buf) {
        Ok(()) => size,
        Err(_) => 0,
    }
}

unsafe extern "C" fn file_output_seek(
    sdata: *mut c_void,
    offset: i64,
    seek_type: SerializeSeekType,
) -> i64 {
    if sdata.is_null() {
        return -1;
    }
    let Some(pos) = to_seek_from(offset, seek_type) else {
        return -1;
    };
    // SAFETY: `sdata` is a `Box<FileOutputData>`.
    let out = unsafe { &mut *sdata.cast::<FileOutputData>() };
    let Some(file) = out.file.as_mut() else {
        return -1;
    };
    file.seek(pos).map(|p| p as i64).unwrap_or(-1)
}

unsafe extern "C" fn file_output_get_pos(sdata: *mut c_void) -> i64 {
    if sdata.is_null() {
        return -1;
    }
    // SAFETY: `sdata` is a `Box<FileOutputData>`.
    let out = unsafe { &mut *sdata.cast::<FileOutputData>() };
    let Some(file) = out.file.as_mut() else {
        return -1;
    };
    file.stream_position().map(|p| p as i64).unwrap_or(-1)
}

fn init_output_with_file(
    s: *mut Serializer,
    file: File,
    temp_name: Option<String>,
    file_name: Option<String>,
) {
    let boxed = Box::into_raw(Box::new(FileOutputData {
        file: Some(BufWriter::new(file)),
        temp_name,
        file_name,
    }));
    // SAFETY: Caller guarantees `s` is writable.
    unsafe {
        *s = Serializer {
            data: boxed.cast::<c_void>(),
            read: None,
            write: Some(file_output_write),
            seek: Some(file_output_seek),
            get_pos: Some(file_output_get_pos),
        };
    }
}

/// C-ABI replacement for `file_output_serializer_init`.
///
/// # Safety
/// `s` must be writable and `path` must be a valid NUL-terminated UTF-8 path string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn file_output_serializer_init(
    s: *mut Serializer,
    path: *const c_char,
) -> bool {
    if s.is_null() {
        return false;
    }
    let Some(path_str) = cstr_cow(path) else {
        return false;
    };
    let Ok(file) = File::create(path_str.as_ref()) else {
        return false;
    };
    init_output_with_file(s, file, None, None);
    true
}

/// C-ABI replacement for `file_output_serializer_init_safe`.
///
/// # Safety
/// `s` must be writable and `path`/`temp_ext` must be valid NUL-terminated UTF-8 strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn file_output_serializer_init_safe(
    s: *mut Serializer,
    path: *const c_char,
    temp_ext: *const c_char,
) -> bool {
    if s.is_null() {
        return false;
    }
    let Some(path_str) = cstr_cow(path) else {
        return false;
    };
    let Some(ext_str) = cstr_cow(temp_ext) else {
        return false;
    };
    if ext_str.is_empty() {
        return false;
    }

    let temp_name = if ext_str.starts_with('.') {
        format!("{path_str}{ext_str}")
    } else {
        format!("{path_str}.{ext_str}")
    };

    let Ok(file) = File::create(&temp_name) else {
        return false;
    };
    init_output_with_file(s, file, Some(temp_name), Some(path_str.into_owned()));
    true
}

/// C-ABI replacement for `file_output_serializer_free`.
///
/// # Safety
/// `s` must be null or have been initialized by `file_output_serializer_init*`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn file_output_serializer_free(s: *mut Serializer) {
    if s.is_null() {
        return;
    }
    // SAFETY: Caller guarantees `s` is valid and `s.data` came from `Box::into_raw`.
    unsafe {
        let data = (*s).data;
        if data.is_null() {
            return;
        }
        let mut out = Box::from_raw(data.cast::<FileOutputData>());
        (*s).data = core::ptr::null_mut();

        if let Some(mut f) = out.file.take() {
            let _ = f.flush();
            drop(f);
        }

        if let (Some(temp_name), Some(file_name)) = (out.temp_name.take(), out.file_name.take()) {
            let _ = std::fs::remove_file(&file_name);
            let _ = std::fs::rename(&temp_name, &file_name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    #[test]
    fn safe_output_and_input_roundtrip() {
        let mut dir = std::env::temp_dir();
        dir.push(format!("obs_rust_file_ser_{}.bin", std::process::id()));
        let path_c = CString::new(dir.to_string_lossy().as_bytes()).unwrap();
        let ext_c = CString::new("tmp").unwrap();

        let mut s_out = Serializer {
            data: core::ptr::null_mut(),
            read: None,
            write: None,
            seek: None,
            get_pos: None,
        };
        let mut s_in = Serializer {
            data: core::ptr::null_mut(),
            read: None,
            write: None,
            seek: None,
            get_pos: None,
        };

        unsafe {
            assert!(file_output_serializer_init_safe(
                &mut s_out,
                path_c.as_ptr(),
                ext_c.as_ptr()
            ));
            let payload = b"hello-obs-rust";
            let w = s_out.write.unwrap()(s_out.data, payload.as_ptr().cast::<c_void>(), payload.len());
            assert_eq!(w, payload.len());
            assert_eq!(s_out.get_pos.unwrap()(s_out.data), payload.len() as i64);
            file_output_serializer_free(&mut s_out);

            assert!(file_input_serializer_init(&mut s_in, path_c.as_ptr()));
            let mut buf = [0u8; 14];
            let r = s_in.read.unwrap()(s_in.data, buf.as_mut_ptr().cast::<c_void>(), buf.len());
            assert_eq!(r, payload.len());
            assert_eq!(&buf, payload);
            assert_eq!(s_in.seek.unwrap()(s_in.data, 6, SerializeSeekType::Start), 6);
            assert_eq!(s_in.get_pos.unwrap()(s_in.data), 6);
            file_input_serializer_free(&mut s_in);
        }

        let _ = std::fs::remove_file(&dir);
    }
}
