//! IEEE 802.3 CRC-32 calculation replacing `libobs/util/crc32.c`.

use core::ffi::c_void;

const fn generate_crc32_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

static CRC32_TAB: [u32; 256] = generate_crc32_table();

/// Computes CRC-32 over `data`, continuing from an initial `crc` value.
pub fn crc32(crc: u32, data: &[u8]) -> u32 {
    let mut state = !crc;
    for &byte in data {
        let idx = ((state ^ u32::from(byte)) & 0xFF) as usize;
        state = CRC32_TAB[idx] ^ (state >> 8);
    }
    !state
}

/// C-ABI drop-in replacement for `calc_crc32` from `libobs/util/crc32.h`.
///
/// # Safety
/// If `size > 0`, `buf` must point to at least `size` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn calc_crc32(crc: u32, buf: *const c_void, size: usize) -> u32 {
    if size == 0 || buf.is_null() {
        return crc;
    }
    // SAFETY: Caller guarantees `buf` is valid for `size` bytes when `size > 0`.
    let bytes = unsafe { core::slice::from_raw_parts(buf.cast::<u8>(), size) };
    crc32(crc, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_and_null_preserve_crc() {
        assert_eq!(crc32(0, &[]), 0);
        assert_eq!(crc32(0x1234_5678, &[]), 0x1234_5678);
        unsafe {
            assert_eq!(calc_crc32(0, core::ptr::null(), 0), 0);
            assert_eq!(calc_crc32(0xDEAD_BEEF, core::ptr::null(), 10), 0xDEAD_BEEF);
        }
    }

    #[test]
    fn standard_check_value() {
        // Standard IEEE 802.3 CRC-32 check value for b"123456789"
        assert_eq!(crc32(0, b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn incremental_matches_oneshot() {
        let full = crc32(0, b"obs-studio-rust");
        let part1 = crc32(0, b"obs-");
        let part2 = crc32(part1, b"studio-rust");
        assert_eq!(full, part2);
    }
}
