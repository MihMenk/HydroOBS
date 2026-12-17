//! Video output ring buffer, thread, and multi-input dispatcher replacing `libobs/media-io/video-io.c`.
//!
//! Keeps `VideoOutput` opaque cleanly on the C side (`typedef struct video_output video_t`),
//! removes `pthread`/`os_sem` overhead with native `Mutex`/`Condvar`/atomics, and preserves
//! exact ABI with `video-io.h` (`video_output_*`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Condvar, Mutex};
use std::thread::{self, JoinHandle, ThreadId};

use crate::bmem::{bfree, bmalloc};
use crate::video_fourcc::VideoFormat;
use crate::video_frame::{MAX_AV_PLANES, VideoFrame, video_frame_init};
use crate::video_matrices::{VideoColorspace, VideoRangeType};

const MAX_CONVERT_BUFFERS: usize = 3;
const MAX_CACHE_SIZE: usize = 16;

pub const VIDEO_OUTPUT_SUCCESS: c_int = 0;
pub const VIDEO_OUTPUT_INVALIDPARAM: c_int = -1;
pub const VIDEO_OUTPUT_FAIL: c_int = -2;

const VIDEO_SCALER_SUCCESS: c_int = 0;
const VIDEO_SCALER_BAD_CONVERSION: c_int = -1;

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum VideoScaleType {
    Default = 0,
    Point = 1,
    FastBilinear = 2,
    Bilinear = 3,
    Bicubic = 4,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VideoData {
    pub data: [*mut u8; MAX_AV_PLANES],
    pub linesize: [u32; MAX_AV_PLANES],
    pub timestamp: u64,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VideoOutputInfo {
    pub name: *const c_char,
    pub format: VideoFormat,
    pub fps_num: u32,
    pub fps_den: u32,
    pub width: u32,
    pub height: u32,
    pub cache_size: usize,
    pub colorspace: VideoColorspace,
    pub range: VideoRangeType,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct VideoScaleInfo {
    pub format: VideoFormat,
    pub width: u32,
    pub height: u32,
    pub range: VideoRangeType,
    pub colorspace: VideoColorspace,
}

pub type VideoInputCallback = unsafe extern "C" fn(param: *mut c_void, frame: *mut VideoData);

#[repr(C)]
pub struct VideoScaler {
    _private: [u8; 0],
}

#[repr(C)]
pub struct ProfilerNameStore {
    _private: [u8; 0],
}

#[cfg(not(test))]
unsafe extern "C" {
    fn video_scaler_create(
        scaler: *mut *mut VideoScaler,
        dst: *const VideoScaleInfo,
        src: *const VideoScaleInfo,
        scale_type: VideoScaleType,
    ) -> c_int;
    fn video_scaler_destroy(scaler: *mut VideoScaler);
    fn video_scaler_scale(
        scaler: *mut VideoScaler,
        output: *mut *mut u8,
        out_linesize: *const u32,
        input: *const *const u8,
        in_linesize: *const u32,
    ) -> bool;

    fn obs_get_profiler_name_store() -> *mut ProfilerNameStore;
    fn profile_store_name(store: *mut ProfilerNameStore, format: *const c_char, ...) -> *const c_char;
    fn profile_start(name: *const c_char);
    fn profile_end(name: *const c_char);
    fn profile_reenable_thread();
    fn blog(log_level: c_int, format: *const c_char, ...);
}

#[cfg(test)]
mod test_shims {
    use super::*;

    pub(super) unsafe fn video_scaler_create(
        scaler: *mut *mut VideoScaler,
        _dst: *const VideoScaleInfo,
        _src: *const VideoScaleInfo,
        _scale_type: VideoScaleType,
    ) -> c_int {
        if !scaler.is_null() {
            unsafe { *scaler = core::ptr::null_mut() };
        }
        VIDEO_SCALER_SUCCESS
    }
    pub(super) unsafe fn video_scaler_destroy(_scaler: *mut VideoScaler) {}
    pub(super) unsafe fn video_scaler_scale(
        _scaler: *mut VideoScaler,
        _output: *mut *mut u8,
        _out_linesize: *const u32,
        _input: *const *const u8,
        _in_linesize: *const u32,
    ) -> bool {
        true
    }
    pub(super) unsafe fn obs_get_profiler_name_store() -> *mut ProfilerNameStore {
        core::ptr::null_mut()
    }
    pub(super) unsafe fn profile_store_name(
        _store: *mut ProfilerNameStore,
        _fmt: *const c_char,
        _arg: *const c_char,
    ) -> *const c_char {
        c"video_thread(test)".as_ptr()
    }
    pub(super) unsafe fn profile_start(_name: *const c_char) {}
    pub(super) unsafe fn profile_end(_name: *const c_char) {}
    pub(super) unsafe fn profile_reenable_thread() {}
    pub(super) unsafe fn blog_msg3(_lvl: c_int, _fmt: *const c_char, _a: i32, _b: i32, _c: f64) {}
    pub(super) unsafe fn blog_plain(_lvl: c_int, _fmt: *const c_char) {}
}

#[cfg(test)]
use test_shims::{
    blog_msg3, blog_plain, obs_get_profiler_name_store, profile_end, profile_reenable_thread,
    profile_start, profile_store_name, video_scaler_create, video_scaler_destroy,
    video_scaler_scale,
};

#[inline]
unsafe fn free_video_frame(frame: &mut VideoFrame) {
    unsafe { bfree(frame.data[0].cast()) };
    *frame = VideoFrame {
        data: [core::ptr::null_mut(); MAX_AV_PLANES],
        linesize: [0; MAX_AV_PLANES],
    };
}

struct VideoInput {
    conversion: VideoScaleInfo,
    scaler: *mut VideoScaler,
    frames: [VideoFrame; MAX_CONVERT_BUFFERS],
    cur_frame: usize,
    frame_rate_divisor: u32,
    frame_rate_divisor_counter: u32,
    callback: VideoInputCallback,
    param: *mut c_void,
}

impl VideoInput {
    fn free_resources(&mut self) {
        for f in &mut self.frames {
            unsafe { free_video_frame(f) };
        }
        unsafe { video_scaler_destroy(self.scaler) };
        self.scaler = core::ptr::null_mut();
    }
}

#[repr(C)]
#[derive(Copy, Clone)]
struct CachedFrameInfo {
    frame: VideoData,
    skipped: c_int,
    count: c_int,
}

impl CachedFrameInfo {
    const fn zero() -> Self {
        Self {
            frame: VideoData {
                data: [core::ptr::null_mut(); MAX_AV_PLANES],
                linesize: [0; MAX_AV_PLANES],
                timestamp: 0,
            },
            skipped: 0,
            count: 0,
        }
    }
}

struct RingData {
    available_frames: usize,
    first_added: usize,
    last_added: usize,
    cache: [CachedFrameInfo; MAX_CACHE_SIZE],
}

struct ReentrantInputs {
    owner: Option<(ThreadId, usize)>,
    inputs: Vec<VideoInput>,
}

struct InputsLock {
    state: Mutex<ReentrantInputs>,
    cv: Condvar,
}

impl InputsLock {
    fn new() -> Self {
        Self {
            state: Mutex::new(ReentrantInputs {
                owner: None,
                inputs: Vec::new(),
            }),
            cv: Condvar::new(),
        }
    }

    fn with_inputs<R>(&self, f: impl FnOnce(&mut Vec<VideoInput>) -> R) -> R {
        let tid = thread::current().id();
        {
            let mut g = self.state.lock().unwrap();
            loop {
                match g.owner {
                    Some((owner_tid, depth)) if owner_tid == tid => {
                        g.owner = Some((tid, depth + 1));
                        break;
                    }
                    None => {
                        g.owner = Some((tid, 1));
                        break;
                    }
                    Some(_) => {
                        g = self.cv.wait(g).unwrap();
                    }
                }
            }
        }

        struct Guard<'a> {
            lock: &'a InputsLock,
            tid: ThreadId,
        }
        impl Drop for Guard<'_> {
            fn drop(&mut self) {
                let mut g = self.lock.state.lock().unwrap();
                if let Some((owner_tid, depth)) = g.owner
                    && owner_tid == self.tid
                {
                    if depth <= 1 {
                        g.owner = None;
                        self.lock.cv.notify_one();
                    } else {
                        g.owner = Some((owner_tid, depth - 1));
                    }
                }
            }
        }

        let _guard = Guard { lock: self, tid };
        let inputs_ptr: *mut Vec<VideoInput> = {
            let mut g = self.state.lock().unwrap();
            &mut g.inputs as *mut Vec<VideoInput>
        };
        // Safety: `self.state.owner` guarantees exclusive access on `tid` while `_guard` is alive.
        unsafe { f(&mut *inputs_ptr) }
    }
}

struct VideoRootState {
    data_mutex: Mutex<RingData>,
    sem_state: Mutex<usize>,
    sem_cv: Condvar,
    inputs_lock: InputsLock,
    stop: AtomicBool,
    skipped_frames: AtomicI32,
    total_frames: AtomicI32,
    raw_active: AtomicBool,
    gpu_refs: AtomicI32,
    thread: Mutex<Option<JoinHandle<()>>>,
}

#[repr(C)]
pub struct VideoOutput {
    info: VideoOutputInfo,
    frame_time: u64,
    parent: *mut VideoOutput,
    root: Option<Box<VideoRootState>>,
}

unsafe impl Send for VideoOutput {}
unsafe impl Sync for VideoOutput {}

#[inline]
unsafe fn get_const_root(mut video: *const VideoOutput) -> *const VideoOutput {
    while !video.is_null() && !unsafe { (*video).parent }.is_null() {
        video = unsafe { (*video).parent };
    }
    video
}

#[inline]
unsafe fn get_root(mut video: *mut VideoOutput) -> *mut VideoOutput {
    while !video.is_null() && !unsafe { (*video).parent }.is_null() {
        video = unsafe { (*video).parent };
    }
    video
}

#[inline]
fn root_state(root: &VideoOutput) -> &VideoRootState {
    root.root.as_deref().expect("root VideoOutput missing state")
}

fn sem_post(st: &VideoRootState) {
    let mut c = st.sem_state.lock().unwrap();
    *c += 1;
    st.sem_cv.notify_one();
}

fn sem_wait(st: &VideoRootState) {
    let mut c = st.sem_state.lock().unwrap();
    while *c == 0 {
        c = st.sem_cv.wait(c).unwrap();
    }
    *c -= 1;
}

fn scale_video_output(input: &mut VideoInput, data: &mut VideoData) -> bool {
    if input.scaler.is_null() {
        return true;
    }
    input.cur_frame += 1;
    if input.cur_frame == MAX_CONVERT_BUFFERS {
        input.cur_frame = 0;
    }
    let frame = &mut input.frames[input.cur_frame];
    let in_ptrs: [*const u8; MAX_AV_PLANES] = [
        data.data[0].cast_const(),
        data.data[1].cast_const(),
        data.data[2].cast_const(),
        data.data[3].cast_const(),
        data.data[4].cast_const(),
        data.data[5].cast_const(),
        data.data[6].cast_const(),
        data.data[7].cast_const(),
    ];
    let success = unsafe {
        video_scaler_scale(
            input.scaler,
            frame.data.as_mut_ptr(),
            frame.linesize.as_ptr(),
            in_ptrs.as_ptr(),
            data.linesize.as_ptr(),
        )
    };
    if success {
        data.data = frame.data;
        data.linesize = frame.linesize;
    } else {
        #[cfg(not(test))]
        unsafe {
            blog(200, c"video-io: Could not scale frame!".as_ptr());
        }
        #[cfg(test)]
        unsafe {
            blog_plain(200, c"video-io: Could not scale frame!".as_ptr());
        }
    }
    success
}

fn video_output_cur_frame(video: &VideoOutput) -> bool {
    let st = root_state(video);
    let mut frame_copy = {
        let g = st.data_mutex.lock().unwrap();
        g.cache[g.first_added].frame
    };

    st.inputs_lock.with_inputs(|inputs| {
        for input in inputs.iter_mut() {
            let mut frame = frame_copy;
            let skip = input.frame_rate_divisor_counter;
            input.frame_rate_divisor_counter += 1;
            if input.frame_rate_divisor_counter == input.frame_rate_divisor {
                input.frame_rate_divisor_counter = 0;
            }
            if skip != 0 {
                continue;
            }
            if scale_video_output(input, &mut frame) {
                unsafe { (input.callback)(input.param, &mut frame) };
            }
        }
    });

    let _ = &mut frame_copy;

    let complete = {
        let mut g = st.data_mutex.lock().unwrap();
        let idx = g.first_added;
        g.cache[idx].frame.timestamp = g.cache[idx].frame.timestamp.wrapping_add(video.frame_time);
        g.cache[idx].count -= 1;
        let complete = g.cache[idx].count == 0;
        let skipped = g.cache[idx].skipped > 0;
        if complete {
            g.first_added += 1;
            if g.first_added == video.info.cache_size {
                g.first_added = 0;
            }
            g.available_frames += 1;
            if g.available_frames == video.info.cache_size {
                g.last_added = g.first_added;
            }
        } else if skipped {
            g.cache[idx].skipped -= 1;
            st.skipped_frames.fetch_add(1, Ordering::Relaxed);
        }
        complete
    };

    complete
}

fn video_thread_main(video_addr: usize) {
    let video = unsafe { &*(video_addr as *const VideoOutput) };
    let st = root_state(video);
    let video_thread_name = unsafe {
        profile_store_name(
            obs_get_profiler_name_store(),
            c"video_thread(%s)".as_ptr(),
            video.info.name,
        )
    };

    loop {
        sem_wait(st);
        if st.stop.load(Ordering::Acquire) {
            break;
        }
        unsafe { profile_start(video_thread_name) };
        while !st.stop.load(Ordering::Acquire) && !video_output_cur_frame(video) {
            st.total_frames.fetch_add(1, Ordering::Relaxed);
        }
        st.total_frames.fetch_add(1, Ordering::Relaxed);
        unsafe {
            profile_end(video_thread_name);
            profile_reenable_thread();
        }
    }
}

#[inline]
fn valid_video_params(info: &VideoOutputInfo) -> bool {
    info.height != 0 && info.width != 0 && info.fps_den != 0 && info.fps_num != 0
}

#[inline]
fn match_range(a: VideoRangeType, b: VideoRangeType) -> bool {
    (a == VideoRangeType::Full) == (b == VideoRangeType::Full)
}

#[inline]
fn collapse_space(cs: VideoColorspace) -> VideoColorspace {
    match cs {
        VideoColorspace::Srgb => VideoColorspace::Cs709,
        VideoColorspace::Cs2100Hlg => VideoColorspace::Cs2100Pq,
        other => other,
    }
}

#[inline]
fn match_space(a: VideoColorspace, b: VideoColorspace) -> bool {
    a == VideoColorspace::Default
        || b == VideoColorspace::Default
        || collapse_space(a) == collapse_space(b)
}

fn video_input_init(input: &mut VideoInput, video: &VideoOutput) -> bool {
    if input.conversion.width != video.info.width
        || input.conversion.height != video.info.height
        || input.conversion.format != video.info.format
        || !match_range(input.conversion.range, video.info.range)
        || !match_space(input.conversion.colorspace, video.info.colorspace)
    {
        let from = VideoScaleInfo {
            format: video.info.format,
            width: video.info.width,
            height: video.info.height,
            range: video.info.range,
            colorspace: video.info.colorspace,
        };
        let ret = unsafe {
            video_scaler_create(
                &mut input.scaler,
                &input.conversion,
                &from,
                VideoScaleType::FastBilinear,
            )
        };
        if ret != VIDEO_SCALER_SUCCESS {
            let msg = if ret == VIDEO_SCALER_BAD_CONVERSION {
                c"video_input_init: Bad scale conversion type"
            } else {
                c"video_input_init: Failed to create scaler"
            };
            #[cfg(not(test))]
            unsafe {
                blog(100, msg.as_ptr());
            }
            #[cfg(test)]
            unsafe {
                blog_plain(100, msg.as_ptr());
            }
            return false;
        }

        for frame in &mut input.frames {
            unsafe {
                video_frame_init(
                    frame,
                    input.conversion.format,
                    input.conversion.width,
                    input.conversion.height,
                );
            }
        }
    }
    true
}

#[inline]
fn reset_frames(st: &VideoRootState) {
    st.skipped_frames.store(0, Ordering::Relaxed);
    st.total_frames.store(0, Ordering::Relaxed);
}

fn log_skipped(st: &VideoRootState) {
    let skipped = st.skipped_frames.load(Ordering::Relaxed);
    if skipped != 0 {
        let total = st.total_frames.load(Ordering::Relaxed);
        let pct = if total != 0 {
            (skipped as f64) / (total as f64) * 100.0
        } else {
            0.0
        };
        let fmt = c"Video stopped, number of skipped frames due to encoding lag: %ld/%ld (%0.1f%%)";
        #[cfg(not(test))]
        unsafe {
            blog(300, fmt.as_ptr(), skipped, total, pct);
        }
        #[cfg(test)]
        unsafe {
            blog_msg3(300, fmt.as_ptr(), skipped, total, pct);
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn video_output_open(
    video_out: *mut *mut VideoOutput,
    info: *mut VideoOutputInfo,
) -> c_int {
    if video_out.is_null() || info.is_null() {
        return VIDEO_OUTPUT_INVALIDPARAM;
    }
    let info_ref = unsafe { &*info };
    if !valid_video_params(info_ref) {
        return VIDEO_OUTPUT_INVALIDPARAM;
    }

    let mut local_info = *info_ref;
    if local_info.cache_size > MAX_CACHE_SIZE {
        local_info.cache_size = MAX_CACHE_SIZE;
    }

    let frame_time =
        ((1_000_000_000u128 * (local_info.fps_den as u128)) / (local_info.fps_num as u128)) as u64;

    let mut cache = [CachedFrameInfo::zero(); MAX_CACHE_SIZE];
    for cfi in cache.iter_mut().take(local_info.cache_size) {
        let frame_ptr = (&mut cfi.frame as *mut VideoData).cast::<VideoFrame>();
        unsafe {
            video_frame_init(
                frame_ptr,
                local_info.format,
                local_info.width,
                local_info.height,
            );
        }
    }

    let out = Box::new(VideoOutput {
        info: local_info,
        frame_time,
        parent: core::ptr::null_mut(),
        root: Some(Box::new(VideoRootState {
            data_mutex: Mutex::new(RingData {
                available_frames: local_info.cache_size,
                first_added: 0,
                last_added: 0,
                cache,
            }),
            sem_state: Mutex::new(0),
            sem_cv: Condvar::new(),
            inputs_lock: InputsLock::new(),
            stop: AtomicBool::new(false),
            skipped_frames: AtomicI32::new(0),
            total_frames: AtomicI32::new(0),
            raw_active: AtomicBool::new(false),
            gpu_refs: AtomicI32::new(0),
            thread: Mutex::new(None),
        })),
    });

    let raw_ptr = Box::into_raw(out);
    let addr = raw_ptr as usize;
    match thread::Builder::new()
        .name("video-io: video thread".to_string())
        .spawn(move || video_thread_main(addr))
    {
        Ok(handle) => {
            let st = root_state(unsafe { &*raw_ptr });
            *st.thread.lock().unwrap() = Some(handle);
            unsafe { *video_out = raw_ptr };
            VIDEO_OUTPUT_SUCCESS
        }
        Err(_) => {
            let mut boxed = unsafe { Box::from_raw(raw_ptr) };
            if let Some(st) = boxed.root.as_deref_mut() {
                let mut g = st.data_mutex.lock().unwrap();
                for cfi in g.cache.iter_mut().take(boxed.info.cache_size) {
                    let frame_ptr = (&mut cfi.frame as *mut VideoData).cast::<VideoFrame>();
                    unsafe {
                        free_video_frame(&mut *frame_ptr);
                    }
                }
            }
            VIDEO_OUTPUT_FAIL
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn video_output_close(video: *mut VideoOutput) {
    if video.is_null() {
        return;
    }
    unsafe { video_output_stop(video) };
    let mut boxed = unsafe { Box::from_raw(video) };
    let cache_size = boxed.info.cache_size;
    if let Some(st) = boxed.root.as_deref_mut() {
        st.inputs_lock.with_inputs(|inputs| {
            for input in inputs.iter_mut() {
                input.free_resources();
            }
            inputs.clear();
        });
        let mut g = st.data_mutex.lock().unwrap();
        for cfi in g.cache.iter_mut().take(cache_size) {
            let frame_ptr = (&mut cfi.frame as *mut VideoData).cast::<VideoFrame>();
            unsafe {
                free_video_frame(&mut *frame_ptr);
            }
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn video_output_connect(
    video: *mut VideoOutput,
    conversion: *const VideoScaleInfo,
    callback: Option<VideoInputCallback>,
    param: *mut c_void,
) -> bool {
    unsafe { video_output_connect2(video, conversion, 1, callback, param) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn video_output_connect2(
    video: *mut VideoOutput,
    conversion: *const VideoScaleInfo,
    frame_rate_divisor: u32,
    callback: Option<VideoInputCallback>,
    param: *mut c_void,
) -> bool {
    let root = unsafe { get_root(video) };
    let Some(cb) = callback else {
        return false;
    };
    if root.is_null() || frame_rate_divisor == 0 {
        return false;
    }
    let root_ref = unsafe { &*root };
    let st = root_state(root_ref);

    st.inputs_lock.with_inputs(|inputs| {
        if inputs
            .iter()
            .any(|i| i.callback as usize == cb as usize && i.param == param)
        {
            return false;
        }

        let mut conv = if !conversion.is_null() {
            unsafe { *conversion }
        } else {
            VideoScaleInfo {
                format: root_ref.info.format,
                width: root_ref.info.width,
                height: root_ref.info.height,
                range: root_ref.info.range,
                colorspace: root_ref.info.colorspace,
            }
        };
        if conv.width == 0 {
            conv.width = root_ref.info.width;
        }
        if conv.height == 0 {
            conv.height = root_ref.info.height;
        }

        let mut input = VideoInput {
            conversion: conv,
            scaler: core::ptr::null_mut(),
            frames: [VideoFrame {
                data: [core::ptr::null_mut(); MAX_AV_PLANES],
                linesize: [0; MAX_AV_PLANES],
            }; MAX_CONVERT_BUFFERS],
            cur_frame: 0,
            frame_rate_divisor,
            frame_rate_divisor_counter: 0,
            callback: cb,
            param,
        };

        if !video_input_init(&mut input, root_ref) {
            return false;
        }

        if inputs.is_empty() {
            if st.gpu_refs.load(Ordering::Relaxed) == 0 {
                reset_frames(st);
            }
            st.raw_active.store(true, Ordering::Release);
        }
        inputs.push(input);
        true
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn video_output_disconnect(
    video: *mut VideoOutput,
    callback: Option<VideoInputCallback>,
    param: *mut c_void,
) {
    unsafe {
        video_output_disconnect2(video, callback, param);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn video_output_disconnect2(
    video: *mut VideoOutput,
    callback: Option<VideoInputCallback>,
    param: *mut c_void,
) -> bool {
    let Some(cb) = callback else {
        return false;
    };
    if video.is_null() {
        return false;
    }
    let root = unsafe { &*get_root(video) };
    let st = root_state(root);

    st.inputs_lock.with_inputs(|inputs| {
        if let Some(idx) = inputs
            .iter()
            .position(|i| i.callback as usize == cb as usize && i.param == param)
        {
            let mut removed = inputs.remove(idx);
            removed.free_resources();
            if inputs.is_empty() {
                st.raw_active.store(false, Ordering::Release);
                if st.gpu_refs.load(Ordering::Relaxed) == 0 {
                    log_skipped(st);
                }
            }
            true
        } else {
            false
        }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn video_output_active(video: *const VideoOutput) -> bool {
    if video.is_null() {
        return false;
    }
    let root = unsafe { &*get_const_root(video) };
    root_state(root).raw_active.load(Ordering::Acquire)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn video_output_get_info(
    video: *const VideoOutput,
) -> *const VideoOutputInfo {
    if video.is_null() {
        core::ptr::null()
    } else {
        unsafe { &(*video).info }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn video_output_lock_frame(
    video: *mut VideoOutput,
    frame: *mut VideoFrame,
    count: c_int,
    timestamp: u64,
) -> bool {
    if video.is_null() {
        return false;
    }
    let root = unsafe { &*get_root(video) };
    let st = root_state(root);
    let mut g = st.data_mutex.lock().unwrap();

    if g.available_frames == 0 {
        let last = g.last_added;
        g.cache[last].count += count;
        g.cache[last].skipped += count;
        false
    } else {
        if g.available_frames != root.info.cache_size {
            g.last_added += 1;
            if g.last_added == root.info.cache_size {
                g.last_added = 0;
            }
        }
        let last = g.last_added;
        g.cache[last].frame.timestamp = timestamp;
        g.cache[last].count = count;
        g.cache[last].skipped = 0;
        if !frame.is_null() {
            unsafe {
                core::ptr::copy_nonoverlapping(
                    (&g.cache[last].frame as *const VideoData).cast::<VideoFrame>(),
                    frame,
                    1,
                );
            }
        }
        true
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn video_output_unlock_frame(video: *mut VideoOutput) {
    if video.is_null() {
        return;
    }
    let root = unsafe { &*get_root(video) };
    let st = root_state(root);
    let mut g = st.data_mutex.lock().unwrap();
    g.available_frames -= 1;
    drop(g);
    sem_post(st);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn video_output_get_frame_time(video: *const VideoOutput) -> u64 {
    if video.is_null() {
        0
    } else {
        unsafe { (*video).frame_time }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn video_output_stop(video: *mut VideoOutput) {
    if video.is_null() {
        return;
    }
    let root = unsafe { &*get_root(video) };
    let st = root_state(root);
    if !st.stop.swap(true, Ordering::AcqRel) {
        sem_post(st);
        if let Some(handle) = st.thread.lock().unwrap().take() {
            let _ = handle.join();
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn video_output_stopped(video: *mut VideoOutput) -> bool {
    if video.is_null() {
        return true;
    }
    let root = unsafe { &*get_root(video) };
    root_state(root).stop.load(Ordering::Acquire)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn video_output_get_format(video: *const VideoOutput) -> VideoFormat {
    if video.is_null() {
        VideoFormat::None
    } else {
        unsafe { (*get_const_root(video)).info.format }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn video_output_get_width(video: *const VideoOutput) -> u32 {
    if video.is_null() {
        0
    } else {
        unsafe { (*get_const_root(video)).info.width }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn video_output_get_height(video: *const VideoOutput) -> u32 {
    if video.is_null() {
        0
    } else {
        unsafe { (*get_const_root(video)).info.height }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn video_output_get_frame_rate(video: *const VideoOutput) -> f64 {
    if video.is_null() {
        return 0.0;
    }
    let root = unsafe { &*get_const_root(video) };
    (root.info.fps_num as f64) / (root.info.fps_den as f64)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn video_output_get_skipped_frames(video: *const VideoOutput) -> u32 {
    if video.is_null() {
        return 0;
    }
    let root = unsafe { &*get_const_root(video) };
    root_state(root).skipped_frames.load(Ordering::Relaxed) as u32
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn video_output_get_total_frames(video: *const VideoOutput) -> u32 {
    if video.is_null() {
        return 0;
    }
    let root = unsafe { &*get_const_root(video) };
    root_state(root).total_frames.load(Ordering::Relaxed) as u32
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn video_output_inc_texture_encoders(video: *mut VideoOutput) {
    let root = unsafe { &*get_root(video) };
    let st = root_state(root);
    if st.gpu_refs.fetch_add(1, Ordering::AcqRel) == 0 && !st.raw_active.load(Ordering::Acquire) {
        reset_frames(st);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn video_output_dec_texture_encoders(video: *mut VideoOutput) {
    let root = unsafe { &*get_root(video) };
    let st = root_state(root);
    if st.gpu_refs.fetch_sub(1, Ordering::AcqRel) == 1 && !st.raw_active.load(Ordering::Acquire) {
        log_skipped(st);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn video_output_inc_texture_frames(video: *mut VideoOutput) {
    let root = unsafe { &*get_root(video) };
    root_state(root).total_frames.fetch_add(1, Ordering::Relaxed);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn video_output_inc_texture_skipped_frames(video: *mut VideoOutput) {
    let root = unsafe { &*get_root(video) };
    root_state(root)
        .skipped_frames
        .fetch_add(1, Ordering::Relaxed);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn video_output_create_with_frame_rate_divisor(
    video: *mut VideoOutput,
    divisor: u32,
) -> *mut VideoOutput {
    if video.is_null() || divisor == 0 || divisor == 1 {
        return core::ptr::null_mut();
    }
    let parent = unsafe { &*video };
    let mut info = parent.info;
    info.fps_den *= divisor;

    let wrapper = Box::new(VideoOutput {
        info,
        frame_time: parent.frame_time,
        parent: video,
        root: None,
    });
    Box::into_raw(wrapper)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn video_output_free_frame_rate_divisor(video: *mut VideoOutput) {
    if !video.is_null() && !unsafe { (*video).parent }.is_null() {
        drop(unsafe { Box::from_raw(video) });
    }
}

#[allow(dead_code)]
fn _keep_links(p: *const c_char, sz: usize) {
    let _ = bmalloc;
    let _ = CStr::from_ptr;
    let _ = (p, sz);
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::AtomicUsize;

    static FRAMES_RECEIVED: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn test_cb(_param: *mut c_void, _frame: *mut VideoData) {
        FRAMES_RECEIVED.fetch_add(1, Ordering::SeqCst);
    }

    #[test]
    fn video_output_lifecycle_lock_dispatch_and_divisor() {
        FRAMES_RECEIVED.store(0, Ordering::SeqCst);
        let mut info = VideoOutputInfo {
            name: c"main_video".as_ptr(),
            format: VideoFormat::Nv12,
            fps_num: 60,
            fps_den: 1,
            width: 32,
            height: 32,
            cache_size: 4,
            colorspace: VideoColorspace::Cs709,
            range: VideoRangeType::Partial,
        };
        let mut video: *mut VideoOutput = core::ptr::null_mut();
        unsafe {
            assert_eq!(video_output_open(&mut video, &mut info), VIDEO_OUTPUT_SUCCESS);
            assert!(!video.is_null());
            assert_eq!(video_output_get_width(video), 32);
            assert_eq!(video_output_get_height(video), 32);

            let div2 = video_output_create_with_frame_rate_divisor(video, 2);
            assert!(!div2.is_null());
            assert_eq!((*video_output_get_info(div2)).fps_den, 2);
            assert!((video_output_get_frame_rate(div2) - 60.0).abs() < 1e-6);

            assert!(video_output_connect(video, core::ptr::null(), Some(test_cb), core::ptr::null_mut()));
            assert!(video_output_active(video));

            let mut frame = VideoFrame {
                data: [core::ptr::null_mut(); MAX_AV_PLANES],
                linesize: [0; MAX_AV_PLANES],
            };
            assert!(video_output_lock_frame(video, &mut frame, 1, 1000));
            video_output_unlock_frame(video);

            for _ in 0..50 {
                if FRAMES_RECEIVED.load(Ordering::SeqCst) >= 1 {
                    break;
                }
                thread::sleep(std::time::Duration::from_millis(5));
            }
            assert_eq!(FRAMES_RECEIVED.load(Ordering::SeqCst), 1);

            assert!(video_output_disconnect2(video, Some(test_cb), core::ptr::null_mut()));
            assert!(!video_output_active(video));
            video_output_free_frame_rate_divisor(div2);
            video_output_close(video);
        }
    }
}
