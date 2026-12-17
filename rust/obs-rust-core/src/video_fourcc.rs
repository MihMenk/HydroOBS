//! FourCC to `enum video_format` mapping replacing `libobs/media-io/video-fourcc.c`.

/// Exact C-ABI mirror of `enum video_format` in `libobs/media-io/video-io.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum VideoFormat {
    None = 0,
    I420 = 1,
    Nv12 = 2,
    Yvyu = 3,
    Yuy2 = 4,
    Uyvy = 5,
    Rgba = 6,
    Bgra = 7,
    Bgrx = 8,
    Y800 = 9,
    I444 = 10,
    Bgr3 = 11,
    I422 = 12,
    I40A = 13,
    I42A = 14,
    Yuva = 15,
    Ayuv = 16,
    I010 = 17,
    P010 = 18,
    I210 = 19,
    I412 = 20,
    Ya2l = 21,
    P216 = 22,
    P416 = 23,
    V210 = 24,
    R10l = 25,
}

const fn make_fourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
    u32::from_le_bytes([a, b, c, d])
}

/// C-ABI replacement for `video_format_from_fourcc`.
#[unsafe(no_mangle)]
pub extern "C" fn video_format_from_fourcc(fourcc: u32) -> VideoFormat {
    const UYVY: u32 = make_fourcc(b'U', b'Y', b'V', b'Y');
    const HDYC: u32 = make_fourcc(b'H', b'D', b'Y', b'C');
    const UYNV: u32 = make_fourcc(b'U', b'Y', b'N', b'V');
    const UYNY: u32 = make_fourcc(b'U', b'Y', b'N', b'Y');
    const UYV1: u32 = make_fourcc(b'u', b'y', b'v', b'1');
    const V2UY_L: u32 = make_fourcc(b'2', b'v', b'u', b'y');
    const V2UY_U: u32 = make_fourcc(b'2', b'V', b'u', b'y');

    const YUY2: u32 = make_fourcc(b'Y', b'U', b'Y', b'2');
    const Y422: u32 = make_fourcc(b'Y', b'4', b'2', b'2');
    const V422: u32 = make_fourcc(b'V', b'4', b'2', b'2');
    const VYUY: u32 = make_fourcc(b'V', b'Y', b'U', b'Y');
    const YUNV: u32 = make_fourcc(b'Y', b'U', b'N', b'V');
    const YUV2: u32 = make_fourcc(b'y', b'u', b'v', b'2');
    const YUVS: u32 = make_fourcc(b'y', b'u', b'v', b's');

    const YVYU: u32 = make_fourcc(b'Y', b'V', b'Y', b'U');
    const Y800: u32 = make_fourcc(b'Y', b'8', b'0', b'0');

    match fourcc {
        UYVY | HDYC | UYNV | UYNY | UYV1 | V2UY_L | V2UY_U => VideoFormat::Uyvy,
        YUY2 | Y422 | V422 | VYUY | YUNV | YUV2 | YUVS => VideoFormat::Yuy2,
        YVYU => VideoFormat::Yvyu,
        Y800 => VideoFormat::Y800,
        _ => VideoFormat::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_known_and_unknown_fourccs() {
        assert_eq!(video_format_from_fourcc(make_fourcc(b'U', b'Y', b'V', b'Y')), VideoFormat::Uyvy);
        assert_eq!(video_format_from_fourcc(make_fourcc(b'Y', b'U', b'Y', b'2')), VideoFormat::Yuy2);
        assert_eq!(video_format_from_fourcc(make_fourcc(b'Y', b'V', b'Y', b'U')), VideoFormat::Yvyu);
        assert_eq!(video_format_from_fourcc(make_fourcc(b'Y', b'8', b'0', b'0')), VideoFormat::Y800);
        assert_eq!(video_format_from_fourcc(0x1234_5678), VideoFormat::None);
    }
}
