//! NAL unit scanning and shared packet/header helpers replacing `libobs/obs-nal.c`
//! and unifying common logic across `obs-avc` and `obs-hevc`.

use core::ffi::{c_int, c_long, c_void};

use crate::array_serializer::{ArrayOutputData, DArray};

pub const OBS_NAL_PRIORITY_DISPOSABLE: c_int = 0;
pub const OBS_NAL_PRIORITY_LOW: c_int = 1;
pub const OBS_NAL_PRIORITY_HIGH: c_int = 2;
pub const OBS_NAL_PRIORITY_HIGHEST: c_int = 3;

/// Exact C-ABI mirror of `enum obs_encoder_type` in `libobs/obs-encoder.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ObsEncoderType {
    Audio = 0,
    Video = 1,
}

/// Exact C-ABI mirror of `struct encoder_packet` in `libobs/obs-encoder.h`.
#[repr(C)]
#[derive(Copy, Clone)]
pub struct EncoderPacket {
    pub data: *mut u8,
    pub size: usize,
    pub pts: i64,
    pub dts: i64,
    pub timebase_num: i32,
    pub timebase_den: i32,
    pub r#type: ObsEncoderType,
    pub keyframe: bool,
    pub dts_usec: i64,
    pub sys_dts_usec: i64,
    pub priority: c_int,
    pub drop_priority: c_int,
    pub track_idx: usize,
    pub encoder: *mut c_void,
}

/// A single Annex-B NAL unit slice, both with and without its leading start code.
pub struct NalUnit<'a> {
    pub with_startcode: &'a [u8],
    pub payload: &'a [u8],
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum NalHeaderKind {
    Header,
    Sei,
    Packet,
}

/// Returns the byte offset of the first Annex-B start code (`00 00 01` or `00 00 00 01`)
/// in `data`, or `data.len()` if none is present.
pub fn find_startcode_offset(data: &[u8]) -> usize {
    if data.len() < 3 {
        return data.len();
    }

    let mut i = 0usize;
    while i + 5 < data.len() {
        let word = u32::from_le_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]);
        if (word.wrapping_sub(0x0101_0101) & !word & 0x8080_8080) != 0 {
            for j in i..i + 4 {
                if data[j] == 0 && data[j + 1] == 0 && data[j + 2] == 1 {
                    return if j > 0 && data[j - 1] == 0 { j - 1 } else { j };
                }
            }
        }
        i += 4;
    }

    while i + 2 < data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            return if i > 0 && data[i - 1] == 0 { i - 1 } else { i };
        }
        i += 1;
    }

    data.len()
}

/// Returns true if `data` begins with a 3-byte or 4-byte Annex-B start code.
pub fn has_start_code(data: &[u8]) -> bool {
    if data.len() < 4 || data[0] != 0 || data[1] != 0 {
        return false;
    }
    data[2] == 1 || (data[2] == 0 && data[3] == 1)
}

/// Iterates Annex-B NAL units in `data` using the exact traversal rules of `libobs`.
pub fn iter_nal_units(data: &[u8]) -> impl Iterator<Item = NalUnit<'_>> {
    let mut cursor = find_startcode_offset(data);
    core::iter::from_fn(move || {
        let code_start = cursor;
        // Advance past leading 0x00 bytes and the terminating non-zero byte (0x01).
        let mut payload_start = code_start;
        while payload_start < data.len() {
            let b = data[payload_start];
            payload_start += 1;
            if b != 0 {
                break;
            }
        }
        if payload_start >= data.len() {
            return None;
        }
        let rel_end = find_startcode_offset(&data[payload_start..]);
        let nal_end = payload_start + rel_end;
        cursor = nal_end;
        Some(NalUnit {
            with_startcode: &data[code_start..nal_end],
            payload: &data[payload_start..nal_end],
        })
    })
}

/// Shared implementation of `obs_parse_{avc,hevc}_packet`.
///
/// # Safety
/// `out_packet` and `src` must be valid pointers, and if `src.size > 0`, `src.data`
/// must point to `src.size` readable bytes.
pub unsafe fn parse_nal_packet<F>(
    out_packet: *mut EncoderPacket,
    src: *const EncoderPacket,
    mut classify: F,
) where
    F: FnMut(&[u8], &mut bool, c_int) -> c_int,
{
    if out_packet.is_null() || src.is_null() {
        return;
    }
    // SAFETY: Caller guarantees `src` and `out_packet` are valid.
    let src_ref = unsafe { &*src };
    let data = if src_ref.size == 0 || src_ref.data.is_null() {
        &[][..]
    } else {
        // SAFETY: Caller guarantees `src.data` is valid for `src.size` bytes.
        unsafe { core::slice::from_raw_parts(src_ref.data, src_ref.size) }
    };

    let mut packet = *src_ref;
    let mut output = ArrayOutputData {
        bytes: DArray::new(),
        cur_pos: 0,
    };

    // Reserve a leading `c_long` refcount word initialized to 1, matching `obs-avc.c` / `obs-hevc.c`.
    let ref_count: c_long = 1;
    output.write_slice(&ref_count.to_ne_bytes());

    for unit in iter_nal_units(data) {
        packet.priority = classify(unit.payload, &mut packet.keyframe, packet.priority);
        output.write_be32(unit.payload.len() as u32);
        output.write_slice(unit.payload);
    }

    let ref_size = core::mem::size_of::<c_long>();
    // SAFETY: `output.bytes.array` has at least `ref_size` bytes written above.
    packet.data = unsafe { output.bytes.array.add(ref_size) };
    packet.size = output.bytes.num - ref_size;
    packet.drop_priority = packet.priority;

    // SAFETY: Caller guarantees `out_packet` is writable.
    unsafe {
        *out_packet = packet;
    }
}

/// Shared implementation of `obs_parse_{avc,hevc}_packet_priority`.
///
/// # Safety
/// `packet` must be a valid pointer (if `packet.size > 0`, `packet.data` must be valid).
pub unsafe fn parse_nal_packet_priority<F>(packet: *const EncoderPacket, mut classify: F) -> c_int
where
    F: FnMut(&[u8], &mut bool, c_int) -> c_int,
{
    if packet.is_null() {
        return 0;
    }
    // SAFETY: Caller guarantees `packet` is valid.
    let pkt = unsafe { &*packet };
    let data = if pkt.size == 0 || pkt.data.is_null() {
        &[][..]
    } else {
        // SAFETY: Caller guarantees `pkt.data` is valid for `pkt.size` bytes.
        unsafe { core::slice::from_raw_parts(pkt.data, pkt.size) }
    };

    let mut priority = pkt.priority;
    let mut unused_keyframe = false;
    for unit in iter_nal_units(data) {
        priority = classify(unit.payload, &mut unused_keyframe, priority);
    }
    priority
}

/// Shared implementation of `obs_extract_{avc,hevc}_headers`.
///
/// # Safety
/// All non-null output pointers must be writable, and if `size > 0`, `packet` must
/// point to `size` readable bytes.
#[allow(clippy::too_many_arguments)]
pub unsafe fn extract_nal_headers<F>(
    packet: *const u8,
    size: usize,
    new_packet_data: *mut *mut u8,
    new_packet_size: *mut usize,
    header_data: *mut *mut u8,
    header_size: *mut usize,
    sei_data: *mut *mut u8,
    sei_size: *mut usize,
    mut classify: F,
) where
    F: FnMut(u8) -> NalHeaderKind,
{
    let data = if size == 0 || packet.is_null() {
        &[][..]
    } else {
        // SAFETY: Caller guarantees `packet` is valid for `size` bytes.
        unsafe { core::slice::from_raw_parts(packet, size) }
    };

    let mut new_packet = DArray::new();
    let mut header = DArray::new();
    let mut sei = DArray::new();

    for unit in iter_nal_units(data) {
        match classify(unit.payload[0]) {
            NalHeaderKind::Header => header.push_back_slice(unit.with_startcode),
            NalHeaderKind::Sei => sei.push_back_slice(unit.with_startcode),
            NalHeaderKind::Packet => new_packet.push_back_slice(unit.with_startcode),
        }
    }

    // SAFETY: Caller guarantees output pointers are valid writable pointers.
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
        if !sei_data.is_null() {
            *sei_data = sei.array;
        }
        if !sei_size.is_null() {
            *sei_size = sei.num;
        }
    }
}

/// C-ABI replacement for `obs_nal_find_startcode`.
///
/// # Safety
/// If `p < end`, `[p, end)` must be a valid readable byte range.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_nal_find_startcode(p: *const u8, end: *const u8) -> *const u8 {
    if p.is_null() || end.is_null() || p >= end {
        return end;
    }
    // SAFETY: Caller guarantees `[p, end)` is within a single allocated object.
    let len = unsafe { end.offset_from(p) } as usize;
    let slice = unsafe { core::slice::from_raw_parts(p, len) };
    let off = find_startcode_offset(slice);
    // SAFETY: `off <= len`, so `p.add(off)` is within `[p, end]`.
    unsafe { p.add(off) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_startcode_three_and_four_byte() {
        let data = [0x11, 0x00, 0x00, 0x01, 0x65, 0x00, 0x00, 0x00, 0x01, 0x41];
        unsafe {
            let p = data.as_ptr();
            let end = p.add(data.len());
            assert_eq!(obs_nal_find_startcode(p, end), p.add(1));
            assert_eq!(obs_nal_find_startcode(p.add(4), end), p.add(5));
            assert_eq!(obs_nal_find_startcode(p.add(9), end), end);
            assert_eq!(obs_nal_find_startcode(end, end), end);
        }
    }

    #[test]
    fn iter_nal_units_splits_mixed_startcodes() {
        let stream = [
            0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x1E, // SPS
            0x00, 0x00, 0x01, 0x68, 0xCE, // PPS
            0x00, 0x00, 0x00, 0x01, 0x65, 0x88, // IDR
        ];
        let units: Vec<NalUnit<'_>> = iter_nal_units(&stream).collect();
        assert_eq!(units.len(), 3);
        assert_eq!(units[0].payload, &[0x67, 0x42, 0x1E]);
        assert_eq!(units[1].payload, &[0x68, 0xCE]);
        assert_eq!(units[2].payload, &[0x65, 0x88]);
        assert_eq!(units[0].with_startcode, &[0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0x1E]);
        assert_eq!(units[1].with_startcode, &[0x00, 0x00, 0x01, 0x68, 0xCE]);
    }

    #[test]
    fn swar_startcode_matches_naive_across_all_alignments() {
        fn naive(data: &[u8]) -> usize {
            data.windows(3)
                .position(|w| w == [0, 0, 1])
                .map_or(data.len(), |p| if p > 0 && data[p - 1] == 0 { p - 1 } else { p })
        }

        for offset in 0..16 {
            let mut buf = vec![0xAAu8; offset + 8];
            buf[offset..offset + 3].copy_from_slice(&[0, 0, 1]);
            assert_eq!(find_startcode_offset(&buf), naive(&buf));

            let mut buf4 = vec![0xAAu8; offset + 8];
            buf4[offset..offset + 4].copy_from_slice(&[0, 0, 0, 1]);
            assert_eq!(find_startcode_offset(&buf4), naive(&buf4));
        }
        assert_eq!(find_startcode_offset(&[0, 0, 0, 0, 0, 0, 0]), 7);
        assert_eq!(find_startcode_offset(&[0, 0]), 2);
    }
}
