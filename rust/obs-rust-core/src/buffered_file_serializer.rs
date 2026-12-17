//! Asynchronous buffered file writer replacing `libobs/util/buffered-file-serializer.c`.
//!
//! Uses a dedicated writer thread with bounded queued byte budget, coalesced 64 KiB+ chunk flushes,
//! and native `std::fs::File` seek/write I/O instead of C `deque`/`dstr`/`os_event`/`FILE*`.

use core::ffi::{CStr, c_char, c_void};
use std::collections::VecDeque;
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

use crate::array_serializer::{SerializeSeekType, Serializer};

const DEFAULT_BUF_SIZE: usize = 256 * 1024 * 1024;
const DEFAULT_CHUNK_SIZE: usize = 1024 * 1024;
const COALESCE_THRESHOLD: usize = 65536;

struct WriteChunk {
    seek_offset: u64,
    data: Vec<u8>,
}

struct QueueState {
    chunks: VecDeque<WriteChunk>,
    queued_bytes: usize,
    next_pos: u64,
    shutdown_requested: bool,
}

struct WriterShared {
    lock: Mutex<QueueState>,
    space_cv: Condvar,
    data_cv: Condvar,
    buffer_size: usize,
    chunk_size: usize,
    output_error: AtomicBool,
}

struct BufferedFileOutputData {
    shared: Arc<WriterShared>,
    thread: Option<JoinHandle<()>>,
}

fn writer_loop(shared: Arc<WriterShared>, mut file: File) {
    let mut current_pos: u64 = 0;
    let mut batch: Vec<u8> = Vec::with_capacity(shared.chunk_size.max(COALESCE_THRESHOLD));
    let mut want_seek = false;
    let mut seek_target = 0u64;

    loop {
        let flush_now;
        let shutting_down;
        {
            let mut guard = shared.lock.lock().unwrap_or_else(|e| e.into_inner());
            while guard.chunks.is_empty() && !guard.shutdown_requested {
                guard = shared.data_cv.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
            shutting_down = guard.shutdown_requested;
            if guard.chunks.is_empty() && shutting_down {
                break;
            }

            let mut force_flush = false;
            while let Some(front) = guard.chunks.front() {
                if front.seek_offset != current_pos {
                    if !batch.is_empty() || want_seek {
                        force_flush = true;
                        break;
                    }
                    want_seek = true;
                    seek_target = front.seek_offset;
                    current_pos = front.seek_offset;
                }
                if batch.len() + front.data.len() > shared.chunk_size {
                    force_flush = true;
                    break;
                }

                let item = guard.chunks.pop_front().unwrap();
                guard.queued_bytes = guard.queued_bytes.saturating_sub(item.data.len());
                current_pos += item.data.len() as u64;
                batch.extend_from_slice(&item.data);
            }

            shared.space_cv.notify_all();
            flush_now =
                force_flush || !batch.is_empty() && (batch.len() >= COALESCE_THRESHOLD || shutting_down);
            if !flush_now && !shutting_down {
                continue;
            }
        }

        if want_seek {
            if file.seek(SeekFrom::Start(seek_target)).is_err() {
                shared.output_error.store(true, Ordering::Release);
                break;
            }
            want_seek = false;
        }

        if !batch.is_empty() {
            if file.write_all(&batch).is_err() {
                shared.output_error.store(true, Ordering::Release);
                break;
            }
            batch.clear();
        }

        if shutting_down {
            let guard = shared.lock.lock().unwrap_or_else(|e| e.into_inner());
            if guard.chunks.is_empty() {
                break;
            }
        }
    }

    let _ = file.flush();
}

unsafe extern "C" fn buffered_seek(
    opaque: *mut c_void,
    offset: i64,
    seek_type: SerializeSeekType,
) -> i64 {
    if opaque.is_null() {
        return -1;
    }
    let out = unsafe { &*(opaque.cast::<BufferedFileOutputData>()) };
    if out.shared.output_error.load(Ordering::Acquire) {
        return -1;
    }

    let mut guard = out.shared.lock.lock().unwrap_or_else(|e| e.into_inner());
    match seek_type {
        SerializeSeekType::Start => {
            guard.next_pos = u64::try_from(offset).unwrap_or(0);
        }
        SerializeSeekType::Current => {
            guard.next_pos = (guard.next_pos as i64).saturating_add(offset).max(0) as u64;
        }
        SerializeSeekType::End => {
            guard.next_pos = (guard.next_pos as i64).saturating_sub(offset).max(0) as u64;
        }
    }
    guard.next_pos as i64
}

unsafe extern "C" fn buffered_write(
    opaque: *mut c_void,
    buf: *const c_void,
    buf_size: usize,
) -> usize {
    if opaque.is_null() || buf.is_null() || buf_size == 0 {
        return 0;
    }
    let out = unsafe { &*(opaque.cast::<BufferedFileOutputData>()) };
    let input = unsafe { core::slice::from_raw_parts(buf.cast::<u8>(), buf_size) };

    let mut offset = 0usize;
    while offset < buf_size {
        if out.shared.output_error.load(Ordering::Acquire) {
            return offset;
        }

        let mut guard = out.shared.lock.lock().unwrap_or_else(|e| e.into_inner());
        let next_chunk = (buf_size - offset).min(out.shared.chunk_size);
        while guard.queued_bytes + next_chunk > out.shared.buffer_size {
            if out.shared.output_error.load(Ordering::Acquire) {
                return offset;
            }
            guard = out
                .shared
                .space_cv
                .wait(guard)
                .unwrap_or_else(|e| e.into_inner());
        }

        let chunk_end = (offset + out.shared.chunk_size).min(buf_size);
        let seek_offset = guard.next_pos;
        let data = input[offset..chunk_end].to_vec();
        let len = data.len();
        guard.queued_bytes += len;
        guard.next_pos += len as u64;
        guard.chunks.push_back(WriteChunk { seek_offset, data });
        out.shared.data_cv.notify_one();
        offset = chunk_end;
    }

    buf_size
}

unsafe extern "C" fn buffered_get_pos(opaque: *mut c_void) -> i64 {
    if opaque.is_null() {
        return -1;
    }
    let out = unsafe { &*(opaque.cast::<BufferedFileOutputData>()) };
    if out.shared.output_error.load(Ordering::Acquire) {
        return -1;
    }
    out.shared
        .lock
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .next_pos as i64
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn buffered_file_serializer_init_defaults(
    s: *mut Serializer,
    path: *const c_char,
) -> bool {
    unsafe { buffered_file_serializer_init(s, path, 0, 0) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn buffered_file_serializer_init(
    s: *mut Serializer,
    path: *const c_char,
    max_bufsize: usize,
    chunk_size: usize,
) -> bool {
    if s.is_null() || path.is_null() {
        return false;
    }
    let path_str = unsafe { CStr::from_ptr(path) }.to_string_lossy();
    let Ok(file) = File::create(path_str.as_ref()) else {
        return false;
    };

    let shared = Arc::new(WriterShared {
        lock: Mutex::new(QueueState {
            chunks: VecDeque::with_capacity(32),
            queued_bytes: 0,
            next_pos: 0,
            shutdown_requested: false,
        }),
        space_cv: Condvar::new(),
        data_cv: Condvar::new(),
        buffer_size: if max_bufsize != 0 {
            max_bufsize
        } else {
            DEFAULT_BUF_SIZE
        },
        chunk_size: if chunk_size != 0 {
            chunk_size
        } else {
            DEFAULT_CHUNK_SIZE
        },
        output_error: AtomicBool::new(false),
    });

    let thread_shared = Arc::clone(&shared);
    let Ok(thread) = std::thread::Builder::new()
        .name("obs-buf-writer".to_string())
        .spawn(move || writer_loop(thread_shared, file))
    else {
        return false;
    };

    let out = Box::into_raw(Box::new(BufferedFileOutputData {
        shared,
        thread: Some(thread),
    }));

    unsafe {
        *s = Serializer {
            data: out.cast(),
            read: None,
            write: Some(buffered_write),
            seek: Some(buffered_seek),
            get_pos: Some(buffered_get_pos),
        };
    }
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn buffered_file_serializer_free(s: *mut Serializer) {
    if s.is_null() {
        return;
    }
    let ser = unsafe { &mut *s };
    if ser.data.is_null() {
        return;
    }
    let mut out = unsafe { Box::from_raw(ser.data.cast::<BufferedFileOutputData>()) };
    ser.data = core::ptr::null_mut();

    {
        let mut guard = out.shared.lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.shutdown_requested = true;
        out.shared.data_cv.notify_all();
    }
    if let Some(handle) = out.thread.take() {
        let _ = handle.join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;

    #[test]
    fn async_write_and_seek_roundtrip() {
        let mut path = std::env::temp_dir();
        path.push(format!("obs_buf_ser_{}.bin", std::process::id()));
        let cpath = CString::new(path.to_str().unwrap()).unwrap();

        let mut s = Serializer {
            data: core::ptr::null_mut(),
            read: None,
            write: None,
            seek: None,
            get_pos: None,
        };
        unsafe {
            assert!(buffered_file_serializer_init(&mut s, cpath.as_ptr(), 4096, 16));
            let write_fn = s.write.unwrap();
            let seek_fn = s.seek.unwrap();
            let pos_fn = s.get_pos.unwrap();

            assert_eq!(write_fn(s.data, b"AAAA____BBBB".as_ptr().cast(), 12), 12);
            assert_eq!(pos_fn(s.data), 12);
            assert_eq!(seek_fn(s.data, 4, SerializeSeekType::Start), 4);
            assert_eq!(write_fn(s.data, b"1234".as_ptr().cast(), 4), 4);

            buffered_file_serializer_free(&mut s);
        }

        let bytes = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(&bytes, b"AAAA1234BBBB");
    }
}
