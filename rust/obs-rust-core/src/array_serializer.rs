//! Array serializer replacing `libobs/util/array-serializer.c`.

use core::ffi::c_void;

use crate::obs_ffi::{bfree, bmalloc};

/// Exact C-ABI mirror of `struct darray` in `libobs/util/darray.h`.
#[repr(C)]
#[derive(Copy, Clone)]
pub struct DArray {
    pub array: *mut u8,
    pub num: usize,
    pub capacity: usize,
}

impl DArray {
    pub const fn new() -> Self {
        Self {
            array: core::ptr::null_mut(),
            num: 0,
            capacity: 0,
        }
    }

    pub fn ensure_capacity(&mut self, new_size: usize) {
        if new_size <= self.capacity {
            return;
        }
        let mut new_cap = if self.capacity == 0 {
            new_size
        } else {
            self.capacity * 2
        };
        if new_size > new_cap {
            new_cap = new_size;
        }
        // SAFETY: `new_cap >= new_size > self.capacity >= 0`, so `new_cap > 0`.
        let ptr = unsafe { bmalloc(new_cap) }.cast::<u8>();
        if !self.array.is_null() {
            if self.capacity > 0 {
                // SAFETY: Both pointers are valid for `self.capacity` bytes and non-overlapping.
                unsafe {
                    core::ptr::copy_nonoverlapping(self.array, ptr, self.capacity);
                }
            }
            // SAFETY: `self.array` was allocated by `bmalloc`.
            unsafe {
                bfree(self.array.cast::<c_void>());
            }
        }
        self.array = ptr;
        self.capacity = new_cap;
    }

    pub fn push_back_slice(&mut self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let new_num = self.num + data.len();
        self.ensure_capacity(new_num);
        // SAFETY: Capacity is at least `new_num`, so writing `data.len()` bytes at `self.num` is in bounds.
        unsafe {
            core::ptr::copy_nonoverlapping(data.as_ptr(), self.array.add(self.num), data.len());
        }
        self.num = new_num;
    }

    pub fn clear(&mut self) {
        self.num = 0;
    }

    pub fn free(&mut self) {
        // SAFETY: `self.array` is either null or allocated by `bmalloc`.
        unsafe {
            bfree(self.array.cast::<c_void>());
        }
        self.array = core::ptr::null_mut();
        self.num = 0;
        self.capacity = 0;
    }
}

/// Exact C-ABI mirror of `enum serialize_seek_type` in `libobs/util/serializer.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SerializeSeekType {
    Start = 0,
    Current = 1,
    End = 2,
}

/// Exact C-ABI mirror of `struct serializer` in `libobs/util/serializer.h`.
#[repr(C)]
pub struct Serializer {
    pub data: *mut c_void,
    pub read: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, usize) -> usize>,
    pub write: Option<unsafe extern "C" fn(*mut c_void, *const c_void, usize) -> usize>,
    pub seek: Option<unsafe extern "C" fn(*mut c_void, i64, SerializeSeekType) -> i64>,
    pub get_pos: Option<unsafe extern "C" fn(*mut c_void) -> i64>,
}

/// Exact C-ABI mirror of `struct array_output_data` in `libobs/util/array-serializer.h`.
#[repr(C)]
pub struct ArrayOutputData {
    pub bytes: DArray,
    pub cur_pos: usize,
}

impl ArrayOutputData {
    pub fn write_slice(&mut self, data: &[u8]) {
        let size = data.len();
        if size == 0 {
            return;
        }
        if self.cur_pos < self.bytes.num {
            let new_size = self.cur_pos + size;
            if new_size > self.bytes.num {
                self.bytes.ensure_capacity(new_size);
                self.bytes.num = new_size;
            }
            // SAFETY: `self.cur_pos + size <= self.bytes.num <= self.bytes.capacity`.
            unsafe {
                core::ptr::copy_nonoverlapping(
                    data.as_ptr(),
                    self.bytes.array.add(self.cur_pos),
                    size,
                );
            }
            self.cur_pos += size;
        } else {
            self.bytes.push_back_slice(data);
            self.cur_pos += size;
        }
    }

    pub fn write_u8(&mut self, v: u8) {
        self.write_slice(&[v]);
    }

    pub fn write_be16(&mut self, v: u16) {
        self.write_slice(&v.to_be_bytes());
    }

    pub fn write_be32(&mut self, v: u32) {
        self.write_slice(&v.to_be_bytes());
    }
}

unsafe extern "C" fn array_output_write(
    param: *mut c_void,
    data: *const c_void,
    size: usize,
) -> usize {
    if param.is_null() || data.is_null() || size == 0 {
        return 0;
    }
    // SAFETY: Caller guarantees `param` points to `ArrayOutputData` and `data` has `size` bytes.
    let output = unsafe { &mut *param.cast::<ArrayOutputData>() };
    let slice = unsafe { core::slice::from_raw_parts(data.cast::<u8>(), size) };
    output.write_slice(slice);
    size
}

unsafe extern "C" fn array_output_get_pos(param: *mut c_void) -> i64 {
    if param.is_null() {
        return -1;
    }
    // SAFETY: Caller guarantees `param` points to `ArrayOutputData`.
    let output = unsafe { &*param.cast::<ArrayOutputData>() };
    output.bytes.num as i64
}

unsafe extern "C" fn array_output_seek(
    param: *mut c_void,
    offset: i64,
    seek_type: SerializeSeekType,
) -> i64 {
    if param.is_null() {
        return -1;
    }
    // SAFETY: Caller guarantees `param` points to `ArrayOutputData`.
    let output = unsafe { &mut *param.cast::<ArrayOutputData>() };

    // Preserve C `size_t` wraparound semantics when checking `new_pos > output->bytes.num`.
    let off = offset as isize as usize;
    let new_pos = match seek_type {
        SerializeSeekType::Start => off,
        SerializeSeekType::Current => output.cur_pos.wrapping_add(off),
        SerializeSeekType::End => output.bytes.num.wrapping_sub(off),
    };

    if new_pos > output.bytes.num {
        return -1;
    }

    output.cur_pos = new_pos;
    new_pos as i64
}

/// C-ABI replacement for `array_output_serializer_init`.
///
/// # Safety
/// `s` and `data` must be valid writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn array_output_serializer_init(
    s: *mut Serializer,
    data: *mut ArrayOutputData,
) {
    if s.is_null() || data.is_null() {
        return;
    }
    // SAFETY: Caller guarantees both pointers are valid and writable.
    unsafe {
        *data = ArrayOutputData {
            bytes: DArray::new(),
            cur_pos: 0,
        };
        *s = Serializer {
            data: data.cast::<c_void>(),
            read: None,
            write: Some(array_output_write),
            seek: Some(array_output_seek),
            get_pos: Some(array_output_get_pos),
        };
    }
}

/// C-ABI replacement for `array_output_serializer_free`.
///
/// # Safety
/// `data` must be null or point to an initialized `ArrayOutputData`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn array_output_serializer_free(data: *mut ArrayOutputData) {
    if data.is_null() {
        return;
    }
    // SAFETY: Caller guarantees `data` is valid.
    unsafe {
        (*data).bytes.free();
    }
}

/// C-ABI replacement for `array_output_serializer_reset`.
///
/// # Safety
/// `data` must be null or point to an initialized `ArrayOutputData`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn array_output_serializer_reset(data: *mut ArrayOutputData) {
    if data.is_null() {
        return;
    }
    // SAFETY: Caller guarantees `data` is valid.
    unsafe {
        (*data).bytes.clear();
        (*data).cur_pos = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_obs_cmocka_serializer_test() {
        let mut output = ArrayOutputData {
            bytes: DArray::new(),
            cur_pos: 0,
        };
        let mut s = Serializer {
            data: core::ptr::null_mut(),
            read: None,
            write: None,
            seek: None,
            get_pos: None,
        };

        unsafe {
            array_output_serializer_init(&mut s, &mut output);
            let write_fn = s.write.unwrap();
            let get_pos_fn = s.get_pos.unwrap();
            let seek_fn = s.seek.unwrap();

            for b in [0x01u8, 0xff, 0xe1] {
                write_fn(s.data, (&raw const b).cast::<c_void>(), 1);
            }

            assert_eq!(output.bytes.num, 3);
            let slice = core::slice::from_raw_parts(output.bytes.array, output.bytes.num);
            assert_eq!(slice, &[0x01, 0xff, 0xe1]);
            assert_eq!(get_pos_fn(s.data), 3);

            // Overwrite middle byte via seek + write
            assert_eq!(seek_fn(s.data, 1, SerializeSeekType::Start), 1);
            let patch = 0xAAu8;
            write_fn(s.data, (&raw const patch).cast::<c_void>(), 1);
            let slice = core::slice::from_raw_parts(output.bytes.array, output.bytes.num);
            assert_eq!(slice, &[0x01, 0xAA, 0xe1]);

            assert_eq!(seek_fn(s.data, 99, SerializeSeekType::Start), -1);

            array_output_serializer_reset(&mut output);
            assert_eq!(output.bytes.num, 0);
            assert_eq!(output.cur_pos, 0);

            array_output_serializer_free(&mut output);
            assert!(output.bytes.array.is_null());
        }
    }
}
