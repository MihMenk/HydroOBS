//! Bitstream reader replacing `libobs/util/bitstream.c`.

use core::ffi::c_int;

/// Exact C-ABI mirror of `struct bitstream_reader` in `libobs/util/bitstream.h`.
#[repr(C)]
pub struct BitstreamReader {
    pub pos: u8,
    pub sub_pos: u8,
    pub buf: *mut u8,
    pub len: usize,
}

impl BitstreamReader {
    fn read_bit(&mut self) -> u8 {
        if usize::from(self.pos) >= self.len || self.buf.is_null() {
            return 0;
        }

        // SAFETY: `usize::from(self.pos) < self.len` and caller initialized `buf` for `len` bytes.
        let byte = unsafe { *self.buf.add(usize::from(self.pos)) };
        let bit = u8::from((byte & self.sub_pos) == self.sub_pos);

        self.sub_pos >>= 1;
        if self.sub_pos == 0 {
            self.sub_pos = 0x80;
            self.pos = self.pos.wrapping_add(1);
        }

        bit
    }

    fn read_bits(&mut self, bits: c_int) -> u8 {
        let mut res = 0u8;
        if bits <= 0 {
            return 0;
        }
        for _ in 0..bits {
            res <<= 1;
            res |= self.read_bit();
        }
        res
    }
}

/// C-ABI replacement for `bitstream_reader_init`.
///
/// # Safety
/// `r` must be a valid writable pointer to `BitstreamReader`.
/// If `len > 0`, `data` must remain valid for `len` bytes while `r` is used.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bitstream_reader_init(
    r: *mut BitstreamReader,
    data: *mut u8,
    len: usize,
) {
    if r.is_null() {
        return;
    }
    // SAFETY: Caller guarantees `r` points to writable `BitstreamReader`.
    unsafe {
        *r = BitstreamReader {
            pos: 0,
            sub_pos: 0x80,
            buf: data,
            len,
        };
    }
}

/// C-ABI replacement for `bitstream_reader_read_bit`.
///
/// # Safety
/// `r` must point to an initialized `BitstreamReader`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bitstream_reader_read_bit(r: *mut BitstreamReader) -> u8 {
    if r.is_null() {
        return 0;
    }
    // SAFETY: Caller guarantees `r` is valid and initialized.
    unsafe { (*r).read_bit() }
}

/// C-ABI replacement for `bitstream_reader_read_bits`.
///
/// # Safety
/// `r` must point to an initialized `BitstreamReader`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bitstream_reader_read_bits(r: *mut BitstreamReader, bits: c_int) -> u8 {
    if r.is_null() {
        return 0;
    }
    // SAFETY: Caller guarantees `r` is valid and initialized.
    unsafe { (*r).read_bits(bits) }
}

/// C-ABI replacement for `bitstream_reader_r8`.
///
/// # Safety
/// `r` must point to an initialized `BitstreamReader`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bitstream_reader_r8(r: *mut BitstreamReader) -> u8 {
    unsafe { bitstream_reader_read_bits(r, 8) }
}

/// C-ABI replacement for `bitstream_reader_r16`.
///
/// # Safety
/// `r` must point to an initialized `BitstreamReader`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn bitstream_reader_r16(r: *mut BitstreamReader) -> u16 {
    let hi = unsafe { bitstream_reader_read_bits(r, 8) };
    let lo = unsafe { bitstream_reader_read_bits(r, 8) };
    (u16::from(hi) << 8) | u16::from(lo)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_obs_cmocka_bitstream_test() {
        let mut data = [0x34u8, 0xff, 0xe1, 0x23, 0x91, 0x45];
        let mut reader = BitstreamReader {
            pos: 0,
            sub_pos: 0,
            buf: core::ptr::null_mut(),
            len: 0,
        };

        unsafe {
            bitstream_reader_init(&mut reader, data.as_mut_ptr(), 5);
            assert_eq!(bitstream_reader_read_bits(&mut reader, 8), 0x34);
            assert_eq!(bitstream_reader_read_bits(&mut reader, 1), 1);
            assert_eq!(bitstream_reader_read_bits(&mut reader, 3), 7);
            assert_eq!(bitstream_reader_read_bits(&mut reader, 4), 0xF);
            assert_eq!(bitstream_reader_r8(&mut reader), 0xe1);
            assert_eq!(bitstream_reader_r16(&mut reader), 0x2391);
            assert_eq!(bitstream_reader_r8(&mut reader), 0);
        }
    }
}
