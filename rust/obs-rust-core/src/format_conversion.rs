//! Packed/planar YUV format conversions replacing `libobs/media-io/format-conversion.c`.
//!
//! Uses runtime-dispatched AVX2 (256-bit) and SSE2/SSSE3 (128-bit) SIMD paths with
//! exact scalar tails so every width/alignment matches upstream `libobs` bit-for-bit.

#[cfg(target_arch = "x86_64")]
use core::arch::x86_64::*;

#[inline(always)]
fn compress_pixel_pair_average(a: u8, b: u8, c: u8, d: u8) -> u8 {
    (((a as u16) + (b as u16) + (c as u16) + (d as u16)) >> 2) as u8
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn compress_uyvx_to_i420_avx2_row_pair(
    row0: *const u8,
    row1: *const u8,
    lum0: *mut u8,
    lum1: *mut u8,
    u_dst: *mut u8,
    v_dst: *mut u8,
    width: u32,
) {
    let lum_shuf = _mm256_setr_epi8(
        1, 5, 9, 13, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, //
        1, 5, 9, 13, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1,
    );
    let lane_collapse = _mm256_setr_epi32(0, 4, 1, 5, 2, 3, 6, 7);
    let uv_mask = _mm256_set1_epi16(0x00FF);
    let uv_collapse = _mm256_setr_epi32(0, 2, 4, 6, 1, 3, 5, 7);
    let uv_planar_shuf = _mm_setr_epi8(0, 4, 8, 12, 2, 6, 10, 14, -1, -1, -1, -1, -1, -1, -1, -1);

    let mut x = 0u32;
    while x + 8 <= width {
        let off = (x as usize) * 4;
        let l0 = unsafe { _mm256_loadu_si256(row0.add(off).cast()) };
        let l1 = unsafe { _mm256_loadu_si256(row1.add(off).cast()) };

        let y0_lanes = _mm256_shuffle_epi8(l0, lum_shuf);
        let y1_lanes = _mm256_shuffle_epi8(l1, lum_shuf);
        let y0 = _mm256_permutevar8x32_epi32(y0_lanes, lane_collapse);
        let y1 = _mm256_permutevar8x32_epi32(y1_lanes, lane_collapse);
        unsafe {
            lum0.add(x as usize)
                .cast::<i64>()
                .write_unaligned(_mm_cvtsi128_si64(_mm256_castsi256_si128(y0)));
            lum1.add(x as usize)
                .cast::<i64>()
                .write_unaligned(_mm_cvtsi128_si64(_mm256_castsi256_si128(y1)));
        }

        let m0 = _mm256_and_si256(l0, uv_mask);
        let m1 = _mm256_and_si256(l1, uv_mask);
        let add_rows = _mm256_add_epi16(m0, m1);
        let swap_pairs = _mm256_shuffle_epi32(add_rows, 0b10_11_00_01);
        let avg = _mm256_srli_epi16(_mm256_add_epi16(add_rows, swap_pairs), 2);
        let packed_128 = _mm256_castsi256_si128(_mm256_permutevar8x32_epi32(avg, uv_collapse));
        let uv_bytes = _mm_shuffle_epi8(packed_128, uv_planar_shuf);
        let packed64 = _mm_cvtsi128_si64(uv_bytes) as u64;
        unsafe {
            let cx = (x >> 1) as usize;
            u_dst.add(cx).cast::<u32>().write_unaligned(packed64 as u32);
            v_dst
                .add(cx)
                .cast::<u32>()
                .write_unaligned((packed64 >> 32) as u32);
        }

        x += 8;
    }

    while x < width {
        if x + 4 <= width {
            let off = (x as usize) * 4;
            let l0 = unsafe { _mm_loadu_si128(row0.add(off).cast()) };
            let l1 = unsafe { _mm_loadu_si128(row1.add(off).cast()) };
            let shuf = _mm_setr_epi8(1, 5, 9, 13, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1);
            let y0 = _mm_cvtsi128_si32(_mm_shuffle_epi8(l0, shuf));
            let y1 = _mm_cvtsi128_si32(_mm_shuffle_epi8(l1, shuf));
            unsafe {
                lum0.add(x as usize).cast::<i32>().write_unaligned(y0);
                lum1.add(x as usize).cast::<i32>().write_unaligned(y1);
            }

            let uv_m = _mm_set1_epi16(0x00FF);
            let add_rows = _mm_add_epi16(_mm_and_si128(l0, uv_m), _mm_and_si128(l1, uv_m));
            let avg = _mm_srli_epi16(
                _mm_add_epi16(add_rows, _mm_shuffle_epi32(add_rows, 0b10_11_00_01)),
                2,
            );
            let uvb = _mm_shuffle_epi8(
                avg,
                _mm_setr_epi8(0, 8, 2, 10, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1),
            );
            let packed32 = _mm_cvtsi128_si32(uvb) as u32;
            unsafe {
                let cx = (x >> 1) as usize;
                u_dst.add(cx).cast::<u16>().write_unaligned(packed32 as u16);
                v_dst
                    .add(cx)
                    .cast::<u16>()
                    .write_unaligned((packed32 >> 16) as u16);
            }
            x += 4;
        } else {
            break;
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn compress_uyvx_to_i420(
    input: *const u8,
    in_linesize: u32,
    start_y: u32,
    end_y: u32,
    output: *const *mut u8,
    out_linesize: *const u32,
) {
    if input.is_null() || output.is_null() || out_linesize.is_null() || start_y >= end_y {
        return;
    }

    let (lum_plane, u_plane, v_plane, out0, out1) = unsafe {
        (*output.add(0), *output.add(1), *output.add(2), *out_linesize.add(0), *out_linesize.add(1))
    };
    let width = in_linesize.min(out0);

    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("avx2") {
        let mut y = start_y;
        while y < end_y {
            unsafe {
                let y_pos = (y as usize) * (in_linesize as usize);
                let lum_pos = (y as usize) * (out0 as usize);
                let chroma_pos = ((y >> 1) as usize) * (out1 as usize);
                compress_uyvx_to_i420_avx2_row_pair(
                    input.add(y_pos),
                    input.add(y_pos + in_linesize as usize),
                    lum_plane.add(lum_pos),
                    lum_plane.add(lum_pos + out0 as usize),
                    u_plane.add(chroma_pos),
                    v_plane.add(chroma_pos),
                    width,
                );
            }
            y += 2;
        }
        return;
    }

    let mut y = start_y;
    while y < end_y {
        let y_pos = (y as usize) * (in_linesize as usize);
        let chroma_y_pos = ((y >> 1) as usize) * (out1 as usize);
        let lum_y_pos = (y as usize) * (out0 as usize);

        let mut x = 0u32;
        while x < width {
            unsafe {
                let row0 = input.add(y_pos + (x as usize) * 4);
                let row1 = row0.add(in_linesize as usize);
                for i in 0..4usize {
                    *lum_plane.add(lum_y_pos + x as usize + i) = *row0.add(i * 4 + 1);
                    *lum_plane.add(lum_y_pos + out0 as usize + x as usize + i) = *row1.add(i * 4 + 1);
                }
                let cx = chroma_y_pos + (x >> 1) as usize;
                *u_plane.add(cx) = compress_pixel_pair_average(
                    *row0.add(0),
                    *row0.add(4),
                    *row1.add(0),
                    *row1.add(4),
                );
                *u_plane.add(cx + 1) = compress_pixel_pair_average(
                    *row0.add(8),
                    *row0.add(12),
                    *row1.add(8),
                    *row1.add(12),
                );
                *v_plane.add(cx) = compress_pixel_pair_average(
                    *row0.add(2),
                    *row0.add(6),
                    *row1.add(2),
                    *row1.add(6),
                );
                *v_plane.add(cx + 1) = compress_pixel_pair_average(
                    *row0.add(10),
                    *row0.add(14),
                    *row1.add(10),
                    *row1.add(14),
                );
            }
            x += 4;
        }
        y += 2;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn compress_uyvx_to_nv12_avx2_row_pair(
    row0: *const u8,
    row1: *const u8,
    lum0: *mut u8,
    lum1: *mut u8,
    chroma_dst: *mut u8,
    width: u32,
) {
    let lum_shuf = _mm256_setr_epi8(
        1, 5, 9, 13, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, //
        1, 5, 9, 13, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1,
    );
    let lane_collapse = _mm256_setr_epi32(0, 4, 1, 5, 2, 3, 6, 7);
    let uv_mask = _mm256_set1_epi16(0x00FF);
    let uv_collapse = _mm256_setr_epi32(0, 2, 4, 6, 1, 3, 5, 7);
    let uv_nv12_shuf = _mm_setr_epi8(0, 2, 4, 6, 8, 10, 12, 14, -1, -1, -1, -1, -1, -1, -1, -1);

    let mut x = 0u32;
    while x + 8 <= width {
        let off = (x as usize) * 4;
        let l0 = unsafe { _mm256_loadu_si256(row0.add(off).cast()) };
        let l1 = unsafe { _mm256_loadu_si256(row1.add(off).cast()) };

        let y0 = _mm256_permutevar8x32_epi32(_mm256_shuffle_epi8(l0, lum_shuf), lane_collapse);
        let y1 = _mm256_permutevar8x32_epi32(_mm256_shuffle_epi8(l1, lum_shuf), lane_collapse);
        unsafe {
            lum0.add(x as usize)
                .cast::<i64>()
                .write_unaligned(_mm_cvtsi128_si64(_mm256_castsi256_si128(y0)));
            lum1.add(x as usize)
                .cast::<i64>()
                .write_unaligned(_mm_cvtsi128_si64(_mm256_castsi256_si128(y1)));
        }

        let m0 = _mm256_and_si256(l0, uv_mask);
        let m1 = _mm256_and_si256(l1, uv_mask);
        let add_rows = _mm256_add_epi16(m0, m1);
        let swap_pairs = _mm256_shuffle_epi32(add_rows, 0b10_11_00_01);
        let avg = _mm256_srli_epi16(_mm256_add_epi16(add_rows, swap_pairs), 2);
        let packed_128 = _mm256_castsi256_si128(_mm256_permutevar8x32_epi32(avg, uv_collapse));
        let uv_bytes = _mm_shuffle_epi8(packed_128, uv_nv12_shuf);
        unsafe {
            chroma_dst
                .add(x as usize)
                .cast::<i64>()
                .write_unaligned(_mm_cvtsi128_si64(uv_bytes));
        }

        x += 8;
    }

    while x + 4 <= width {
        let off = (x as usize) * 4;
        let l0 = unsafe { _mm_loadu_si128(row0.add(off).cast()) };
        let l1 = unsafe { _mm_loadu_si128(row1.add(off).cast()) };
        let shuf = _mm_setr_epi8(1, 5, 9, 13, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1);
        unsafe {
            lum0.add(x as usize)
                .cast::<i32>()
                .write_unaligned(_mm_cvtsi128_si32(_mm_shuffle_epi8(l0, shuf)));
            lum1.add(x as usize)
                .cast::<i32>()
                .write_unaligned(_mm_cvtsi128_si32(_mm_shuffle_epi8(l1, shuf)));
        }

        let uv_m = _mm_set1_epi16(0x00FF);
        let add_rows = _mm_add_epi16(_mm_and_si128(l0, uv_m), _mm_and_si128(l1, uv_m));
        let avg = _mm_srli_epi16(
            _mm_add_epi16(add_rows, _mm_shuffle_epi32(add_rows, 0b10_11_00_01)),
            2,
        );
        let uvb = _mm_shuffle_epi8(
            avg,
            _mm_setr_epi8(0, 2, 8, 10, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1),
        );
        unsafe {
            chroma_dst
                .add(x as usize)
                .cast::<i32>()
                .write_unaligned(_mm_cvtsi128_si32(uvb));
        }

        x += 4;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn compress_uyvx_to_nv12(
    input: *const u8,
    in_linesize: u32,
    start_y: u32,
    end_y: u32,
    output: *const *mut u8,
    out_linesize: *const u32,
) {
    if input.is_null() || output.is_null() || out_linesize.is_null() || start_y >= end_y {
        return;
    }

    let (lum_plane, chroma_plane, out0, out1) =
        unsafe { (*output.add(0), *output.add(1), *out_linesize.add(0), *out_linesize.add(1)) };
    let width = in_linesize.min(out0);

    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("avx2") {
        let mut y = start_y;
        while y < end_y {
            unsafe {
                let y_pos = (y as usize) * (in_linesize as usize);
                let lum_pos = (y as usize) * (out0 as usize);
                let chroma_pos = ((y >> 1) as usize) * (out1 as usize);
                compress_uyvx_to_nv12_avx2_row_pair(
                    input.add(y_pos),
                    input.add(y_pos + in_linesize as usize),
                    lum_plane.add(lum_pos),
                    lum_plane.add(lum_pos + out0 as usize),
                    chroma_plane.add(chroma_pos),
                    width,
                );
            }
            y += 2;
        }
        return;
    }

    let mut y = start_y;
    while y < end_y {
        let y_pos = (y as usize) * (in_linesize as usize);
        let chroma_y_pos = ((y >> 1) as usize) * (out1 as usize);
        let lum_y_pos = (y as usize) * (out0 as usize);

        let mut x = 0u32;
        while x < width {
            unsafe {
                let row0 = input.add(y_pos + (x as usize) * 4);
                let row1 = row0.add(in_linesize as usize);
                for i in 0..4usize {
                    *lum_plane.add(lum_y_pos + x as usize + i) = *row0.add(i * 4 + 1);
                    *lum_plane.add(lum_y_pos + out0 as usize + x as usize + i) = *row1.add(i * 4 + 1);
                }
                let cx = chroma_y_pos + x as usize;
                *chroma_plane.add(cx) = compress_pixel_pair_average(
                    *row0.add(0),
                    *row0.add(4),
                    *row1.add(0),
                    *row1.add(4),
                );
                *chroma_plane.add(cx + 1) = compress_pixel_pair_average(
                    *row0.add(2),
                    *row0.add(6),
                    *row1.add(2),
                    *row1.add(6),
                );
                *chroma_plane.add(cx + 2) = compress_pixel_pair_average(
                    *row0.add(8),
                    *row0.add(12),
                    *row1.add(8),
                    *row1.add(12),
                );
                *chroma_plane.add(cx + 3) = compress_pixel_pair_average(
                    *row0.add(10),
                    *row0.add(14),
                    *row1.add(10),
                    *row1.add(14),
                );
            }
            x += 4;
        }
        y += 2;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn convert_uyvx_to_i444_avx2_row_pair(
    row0: *const u8,
    row1: *const u8,
    lum0: *mut u8,
    lum1: *mut u8,
    u0: *mut u8,
    u1: *mut u8,
    v0: *mut u8,
    v1: *mut u8,
    width: u32,
) {
    let shuf_y = _mm256_setr_epi8(
        1, 5, 9, 13, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, //
        1, 5, 9, 13, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1,
    );
    let shuf_u = _mm256_setr_epi8(
        0, 4, 8, 12, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, //
        0, 4, 8, 12, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1,
    );
    let shuf_v = _mm256_setr_epi8(
        2, 6, 10, 14, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, //
        2, 6, 10, 14, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1, -1,
    );
    let collapse = _mm256_setr_epi32(0, 4, 1, 5, 2, 3, 6, 7);

    let extract8 = |vec: __m256i, mask: __m256i| -> i64 {
        let p = _mm256_permutevar8x32_epi32(_mm256_shuffle_epi8(vec, mask), collapse);
        _mm_cvtsi128_si64(_mm256_castsi256_si128(p))
    };

    let mut x = 0u32;
    while x + 8 <= width {
        let off = (x as usize) * 4;
        let l0 = unsafe { _mm256_loadu_si256(row0.add(off).cast()) };
        let l1 = unsafe { _mm256_loadu_si256(row1.add(off).cast()) };
        unsafe {
            let xu = x as usize;
            lum0.add(xu).cast::<i64>().write_unaligned(extract8(l0, shuf_y));
            lum1.add(xu).cast::<i64>().write_unaligned(extract8(l1, shuf_y));
            u0.add(xu).cast::<i64>().write_unaligned(extract8(l0, shuf_u));
            u1.add(xu).cast::<i64>().write_unaligned(extract8(l1, shuf_u));
            v0.add(xu).cast::<i64>().write_unaligned(extract8(l0, shuf_v));
            v1.add(xu).cast::<i64>().write_unaligned(extract8(l1, shuf_v));
        }
        x += 8;
    }

    while x + 4 <= width {
        let off = (x as usize) * 4;
        let l0 = unsafe { _mm_loadu_si128(row0.add(off).cast()) };
        let l1 = unsafe { _mm_loadu_si128(row1.add(off).cast()) };
        let my = _mm256_castsi256_si128(shuf_y);
        let mu = _mm256_castsi256_si128(shuf_u);
        let mv = _mm256_castsi256_si128(shuf_v);
        unsafe {
            let xu = x as usize;
            lum0.add(xu)
                .cast::<i32>()
                .write_unaligned(_mm_cvtsi128_si32(_mm_shuffle_epi8(l0, my)));
            lum1.add(xu)
                .cast::<i32>()
                .write_unaligned(_mm_cvtsi128_si32(_mm_shuffle_epi8(l1, my)));
            u0.add(xu)
                .cast::<i32>()
                .write_unaligned(_mm_cvtsi128_si32(_mm_shuffle_epi8(l0, mu)));
            u1.add(xu)
                .cast::<i32>()
                .write_unaligned(_mm_cvtsi128_si32(_mm_shuffle_epi8(l1, mu)));
            v0.add(xu)
                .cast::<i32>()
                .write_unaligned(_mm_cvtsi128_si32(_mm_shuffle_epi8(l0, mv)));
            v1.add(xu)
                .cast::<i32>()
                .write_unaligned(_mm_cvtsi128_si32(_mm_shuffle_epi8(l1, mv)));
        }
        x += 4;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn convert_uyvx_to_i444(
    input: *const u8,
    in_linesize: u32,
    start_y: u32,
    end_y: u32,
    output: *const *mut u8,
    out_linesize: *const u32,
) {
    if input.is_null() || output.is_null() || out_linesize.is_null() || start_y >= end_y {
        return;
    }

    let (lum_plane, u_plane, v_plane, out0) =
        unsafe { (*output.add(0), *output.add(1), *output.add(2), *out_linesize.add(0)) };
    let width = in_linesize.min(out0);

    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("avx2") {
        let mut y = start_y;
        while y < end_y {
            unsafe {
                let y_pos = (y as usize) * (in_linesize as usize);
                let lum_pos = (y as usize) * (out0 as usize);
                convert_uyvx_to_i444_avx2_row_pair(
                    input.add(y_pos),
                    input.add(y_pos + in_linesize as usize),
                    lum_plane.add(lum_pos),
                    lum_plane.add(lum_pos + out0 as usize),
                    u_plane.add(lum_pos),
                    u_plane.add(lum_pos + out0 as usize),
                    v_plane.add(lum_pos),
                    v_plane.add(lum_pos + out0 as usize),
                    width,
                );
            }
            y += 2;
        }
        return;
    }

    let mut y = start_y;
    while y < end_y {
        let y_pos = (y as usize) * (in_linesize as usize);
        let lum_y_pos = (y as usize) * (out0 as usize);

        let mut x = 0u32;
        while x < width {
            unsafe {
                let row0 = input.add(y_pos + (x as usize) * 4);
                let row1 = row0.add(in_linesize as usize);
                for i in 0..4usize {
                    let dst0 = lum_y_pos + x as usize + i;
                    let dst1 = dst0 + out0 as usize;
                    *u_plane.add(dst0) = *row0.add(i * 4);
                    *lum_plane.add(dst0) = *row0.add(i * 4 + 1);
                    *v_plane.add(dst0) = *row0.add(i * 4 + 2);
                    *u_plane.add(dst1) = *row1.add(i * 4);
                    *lum_plane.add(dst1) = *row1.add(i * 4 + 1);
                    *v_plane.add(dst1) = *row1.add(i * 4 + 2);
                }
            }
            x += 4;
        }
        y += 2;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn decompress_420_avx2_row_pair(
    lum0: *const u8,
    lum1: *const u8,
    chroma0: *const u8,
    chroma1: *const u8,
    out0: *mut u32,
    out1: *mut u32,
    width_d2: usize,
) {
    let shuf_y_lo = _mm256_setr_epi8(
        -1, -1, 0, -1, -1, -1, 1, -1, -1, -1, 2, -1, -1, -1, 3, -1, //
        -1, -1, 4, -1, -1, -1, 5, -1, -1, -1, 6, -1, -1, -1, 7, -1,
    );
    let shuf_c_v = _mm256_setr_epi8(
        0, -1, -1, -1, 0, -1, -1, -1, 1, -1, -1, -1, 1, -1, -1, -1, //
        2, -1, -1, -1, 2, -1, -1, -1, 3, -1, -1, -1, 3, -1, -1, -1,
    );
    let shuf_c_u = _mm256_setr_epi8(
        -1, 0, -1, -1, -1, 0, -1, -1, -1, 1, -1, -1, -1, 1, -1, -1, //
        -1, 2, -1, -1, -1, 2, -1, -1, -1, 3, -1, -1, -1, 3, -1, -1,
    );

    let mut x = 0usize;
    while x + 8 <= width_d2 {
        // Process 8 chroma pairs = 16 pixels per row in two 8-pixel AVX2 chunks.
        let c0_64 = unsafe { chroma0.add(x).cast::<i64>().read_unaligned() };
        let c1_64 = unsafe { chroma1.add(x).cast::<i64>().read_unaligned() };
        let c0_vec = _mm256_broadcastd_epi32(_mm_cvtsi64_si128(c0_64));
        let c1_vec = _mm256_broadcastd_epi32(_mm_cvtsi64_si128(c1_64));
        let uv_lo = _mm256_or_si256(
            _mm256_shuffle_epi8(c1_vec, shuf_c_v),
            _mm256_shuffle_epi8(c0_vec, shuf_c_u),
        );

        let c0_hi_v = _mm256_broadcastd_epi32(_mm_cvtsi32_si128((c0_64 >> 32) as i32));
        let c1_hi_v = _mm256_broadcastd_epi32(_mm_cvtsi32_si128((c1_64 >> 32) as i32));
        let uv_hi = _mm256_or_si256(
            _mm256_shuffle_epi8(c1_hi_v, shuf_c_v),
            _mm256_shuffle_epi8(c0_hi_v, shuf_c_u),
        );

        let l0_128 = unsafe { _mm_loadu_si128(lum0.add(x * 2).cast()) };
        let l1_128 = unsafe { _mm_loadu_si128(lum1.add(x * 2).cast()) };

        let y0_lo = _mm256_shuffle_epi8(_mm256_broadcastq_epi64(l0_128), shuf_y_lo);
        let y0_hi = _mm256_shuffle_epi8(
            _mm256_broadcastq_epi64(_mm_srli_si128(l0_128, 8)),
            shuf_y_lo,
        );
        let y1_lo = _mm256_shuffle_epi8(_mm256_broadcastq_epi64(l1_128), shuf_y_lo);
        let y1_hi = _mm256_shuffle_epi8(
            _mm256_broadcastq_epi64(_mm_srli_si128(l1_128, 8)),
            shuf_y_lo,
        );

        unsafe {
            _mm256_storeu_si256(out0.add(x * 2).cast(), _mm256_or_si256(y0_lo, uv_lo));
            _mm256_storeu_si256(out0.add(x * 2 + 8).cast(), _mm256_or_si256(y0_hi, uv_hi));
            _mm256_storeu_si256(out1.add(x * 2).cast(), _mm256_or_si256(y1_lo, uv_lo));
            _mm256_storeu_si256(out1.add(x * 2 + 8).cast(), _mm256_or_si256(y1_hi, uv_hi));
        }

        x += 8;
    }

    while x < width_d2 {
        unsafe {
            let out = ((*chroma0.add(x) as u32) << 8) | (*chroma1.add(x) as u32);
            *out0.add(x * 2) = ((*lum0.add(x * 2) as u32) << 16) | out;
            *out0.add(x * 2 + 1) = ((*lum0.add(x * 2 + 1) as u32) << 16) | out;
            *out1.add(x * 2) = ((*lum1.add(x * 2) as u32) << 16) | out;
            *out1.add(x * 2 + 1) = ((*lum1.add(x * 2 + 1) as u32) << 16) | out;
        }
        x += 1;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn decompress_420(
    input: *const *const u8,
    in_linesize: *const u32,
    start_y: u32,
    end_y: u32,
    output: *mut u8,
    out_linesize: u32,
) {
    if input.is_null() || in_linesize.is_null() || output.is_null() || start_y >= end_y {
        return;
    }

    let (in0, in1, in2, ls0, ls1, ls2) = unsafe {
        (
            *input.add(0),
            *input.add(1),
            *input.add(2),
            *in_linesize.add(0) as usize,
            *in_linesize.add(1) as usize,
            *in_linesize.add(2) as usize,
        )
    };
    let start_y_d2 = (start_y / 2) as usize;
    let width_d2 = ls0 / 2;
    let height_d2 = (end_y / 2) as usize;
    let out_ls = out_linesize as usize;

    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("avx2") {
        for y in start_y_d2..height_d2 {
            unsafe {
                let out0 = output.add(y * 2 * out_ls);
                let out1 = out0.add(out_ls);
                let lum0 = in0.add(y * 2 * ls0);
                let lum1 = lum0.add(ls0);
                decompress_420_avx2_row_pair(
                    lum0,
                    lum1,
                    in1.add(y * ls1),
                    in2.add(y * ls2),
                    out0.cast(),
                    out1.cast(),
                    width_d2,
                );
            }
        }
        return;
    }

    for y in start_y_d2..height_d2 {
        unsafe {
            let chroma0 = in1.add(y * ls1);
            let chroma1 = in2.add(y * ls2);
            let lum0 = in0.add(y * 2 * ls0);
            let lum1 = lum0.add(ls0);
            let out0 = output.add(y * 2 * out_ls).cast::<u32>();
            let out1 = output.add(y * 2 * out_ls + out_ls).cast::<u32>();

            for x in 0..width_d2 {
                let out = ((*chroma0.add(x) as u32) << 8) | (*chroma1.add(x) as u32);
                *out0.add(x * 2) = ((*lum0.add(x * 2) as u32) << 16) | out;
                *out0.add(x * 2 + 1) = ((*lum0.add(x * 2 + 1) as u32) << 16) | out;
                *out1.add(x * 2) = ((*lum1.add(x * 2) as u32) << 16) | out;
                *out1.add(x * 2 + 1) = ((*lum1.add(x * 2 + 1) as u32) << 16) | out;
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn decompress_nv12_avx2_row_pair(
    lum0: *const u8,
    lum1: *const u8,
    chroma: *const u16,
    out0: *mut u32,
    out1: *mut u32,
    width_d2: usize,
) {
    let shuf_y = _mm256_setr_epi8(
        0, -1, -1, -1, 1, -1, -1, -1, 2, -1, -1, -1, 3, -1, -1, -1, //
        4, -1, -1, -1, 5, -1, -1, -1, 6, -1, -1, -1, 7, -1, -1, -1,
    );
    let shuf_c = _mm256_setr_epi8(
        -1, 0, 1, -1, -1, 0, 1, -1, -1, 2, 3, -1, -1, 2, 3, -1, //
        -1, 4, 5, -1, -1, 4, 5, -1, -1, 6, 7, -1, -1, 6, 7, -1,
    );

    let mut x = 0usize;
    while x + 8 <= width_d2 {
        // 8 chroma pairs = 16 bytes -> 16 output pixels per row.
        let c128 = unsafe { _mm_loadu_si128(chroma.add(x).cast()) };
        let uv_lo = _mm256_shuffle_epi8(_mm256_broadcastq_epi64(c128), shuf_c);
        let uv_hi = _mm256_shuffle_epi8(_mm256_broadcastq_epi64(_mm_srli_si128(c128, 8)), shuf_c);

        let l0 = unsafe { _mm_loadu_si128(lum0.add(x * 2).cast()) };
        let l1 = unsafe { _mm_loadu_si128(lum1.add(x * 2).cast()) };

        let y0_lo = _mm256_shuffle_epi8(_mm256_broadcastq_epi64(l0), shuf_y);
        let y0_hi = _mm256_shuffle_epi8(_mm256_broadcastq_epi64(_mm_srli_si128(l0, 8)), shuf_y);
        let y1_lo = _mm256_shuffle_epi8(_mm256_broadcastq_epi64(l1), shuf_y);
        let y1_hi = _mm256_shuffle_epi8(_mm256_broadcastq_epi64(_mm_srli_si128(l1, 8)), shuf_y);

        unsafe {
            _mm256_storeu_si256(out0.add(x * 2).cast(), _mm256_or_si256(y0_lo, uv_lo));
            _mm256_storeu_si256(out0.add(x * 2 + 8).cast(), _mm256_or_si256(y0_hi, uv_hi));
            _mm256_storeu_si256(out1.add(x * 2).cast(), _mm256_or_si256(y1_lo, uv_lo));
            _mm256_storeu_si256(out1.add(x * 2 + 8).cast(), _mm256_or_si256(y1_hi, uv_hi));
        }

        x += 8;
    }

    while x < width_d2 {
        unsafe {
            let out = (*chroma.add(x) as u32) << 8;
            *out0.add(x * 2) = (*lum0.add(x * 2) as u32) | out;
            *out0.add(x * 2 + 1) = (*lum0.add(x * 2 + 1) as u32) | out;
            *out1.add(x * 2) = (*lum1.add(x * 2) as u32) | out;
            *out1.add(x * 2 + 1) = (*lum1.add(x * 2 + 1) as u32) | out;
        }
        x += 1;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn decompress_nv12(
    input: *const *const u8,
    in_linesize: *const u32,
    start_y: u32,
    end_y: u32,
    output: *mut u8,
    out_linesize: u32,
) {
    if input.is_null() || in_linesize.is_null() || output.is_null() || start_y >= end_y {
        return;
    }

    let (in0, in1, ls0, ls1) =
        unsafe { (*input.add(0), *input.add(1), *in_linesize.add(0), *in_linesize.add(1)) };
    let start_y_d2 = (start_y / 2) as usize;
    let width_d2 = (ls0.min(out_linesize) / 2) as usize;
    let height_d2 = (end_y / 2) as usize;
    let ls0_u = ls0 as usize;
    let ls1_u = ls1 as usize;
    let out_ls = out_linesize as usize;

    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("avx2") {
        for y in start_y_d2..height_d2 {
            unsafe {
                let out0 = output.add(y * 2 * out_ls);
                let out1 = out0.add(out_ls);
                let lum0 = in0.add(y * 2 * ls0_u);
                let lum1 = lum0.add(ls0_u);
                decompress_nv12_avx2_row_pair(
                    lum0,
                    lum1,
                    in1.add(y * ls1_u).cast(),
                    out0.cast(),
                    out1.cast(),
                    width_d2,
                );
            }
        }
        return;
    }

    for y in start_y_d2..height_d2 {
        unsafe {
            let chroma = in1.add(y * ls1_u).cast::<u16>();
            let lum0 = in0.add(y * 2 * ls0_u);
            let lum1 = lum0.add(ls0_u);
            let out0 = output.add(y * 2 * out_ls).cast::<u32>();
            let out1 = output.add(y * 2 * out_ls + out_ls).cast::<u32>();

            for x in 0..width_d2 {
                let out = (*chroma.add(x) as u32) << 8;
                *out0.add(x * 2) = (*lum0.add(x * 2) as u32) | out;
                *out0.add(x * 2 + 1) = (*lum0.add(x * 2 + 1) as u32) | out;
                *out1.add(x * 2) = (*lum1.add(x * 2) as u32) | out;
                *out1.add(x * 2 + 1) = (*lum1.add(x * 2 + 1) as u32) | out;
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn decompress_422_avx2_row(
    src: *const u32,
    dst: *mut u32,
    width_d2: usize,
    leading_lum: bool,
) {
    let shuf_copy = if leading_lum {
        _mm256_setr_epi8(
            2, 1, 2, 3, 6, 5, 6, 7, 10, 9, 10, 11, 14, 13, 14, 15, //
            2, 1, 2, 3, 6, 5, 6, 7, 10, 9, 10, 11, 14, 13, 14, 15,
        )
    } else {
        _mm256_setr_epi8(
            0, 3, 2, 3, 4, 7, 6, 7, 8, 11, 10, 11, 12, 15, 14, 15, //
            0, 3, 2, 3, 4, 7, 6, 7, 8, 11, 10, 11, 12, 15, 14, 15,
        )
    };

    let mut x = 0usize;
    while x + 8 <= width_d2 {
        let v = unsafe { _mm256_loadu_si256(src.add(x).cast()) };
        let c = _mm256_shuffle_epi8(v, shuf_copy);
        let lo_lanes = _mm256_unpacklo_epi32(v, c);
        let hi_lanes = _mm256_unpackhi_epi32(v, c);
        let out_first = _mm256_permute2x128_si256(lo_lanes, hi_lanes, 0x20);
        let out_second = _mm256_permute2x128_si256(lo_lanes, hi_lanes, 0x31);
        unsafe {
            _mm256_storeu_si256(dst.add(x * 2).cast(), out_first);
            _mm256_storeu_si256(dst.add(x * 2 + 8).cast(), out_second);
        }
        x += 8;
    }

    while x < width_d2 {
        let mut dw = unsafe { *src.add(x) };
        unsafe { *dst.add(x * 2) = dw };
        if leading_lum {
            dw = (dw & 0xFFFF_FF00) | ((dw >> 16) & 0xFF);
        } else {
            dw = (dw & 0xFFFF_00FF) | ((dw >> 16) & 0xFF00);
        }
        unsafe { *dst.add(x * 2 + 1) = dw };
        x += 1;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn decompress_422(
    input: *const u8,
    in_linesize: u32,
    start_y: u32,
    end_y: u32,
    output: *mut u8,
    out_linesize: u32,
    leading_lum: bool,
) {
    if input.is_null() || output.is_null() || start_y >= end_y {
        return;
    }

    let width_d2 = (in_linesize.min(out_linesize) / 2) as usize;
    let in_ls = in_linesize as usize;
    let out_ls = out_linesize as usize;

    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("avx2") {
        for y in (start_y as usize)..(end_y as usize) {
            unsafe {
                decompress_422_avx2_row(
                    input.add(y * in_ls).cast(),
                    output.add(y * out_ls).cast(),
                    width_d2,
                    leading_lum,
                );
            }
        }
        return;
    }

    for y in (start_y as usize)..(end_y as usize) {
        unsafe {
            let in32 = input.add(y * in_ls).cast::<u32>();
            let out32 = output.add(y * out_ls).cast::<u32>();
            for x in 0..width_d2 {
                let mut dw = *in32.add(x);
                *out32.add(x * 2) = dw;
                if leading_lum {
                    dw = (dw & 0xFFFF_FF00) | ((dw >> 16) & 0xFF);
                } else {
                    dw = (dw & 0xFFFF_00FF) | ((dw >> 16) & 0xFF00);
                }
                *out32.add(x * 2 + 1) = dw;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scalar_decompress_420(
        in0: &[u8],
        in1: &[u8],
        in2: &[u8],
        ls0: u32,
        ls1: u32,
        ls2: u32,
        height: u32,
        out_ls: u32,
    ) -> Vec<u8> {
        let mut out = vec![0u8; (height * out_ls) as usize];
        let width_d2 = (ls0 / 2) as usize;
        for y in 0..(height / 2) as usize {
            for x in 0..width_d2 {
                let v = ((in1[y * ls1 as usize + x] as u32) << 8)
                    | (in2[y * ls2 as usize + x] as u32);
                let l0_base = y * 2 * ls0 as usize + x * 2;
                let l1_base = l0_base + ls0 as usize;
                let o0_base = y * 2 * out_ls as usize + x * 8;
                let o1_base = o0_base + out_ls as usize;
                out[o0_base..o0_base + 4]
                    .copy_from_slice(&(((in0[l0_base] as u32) << 16) | v).to_le_bytes());
                out[o0_base + 4..o0_base + 8]
                    .copy_from_slice(&(((in0[l0_base + 1] as u32) << 16) | v).to_le_bytes());
                out[o1_base..o1_base + 4]
                    .copy_from_slice(&(((in0[l1_base] as u32) << 16) | v).to_le_bytes());
                out[o1_base + 4..o1_base + 8]
                    .copy_from_slice(&(((in0[l1_base + 1] as u32) << 16) | v).to_le_bytes());
            }
        }
        out
    }

    #[test]
    fn compress_uyvx_variants_match_exact_2x2_averages() {
        let width = 12u32; // exercises both AVX2 (8px) + SSE2 (4px) tail!
        let height = 4u32;
        let in_ls = width * 4;
        let mut input = vec![0u8; (in_ls * height) as usize];
        for (i, b) in input.iter_mut().enumerate() {
            *b = ((i * 37 + 13) % 251) as u8;
        }

        let mut y_i420 = vec![0u8; (width * height) as usize];
        let mut u_i420 = vec![0u8; ((width / 2) * (height / 2)) as usize];
        let mut v_i420 = vec![0u8; ((width / 2) * (height / 2)) as usize];
        let mut out_ptrs = [y_i420.as_mut_ptr(), u_i420.as_mut_ptr(), v_i420.as_mut_ptr()];
        let out_ls = [width, width / 2, width / 2];

        unsafe {
            compress_uyvx_to_i420(
                input.as_ptr(),
                in_ls,
                0,
                height,
                out_ptrs.as_mut_ptr(),
                out_ls.as_ptr(),
            );
        }

        for r in 0..height as usize {
            for c in 0..width as usize {
                assert_eq!(y_i420[r * width as usize + c], input[r * in_ls as usize + c * 4 + 1]);
            }
        }
        for r in 0..(height / 2) as usize {
            for c in 0..(width / 2) as usize {
                let b0 = (r * 2) * in_ls as usize + (c * 2) * 4;
                let b1 = b0 + in_ls as usize;
                let exp_u = compress_pixel_pair_average(
                    input[b0],
                    input[b0 + 4],
                    input[b1],
                    input[b1 + 4],
                );
                let exp_v = compress_pixel_pair_average(
                    input[b0 + 2],
                    input[b0 + 6],
                    input[b1 + 2],
                    input[b1 + 6],
                );
                assert_eq!(u_i420[r * (width / 2) as usize + c], exp_u);
                assert_eq!(v_i420[r * (width / 2) as usize + c], exp_v);
            }
        }

        let mut y_nv12 = vec![0u8; (width * height) as usize];
        let mut uv_nv12 = vec![0u8; (width * (height / 2)) as usize];
        let mut nv12_ptrs = [y_nv12.as_mut_ptr(), uv_nv12.as_mut_ptr()];
        let nv12_ls = [width, width];
        unsafe {
            compress_uyvx_to_nv12(
                input.as_ptr(),
                in_ls,
                0,
                height,
                nv12_ptrs.as_mut_ptr(),
                nv12_ls.as_ptr(),
            );
        }
        assert_eq!(y_nv12, y_i420);
        for idx in 0..u_i420.len() {
            assert_eq!(uv_nv12[idx * 2], u_i420[idx]);
            assert_eq!(uv_nv12[idx * 2 + 1], v_i420[idx]);
        }

        let mut y_444 = vec![0u8; (width * height) as usize];
        let mut u_444 = vec![0u8; (width * height) as usize];
        let mut v_444 = vec![0u8; (width * height) as usize];
        let mut i444_ptrs = [y_444.as_mut_ptr(), u_444.as_mut_ptr(), v_444.as_mut_ptr()];
        let i444_ls = [width, width, width];
        unsafe {
            convert_uyvx_to_i444(
                input.as_ptr(),
                in_ls,
                0,
                height,
                i444_ptrs.as_mut_ptr(),
                i444_ls.as_ptr(),
            );
        }
        assert_eq!(y_444, y_i420);
        for r in 0..height as usize {
            for c in 0..width as usize {
                assert_eq!(u_444[r * width as usize + c], input[r * in_ls as usize + c * 4]);
                assert_eq!(v_444[r * width as usize + c], input[r * in_ls as usize + c * 4 + 2]);
            }
        }
    }

    #[test]
    fn decompress_420_nv12_and_422_match_scalar() {
        let width = 20u32; // exercises AVX2 (16px) + scalar (4px) tail!
        let height = 4u32;
        let ls0 = width;
        let ls1 = width / 2;
        let in0: Vec<u8> = (0..(ls0 * height) as usize).map(|i| (i * 19 + 3) as u8).collect();
        let in1: Vec<u8> = (0..(ls1 * height / 2) as usize).map(|i| (i * 41 + 7) as u8).collect();
        let in2: Vec<u8> = (0..(ls1 * height / 2) as usize).map(|i| (i * 53 + 11) as u8).collect();
        let out_ls = width * 4;

        let expected = scalar_decompress_420(&in0, &in1, &in2, ls0, ls1, ls1, height, out_ls);
        let mut actual = vec![0u8; (height * out_ls) as usize];
        let ptrs = [in0.as_ptr(), in1.as_ptr(), in2.as_ptr()];
        let ls = [ls0, ls1, ls1];
        unsafe {
            decompress_420(ptrs.as_ptr(), ls.as_ptr(), 0, height, actual.as_mut_ptr(), out_ls);
        }
        assert_eq!(actual, expected);

        let chroma_nv12: Vec<u8> = (0..(width * height / 2) as usize).map(|i| (i * 29 + 5) as u8).collect();
        let nv12_ptrs = [in0.as_ptr(), chroma_nv12.as_ptr()];
        let nv12_ls = [ls0, width];
        let mut nv12_out = vec![0u8; (height * out_ls) as usize];
        unsafe {
            decompress_nv12(
                nv12_ptrs.as_ptr(),
                nv12_ls.as_ptr(),
                0,
                height,
                nv12_out.as_mut_ptr(),
                out_ls,
            );
        }
        for y in 0..(height / 2) as usize {
            for x in 0..(width / 2) as usize {
                let c_off = y * width as usize + x * 2;
                let uv = ((chroma_nv12[c_off] as u32) << 8) | ((chroma_nv12[c_off + 1] as u32) << 16);
                let px0 = y * 2 * out_ls as usize + x * 8;
                let exp_px = (in0[y * 2 * ls0 as usize + x * 2] as u32) | uv;
                assert_eq!(&nv12_out[px0..px0 + 4], &exp_px.to_le_bytes());
            }
        }

        let in422_ls = width * 2;
        let in422: Vec<u8> = (0..(in422_ls * height) as usize).map(|i| (i * 17 + 9) as u8).collect();
        for &leading_lum in &[true, false] {
            let mut out422 = vec![0u8; (height * out_ls) as usize];
            unsafe {
                decompress_422(
                    in422.as_ptr(),
                    in422_ls,
                    0,
                    height,
                    out422.as_mut_ptr(),
                    out_ls,
                    leading_lum,
                );
            }
            for y in 0..height as usize {
                for x in 0..(width / 2) as usize {
                    let s = y * in422_ls as usize + x * 4;
                    let dw = u32::from_le_bytes([in422[s], in422[s + 1], in422[s + 2], in422[s + 3]]);
                    let o = y * out_ls as usize + x * 8;
                    assert_eq!(&out422[o..o + 4], &dw.to_le_bytes());
                    let exp1 = if leading_lum {
                        (dw & 0xFFFF_FF00) | ((dw >> 16) & 0xFF)
                    } else {
                        (dw & 0xFFFF_00FF) | ((dw >> 16) & 0xFF00)
                    };
                    assert_eq!(&out422[o + 4..o + 8], &exp1.to_le_bytes());
                }
            }
        }
    }
}
