//! AV1 OBU parsing and metadata generation replacing `libobs/obs-av1.c`.

use crate::array_serializer::DArray;
use crate::obs_ffi::bmalloc;

const OBS_OBU_SEQUENCE_HEADER: u8 = 1;
const OBS_OBU_FRAME_HEADER: u8 = 3;
const OBS_OBU_METADATA: u8 = 5;
const OBS_OBU_FRAME: u8 = 6;
const METADATA_TYPE_ITUT_T35: u8 = 4;

fn leb128(buf: &[u8]) -> (u64, usize) {
    let mut value = 0u64;
    let mut len = 0usize;

    for &byte in buf.iter().take(8) {
        len += 1;
        value |= u64::from(byte & 0x7f) << ((len - 1) * 7);
        if (byte & 0x80) == 0 {
            break;
        }
    }

    (value, len)
}

#[inline]
fn get_bits(val: u8, n: u32, count: u32) -> u8 {
    (val >> (8 - n - count)) & ((1u8 << count) - 1)
}

fn parse_obu_header(buf: &[u8]) -> (usize, usize, u8) {
    if buf.is_empty() {
        return (0, 0, 0);
    }

    let first = buf[0];
    let obu_type = get_bits(first, 1, 4);
    let extension_flag = get_bits(first, 5, 1);
    let has_size_field = get_bits(first, 6, 1);

    let mut obu_start = 1usize + usize::from(extension_flag != 0);
    let obu_size = if has_size_field != 0 {
        let rem = buf.get(obu_start..).unwrap_or(&[]);
        let (sz, size_len) = leb128(rem);
        obu_start += size_len;
        sz as usize
    } else {
        buf.len() - 1
    };

    (obu_start, obu_size, obu_type)
}

fn encode_uleb128(mut val: u64, out_buf: &mut [u8; 10]) -> usize {
    let mut num_bytes = 0usize;
    let mut b = (val & 0x7f) as u8;
    val >>= 7;
    while val > 0 {
        out_buf[num_bytes] = b | 0x80;
        num_bytes += 1;
        b = (val & 0x7f) as u8;
        val >>= 7;
    }
    out_buf[num_bytes] = b;
    num_bytes + 1
}

/// C-ABI replacement for `metadata_obu_itu_t35`.
///
/// # Safety
/// `out_buffer` and `outbuf_size` must be valid writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn metadata_obu_itu_t35(
    itut_t35_buffer: *const u8,
    itut_bufsize: usize,
    out_buffer: *mut *mut u8,
    outbuf_size: *mut usize,
) {
    unsafe {
        metadata_obu(
            itut_t35_buffer,
            itut_bufsize,
            out_buffer,
            outbuf_size,
            METADATA_TYPE_ITUT_T35,
        );
    }
}

/// C-ABI replacement for `metadata_obu`.
///
/// # Safety
/// `out_buffer` and `outbuf_size` must be valid writable pointers, and if
/// `source_bufsize > 0`, `source_buffer` must point to `source_bufsize` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn metadata_obu(
    source_buffer: *const u8,
    source_bufsize: usize,
    out_buffer: *mut *mut u8,
    outbuf_size: *mut usize,
    metadata_type: u8,
) {
    if out_buffer.is_null() || outbuf_size.is_null() {
        return;
    }

    let obu_header_byte: u8 = (OBS_OBU_METADATA << 3) | (1 << 1);
    let size_field = (1 + source_bufsize + 1) as u64;
    let mut size_buf = [0u8; 10];
    let size_buf_size = encode_uleb128(size_field, &mut size_buf);

    let total_size = 1 + size_buf_size + 1 + source_bufsize + 1;
    // SAFETY: `total_size >= 3 > 0`, freed by C caller with `bfree()`.
    let out_ptr = unsafe { bmalloc(total_size) }.cast::<u8>();
    // SAFETY: `out_ptr` is newly allocated for `total_size` bytes.
    let out_slice = unsafe { core::slice::from_raw_parts_mut(out_ptr, total_size) };

    let mut offset = 0usize;
    out_slice[offset] = obu_header_byte;
    offset += 1;
    out_slice[offset..offset + size_buf_size].copy_from_slice(&size_buf[..size_buf_size]);
    offset += size_buf_size;
    out_slice[offset] = metadata_type;
    offset += 1;
    if source_bufsize > 0 && !source_buffer.is_null() {
        // SAFETY: Caller guarantees `source_buffer` has `source_bufsize` bytes.
        let src_slice = unsafe { core::slice::from_raw_parts(source_buffer, source_bufsize) };
        out_slice[offset..offset + source_bufsize].copy_from_slice(src_slice);
        offset += source_bufsize;
    }
    out_slice[offset] = 0x80;

    // SAFETY: Caller guarantees `out_buffer` and `outbuf_size` are writable.
    unsafe {
        *out_buffer = out_ptr;
        *outbuf_size = total_size;
    }
}

/// C-ABI replacement for `obs_av1_keyframe`.
///
/// # Safety
/// If `size > 0`, `data` must point to at least `size` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_av1_keyframe(data: *const u8, size: usize) -> bool {
    if size == 0 || data.is_null() {
        return false;
    }
    // SAFETY: Caller guarantees `data` is valid for `size` bytes.
    let mut slice = unsafe { core::slice::from_raw_parts(data, size) };

    while !slice.is_empty() {
        let (obu_start, obu_size, obu_type) = parse_obu_header(slice);
        if obu_size > 0 && obu_start < slice.len() {
            if obu_type == OBS_OBU_FRAME || obu_type == OBS_OBU_FRAME_HEADER {
                let val = slice[obu_start];
                if get_bits(val, 0, 1) == 0 {
                    return get_bits(val, 1, 2) == 0;
                }
                return false;
            }
        }
        let step = obu_start.saturating_add(obu_size);
        if step == 0 || step >= slice.len() {
            break;
        }
        slice = &slice[step..];
    }

    false
}

/// C-ABI replacement for `obs_extract_av1_headers`.
///
/// # Safety
/// Output pointers must be writable and `packet` valid for `size` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_extract_av1_headers(
    packet: *const u8,
    size: usize,
    new_packet_data: *mut *mut u8,
    new_packet_size: *mut usize,
    header_data: *mut *mut u8,
    header_size: *mut usize,
) {
    let mut slice = if size == 0 || packet.is_null() {
        &[][..]
    } else {
        // SAFETY: Caller guarantees `packet` is valid for `size` bytes.
        unsafe { core::slice::from_raw_parts(packet, size) }
    };

    let mut new_packet = DArray::new();
    let mut header = DArray::new();

    while !slice.is_empty() {
        let (obu_start, obu_size, obu_type) = parse_obu_header(slice);
        let step = obu_start.saturating_add(obu_size).min(slice.len());
        if step == 0 {
            break;
        }
        let obu = &slice[..step];
        if obu_type == OBS_OBU_METADATA || obu_type == OBS_OBU_SEQUENCE_HEADER {
            header.push_back_slice(obu);
        }
        new_packet.push_back_slice(obu);
        slice = &slice[step..];
    }

    // SAFETY: Caller guarantees output pointers are writable.
    unsafe {
        if !new_packet_data.is_null() {
            *new_packet_data = new_packet.array;
        }
        if !new_packet_size.is_null() {
            *new_packet_size = new_packet.num;
        }
        if !header_data.is_null() {
            *header_data = header.array;
        }
        if !header_size.is_null() {
            *header_size = header.num;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::obs_ffi::bfree;
    use core::ffi::c_void;

    #[test]
    fn av1_keyframe_and_extract_headers() {
        // Sequence header OBU (type=1, has_size=1 => 0x0A), len=2, payload=[0x00, 0x00]
        // Keyframe OBU (type=6, has_size=1 => 0x32), len=2, payload=[0x10 (show_existing=0, frame_type=0), 0x00]
        let packet = [0x0A, 0x02, 0x00, 0x00, 0x32, 0x02, 0x10, 0x00];
        let non_kf = [0x32, 0x02, 0x30, 0x00]; // frame_type = 1 (inter)
        unsafe {
            assert!(obs_av1_keyframe(packet.as_ptr(), packet.len()));
            assert!(!obs_av1_keyframe(non_kf.as_ptr(), non_kf.len()));

            let (mut np, mut np_sz) = (core::ptr::null_mut(), 0usize);
            let (mut hd, mut hd_sz) = (core::ptr::null_mut(), 0usize);
            obs_extract_av1_headers(
                packet.as_ptr(),
                packet.len(),
                &mut np,
                &mut np_sz,
                &mut hd,
                &mut hd_sz,
            );
            assert_eq!(hd_sz, 4);
            assert_eq!(np_sz, 8);
            bfree(np.cast::<c_void>());
            bfree(hd.cast::<c_void>());
        }
    }

    #[test]
    fn metadata_obu_builds_valid_itu_t35() {
        let payload = [0xB5u8, 0x00, 0x31];
        let mut out: *mut u8 = core::ptr::null_mut();
        let mut out_sz = 0usize;
        unsafe {
            metadata_obu_itu_t35(payload.as_ptr(), payload.len(), &mut out, &mut out_sz);
            assert_eq!(out_sz, 1 + 1 + 1 + 3 + 1);
            let slice = core::slice::from_raw_parts(out, out_sz);
            assert_eq!(slice[0], (OBS_OBU_METADATA << 3) | 0x02);
            assert_eq!(slice[1], 5); // 1 + 3 + 1
            assert_eq!(slice[2], METADATA_TYPE_ITUT_T35);
            assert_eq!(&slice[3..6], &payload);
            assert_eq!(slice[6], 0x80);
            bfree(out.cast::<c_void>());
        }
    }
}
