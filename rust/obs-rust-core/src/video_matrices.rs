//! Color space conversion matrices replacing `libobs/media-io/video-matrices.c`.

use std::sync::OnceLock;

use crate::math::vec::vec3_rotate;
use crate::math::{Matrix3, Vec3};
use crate::video_fourcc::VideoFormat;

/// Exact C-ABI mirror of `enum video_colorspace` in `libobs/media-io/video-io.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum VideoColorspace {
    Default = 0,
    Cs601 = 1,
    Cs709 = 2,
    Srgb = 3,
    Cs2100Pq = 4,
    Cs2100Hlg = 5,
}

/// Exact C-ABI mirror of `enum video_range_type` in `libobs/media-io/video-io.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum VideoRangeType {
    Default = 0,
    Partial = 1,
    Full = 2,
}

#[derive(Copy, Clone, Default)]
struct BppInfo {
    float_range_min: [f32; 3],
    float_range_max: [f32; 3],
}

#[derive(Copy, Clone)]
struct FormatMatrices {
    color_space: VideoColorspace,
    /// `[bpp - 8][full_range as usize][16]`
    matrix: [[[f32; 16]; 2]; 9],
}

struct VideoMatrices {
    bpp_info: [BppInfo; 9],
    formats: [FormatMatrices; 3],
}

static MATRICES: OnceLock<VideoMatrices> = OnceLock::new();
const FULL_MIN: [f32; 3] = [0.0, 0.0, 0.0];
const FULL_MAX: [f32; 3] = [1.0, 1.0, 1.0];

fn compute_matrix(
    kb: f32,
    kr: f32,
    bit_range_max: f32,
    range_min: [f32; 3],
    range_max: [f32; 3],
    black_levels: [f32; 3],
) -> [f32; 16] {
    let yvals = range_max[0] - range_min[0];
    let uvals = (range_max[1] - range_min[1]) / 2.0;
    let vvals = (range_max[2] - range_min[2]) / 2.0;

    let yscale = bit_range_max / yvals;
    let uscale = bit_range_max / uvals;
    let vscale = bit_range_max / vvals;
    let kg = 1.0 - kb - kr;

    let color_matrix = Matrix3 {
        x: Vec3::new(yscale, 0.0, vscale * (1.0 - kr)),
        y: Vec3::new(yscale, uscale * (kb - 1.0) * kb / kg, vscale * (kr - 1.0) * kr / kg),
        z: Vec3::new(yscale, uscale * (1.0 - kb), 0.0),
        t: Vec3::default(),
    };

    let offsets = Vec3::new(
        -black_levels[0] / bit_range_max,
        -black_levels[1] / bit_range_max,
        -black_levels[2] / bit_range_max,
    );
    let mut multiplied = Vec3::default();
    unsafe {
        vec3_rotate(&mut multiplied, &offsets, &color_matrix);
    }

    [
        color_matrix.x.x,
        color_matrix.x.y,
        color_matrix.x.z,
        multiplied.x,
        color_matrix.y.x,
        color_matrix.y.y,
        color_matrix.y.z,
        multiplied.y,
        color_matrix.z.x,
        color_matrix.z.y,
        color_matrix.z.z,
        multiplied.z,
        0.0,
        0.0,
        0.0,
        1.0,
    ]
}

fn init_matrices() -> VideoMatrices {
    const SPECS: [(VideoColorspace, f32, f32); 3] = [
        (VideoColorspace::Cs601, 0.114, 0.299),
        (VideoColorspace::Cs709, 0.0722, 0.2126),
        (VideoColorspace::Cs2100Pq, 0.0593, 0.2627),
    ];

    let mut bpp_info = [BppInfo::default(); 9];
    let mut formats = [
        FormatMatrices {
            color_space: SPECS[0].0,
            matrix: [[[0.0; 16]; 2]; 9],
        },
        FormatMatrices {
            color_space: SPECS[1].0,
            matrix: [[[0.0; 16]; 2]; 9],
        },
        FormatMatrices {
            color_space: SPECS[2].0,
            matrix: [[[0.0; 16]; 2]; 9],
        },
    ];

    let mut min_value = 16.0f32;
    let mut max_luma = 235.0f32;
    let mut max_chroma = 240.0f32;
    let mut range = 256.0f32;

    for bpp_index in 0..9usize {
        let range_min = [min_value, min_value, min_value];
        let range_max_arr = [max_luma, max_chroma, max_chroma];
        let mid_chroma = 0.5 * (min_value + max_chroma);
        let black_partial = [min_value, mid_chroma, mid_chroma];
        let black_full = [0.0, mid_chroma, mid_chroma];
        let range_max = range - 1.0;

        bpp_info[bpp_index] = BppInfo {
            float_range_min: [
                min_value / range_max,
                min_value / range_max,
                min_value / range_max,
            ],
            float_range_max: [
                max_luma / range_max,
                max_chroma / range_max,
                max_chroma / range_max,
            ],
        };

        let full_range_min3 = [0.0, 0.0, 0.0];
        let full_range_max3 = [range_max, range_max, range_max];

        for (i, &(_, kb, kr)) in SPECS.iter().enumerate() {
            formats[i].matrix[bpp_index][1] = compute_matrix(
                kb,
                kr,
                range_max,
                full_range_min3,
                full_range_max3,
                black_full,
            );
            formats[i].matrix[bpp_index][0] =
                compute_matrix(kb, kr, range_max, range_min, range_max_arr, black_partial);
        }

        min_value *= 2.0;
        max_luma *= 2.0;
        max_chroma *= 2.0;
        range *= 2.0;
    }

    VideoMatrices { bpp_info, formats }
}

unsafe fn get_parameters_for_bpc(
    mut color_space: VideoColorspace,
    range: VideoRangeType,
    matrix: *mut f32,
    range_min: *mut f32,
    range_max: *mut f32,
    bpc: u32,
) -> bool {
    let mats = MATRICES.get_or_init(init_matrices);

    if matches!(color_space, VideoColorspace::Default | VideoColorspace::Srgb) {
        color_space = VideoColorspace::Cs709;
    } else if color_space == VideoColorspace::Cs2100Hlg {
        color_space = VideoColorspace::Cs2100Pq;
    }

    let bpc_index = (bpc.clamp(8, 16) - 8) as usize;
    let Some(fmt) = mats.formats.iter().find(|f| f.color_space == color_space) else {
        return false;
    };

    let full_range = range == VideoRangeType::Full;
    if !matrix.is_null() {
        // SAFETY: Caller passes a 16-float output buffer.
        unsafe {
            core::ptr::copy_nonoverlapping(
                fmt.matrix[bpc_index][usize::from(full_range)].as_ptr(),
                matrix,
                16,
            );
        }
    }
    if !range_min.is_null() {
        let src = if full_range {
            &FULL_MIN
        } else {
            &mats.bpp_info[bpc_index].float_range_min
        };
        unsafe {
            core::ptr::copy_nonoverlapping(src.as_ptr(), range_min, 3);
        }
    }
    if !range_max.is_null() {
        let src = if full_range {
            &FULL_MAX
        } else {
            &mats.bpp_info[bpc_index].float_range_max
        };
        unsafe {
            core::ptr::copy_nonoverlapping(src.as_ptr(), range_max, 3);
        }
    }

    true
}

/// C-ABI replacement for `video_format_get_parameters`.
///
/// # Safety
/// `matrix` must point to 16 writable floats; `range_min`/`range_max` (if non-null) to 3 floats.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn video_format_get_parameters(
    color_space: VideoColorspace,
    range: VideoRangeType,
    matrix: *mut f32,
    range_min: *mut f32,
    range_max: *mut f32,
) -> bool {
    let bpc = if matches!(
        color_space,
        VideoColorspace::Cs2100Pq | VideoColorspace::Cs2100Hlg
    ) {
        10
    } else {
        8
    };
    unsafe { get_parameters_for_bpc(color_space, range, matrix, range_min, range_max, bpc) }
}

/// C-ABI replacement for `video_format_get_parameters_for_format`.
///
/// # Safety
/// `matrix` must point to 16 writable floats; `range_min`/`range_max` (if non-null) to 3 floats.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn video_format_get_parameters_for_format(
    color_space: VideoColorspace,
    range: VideoRangeType,
    format: VideoFormat,
    matrix: *mut f32,
    range_min: *mut f32,
    range_max: *mut f32,
) -> bool {
    let bpc = match format {
        VideoFormat::I010
        | VideoFormat::P010
        | VideoFormat::I210
        | VideoFormat::V210
        | VideoFormat::R10l => 10,
        VideoFormat::I412 | VideoFormat::Ya2l => 12,
        VideoFormat::P216 | VideoFormat::P416 => 16,
        _ => 8,
    };
    unsafe { get_parameters_for_bpc(color_space, range, matrix, range_min, range_max, bpc) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rec709_partial_and_full_matrices() {
        let mut matrix = [0.0f32; 16];
        let mut rmin = [0.0f32; 3];
        let mut rmax = [0.0f32; 3];

        unsafe {
            assert!(video_format_get_parameters(
                VideoColorspace::Cs709,
                VideoRangeType::Partial,
                matrix.as_mut_ptr(),
                rmin.as_mut_ptr(),
                rmax.as_mut_ptr(),
            ));
            assert!((rmin[0] - 16.0 / 255.0).abs() < 1e-6);
            assert!((rmax[0] - 235.0 / 255.0).abs() < 1e-6);
            assert!((matrix[15] - 1.0).abs() < 1e-6);

            assert!(video_format_get_parameters_for_format(
                VideoColorspace::Cs2100Pq,
                VideoRangeType::Full,
                VideoFormat::P010,
                matrix.as_mut_ptr(),
                rmin.as_mut_ptr(),
                rmax.as_mut_ptr(),
            ));
            assert_eq!(rmin, [0.0, 0.0, 0.0]);
            assert_eq!(rmax, [1.0, 1.0, 1.0]);
        }
    }
}
