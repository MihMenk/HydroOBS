//! Audio mixer and output thread replacing `libobs/media-io/audio-io.c`.
//!
//! Preserves exact `audio-io.h` ABI, reentrant input-callback locking, Windows MMCSS real-time
//! thread priority, lock-free active-mix tracking, thread-private mix buffers, and AVX2 clamping.

#[cfg(target_arch = "x86_64")]
use core::arch::x86_64::*;
use core::cell::UnsafeCell;
use core::ffi::{c_char, c_int, c_void};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{JoinHandle, ThreadId};

pub const MAX_AUDIO_MIXES: usize = 6;
pub const MAX_AUDIO_CHANNELS: usize = 8;
pub const MAX_AV_PLANES: usize = 8;
pub const AUDIO_OUTPUT_FRAMES: usize = 1024;

pub const AUDIO_OUTPUT_SUCCESS: c_int = 0;
pub const AUDIO_OUTPUT_INVALIDPARAM: c_int = -1;
pub const AUDIO_OUTPUT_FAIL: c_int = -2;

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum AudioFormat {
    Unknown = 0,
    U8Bit = 1,
    I16Bit = 2,
    I32Bit = 3,
    Float = 4,
    U8BitPlanar = 5,
    I16BitPlanar = 6,
    I32BitPlanar = 7,
    FloatPlanar = 8,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum SpeakerLayout {
    Unknown = 0,
    Mono = 1,
    Stereo = 2,
    TwoPointOne = 3,
    FourPointZero = 4,
    FourPointOne = 5,
    FivePointOne = 6,
    SevenPointOne = 8,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct AudioData {
    pub data: [*mut u8; MAX_AV_PLANES],
    pub frames: u32,
    pub timestamp: u64,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct AudioOutputData {
    pub data: [*mut f32; MAX_AUDIO_CHANNELS],
}

pub type AudioInputCallbackFn = unsafe extern "C" fn(
    param: *mut c_void,
    start_ts: u64,
    end_ts: u64,
    new_ts: *mut u64,
    active_mixers: u32,
    mixes: *mut AudioOutputData,
) -> bool;

pub type AudioOutputCallbackFn =
    unsafe extern "C" fn(param: *mut c_void, mix_idx: usize, data: *mut AudioData);

#[repr(C)]
#[derive(Copy, Clone)]
pub struct AudioOutputInfo {
    pub name: *const c_char,
    pub samples_per_sec: u32,
    pub format: AudioFormat,
    pub speakers: SpeakerLayout,
    pub input_callback: Option<AudioInputCallbackFn>,
    pub input_param: *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct AudioConvertInfo {
    pub samples_per_sec: u32,
    pub format: AudioFormat,
    pub speakers: SpeakerLayout,
    pub allow_clipping: bool,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct ResampleInfo {
    pub samples_per_sec: u32,
    pub format: AudioFormat,
    pub speakers: SpeakerLayout,
}

#[repr(C)]
pub struct AudioResampler {
    _private: [u8; 0],
}

#[cfg(not(test))]
unsafe extern "C" {
    fn os_gettime_ns() -> u64;
    fn os_sleepto_ns_fast(time_target: u64) -> bool;
    fn os_set_thread_name(name: *const c_char);
    fn obs_get_profiler_name_store() -> *mut c_void;
    fn profile_store_name(store: *mut c_void, format: *const c_char, ...) -> *const c_char;
    fn profile_start(name: *const c_char);
    fn profile_end(name: *const c_char);
    fn profile_reenable_thread();
    fn audio_resampler_create(
        dst: *const ResampleInfo,
        src: *const ResampleInfo,
    ) -> *mut AudioResampler;
    fn audio_resampler_destroy(resampler: *mut AudioResampler);
    fn audio_resampler_resample(
        resampler: *mut AudioResampler,
        output: *mut *mut u8,
        out_frames: *mut u32,
        ts_offset: *mut u64,
        input: *const *const u8,
        in_frames: u32,
    ) -> bool;
    fn blog(log_level: c_int, format: *const c_char, ...);
}

#[cfg(all(windows, not(test)))]
#[link(name = "avrt")]
unsafe extern "system" {
    fn AvSetMmThreadCharacteristicsW(task_name: *const u16, task_index: *mut u32) -> *mut c_void;
    fn AvRevertMmThreadCharacteristics(avrt_handle: *mut c_void) -> i32;
}

#[cfg(test)]
mod test_shims {
    use super::*;
    use std::sync::OnceLock;
    use std::time::Instant;

    static START: OnceLock<Instant> = OnceLock::new();

    pub(super) unsafe fn os_gettime_ns() -> u64 {
        START.get_or_init(Instant::now).elapsed().as_nanos() as u64
    }

    pub(super) unsafe fn os_sleepto_ns_fast(time_target: u64) -> bool {
        let now = unsafe { os_gettime_ns() };
        if time_target > now {
            std::thread::sleep(std::time::Duration::from_nanos(
                (time_target - now).min(5_000_000),
            ));
        }
        true
    }

    pub(super) unsafe fn os_set_thread_name(_: *const c_char) {}
    pub(super) unsafe fn obs_get_profiler_name_store() -> *mut c_void {
        core::ptr::null_mut()
    }
    pub(super) unsafe fn profile_store_name(
        _: *mut c_void,
        f: *const c_char,
        _: *const c_char,
    ) -> *const c_char {
        f
    }
    pub(super) unsafe fn profile_start(_: *const c_char) {}
    pub(super) unsafe fn profile_end(_: *const c_char) {}
    pub(super) unsafe fn profile_reenable_thread() {}
    pub(super) unsafe fn audio_resampler_create(
        _: *const ResampleInfo,
        _: *const ResampleInfo,
    ) -> *mut AudioResampler {
        core::ptr::null_mut()
    }
    pub(super) unsafe fn audio_resampler_destroy(_: *mut AudioResampler) {}
    pub(super) unsafe fn audio_resampler_resample(
        _: *mut AudioResampler,
        _: *mut *mut u8,
        _: *mut u32,
        _: *mut u64,
        _: *const *const u8,
        _: u32,
    ) -> bool {
        true
    }
    pub(super) unsafe fn blog(_: c_int, _: *const c_char) {}
}

#[cfg(test)]
use test_shims::*;

#[inline]
const fn get_audio_channels(speakers: SpeakerLayout) -> usize {
    match speakers {
        SpeakerLayout::Mono => 1,
        SpeakerLayout::Stereo => 2,
        SpeakerLayout::TwoPointOne => 3,
        SpeakerLayout::FourPointZero => 4,
        SpeakerLayout::FourPointOne => 5,
        SpeakerLayout::FivePointOne => 6,
        SpeakerLayout::SevenPointOne => 8,
        SpeakerLayout::Unknown => 0,
    }
}

#[inline]
const fn get_audio_bytes_per_channel(format: AudioFormat) -> usize {
    match format {
        AudioFormat::U8Bit | AudioFormat::U8BitPlanar => 1,
        AudioFormat::I16Bit | AudioFormat::I16BitPlanar => 2,
        AudioFormat::Float
        | AudioFormat::FloatPlanar
        | AudioFormat::I32Bit
        | AudioFormat::I32BitPlanar => 4,
        AudioFormat::Unknown => 0,
    }
}

#[inline]
const fn is_audio_planar(format: AudioFormat) -> bool {
    matches!(
        format,
        AudioFormat::U8BitPlanar
            | AudioFormat::I16BitPlanar
            | AudioFormat::I32BitPlanar
            | AudioFormat::FloatPlanar
    )
}

#[inline]
const fn audio_frames_to_ns(sample_rate: u64, frames: u64) -> u64 {
    ((frames as u128 * 1_000_000_000u128) / (sample_rate as u128)) as u64
}

struct ReentrantLockState {
    owner: Option<ThreadId>,
    depth: usize,
}

struct ReentrantCell<T> {
    mutex: Mutex<ReentrantLockState>,
    cv: Condvar,
    value: UnsafeCell<T>,
}

impl<T> ReentrantCell<T> {
    fn new(value: T) -> Self {
        Self {
            mutex: Mutex::new(ReentrantLockState {
                owner: None,
                depth: 0,
            }),
            cv: Condvar::new(),
            value: UnsafeCell::new(value),
        }
    }

    fn lock(&self) -> ReentrantGuard<'_, T> {
        let tid = std::thread::current().id();
        let mut state = self.mutex.lock().unwrap_or_else(|e| e.into_inner());
        while let Some(owner) = state.owner {
            if owner == tid {
                break;
            }
            state = self.cv.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        state.owner = Some(tid);
        state.depth += 1;
        ReentrantGuard { cell: self }
    }
}

struct ReentrantGuard<'a, T> {
    cell: &'a ReentrantCell<T>,
}

impl<T> ReentrantGuard<'_, T> {
    #[inline]
    fn as_mut_ptr(&self) -> *mut T {
        self.cell.value.get()
    }
}

impl<T> Drop for ReentrantGuard<'_, T> {
    fn drop(&mut self) {
        let mut state = self.cell.mutex.lock().unwrap_or_else(|e| e.into_inner());
        state.depth -= 1;
        if state.depth == 0 {
            state.owner = None;
            self.cell.cv.notify_one();
        }
    }
}

struct AudioInput {
    conversion: AudioConvertInfo,
    resampler: *mut AudioResampler,
    callback: AudioOutputCallbackFn,
    param: *mut c_void,
}

impl Drop for AudioInput {
    fn drop(&mut self) {
        if !self.resampler.is_null() {
            unsafe { audio_resampler_destroy(self.resampler) };
            self.resampler = core::ptr::null_mut();
        }
    }
}

#[derive(Clone)]
struct AudioMixBuffers {
    buffer: [[f32; AUDIO_OUTPUT_FRAMES]; MAX_AUDIO_CHANNELS],
    buffer_unclamped: [[f32; AUDIO_OUTPUT_FRAMES]; MAX_AUDIO_CHANNELS],
}

impl AudioMixBuffers {
    fn alloc_vec() -> Vec<Self> {
        let mut v = Vec::with_capacity(MAX_AUDIO_MIXES);
        // Allocate directly in the heap buffer (0 bytes on worker stack; safe because 0.0f32 is all-zero bits).
        unsafe {
            core::ptr::write_bytes(v.as_mut_ptr(), 0, MAX_AUDIO_MIXES);
            v.set_len(MAX_AUDIO_MIXES);
        }
        v
    }
}

struct AudioShared {
    info: AudioOutputInfo,
    block_size: usize,
    channels: usize,
    planes: usize,
    input_cb: AudioInputCallbackFn,
    input_param: *mut c_void,
    inputs: ReentrantCell<[Vec<AudioInput>; MAX_AUDIO_MIXES]>,
    active_mask: AtomicU32,
    stop: AtomicBool,
}

// SAFETY: Access to `inputs` is serialized by `ReentrantCell`; C callbacks match upstream threading.
unsafe impl Send for AudioShared {}
unsafe impl Sync for AudioShared {}

pub struct AudioOutput {
    shared: Arc<AudioShared>,
    thread: Option<JoinHandle<()>>,
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn clamp_floats_avx2(data: &mut [f32]) {
    let neg_one = _mm256_set1_ps(-1.0);
    let pos_one = _mm256_set1_ps(1.0);
    let mut i = 0usize;
    let ptr = data.as_mut_ptr();
    while i + 8 <= data.len() {
        let v = unsafe { _mm256_loadu_ps(ptr.add(i)) };
        let non_nan = _mm256_cmp_ps::<_CMP_ORD_Q>(v, v);
        let clean = _mm256_and_ps(v, non_nan);
        let clamped = _mm256_min_ps(_mm256_max_ps(clean, neg_one), pos_one);
        unsafe { _mm256_storeu_ps(ptr.add(i), clamped) };
        i += 8;
    }
    for s in &mut data[i..] {
        let v = if *s == *s { *s } else { 0.0 };
        *s = v.clamp(-1.0, 1.0);
    }
}

#[inline]
fn clamp_floats_in_place(data: &mut [f32]) {
    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("avx2") {
        unsafe { clamp_floats_avx2(data) };
        return;
    }

    for s in data {
        let v = if *s == *s { *s } else { 0.0 };
        *s = v.clamp(-1.0, 1.0);
    }
}

fn update_active_mask(shared: &AudioShared, mixes: &[Vec<AudioInput>; MAX_AUDIO_MIXES]) {
    let mut mask = 0u32;
    for (idx, list) in mixes.iter().enumerate() {
        if !list.is_empty() {
            mask |= 1u32 << idx;
        }
    }
    shared.active_mask.store(mask, Ordering::Release);
}

fn resample_audio_output(resampler: *mut AudioResampler, data: &mut AudioData) -> bool {
    if resampler.is_null() {
        return true;
    }
    let mut output = [core::ptr::null_mut::<u8>(); MAX_AV_PLANES];
    let mut frames = 0u32;
    let mut offset = 0u64;
    let input_ptrs: [*const u8; MAX_AV_PLANES] = data.data.map(|p| p.cast_const());
    let ok = unsafe {
        audio_resampler_resample(
            resampler,
            output.as_mut_ptr(),
            &mut frames,
            &mut offset,
            input_ptrs.as_ptr(),
            data.frames,
        )
    };
    data.data = output;
    data.frames = frames;
    data.timestamp = data.timestamp.wrapping_sub(offset);
    ok
}

fn input_and_output(
    shared: &AudioShared,
    mixes: &mut [AudioMixBuffers],
    audio_time: u64,
    prev_time: u64,
) {
    let bytes = AUDIO_OUTPUT_FRAMES * shared.block_size;
    let float_count = (bytes / core::mem::size_of::<f32>()).min(AUDIO_OUTPUT_FRAMES);

    let active_mixes = shared.active_mask.load(Ordering::Acquire);
    let mut data = [AudioOutputData {
        data: [core::ptr::null_mut(); MAX_AUDIO_CHANNELS],
    }; MAX_AUDIO_MIXES];

    for (mix_idx, mix) in mixes.iter_mut().enumerate() {
        for plane in mix.buffer.iter_mut() {
            plane.fill(0.0);
        }
        for i in 0..shared.planes {
            data[mix_idx].data[i] = mix.buffer[i].as_mut_ptr();
        }
    }

    let mut new_ts = 0u64;
    let success = unsafe {
        (shared.input_cb)(
            shared.input_param,
            prev_time,
            audio_time,
            &mut new_ts,
            active_mixes,
            data.as_mut_ptr(),
        )
    };
    if !success {
        return;
    }

    let post_active = shared.active_mask.load(Ordering::Acquire);
    for (mix_idx, mix) in mixes.iter_mut().enumerate() {
        if (post_active & (1u32 << mix_idx)) == 0 {
            continue;
        }
        for plane in 0..shared.planes {
            mix.buffer_unclamped[plane][..float_count]
                .copy_from_slice(&mix.buffer[plane][..float_count]);
            clamp_floats_in_place(&mut mix.buffer[plane][..float_count]);
        }
    }

    let guard = shared.inputs.lock();
    let inputs_ptr = guard.as_mut_ptr();
    for (mix_idx, mix) in mixes.iter_mut().enumerate() {
        let mut idx = unsafe { (&(*inputs_ptr)[mix_idx]).len() };
        while idx > 0 {
            idx -= 1;
            let (allow_clipping, resampler, callback, param) = unsafe {
                let list = &(*inputs_ptr)[mix_idx];
                if idx >= list.len() {
                    continue;
                }
                let item = &list[idx];
                (
                    item.conversion.allow_clipping,
                    item.resampler,
                    item.callback,
                    item.param,
                )
            };

            let src_buf = if allow_clipping {
                &mut mix.buffer_unclamped
            } else {
                &mut mix.buffer
            };
            let mut out_data = AudioData {
                data: [core::ptr::null_mut(); MAX_AV_PLANES],
                frames: AUDIO_OUTPUT_FRAMES as u32,
                timestamp: new_ts,
            };
            for plane in 0..shared.planes {
                out_data.data[plane] = src_buf[plane].as_mut_ptr().cast();
            }
            if resample_audio_output(resampler, &mut out_data) {
                unsafe { callback(param, mix_idx, &mut out_data) };
            }
        }
    }
}

fn audio_thread_main(shared: Arc<AudioShared>) {
    #[cfg(all(windows, not(test)))]
    let mmcss_handle = unsafe {
        const TASK_NAME: [u16; 6] = [b'A' as u16, b'u' as u16, b'd' as u16, b'i' as u16, b'o' as u16, 0];
        let mut unused = 0u32;
        AvSetMmThreadCharacteristicsW(TASK_NAME.as_ptr(), &mut unused)
    };

    unsafe { os_set_thread_name(c"audio-io: audio thread".as_ptr()) };

    let mut mixes = AudioMixBuffers::alloc_vec();
    let rate = shared.info.samples_per_sec as u64;
    let mut samples = 0u64;
    let start_time = unsafe { os_gettime_ns() };
    let mut prev_time = start_time;

    let audio_thread_name = unsafe {
        profile_store_name(
            obs_get_profiler_name_store(),
            c"audio_thread(%s)".as_ptr(),
            shared.info.name,
        )
    };

    while !shared.stop.load(Ordering::Acquire) {
        samples += AUDIO_OUTPUT_FRAMES as u64;
        let audio_time = start_time + audio_frames_to_ns(rate, samples);
        unsafe { os_sleepto_ns_fast(audio_time) };

        if shared.stop.load(Ordering::Acquire) {
            break;
        }

        unsafe { profile_start(audio_thread_name) };
        input_and_output(&shared, &mut mixes, audio_time, prev_time);
        prev_time = audio_time;
        unsafe {
            profile_end(audio_thread_name);
            profile_reenable_thread();
        }
    }

    #[cfg(all(windows, not(test)))]
    if !mmcss_handle.is_null() {
        unsafe {
            AvRevertMmThreadCharacteristics(mmcss_handle);
        }
    }
}

fn audio_input_init(input: &mut AudioInput, shared: &AudioShared) -> bool {
    if input.conversion.format != shared.info.format
        || input.conversion.samples_per_sec != shared.info.samples_per_sec
        || input.conversion.speakers != shared.info.speakers
    {
        let from = ResampleInfo {
            format: shared.info.format,
            samples_per_sec: shared.info.samples_per_sec,
            speakers: shared.info.speakers,
        };
        let to = ResampleInfo {
            format: input.conversion.format,
            samples_per_sec: input.conversion.samples_per_sec,
            speakers: input.conversion.speakers,
        };
        input.resampler = unsafe { audio_resampler_create(&to, &from) };
        if input.resampler.is_null() {
            unsafe {
                blog(
                    100, // LOG_ERROR
                    c"audio_input_init: Failed to create resampler".as_ptr(),
                );
            }
            return false;
        }
    } else {
        input.resampler = core::ptr::null_mut();
    }
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn audio_output_connect(
    audio: *mut AudioOutput,
    mi: usize,
    conversion: *const AudioConvertInfo,
    callback: Option<AudioOutputCallbackFn>,
    param: *mut c_void,
) -> bool {
    if audio.is_null() || mi >= MAX_AUDIO_MIXES {
        return false;
    }
    let Some(callback) = callback else {
        return false;
    };
    let audio = unsafe { &*audio };
    let shared = &audio.shared;

    let guard = shared.inputs.lock();
    let mixes = unsafe { &mut *guard.as_mut_ptr() };
    let mix = &mut mixes[mi];

    if mix
        .iter()
        .any(|item| core::ptr::fn_addr_eq(item.callback, callback) && item.param == param)
    {
        return false;
    }

    let mut conv = if !conversion.is_null() {
        unsafe { *conversion }
    } else {
        AudioConvertInfo {
            samples_per_sec: shared.info.samples_per_sec,
            format: shared.info.format,
            speakers: shared.info.speakers,
            allow_clipping: false,
        }
    };
    if conv.format == AudioFormat::Unknown {
        conv.format = shared.info.format;
    }
    if conv.speakers == SpeakerLayout::Unknown {
        conv.speakers = shared.info.speakers;
    }
    if conv.samples_per_sec == 0 {
        conv.samples_per_sec = shared.info.samples_per_sec;
    }

    let mut input = AudioInput {
        conversion: conv,
        resampler: core::ptr::null_mut(),
        callback,
        param,
    };
    let ok = audio_input_init(&mut input, shared);
    if ok {
        mix.push(input);
        update_active_mask(shared, mixes);
    }
    ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn audio_output_disconnect(
    audio: *mut AudioOutput,
    mix_idx: usize,
    callback: Option<AudioOutputCallbackFn>,
    param: *mut c_void,
) {
    if audio.is_null() || mix_idx >= MAX_AUDIO_MIXES {
        return;
    }
    let Some(callback) = callback else {
        return;
    };
    let audio = unsafe { &*audio };
    let shared = &audio.shared;

    let guard = shared.inputs.lock();
    let mixes = unsafe { &mut *guard.as_mut_ptr() };
    let mix = &mut mixes[mix_idx];
    if let Some(pos) = mix
        .iter()
        .position(|item| core::ptr::fn_addr_eq(item.callback, callback) && item.param == param)
    {
        mix.remove(pos);
        update_active_mask(shared, mixes);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn audio_output_open(
    audio: *mut *mut AudioOutput,
    info: *mut AudioOutputInfo,
) -> c_int {
    if audio.is_null() || info.is_null() {
        return AUDIO_OUTPUT_INVALIDPARAM;
    }
    let info_val = unsafe { *info };
    if info_val.format == AudioFormat::Unknown
        || info_val.name.is_null()
        || info_val.samples_per_sec == 0
        || info_val.speakers == SpeakerLayout::Unknown
        || info_val.input_callback.is_none()
    {
        return AUDIO_OUTPUT_INVALIDPARAM;
    }

    let planar = is_audio_planar(info_val.format);
    let channels = get_audio_channels(info_val.speakers);
    let planes = if planar { channels } else { 1 };
    let block_size =
        (if planar { 1 } else { channels }) * get_audio_bytes_per_channel(info_val.format);

    let shared = Arc::new(AudioShared {
        info: info_val,
        block_size,
        channels,
        planes,
        input_cb: info_val.input_callback.unwrap(),
        input_param: info_val.input_param,
        inputs: ReentrantCell::new(core::array::from_fn(|_| Vec::new())),
        active_mask: AtomicU32::new(0),
        stop: AtomicBool::new(false),
    });

    let thread_shared = Arc::clone(&shared);
    let Ok(thread) = std::thread::Builder::new()
        .name("obs-audio".to_string())
        .spawn(move || audio_thread_main(thread_shared))
    else {
        return AUDIO_OUTPUT_FAIL;
    };

    let out = Box::into_raw(Box::new(AudioOutput {
        shared,
        thread: Some(thread),
    }));
    unsafe { *audio = out };
    AUDIO_OUTPUT_SUCCESS
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn audio_output_close(audio: *mut AudioOutput) {
    if audio.is_null() {
        return;
    }
    let mut audio = unsafe { Box::from_raw(audio) };
    audio.shared.stop.store(true, Ordering::Release);
    if let Some(handle) = audio.thread.take() {
        let _ = handle.join();
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn audio_output_get_info(audio: *const AudioOutput) -> *const AudioOutputInfo {
    if audio.is_null() {
        return core::ptr::null();
    }
    let audio = unsafe { &*audio };
    &raw const audio.shared.info
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn audio_output_active(audio: *const AudioOutput) -> bool {
    if audio.is_null() {
        return false;
    }
    let audio = unsafe { &*audio };
    audio.shared.active_mask.load(Ordering::Acquire) != 0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn audio_output_get_block_size(audio: *const AudioOutput) -> usize {
    if audio.is_null() {
        return 0;
    }
    unsafe { &*audio }.shared.block_size
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn audio_output_get_planes(audio: *const AudioOutput) -> usize {
    if audio.is_null() {
        return 0;
    }
    unsafe { &*audio }.shared.planes
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn audio_output_get_channels(audio: *const AudioOutput) -> usize {
    if audio.is_null() {
        return 0;
    }
    unsafe { &*audio }.shared.channels
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn audio_output_get_sample_rate(audio: *const AudioOutput) -> u32 {
    if audio.is_null() {
        return 0;
    }
    unsafe { &*audio }.shared.info.samples_per_sec
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn mix_add_avx2(dst: *mut f32, src: *const f32, count: usize) {
    let mut i = 0usize;
    while i + 8 <= count {
        unsafe {
            let d = _mm256_loadu_ps(dst.add(i));
            let s = _mm256_loadu_ps(src.add(i));
            _mm256_storeu_ps(dst.add(i), _mm256_add_ps(d, s));
        }
        i += 8;
    }
    while i < count {
        unsafe {
            *dst.add(i) += *src.add(i);
        }
        i += 1;
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn mix_add_scaled_avx2_fma(dst: *mut f32, src: *const f32, count: usize, gain: f32) {
    let g = _mm256_set1_ps(gain);
    let mut i = 0usize;
    while i + 8 <= count {
        unsafe {
            let d = _mm256_loadu_ps(dst.add(i));
            let s = _mm256_loadu_ps(src.add(i));
            _mm256_storeu_ps(dst.add(i), _mm256_fmadd_ps(s, g, d));
        }
        i += 8;
    }
    while i < count {
        unsafe {
            *dst.add(i) += *src.add(i) * gain;
        }
        i += 1;
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_rust_mix_add_f32(dst: *mut f32, src: *const f32, count: usize) {
    if dst.is_null() || src.is_null() || count == 0 {
        return;
    }
    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("avx2") {
        unsafe { mix_add_avx2(dst, src, count) };
        return;
    }
    for i in 0..count {
        unsafe { *dst.add(i) += *src.add(i) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_rust_mix_add_scaled_f32(
    dst: *mut f32,
    src: *const f32,
    count: usize,
    gain: f32,
) {
    if dst.is_null() || src.is_null() || count == 0 {
        return;
    }
    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma") {
        unsafe { mix_add_scaled_avx2_fma(dst, src, count, gain) };
        return;
    }
    for i in 0..count {
        unsafe { *dst.add(i) += *src.add(i) * gain };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_rust_clamp_audio_f32(data: *mut f32, count: usize) {
    if data.is_null() || count == 0 {
        return;
    }
    let slice = unsafe { core::slice::from_raw_parts_mut(data, count) };
    clamp_floats_in_place(slice);
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::AtomicUsize;

    unsafe extern "C" fn test_input_cb(
        _param: *mut c_void,
        _start_ts: u64,
        end_ts: u64,
        new_ts: *mut u64,
        _active_mixers: u32,
        mixes: *mut AudioOutputData,
    ) -> bool {
        unsafe {
            *new_ts = end_ts;
            let mix0 = &mut *mixes;
            if !mix0.data[0].is_null() {
                *mix0.data[0] = 2.5;
            }
        }
        true
    }

    unsafe extern "C" fn test_output_cb(
        param: *mut c_void,
        _mix_idx: usize,
        data: *mut AudioData,
    ) {
        let seen = unsafe { &*(param.cast::<AtomicUsize>()) };
        let sample0 = unsafe { *((*data).data[0].cast::<f32>()) };
        if (sample0 - 1.0).abs() < 1e-6 {
            seen.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn simd_clamp_handles_nans_and_bounds() {
        let mut samples = [
            -2.5f32,
            -1.0,
            -0.5,
            0.0,
            0.75,
            1.0,
            3.25,
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            0.125,
        ];
        clamp_floats_in_place(&mut samples);
        assert_eq!(
            samples,
            [-1.0, -1.0, -0.5, 0.0, 0.75, 1.0, 1.0, 0.0, 1.0, -1.0, 0.125]
        );

        let mut dst = [1.0f32; 11];
        let src = [2.0f32; 11];
        unsafe {
            obs_rust_mix_add_f32(dst.as_mut_ptr(), src.as_ptr(), dst.len());
            assert!(dst.iter().all(|&x| (x - 3.0).abs() < 1e-6));
            obs_rust_mix_add_scaled_f32(dst.as_mut_ptr(), src.as_ptr(), dst.len(), 0.5);
            assert!(dst.iter().all(|&x| (x - 4.0).abs() < 1e-6));
        }
    }

    #[test]
    fn audio_output_lifecycle_mixes_clamps_and_closes() {
        let mut audio: *mut AudioOutput = core::ptr::null_mut();
        let mut info = AudioOutputInfo {
            name: c"test_audio".as_ptr(),
            samples_per_sec: 48000,
            format: AudioFormat::FloatPlanar,
            speakers: SpeakerLayout::Stereo,
            input_callback: Some(test_input_cb),
            input_param: core::ptr::null_mut(),
        };
        let seen = AtomicUsize::new(0);
        unsafe {
            assert_eq!(audio_output_open(&mut audio, &mut info), AUDIO_OUTPUT_SUCCESS);
            assert!(!audio.is_null());
            assert_eq!(audio_output_get_channels(audio), 2);
            assert_eq!(audio_output_get_planes(audio), 2);
            assert_eq!(audio_output_get_sample_rate(audio), 48000);
            assert!(!audio_output_active(audio));

            assert!(audio_output_connect(
                audio,
                0,
                core::ptr::null(),
                Some(test_output_cb),
                (&raw const seen as *mut AtomicUsize).cast(),
            ));
            assert!(audio_output_active(audio));

            std::thread::sleep(std::time::Duration::from_millis(60));
            assert!(seen.load(Ordering::SeqCst) > 0);

            audio_output_disconnect(
                audio,
                0,
                Some(test_output_cb),
                (&raw const seen as *mut AtomicUsize).cast(),
            );
            assert!(!audio_output_active(audio));
            audio_output_close(audio);
        }
    }
}
