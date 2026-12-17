//! Video frame allocation and copy helpers replacing `libobs/media-io/video-frame.c`.

use crate::bmem::{base_get_alignment, bmalloc};
use crate::video_fourcc::VideoFormat;

pub const MAX_AV_PLANES: usize = 8;

/// Exact C-ABI mirror of `struct video_frame` in `libobs/media-io/video-frame.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct VideoFrame {
    pub data: [*mut u8; MAX_AV_PLANES],
    pub linesize: [u32; MAX_AV_PLANES],
}

#[inline(always)]
const fn half(size: u32) -> u32 {
    size.div_ceil(2)
}

#[inline(always)]
const fn align_up(size: usize, alignment: usize) -> usize {
    (size + alignment - 1) & !(alignment - 1)
}

/// Populates byte strides (`linesize`) per plane; assumes `linesize` is zero-initialized or overwrites active slots.
pub fn video_frame_get_linesizes(linesize: &mut [u32; MAX_AV_PLANES], format: VideoFormat, width: u32) {
    match format {
        VideoFormat::None => {}
        VideoFormat::Bgr3 => {
            linesize[0] = width * 3;
        }
        VideoFormat::Rgba
        | VideoFormat::Bgra
        | VideoFormat::Bgrx
        | VideoFormat::Ayuv
        | VideoFormat::R10l => {
            linesize[0] = width * 4;
        }
        VideoFormat::P416 => {
            linesize[0] = width * 2;
            linesize[1] = width * 4;
        }
        VideoFormat::I420 | VideoFormat::I422 => {
            linesize[0] = width;
            linesize[1] = half(width);
            linesize[2] = half(width);
        }
        VideoFormat::I210 | VideoFormat::I010 => {
            linesize[0] = width * 2;
            linesize[1] = width;
            linesize[2] = width;
        }
        VideoFormat::I40A | VideoFormat::I42A => {
            linesize[0] = width;
            linesize[1] = half(width);
            linesize[2] = half(width);
            linesize[3] = width;
        }
        VideoFormat::Yvyu | VideoFormat::Yuy2 | VideoFormat::Uyvy => {
            linesize[0] = width * 2;
        }
        VideoFormat::P010 | VideoFormat::P216 => {
            linesize[0] = width * 2;
            linesize[1] = width * 2;
        }
        VideoFormat::I412 => {
            linesize[0] = width * 2;
            linesize[1] = width * 2;
            linesize[2] = width * 2;
        }
        VideoFormat::Ya2l => {
            linesize[0] = width * 2;
            linesize[1] = width * 2;
            linesize[2] = width * 2;
            linesize[3] = width * 2;
        }
        VideoFormat::Y800 => {
            linesize[0] = width;
        }
        VideoFormat::Nv12 => {
            linesize[0] = width;
            linesize[1] = width;
        }
        VideoFormat::I444 => {
            linesize[0] = width;
            linesize[1] = width;
            linesize[2] = width;
        }
        VideoFormat::Yuva => {
            linesize[0] = width;
            linesize[1] = width;
            linesize[2] = width;
            linesize[3] = width;
        }
        VideoFormat::V210 => {
            let aligned_w = align_up(width as usize, 48) as u32;
            linesize[0] = ((aligned_w + 5) / 6) * 16;
        }
    }
}

pub fn video_frame_get_plane_heights(
    heights: &mut [u32; MAX_AV_PLANES],
    format: VideoFormat,
    height: u32,
) {
    match format {
        VideoFormat::None => {}
        VideoFormat::I420 | VideoFormat::I010 => {
            heights[0] = height;
            heights[1] = half(height);
            heights[2] = half(height);
        }
        VideoFormat::Nv12 | VideoFormat::P010 => {
            heights[0] = height;
            heights[1] = half(height);
        }
        VideoFormat::Y800
        | VideoFormat::Yvyu
        | VideoFormat::Yuy2
        | VideoFormat::Uyvy
        | VideoFormat::Rgba
        | VideoFormat::Bgra
        | VideoFormat::Bgrx
        | VideoFormat::Bgr3
        | VideoFormat::Ayuv
        | VideoFormat::V210
        | VideoFormat::R10l => {
            heights[0] = height;
        }
        VideoFormat::I444 | VideoFormat::I422 | VideoFormat::I210 | VideoFormat::I412 => {
            heights[0] = height;
            heights[1] = height;
            heights[2] = height;
        }
        VideoFormat::I40A => {
            heights[0] = height;
            heights[1] = half(height);
            heights[2] = half(height);
            heights[3] = height;
        }
        VideoFormat::I42A | VideoFormat::Yuva | VideoFormat::Ya2l => {
            heights[0] = height;
            heights[1] = height;
            heights[2] = height;
            heights[3] = height;
        }
        VideoFormat::P216 | VideoFormat::P416 => {
            heights[0] = height;
            heights[1] = height;
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn video_frame_init(
    frame: *mut VideoFrame,
    format: VideoFormat,
    width: u32,
    height: u32,
) {
    if frame.is_null() {
        return;
    }

    let alignment = base_get_alignment().max(1) as usize;
    let mut linesizes = [0u32; MAX_AV_PLANES];
    let mut heights = [0u32; MAX_AV_PLANES];
    let mut offsets = [0usize; MAX_AV_PLANES];
    let mut total_size = 0usize;

    let frame = unsafe { &mut *frame };
    *frame = VideoFrame {
        data: [core::ptr::null_mut(); MAX_AV_PLANES],
        linesize: [0; MAX_AV_PLANES],
    };

    video_frame_get_linesizes(&mut linesizes, format, width);
    video_frame_get_plane_heights(&mut heights, format, height);

    for i in 0..MAX_AV_PLANES {
        if linesizes[i] == 0 || heights[i] == 0 {
            continue;
        }
        let plane_size = align_up((linesizes[i] as usize) * (heights[i] as usize), alignment);
        total_size += plane_size;
        offsets[i] = total_size;
    }

    if total_size == 0 {
        return;
    }

    let base = unsafe { bmalloc(total_size).cast::<u8>() };
    frame.data[0] = base;
    frame.linesize[0] = linesizes[0];

    for i in 1..MAX_AV_PLANES {
        if linesizes[i] == 0 || heights[i] == 0 {
            continue;
        }
        frame.data[i] = unsafe { base.add(offsets[i - 1]) };
        frame.linesize[i] = linesizes[i];
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn video_frame_copy(
    dst: *mut VideoFrame,
    src: *const VideoFrame,
    format: VideoFormat,
    cy: u32,
) {
    if dst.is_null() || src.is_null() {
        return;
    }

    let dst = unsafe { &mut *dst };
    let src = unsafe { &*src };
    let mut heights = [0u32; MAX_AV_PLANES];
    video_frame_get_plane_heights(&mut heights, format, cy);

    for i in 0..MAX_AV_PLANES {
        if heights[i] == 0 || dst.data[i].is_null() || src.data[i].is_null() {
            continue;
        }

        if src.linesize[i] == dst.linesize[i] {
            let bytes = (src.linesize[i] as usize) * (heights[i] as usize);
            unsafe {
                core::ptr::copy_nonoverlapping(src.data[i], dst.data[i], bytes);
            }
        } else {
            let src_ls = src.linesize[i] as usize;
            let dst_ls = dst.linesize[i] as usize;
            let copy_ls = src_ls.min(dst_ls);
            for y in 0..heights[i] as usize {
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        src.data[i].add(src_ls * y),
                        dst.data[i].add(dst_ls * y),
                        copy_ls,
                    );
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bmem::bfree;

    #[test]
    fn nv12_frame_init_and_copy_preserves_alignment_and_planes() {
        let mut src = VideoFrame {
            data: [core::ptr::null_mut(); MAX_AV_PLANES],
            linesize: [0; MAX_AV_PLANES],
        };
        let mut dst = src;
        unsafe {
            video_frame_init(&mut src, VideoFormat::Nv12, 1920, 1080);
            video_frame_init(&mut dst, VideoFormat::Nv12, 1920, 1080);

            assert!(!src.data[0].is_null());
            assert_eq!((src.data[0] as usize) % 32, 0);
            assert_eq!((src.data[1] as usize) % 32, 0);
            assert_eq!(src.linesize[0], 1920);
            assert_eq!(src.linesize[1], 1920);

            core::ptr::write_bytes(src.data[0], 0x10, 1920 * 1080);
            core::ptr::write_bytes(src.data[1], 0x80, 1920 * 540);
            video_frame_copy(&mut dst, &src, VideoFormat::Nv12, 1080);

            assert_eq!(core::slice::from_raw_parts(dst.data[0], 64), &[0x10; 64]);
            assert_eq!(core::slice::from_raw_parts(dst.data[1], 64), &[0x80; 64]);

            bfree(src.data[0].cast());
            bfree(dst.data[0].cast());
        }
    }
}
