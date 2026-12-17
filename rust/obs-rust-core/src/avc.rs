//! H.264/AVC NAL parsing replacing `libobs/obs-avc.c`.

use core::ffi::{c_int, c_void};

use crate::array_serializer::{ArrayOutputData, DArray};
use crate::bitstream::{
    BitstreamReader, bitstream_reader_init, bitstream_reader_read_bits,
};
use crate::nal::{
    EncoderPacket, NalHeaderKind, extract_nal_headers, has_start_code, iter_nal_units,
    obs_nal_find_startcode, parse_nal_packet, parse_nal_packet_priority,
};
use crate::obs_ffi::bmemdup;

pub const OBS_NAL_SLICE: u8 = 1;
pub const OBS_NAL_SLICE_IDR: u8 = 5;
pub const OBS_NAL_SEI: u8 = 6;
pub const OBS_NAL_SPS: u8 = 7;
pub const OBS_NAL_PPS: u8 = 8;

fn compute_avc_keyframe_priority(
    nal_payload: &[u8],
    is_keyframe: &mut bool,
    mut priority: c_int,
) -> c_int {
    let nal_type = nal_payload[0] & 0x1F;
    if nal_type == OBS_NAL_SLICE_IDR {
        *is_keyframe = true;
    }
    let new_priority = c_int::from(nal_payload[0] >> 5);
    if priority < new_priority {
        priority = new_priority;
    }
    priority
}

fn get_ue_golomb(gb: &mut BitstreamReader) -> u8 {
    let mut i = 0i32;
    // SAFETY: `gb` is initialized and valid for reading.
    unsafe {
        while i < 32 && bitstream_reader_read_bits(gb, 1) == 0 {
            i += 1;
        }
        let val = u32::from(bitstream_reader_read_bits(gb, i));
        let base = 1u32.wrapping_shl(i as u32).wrapping_sub(1);
        val.wrapping_add(base) as u8
    }
}

fn get_sps_high_params(sps: &[u8]) -> (u8, u8, u8) {
    // Strip Annex-B emulation_prevention_three_byte (`00 00 03` -> `00 00`).
    let mut rbsp = Vec::with_capacity(sps.len());
    let mut i = 0;
    while i + 2 < sps.len() {
        if sps[i] == 0 && sps[i + 1] == 0 && sps[i + 2] == 3 {
            rbsp.push(sps[i]);
            rbsp.push(sps[i + 1]);
            i += 3;
        } else {
            rbsp.push(sps[i]);
            i += 1;
        }
    }
    rbsp.extend_from_slice(&sps[i..]);

    let mut gb = BitstreamReader {
        pos: 0,
        sub_pos: 0,
        buf: core::ptr::null_mut(),
        len: 0,
    };

    // SAFETY: `rbsp` remains alive and untouched for the duration of `gb` reads.
    unsafe {
        bitstream_reader_init(&mut gb, rbsp.as_mut_ptr(), rbsp.len());
        bitstream_reader_read_bits(&mut gb, 24);
        let _id = get_ue_golomb(&mut gb);
        let chroma_format_idc = get_ue_golomb(&mut gb);
        if chroma_format_idc == 3 {
            bitstream_reader_read_bits(&mut gb, 1);
        }
        let bit_depth_luma = get_ue_golomb(&mut gb);
        let bit_depth_chroma = get_ue_golomb(&mut gb);
        (chroma_format_idc, bit_depth_luma, bit_depth_chroma)
    }
}

/// C-ABI replacement for `obs_avc_keyframe`.
///
/// # Safety
/// If `size > 0`, `data` must point to at least `size` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_avc_keyframe(data: *const u8, size: usize) -> bool {
    if size == 0 || data.is_null() {
        return false;
    }
    // SAFETY: Caller guarantees `data` is valid for `size` bytes.
    let slice = unsafe { core::slice::from_raw_parts(data, size) };
    for unit in iter_nal_units(slice) {
        let nal_type = unit.payload[0] & 0x1F;
        if nal_type == OBS_NAL_SLICE_IDR || nal_type == OBS_NAL_SLICE {
            return nal_type == OBS_NAL_SLICE_IDR;
        }
    }
    false
}

/// C-ABI replacement for `obs_avc_find_startcode`.
///
/// # Safety
/// Same safety invariants as `obs_nal_find_startcode`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_avc_find_startcode(p: *const u8, end: *const u8) -> *const u8 {
    unsafe { obs_nal_find_startcode(p, end) }
}

/// C-ABI replacement for `obs_parse_avc_packet`.
///
/// # Safety
/// `avc_packet` and `src` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_parse_avc_packet(
    avc_packet: *mut EncoderPacket,
    src: *const EncoderPacket,
) {
    unsafe { parse_nal_packet(avc_packet, src, compute_avc_keyframe_priority) }
}

/// C-ABI replacement for `obs_parse_avc_packet_priority`.
///
/// # Safety
/// `packet` must be a valid pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_parse_avc_packet_priority(packet: *const EncoderPacket) -> c_int {
    unsafe { parse_nal_packet_priority(packet, compute_avc_keyframe_priority) }
}

/// C-ABI replacement for `obs_parse_avc_header`.
///
/// # Safety
/// `header` must be a valid writable pointer, and `data` must point to `size` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_parse_avc_header(
    header: *mut *mut u8,
    data: *const u8,
    size: usize,
) -> usize {
    if header.is_null() || data.is_null() || size <= 6 {
        return 0;
    }

    // SAFETY: Caller guarantees `data` is valid for `size` bytes.
    let slice = unsafe { core::slice::from_raw_parts(data, size) };
    if !has_start_code(slice) {
        // SAFETY: `bmemdup` duplicates `size` bytes into `libobs` heap memory.
        unsafe {
            *header = bmemdup(data.cast::<c_void>(), size).cast::<u8>();
        }
        return size;
    }

    let mut sps: Option<&[u8]> = None;
    let mut pps: Option<&[u8]> = None;
    for unit in iter_nal_units(slice) {
        match unit.payload[0] & 0x1F {
            OBS_NAL_SPS => sps = Some(unit.payload),
            OBS_NAL_PPS => pps = Some(unit.payload),
            _ => {}
        }
    }

    let (Some(sps), Some(pps)) = (sps, pps) else {
        return 0;
    };
    if sps.len() < 4 || sps.len() > u16::MAX as usize || pps.len() > u16::MAX as usize {
        return 0;
    }

    let mut output = ArrayOutputData {
        bytes: DArray::new(),
        cur_pos: 0,
    };

    output.write_u8(0x01);
    output.write_slice(&sps[1..4]);
    output.write_u8(0xff);
    output.write_u8(0xe1);

    output.write_be16(sps.len() as u16);
    output.write_slice(sps);
    output.write_u8(0x01);
    output.write_be16(pps.len() as u16);
    output.write_slice(pps);

    let profile_idc = sps[1];
    if matches!(profile_idc, 100 | 110 | 122 | 244) {
        let (chroma_format_idc, bit_depth_luma, bit_depth_chroma) =
            get_sps_high_params(&sps[1..]);
        output.write_u8(0xfc | chroma_format_idc);
        output.write_u8(0xf8 | bit_depth_luma);
        output.write_u8(0xf8 | bit_depth_chroma);
        output.write_u8(0);
    }

    // SAFETY: Caller guarantees `header` is writable.
    unsafe {
        *header = output.bytes.array;
    }
    output.bytes.num
}

/// C-ABI replacement for `obs_extract_avc_headers`.
///
/// # Safety
/// All output pointers must be writable and `packet` valid for `size` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_extract_avc_headers(
    packet: *const u8,
    size: usize,
    new_packet_data: *mut *mut u8,
    new_packet_size: *mut usize,
    header_data: *mut *mut u8,
    header_size: *mut usize,
    sei_data: *mut *mut u8,
    sei_size: *mut usize,
) {
    unsafe {
        extract_nal_headers(
            packet,
            size,
            new_packet_data,
            new_packet_size,
            header_data,
            header_size,
            sei_data,
            sei_size,
            |first_byte| match first_byte & 0x1F {
                OBS_NAL_SPS | OBS_NAL_PPS => NalHeaderKind::Header,
                OBS_NAL_SEI => NalHeaderKind::Sei,
                _ => NalHeaderKind::Packet,
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nal::ObsEncoderType;
    use crate::obs_ffi::bfree;
    use core::ffi::c_long;

    #[test]
    fn keyframe_detection_checks_first_vcl_nal() {
        let idr = [0x00, 0x00, 0x01, 0x67, 0x42, 0x00, 0x00, 0x01, 0x65, 0x88];
        let p_frame = [0x00, 0x00, 0x01, 0x41, 0x9A];
        unsafe {
            assert!(obs_avc_keyframe(idr.as_ptr(), idr.len()));
            assert!(!obs_avc_keyframe(p_frame.as_ptr(), p_frame.len()));
        }
    }

    #[test]
    fn parse_avc_header_builds_avcc_record() {
        // Baseline SPS (profile 66) + PPS (trailing 0x00 merges with 0x00,0x00,0x01 startcode -> 5-byte SPS)
        let annexb = [
            0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xC0, 0x1E, 0xD9, 0x01, // 6-byte SPS
            0x00, 0x00, 0x01, 0x68, 0xCE, 0x38, 0x80, // 4-byte PPS
        ];
        let mut hdr: *mut u8 = core::ptr::null_mut();
        unsafe {
            let len = obs_parse_avc_header(&mut hdr, annexb.as_ptr(), annexb.len());
            assert_eq!(len, 21);
            let out = core::slice::from_raw_parts(hdr, len);
            assert_eq!(out[0], 0x01);
            assert_eq!(&out[1..4], &[0x42, 0xC0, 0x1E]);
            assert_eq!(out[4], 0xFF);
            assert_eq!(out[5], 0xE1);
            assert_eq!(&out[6..8], &[0x00, 0x06]);
            bfree(hdr.cast::<c_void>());
        }
    }

    #[test]
    fn parse_and_extract_avc_packet_roundtrip() {
        let mut annexb = [
            0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xC0, 0x1E, // SPS
            0x00, 0x00, 0x01, 0x06, 0x05, // SEI
            0x00, 0x00, 0x01, 0x65, 0x88, // IDR
        ];
        let src = EncoderPacket {
            data: annexb.as_mut_ptr(),
            size: annexb.len(),
            pts: 100,
            dts: 100,
            timebase_num: 1,
            timebase_den: 60,
            r#type: ObsEncoderType::Video,
            keyframe: false,
            dts_usec: 0,
            sys_dts_usec: 0,
            priority: 0,
            drop_priority: 0,
            track_idx: 0,
            encoder: core::ptr::null_mut(),
        };
        let mut out = src;
        unsafe {
            obs_parse_avc_packet(&mut out, &src);
            assert!(out.keyframe);
            assert_eq!(out.priority, 3);
            assert_eq!(out.drop_priority, 3);
            let payload = core::slice::from_raw_parts(out.data, out.size);
            // 3 length-prefixed NALs: (4+4) + (4+2) + (4+2) = 20 bytes
            assert_eq!(payload.len(), 20);
            assert_eq!(&payload[0..4], &[0, 0, 0, 4]);
            let base = out.data.sub(core::mem::size_of::<c_long>());
            bfree(base.cast::<c_void>());

            let (mut np, mut np_sz) = (core::ptr::null_mut(), 0usize);
            let (mut hd, mut hd_sz) = (core::ptr::null_mut(), 0usize);
            let (mut sei, mut sei_sz) = (core::ptr::null_mut(), 0usize);
            obs_extract_avc_headers(
                annexb.as_ptr(),
                annexb.len(),
                &mut np,
                &mut np_sz,
                &mut hd,
                &mut hd_sz,
                &mut sei,
                &mut sei_sz,
            );
            assert_eq!(hd_sz, 8);
            assert_eq!(sei_sz, 5);
            assert_eq!(np_sz, 5);
            bfree(np.cast::<c_void>());
            bfree(hd.cast::<c_void>());
            bfree(sei.cast::<c_void>());
        }
    }

    #[test]
    fn get_ue_golomb_handles_long_zero_runs_without_panic() {
        let mut zeros = [0u8; 8];
        let mut gb = BitstreamReader {
            pos: 0,
            sub_pos: 0,
            buf: core::ptr::null_mut(),
            len: 0,
        };
        unsafe {
            bitstream_reader_init(&mut gb, zeros.as_mut_ptr(), zeros.len());
            // Previously panicked on `1u8 << 32`.
            let _ = get_ue_golomb(&mut gb);
        }
    }
}
