//! HEVC/H.265 NAL parsing replacing `libobs/obs-hevc.c`.

use core::ffi::c_int;

use crate::nal::{
    EncoderPacket, NalHeaderKind, OBS_NAL_PRIORITY_DISPOSABLE, OBS_NAL_PRIORITY_HIGH,
    OBS_NAL_PRIORITY_HIGHEST, extract_nal_headers, iter_nal_units, parse_nal_packet,
    parse_nal_packet_priority,
};

const OBS_HEVC_NAL_TRAIL_N: u8 = 0;
const OBS_HEVC_NAL_TRAIL_R: u8 = 1;
const OBS_HEVC_NAL_TSA_N: u8 = 2;
const OBS_HEVC_NAL_TSA_R: u8 = 3;
const OBS_HEVC_NAL_STSA_N: u8 = 4;
const OBS_HEVC_NAL_STSA_R: u8 = 5;
const OBS_HEVC_NAL_RADL_N: u8 = 6;
const OBS_HEVC_NAL_RADL_R: u8 = 7;
const OBS_HEVC_NAL_RASL_N: u8 = 8;
const OBS_HEVC_NAL_RASL_R: u8 = 9;
const OBS_HEVC_NAL_BLA_W_LP: u8 = 16;
const OBS_HEVC_NAL_RSV_IRAP_VCL23: u8 = 23;
const OBS_HEVC_NAL_VPS: u8 = 32;
const OBS_HEVC_NAL_SPS: u8 = 33;
const OBS_HEVC_NAL_PPS: u8 = 34;
const OBS_HEVC_NAL_SEI_PREFIX: u8 = 39;
const OBS_HEVC_NAL_SEI_SUFFIX: u8 = 40;

fn compute_hevc_keyframe_priority(
    nal_payload: &[u8],
    is_keyframe: &mut bool,
    priority: c_int,
) -> c_int {
    let nal_type = (nal_payload[0] & 0x7F) >> 1;
    let new_priority = match nal_type {
        OBS_HEVC_NAL_BLA_W_LP..=OBS_HEVC_NAL_RSV_IRAP_VCL23 => {
            *is_keyframe = true;
            OBS_NAL_PRIORITY_HIGHEST
        }
        OBS_HEVC_NAL_TRAIL_R
        | OBS_HEVC_NAL_TSA_R
        | OBS_HEVC_NAL_STSA_R
        | OBS_HEVC_NAL_RADL_R
        | OBS_HEVC_NAL_RASL_R => OBS_NAL_PRIORITY_HIGH,
        OBS_HEVC_NAL_TRAIL_N
        | OBS_HEVC_NAL_TSA_N
        | OBS_HEVC_NAL_STSA_N
        | OBS_HEVC_NAL_RADL_N
        | OBS_HEVC_NAL_RASL_N
        | _ => OBS_NAL_PRIORITY_DISPOSABLE,
    };
    priority.max(new_priority)
}

/// C-ABI replacement for `obs_hevc_keyframe`.
///
/// # Safety
/// If `size > 0`, `data` must point to at least `size` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_hevc_keyframe(data: *const u8, size: usize) -> bool {
    if size == 0 || data.is_null() {
        return false;
    }
    // SAFETY: Caller guarantees `data` is valid for `size` bytes.
    let slice = unsafe { core::slice::from_raw_parts(data, size) };
    for unit in iter_nal_units(slice) {
        let nal_type = (unit.payload[0] & 0x7F) >> 1;
        if nal_type <= OBS_HEVC_NAL_RSV_IRAP_VCL23 {
            return nal_type >= OBS_HEVC_NAL_BLA_W_LP;
        }
    }
    false
}

/// C-ABI replacement for `obs_parse_hevc_packet`.
///
/// # Safety
/// `hevc_packet` and `src` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_parse_hevc_packet(
    hevc_packet: *mut EncoderPacket,
    src: *const EncoderPacket,
) {
    unsafe { parse_nal_packet(hevc_packet, src, compute_hevc_keyframe_priority) }
}

/// C-ABI replacement for `obs_parse_hevc_packet_priority`.
///
/// # Safety
/// `packet` must be a valid pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_parse_hevc_packet_priority(packet: *const EncoderPacket) -> c_int {
    unsafe { parse_nal_packet_priority(packet, compute_hevc_keyframe_priority) }
}

/// C-ABI replacement for `obs_extract_hevc_headers`.
///
/// # Safety
/// All output pointers must be writable and `packet` valid for `size` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_extract_hevc_headers(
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
            |first_byte| match (first_byte & 0x7F) >> 1 {
                OBS_HEVC_NAL_VPS | OBS_HEVC_NAL_SPS | OBS_HEVC_NAL_PPS => NalHeaderKind::Header,
                OBS_HEVC_NAL_SEI_PREFIX | OBS_HEVC_NAL_SEI_SUFFIX => NalHeaderKind::Sei,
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
    use core::ffi::{c_long, c_void};

    #[test]
    fn hevc_keyframe_and_priority() {
        // IDR_W_RADL = type 19 => (19 << 1) = 0x26
        let mut idr = [0x00, 0x00, 0x01, 0x26, 0x01, 0xAF];
        // TRAIL_R = type 1 => (1 << 1) = 0x02
        let p_frame = [0x00, 0x00, 0x01, 0x02, 0x01, 0xB0];
        unsafe {
            assert!(obs_hevc_keyframe(idr.as_ptr(), idr.len()));
            assert!(!obs_hevc_keyframe(p_frame.as_ptr(), p_frame.len()));

            let src = EncoderPacket {
                data: idr.as_mut_ptr(),
                size: idr.len(),
                pts: 0,
                dts: 0,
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
            obs_parse_hevc_packet(&mut out, &src);
            assert!(out.keyframe);
            assert_eq!(out.priority, OBS_NAL_PRIORITY_HIGHEST);
            let base = out.data.sub(core::mem::size_of::<c_long>());
            bfree(base.cast::<c_void>());
        }
    }
}
