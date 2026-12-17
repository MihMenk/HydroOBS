//! Faders and AVX2/FMA volume meters replacing `libobs/obs-audio-controls.c`.
//!
//! Preserves exact C ABI (`obs-audio-controls.h`), attaches to OBS sources strictly through
//! public `obs.h` APIs + Rust `signal`/`calldata`, and accelerates RMS/peak metering via AVX2+FMA.

#[cfg(target_arch = "x86_64")]
use core::arch::x86_64::*;
use core::ffi::{c_char, c_int, c_void};
use std::sync::Mutex;

use crate::audio_io::{AudioData, MAX_AUDIO_CHANNELS, MAX_AV_PLANES, SpeakerLayout};
use crate::calldata::{Calldata, calldata_get_data};
use crate::signal::{SignalHandler, signal_handler_connect, signal_handler_disconnect};

const LOG_OFFSET_DB: f32 = 6.0;
const LOG_RANGE_DB: f32 = 96.0;
const LOG_OFFSET_VAL: f32 = -0.77815125038364363;
const LOG_RANGE_VAL: f32 = -2.00860017176191756;

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ObsFaderType {
    Cubic = 0,
    Iec = 1,
    Log = 2,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ObsPeakMeterType {
    SamplePeakMeter = 0,
    TruePeakMeter = 1,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct ObsAudioInfo {
    pub samples_per_sec: u32,
    pub speakers: SpeakerLayout,
}

#[repr(C)]
pub struct ObsSource {
    _private: [u8; 0],
}

pub type ObsFaderConversionFn = unsafe extern "C" fn(val: f32) -> f32;
pub type ObsFaderChangedFn = unsafe extern "C" fn(param: *mut c_void, db: f32);
pub type ObsVolmeterUpdatedFn = unsafe extern "C" fn(
    param: *mut c_void,
    magnitude: *const f32,
    peak: *const f32,
    input_peak: *const f32,
);
pub type ObsSourceAudioCaptureFn = unsafe extern "C" fn(
    param: *mut c_void,
    source: *mut ObsSource,
    audio_data: *const AudioData,
    muted: bool,
);

#[cfg(not(test))]
unsafe extern "C" {
    fn obs_get_audio_info(oai: *mut ObsAudioInfo) -> bool;
    fn obs_source_get_signal_handler(source: *const ObsSource) -> *mut c_void;
    fn obs_source_get_volume(source: *const ObsSource) -> f32;
    fn obs_source_set_volume(source: *mut ObsSource, volume: f32);
    fn obs_source_get_speaker_layout(source: *mut ObsSource) -> SpeakerLayout;
    fn obs_source_muted(source: *const ObsSource) -> bool;
    fn obs_source_add_audio_capture_callback(
        source: *mut ObsSource,
        callback: ObsSourceAudioCaptureFn,
        param: *mut c_void,
    );
    fn obs_source_remove_audio_capture_callback(
        source: *mut ObsSource,
        callback: ObsSourceAudioCaptureFn,
        param: *mut c_void,
    );
}

#[cfg(test)]
mod test_shims {
    use super::*;

    pub(super) unsafe fn obs_get_audio_info(oai: *mut ObsAudioInfo) -> bool {
        if !oai.is_null() {
            unsafe {
                *oai = ObsAudioInfo {
                    samples_per_sec: 48000,
                    speakers: SpeakerLayout::Stereo,
                };
            }
        }
        true
    }
    pub(super) unsafe fn obs_source_get_signal_handler(_: *const ObsSource) -> *mut c_void {
        core::ptr::null_mut()
    }
    pub(super) unsafe fn obs_source_get_volume(_: *const ObsSource) -> f32 {
        1.0
    }
    pub(super) unsafe fn obs_source_set_volume(_: *mut ObsSource, _: f32) {}
    pub(super) unsafe fn obs_source_get_speaker_layout(_: *mut ObsSource) -> SpeakerLayout {
        SpeakerLayout::Stereo
    }
    pub(super) unsafe fn obs_source_muted(_: *const ObsSource) -> bool {
        false
    }
    pub(super) unsafe fn obs_source_add_audio_capture_callback(
        _: *mut ObsSource,
        _: ObsSourceAudioCaptureFn,
        _: *mut c_void,
    ) {
    }
    pub(super) unsafe fn obs_source_remove_audio_capture_callback(
        _: *mut ObsSource,
        _: ObsSourceAudioCaptureFn,
        _: *mut c_void,
    ) {
    }
}

#[cfg(test)]
use test_shims::*;

#[inline(always)]
fn mul_to_db(mul: f32) -> f32 {
    if mul == 0.0 {
        f32::NEG_INFINITY
    } else {
        20.0 * mul.log10()
    }
}

#[inline(always)]
fn db_to_mul(db: f32) -> f32 {
    if db.is_finite() {
        10.0f32.powf(db / 20.0)
    } else {
        0.0
    }
}

#[inline(always)]
const fn get_audio_channels(speakers: SpeakerLayout) -> i32 {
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

unsafe extern "C" fn cubic_def_to_db(def: f32) -> f32 {
    if def == 1.0 {
        0.0
    } else if def <= 0.0 {
        f32::NEG_INFINITY
    } else {
        mul_to_db(def * def * def)
    }
}

unsafe extern "C" fn cubic_db_to_def(db: f32) -> f32 {
    if db == 0.0 {
        1.0
    } else if db == f32::NEG_INFINITY {
        0.0
    } else {
        db_to_mul(db).cbrt()
    }
}

unsafe extern "C" fn iec_def_to_db(def: f32) -> f32 {
    if def == 1.0 {
        0.0
    } else if def <= 0.0 {
        f32::NEG_INFINITY
    } else if def >= 0.75 {
        (def - 1.0) / 0.25 * 9.0
    } else if def >= 0.5 {
        (def - 0.75) / 0.25 * 11.0 - 9.0
    } else if def >= 0.3 {
        (def - 0.5) / 0.2 * 10.0 - 20.0
    } else if def >= 0.15 {
        (def - 0.3) / 0.15 * 10.0 - 30.0
    } else if def >= 0.075 {
        (def - 0.15) / 0.075 * 10.0 - 40.0
    } else if def >= 0.025 {
        (def - 0.075) / 0.05 * 10.0 - 50.0
    } else if def >= 0.001 {
        (def - 0.025) / 0.025 * 90.0 - 60.0
    } else {
        f32::NEG_INFINITY
    }
}

unsafe extern "C" fn iec_db_to_def(db: f32) -> f32 {
    if db == 0.0 {
        1.0
    } else if db == f32::NEG_INFINITY {
        0.0
    } else if db >= -9.0 {
        (db + 9.0) / 9.0 * 0.25 + 0.75
    } else if db >= -20.0 {
        (db + 20.0) / 11.0 * 0.25 + 0.5
    } else if db >= -30.0 {
        (db + 30.0) / 10.0 * 0.2 + 0.3
    } else if db >= -40.0 {
        (db + 40.0) / 10.0 * 0.15 + 0.15
    } else if db >= -50.0 {
        (db + 50.0) / 10.0 * 0.075 + 0.075
    } else if db >= -60.0 {
        (db + 60.0) / 10.0 * 0.05 + 0.025
    } else if db >= -114.0 {
        (db + 150.0) / 90.0 * 0.025
    } else {
        0.0
    }
}

unsafe extern "C" fn log_def_to_db(def: f32) -> f32 {
    if def >= 1.0 {
        0.0
    } else if def <= 0.0 {
        f32::NEG_INFINITY
    } else {
        -(LOG_RANGE_DB + LOG_OFFSET_DB)
            * ((LOG_RANGE_DB + LOG_OFFSET_DB) / LOG_OFFSET_DB).powf(-def)
            + LOG_OFFSET_DB
    }
}

unsafe extern "C" fn log_db_to_def(db: f32) -> f32 {
    if db >= 0.0 {
        1.0
    } else if db <= -96.0 {
        0.0
    } else {
        (-(-db + LOG_OFFSET_DB).log10() - LOG_RANGE_VAL) / (LOG_OFFSET_VAL - LOG_RANGE_VAL)
    }
}

#[derive(Copy, Clone)]
struct FaderCb {
    callback: ObsFaderChangedFn,
    param: *mut c_void,
}

struct FaderState {
    source: *mut ObsSource,
    cur_db: f32,
    ignore_next_signal: bool,
}

pub struct ObsFader {
    state: Mutex<FaderState>,
    callbacks: Mutex<Vec<FaderCb>>,
    def_to_db: ObsFaderConversionFn,
    db_to_def: ObsFaderConversionFn,
    max_db: f32,
    min_db: f32,
}

#[derive(Copy, Clone)]
struct MeterCb {
    callback: ObsVolmeterUpdatedFn,
    param: *mut c_void,
}

struct VolmeterState {
    source: *mut ObsSource,
    cur_db: f32,
    peak_meter_type: ObsPeakMeterType,
    prev_samples: [[f32; 4]; MAX_AUDIO_CHANNELS],
    magnitude: [f32; MAX_AUDIO_CHANNELS],
    peak: [f32; MAX_AUDIO_CHANNELS],
}

pub struct ObsVolmeter {
    state: Mutex<VolmeterState>,
    callbacks: Mutex<Vec<MeterCb>>,
}

fn calldata_read_float(cd: *const Calldata, name: *const c_char) -> f32 {
    let mut val = 0.0f64;
    unsafe {
        calldata_get_data(
            cd,
            name,
            (&raw mut val).cast::<c_void>(),
            core::mem::size_of::<f64>(),
        );
    }
    val as f32
}

fn signal_volume_changed(fader: &ObsFader, db: f32) {
    let cbs: Vec<FaderCb> = {
        let guard = fader.callbacks.lock().unwrap_or_else(|e| e.into_inner());
        guard.iter().rev().copied().collect()
    };
    for cb in cbs {
        unsafe { (cb.callback)(cb.param, db) };
    }
}

fn signal_levels_updated(
    volmeter: &ObsVolmeter,
    magnitude: &[f32; MAX_AUDIO_CHANNELS],
    peak: &[f32; MAX_AUDIO_CHANNELS],
    input_peak: &[f32; MAX_AUDIO_CHANNELS],
) {
    let cbs: Vec<MeterCb> = {
        let guard = volmeter.callbacks.lock().unwrap_or_else(|e| e.into_inner());
        guard.iter().rev().copied().collect()
    };
    for cb in cbs {
        unsafe { (cb.callback)(cb.param, magnitude.as_ptr(), peak.as_ptr(), input_peak.as_ptr()) };
    }
}

unsafe extern "C" fn fader_source_volume_changed(vptr: *mut c_void, calldata: *mut Calldata) {
    if vptr.is_null() {
        return;
    }
    let fader = unsafe { &*(vptr.cast::<ObsFader>()) };
    let db = {
        let mut st = fader.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.ignore_next_signal {
            st.ignore_next_signal = false;
            return;
        }
        let mul = calldata_read_float(calldata, c"volume".as_ptr());
        let db = mul_to_db(mul);
        st.cur_db = db;
        db
    };
    signal_volume_changed(fader, db);
}

unsafe extern "C" fn volmeter_source_volume_changed(vptr: *mut c_void, calldata: *mut Calldata) {
    if vptr.is_null() {
        return;
    }
    let volmeter = unsafe { &*(vptr.cast::<ObsVolmeter>()) };
    let mul = calldata_read_float(calldata, c"volume".as_ptr());
    let mut st = volmeter.state.lock().unwrap_or_else(|e| e.into_inner());
    st.cur_db = mul_to_db(mul);
}

unsafe extern "C" fn fader_source_destroyed(vptr: *mut c_void, _calldata: *mut Calldata) {
    unsafe { obs_fader_detach_source(vptr.cast::<ObsFader>()) };
}

unsafe extern "C" fn volmeter_source_destroyed(vptr: *mut c_void, _calldata: *mut Calldata) {
    unsafe { obs_volmeter_detach_source(vptr.cast::<ObsVolmeter>()) };
}

fn get_nr_channels_from_audio_data(data: &AudioData) -> usize {
    let mut nr = 0usize;
    for ptr in &data.data[..MAX_AV_PLANES] {
        if !ptr.is_null() {
            nr += 1;
        }
    }
    nr.min(MAX_AUDIO_CHANNELS)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn get_sample_peak_avx2(previous: [f32; 4], samples: &[f32]) -> f32 {
    let abs_mask = _mm256_castsi256_ps(_mm256_set1_epi32(0x7FFF_FFFFu32 as i32));
    let mut peak = _mm256_setzero_ps();
    for &p in &previous {
        peak = _mm256_max_ps(peak, _mm256_set1_ps(p.abs()));
    }
    let mut i = 0usize;
    let ptr = samples.as_ptr();
    while i + 8 <= samples.len() {
        let v = unsafe { _mm256_loadu_ps(ptr.add(i)) };
        peak = _mm256_max_ps(peak, _mm256_and_ps(v, abs_mask));
        i += 8;
    }
    let mut lanes = [0.0f32; 8];
    unsafe { _mm256_storeu_ps(lanes.as_mut_ptr(), peak) };
    let mut max_val = lanes[0]
        .max(lanes[1])
        .max(lanes[2])
        .max(lanes[3])
        .max(lanes[4])
        .max(lanes[5])
        .max(lanes[6])
        .max(lanes[7]);
    for &s in &samples[i..] {
        max_val = max_val.max(s.abs());
    }
    max_val
}

fn get_sample_peak(previous: [f32; 4], samples: &[f32]) -> f32 {
    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("avx2") {
        return unsafe { get_sample_peak_avx2(previous, samples) };
    }
    let mut max_val = 0.0f32;
    for &p in &previous {
        max_val = max_val.max(p.abs());
    }
    for &s in samples {
        max_val = max_val.max(s.abs());
    }
    max_val
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn get_true_peak_sse2(previous: [f32; 4], samples: &[f32]) -> f32 {
    let m3 = _mm_set_ps(-0.155915, 0.935489, 0.233872, -0.103943);
    let m1 = _mm_set_ps(-0.216236, 0.756827, 0.504551, -0.189207);
    let p1 = _mm_set_ps(-0.189207, 0.504551, 0.756827, -0.216236);
    let p3 = _mm_set_ps(-0.103943, 0.233872, 0.935489, -0.155915);
    let sign_mask = _mm_set1_ps(-0.0f32);

    let mut work = unsafe { _mm_loadu_ps(previous.as_ptr()) };
    let mut peak = _mm_andnot_ps(sign_mask, work);

    let shift_right_2ps = |msb: &mut __m128, lsb: &mut __m128| {
        let tmp = _mm_shuffle_ps::<0b00_00_11_11>(*lsb, *msb);
        *lsb = _mm_shuffle_ps::<0b10_01_10_01>(*lsb, tmp);
        *msb = _mm_shuffle_ps::<0b11_11_10_01>(*msb, *msb);
    };

    let vec_mat_cross = |v: __m128| -> __m128 {
        let mut out = _mm_mul_ps(v, m3);
        let mut mul1 = _mm_mul_ps(v, m1);
        let mut mul2 = _mm_mul_ps(v, p1);
        let mut mul3 = _mm_mul_ps(v, p3);
        _MM_TRANSPOSE4_PS(&mut out, &mut mul1, &mut mul2, &mut mul3);
        _mm_add_ps(_mm_add_ps(out, mul1), _mm_add_ps(mul2, mul3))
    };

    let mut i = 0usize;
    let ptr = samples.as_ptr();
    while i + 3 < samples.len() {
        let mut new_work = unsafe { _mm_loadu_ps(ptr.add(i)) };
        peak = _mm_max_ps(peak, _mm_andnot_ps(sign_mask, new_work));

        for _ in 0..3 {
            shift_right_2ps(&mut new_work, &mut work);
            let intrp = vec_mat_cross(work);
            peak = _mm_max_ps(peak, _mm_andnot_ps(sign_mask, intrp));
        }
        i += 4;
    }

    let mut lanes = [0.0f32; 4];
    unsafe { _mm_storeu_ps(lanes.as_mut_ptr(), peak) };
    lanes[0].max(lanes[1]).max(lanes[2]).max(lanes[3])
}

fn get_true_peak(previous: [f32; 4], samples: &[f32]) -> f32 {
    #[cfg(target_arch = "x86_64")]
    {
        return unsafe { get_true_peak_sse2(previous, samples) };
    }
    #[allow(unreachable_code)]
    get_sample_peak(previous, samples)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2,fma")]
unsafe fn rms_magnitude_avx2_fma(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let mut acc = _mm256_setzero_ps();
    let mut i = 0usize;
    let ptr = samples.as_ptr();
    while i + 8 <= samples.len() {
        let v = unsafe { _mm256_loadu_ps(ptr.add(i)) };
        acc = _mm256_fmadd_ps(v, v, acc);
        i += 8;
    }
    let mut lanes = [0.0f32; 8];
    unsafe { _mm256_storeu_ps(lanes.as_mut_ptr(), acc) };
    let mut sum = lanes.iter().sum::<f32>();
    for &s in &samples[i..] {
        sum += s * s;
    }
    (sum / (samples.len() as f32)).sqrt()
}

fn rms_magnitude(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    #[cfg(target_arch = "x86_64")]
    if is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma") {
        return unsafe { rms_magnitude_avx2_fma(samples) };
    }
    let sum: f32 = samples.iter().map(|&s| s * s).sum();
    (sum / (samples.len() as f32)).sqrt()
}

fn volmeter_process_peak_last_samples(st: &mut VolmeterState, channel_nr: usize, samples: &[f32]) {
    let n = samples.len();
    let prev = &mut st.prev_samples[channel_nr];
    match n {
        0 => {}
        1 => {
            prev[0] = prev[1];
            prev[1] = prev[2];
            prev[2] = prev[3];
            prev[3] = samples[0];
        }
        2 => {
            prev[0] = prev[2];
            prev[1] = prev[3];
            prev[2] = samples[0];
            prev[3] = samples[1];
        }
        3 => {
            prev[0] = prev[3];
            prev[1] = samples[0];
            prev[2] = samples[1];
            prev[3] = samples[2];
        }
        _ => {
            prev.copy_from_slice(&samples[n - 4..n]);
        }
    }
}

fn volmeter_process_audio_data(st: &mut VolmeterState, data: &AudioData) {
    let nr_channels = get_nr_channels_from_audio_data(data);
    let nr_samples = data.frames as usize;

    let mut channel_nr = 0usize;
    for plane_nr in 0..MAX_AV_PLANES {
        if channel_nr >= nr_channels {
            break;
        }
        let ptr = data.data[plane_nr];
        if ptr.is_null() {
            continue;
        }
        let samples = unsafe { core::slice::from_raw_parts(ptr.cast::<f32>(), nr_samples) };

        let peak = match st.peak_meter_type {
            ObsPeakMeterType::TruePeakMeter => get_true_peak(st.prev_samples[channel_nr], samples),
            ObsPeakMeterType::SamplePeakMeter => get_sample_peak(st.prev_samples[channel_nr], samples),
        };
        volmeter_process_peak_last_samples(st, channel_nr, samples);
        st.peak[channel_nr] = peak;
        st.magnitude[channel_nr] = rms_magnitude(samples);

        channel_nr += 1;
    }

    for ch in channel_nr..MAX_AUDIO_CHANNELS {
        st.peak[ch] = 0.0;
    }
}

unsafe extern "C" fn volmeter_source_data_received(
    vptr: *mut c_void,
    source: *mut ObsSource,
    data: *const AudioData,
    muted: bool,
) {
    if vptr.is_null() || data.is_null() {
        return;
    }
    let volmeter = unsafe { &*(vptr.cast::<ObsVolmeter>()) };
    let data_ref = unsafe { &*data };

    let mut magnitude = [0.0f32; MAX_AUDIO_CHANNELS];
    let mut peak = [0.0f32; MAX_AUDIO_CHANNELS];
    let mut input_peak = [0.0f32; MAX_AUDIO_CHANNELS];

    {
        let mut st = volmeter.state.lock().unwrap_or_else(|e| e.into_inner());
        volmeter_process_audio_data(&mut st, data_ref);

        let is_source_muted = if source.is_null() {
            false
        } else {
            unsafe { obs_source_muted(source) }
        };
        let mul = if muted && !is_source_muted {
            0.0
        } else {
            db_to_mul(st.cur_db)
        };

        for ch in 0..MAX_AUDIO_CHANNELS {
            magnitude[ch] = mul_to_db(st.magnitude[ch] * mul);
            peak[ch] = mul_to_db(st.peak[ch] * mul);
            input_peak[ch] = mul_to_db(st.peak[ch]);
        }
    }

    signal_levels_updated(volmeter, &magnitude, &peak, &input_peak);
}

#[unsafe(no_mangle)]
pub extern "C" fn obs_fader_create(fader_type: ObsFaderType) -> *mut ObsFader {
    let (def_to_db, db_to_def, max_db, min_db): (ObsFaderConversionFn, ObsFaderConversionFn, f32, f32) =
        match fader_type {
            ObsFaderType::Cubic => (cubic_def_to_db, cubic_db_to_def, 0.0, f32::NEG_INFINITY),
            ObsFaderType::Iec => (iec_def_to_db, iec_db_to_def, 0.0, f32::NEG_INFINITY),
            ObsFaderType::Log => (log_def_to_db, log_db_to_def, 0.0, -96.0),
        };

    Box::into_raw(Box::new(ObsFader {
        state: Mutex::new(FaderState {
            source: core::ptr::null_mut(),
            cur_db: 0.0,
            ignore_next_signal: false,
        }),
        callbacks: Mutex::new(Vec::new()),
        def_to_db,
        db_to_def,
        max_db,
        min_db,
    }))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_fader_destroy(fader: *mut ObsFader) {
    if fader.is_null() {
        return;
    }
    unsafe { obs_fader_detach_source(fader) };
    drop(unsafe { Box::from_raw(fader) });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_fader_set_db(fader: *mut ObsFader, db: f32) -> bool {
    if fader.is_null() {
        return false;
    }
    let fader = unsafe { &*fader };
    let (clamped, src, mul) = {
        let mut st = fader.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut clamped = false;
        let mut val = db;
        if val > fader.max_db {
            val = fader.max_db;
            clamped = true;
        }
        if val < fader.min_db {
            val = f32::NEG_INFINITY;
            clamped = true;
        }
        st.cur_db = val;
        st.ignore_next_signal = true;
        (clamped, st.source, db_to_mul(val))
    };
    if !src.is_null() {
        unsafe { obs_source_set_volume(src, mul) };
    }
    !clamped
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_fader_get_db(fader: *const ObsFader) -> f32 {
    if fader.is_null() {
        return 0.0;
    }
    let fader = unsafe { &*fader };
    fader.state.lock().unwrap_or_else(|e| e.into_inner()).cur_db
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_fader_set_deflection(fader: *mut ObsFader, def: f32) -> bool {
    if fader.is_null() {
        return false;
    }
    let f = unsafe { &*fader };
    let db = unsafe { (f.def_to_db)(def) };
    unsafe { obs_fader_set_db(fader, db) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_fader_get_deflection(fader: *const ObsFader) -> f32 {
    if fader.is_null() {
        return 0.0;
    }
    let fader = unsafe { &*fader };
    let cur_db = fader.state.lock().unwrap_or_else(|e| e.into_inner()).cur_db;
    unsafe { (fader.db_to_def)(cur_db) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_fader_set_mul(fader: *mut ObsFader, mul: f32) -> bool {
    if fader.is_null() {
        return false;
    }
    unsafe { obs_fader_set_db(fader, mul_to_db(mul)) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_fader_get_mul(fader: *const ObsFader) -> f32 {
    if fader.is_null() {
        return 0.0;
    }
    let fader = unsafe { &*fader };
    let cur_db = fader.state.lock().unwrap_or_else(|e| e.into_inner()).cur_db;
    db_to_mul(cur_db)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_fader_attach_source(
    fader: *mut ObsFader,
    source: *mut ObsSource,
) -> bool {
    if fader.is_null() || source.is_null() {
        return false;
    }
    unsafe { obs_fader_detach_source(fader) };

    let sh = unsafe { obs_source_get_signal_handler(source) }.cast::<SignalHandler>();
    if !sh.is_null() {
        unsafe {
            signal_handler_connect(
                sh,
                c"volume".as_ptr(),
                Some(fader_source_volume_changed),
                fader.cast(),
            );
            signal_handler_connect(
                sh,
                c"destroy".as_ptr(),
                Some(fader_source_destroyed),
                fader.cast(),
            );
        }
    }
    let vol = unsafe { obs_source_get_volume(source) };
    let fader_ref = unsafe { &*fader };
    let mut st = fader_ref.state.lock().unwrap_or_else(|e| e.into_inner());
    st.source = source;
    st.cur_db = mul_to_db(vol);
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_fader_detach_source(fader: *mut ObsFader) {
    if fader.is_null() {
        return;
    }
    let fader_ref = unsafe { &*fader };
    let source = {
        let mut st = fader_ref.state.lock().unwrap_or_else(|e| e.into_inner());
        let s = st.source;
        st.source = core::ptr::null_mut();
        s
    };
    if source.is_null() {
        return;
    }
    let sh = unsafe { obs_source_get_signal_handler(source) }.cast::<SignalHandler>();
    if !sh.is_null() {
        unsafe {
            signal_handler_disconnect(
                sh,
                c"volume".as_ptr(),
                Some(fader_source_volume_changed),
                fader.cast(),
            );
            signal_handler_disconnect(
                sh,
                c"destroy".as_ptr(),
                Some(fader_source_destroyed),
                fader.cast(),
            );
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_fader_add_callback(
    fader: *mut ObsFader,
    callback: Option<ObsFaderChangedFn>,
    param: *mut c_void,
) {
    if fader.is_null() {
        return;
    }
    let Some(callback) = callback else {
        return;
    };
    let fader_ref = unsafe { &*fader };
    let mut cbs = fader_ref.callbacks.lock().unwrap_or_else(|e| e.into_inner());
    cbs.push(FaderCb { callback, param });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_fader_remove_callback(
    fader: *mut ObsFader,
    callback: Option<ObsFaderChangedFn>,
    param: *mut c_void,
) {
    if fader.is_null() {
        return;
    }
    let Some(callback) = callback else {
        return;
    };
    let fader_ref = unsafe { &*fader };
    let mut cbs = fader_ref.callbacks.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(pos) = cbs
        .iter()
        .position(|c| core::ptr::fn_addr_eq(c.callback, callback) && c.param == param)
    {
        cbs.remove(pos);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn obs_volmeter_create(_fader_type: ObsFaderType) -> *mut ObsVolmeter {
    Box::into_raw(Box::new(ObsVolmeter {
        state: Mutex::new(VolmeterState {
            source: core::ptr::null_mut(),
            cur_db: 0.0,
            peak_meter_type: ObsPeakMeterType::SamplePeakMeter,
            prev_samples: [[0.0; 4]; MAX_AUDIO_CHANNELS],
            magnitude: [0.0; MAX_AUDIO_CHANNELS],
            peak: [0.0; MAX_AUDIO_CHANNELS],
        }),
        callbacks: Mutex::new(Vec::new()),
    }))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_volmeter_destroy(volmeter: *mut ObsVolmeter) {
    if volmeter.is_null() {
        return;
    }
    unsafe { obs_volmeter_detach_source(volmeter) };
    drop(unsafe { Box::from_raw(volmeter) });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_volmeter_attach_source(
    volmeter: *mut ObsVolmeter,
    source: *mut ObsSource,
) -> bool {
    if volmeter.is_null() || source.is_null() {
        return false;
    }
    unsafe { obs_volmeter_detach_source(volmeter) };

    let sh = unsafe { obs_source_get_signal_handler(source) }.cast::<SignalHandler>();
    if !sh.is_null() {
        unsafe {
            signal_handler_connect(
                sh,
                c"volume".as_ptr(),
                Some(volmeter_source_volume_changed),
                volmeter.cast(),
            );
            signal_handler_connect(
                sh,
                c"destroy".as_ptr(),
                Some(volmeter_source_destroyed),
                volmeter.cast(),
            );
        }
    }
    unsafe {
        obs_source_add_audio_capture_callback(
            source,
            volmeter_source_data_received,
            volmeter.cast(),
        );
    }
    let vol = unsafe { obs_source_get_volume(source) };
    let v_ref = unsafe { &*volmeter };
    let mut st = v_ref.state.lock().unwrap_or_else(|e| e.into_inner());
    st.source = source;
    st.cur_db = mul_to_db(vol);
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_volmeter_detach_source(volmeter: *mut ObsVolmeter) {
    if volmeter.is_null() {
        return;
    }
    let v_ref = unsafe { &*volmeter };
    let source = {
        let mut st = v_ref.state.lock().unwrap_or_else(|e| e.into_inner());
        let s = st.source;
        st.source = core::ptr::null_mut();
        s
    };
    if source.is_null() {
        return;
    }
    let sh = unsafe { obs_source_get_signal_handler(source) }.cast::<SignalHandler>();
    if !sh.is_null() {
        unsafe {
            signal_handler_disconnect(
                sh,
                c"volume".as_ptr(),
                Some(volmeter_source_volume_changed),
                volmeter.cast(),
            );
            signal_handler_disconnect(
                sh,
                c"destroy".as_ptr(),
                Some(volmeter_source_destroyed),
                volmeter.cast(),
            );
        }
    }
    unsafe {
        obs_source_remove_audio_capture_callback(
            source,
            volmeter_source_data_received,
            volmeter.cast(),
        );
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_volmeter_set_peak_meter_type(
    volmeter: *mut ObsVolmeter,
    peak_meter_type: ObsPeakMeterType,
) {
    if volmeter.is_null() {
        return;
    }
    let v_ref = unsafe { &*volmeter };
    v_ref
        .state
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .peak_meter_type = peak_meter_type;
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_volmeter_get_nr_channels(volmeter: *mut ObsVolmeter) -> c_int {
    if volmeter.is_null() {
        return 0;
    }
    let v_ref = unsafe { &*volmeter };
    let source = v_ref.state.lock().unwrap_or_else(|e| e.into_inner()).source;
    let source_channels = if !source.is_null() {
        get_audio_channels(unsafe { obs_source_get_speaker_layout(source) })
    } else {
        0
    };
    let mut info = ObsAudioInfo {
        samples_per_sec: 0,
        speakers: SpeakerLayout::Unknown,
    };
    let obs_channels = if unsafe { obs_get_audio_info(&mut info) } {
        get_audio_channels(info.speakers)
    } else {
        2
    };
    source_channels.clamp(0, obs_channels)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_volmeter_add_callback(
    volmeter: *mut ObsVolmeter,
    callback: Option<ObsVolmeterUpdatedFn>,
    param: *mut c_void,
) {
    if volmeter.is_null() {
        return;
    }
    let Some(callback) = callback else {
        return;
    };
    let v_ref = unsafe { &*volmeter };
    let mut cbs = v_ref.callbacks.lock().unwrap_or_else(|e| e.into_inner());
    cbs.push(MeterCb { callback, param });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_volmeter_remove_callback(
    volmeter: *mut ObsVolmeter,
    callback: Option<ObsVolmeterUpdatedFn>,
    param: *mut c_void,
) {
    if volmeter.is_null() {
        return;
    }
    let Some(callback) = callback else {
        return;
    };
    let v_ref = unsafe { &*volmeter };
    let mut cbs = v_ref.callbacks.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(pos) = cbs
        .iter()
        .position(|c| core::ptr::fn_addr_eq(c.callback, callback) && c.param == param)
    {
        cbs.remove(pos);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn obs_mul_to_db(mul: f32) -> f32 {
    mul_to_db(mul)
}

#[unsafe(no_mangle)]
pub extern "C" fn obs_db_to_mul(db: f32) -> f32 {
    db_to_mul(db)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_fader_db_to_def(fader: *mut ObsFader) -> Option<ObsFaderConversionFn> {
    if fader.is_null() {
        return None;
    }
    Some(unsafe { &*fader }.db_to_def)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fader_db_mul_and_curves_roundtrip() {
        unsafe {
            assert_eq!(obs_mul_to_db(0.0), f32::NEG_INFINITY);
            assert!((obs_mul_to_db(1.0) - 0.0).abs() < 1e-6);
            assert!((obs_db_to_mul(-20.0) - 0.1).abs() < 1e-6);

            let f = obs_fader_create(ObsFaderType::Iec);
            assert!(!f.is_null());
            assert!(obs_fader_set_deflection(f, 0.75));
            assert!((obs_fader_get_db(f) - (-9.0)).abs() < 1e-5);
            assert!((obs_fader_get_deflection(f) - 0.75).abs() < 1e-5);
            obs_fader_destroy(f);
        }
    }

    #[test]
    fn simd_peak_and_rms_match_scalar() {
        let samples = [-0.5f32, 0.25, -0.75, 0.1, 0.2, -0.3, 0.85, -0.4, 0.6, -0.95];
        let peak = get_sample_peak([0.0; 4], &samples);
        assert!((peak - 0.95).abs() < 1e-6);

        let expected_rms = (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt();
        let actual_rms = rms_magnitude(&samples);
        assert!((actual_rms - expected_rms).abs() < 1e-6);

        let tp = get_true_peak([0.0; 4], &samples);
        assert!(tp >= 0.84);
    }
}
