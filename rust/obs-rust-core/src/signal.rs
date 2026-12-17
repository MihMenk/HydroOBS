//! Thread-safe, re-entrant signal handler replacing `libobs/callback/signal.c`.

use core::cell::Cell;
use core::ffi::{CStr, c_char, c_void};
use core::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::calldata::Calldata;
use crate::decl::parse_decl_str;

pub type SignalCallbackFn = unsafe extern "C" fn(*mut c_void, *mut Calldata);
pub type GlobalSignalCallbackFn = unsafe extern "C" fn(*mut c_void, *const c_char, *mut Calldata);

struct SignalCallbackEntry {
    callback: SignalCallbackFn,
    data: *mut c_void,
    keep_ref: bool,
    remove: AtomicBool,
}

// SAFETY: Synchronized by signal mutex and OBS caller contract, matching `signal.c`.
unsafe impl Send for SignalCallbackEntry {}
unsafe impl Sync for SignalCallbackEntry {}

#[derive(Default)]
struct SignalCallbacksState {
    callbacks: Vec<Arc<SignalCallbackEntry>>,
    signalling_depth: usize,
}

struct SignalEntry {
    state: Mutex<SignalCallbacksState>,
}

struct GlobalCallbackEntry {
    callback: GlobalSignalCallbackFn,
    data: *mut c_void,
    remove: AtomicBool,
}

// SAFETY: Synchronized by global_callbacks mutex and OBS caller contract.
unsafe impl Send for GlobalCallbackEntry {}
unsafe impl Sync for GlobalCallbackEntry {}

#[derive(Default)]
struct GlobalCallbacksState {
    callbacks: Vec<Arc<GlobalCallbackEntry>>,
    signalling_depth: usize,
}

pub struct SignalHandler {
    signals: Mutex<HashMap<String, Arc<SignalEntry>>>,
    global_callbacks: Mutex<GlobalCallbacksState>,
    refs: AtomicIsize,
}

std::thread_local! {
    static CURRENT_REMOVE_FLAG: Cell<Option<*const AtomicBool>> = const { Cell::new(None) };
}

fn release_ref(handler: *mut SignalHandler, count: isize) {
    if handler.is_null() || count == 0 {
        return;
    }
    // SAFETY: Caller holds a valid `SignalHandler` reference; freeing only when refs drops to 0.
    let prev = unsafe { &*handler }.refs.fetch_sub(count, Ordering::AcqRel);
    if prev - count <= 0 {
        unsafe {
            drop(Box::from_raw(handler));
        }
    }
}

/// C-ABI replacement for `signal_handler_create`.
#[unsafe(no_mangle)]
pub extern "C" fn signal_handler_create() -> *mut SignalHandler {
    Box::into_raw(Box::new(SignalHandler {
        signals: Mutex::new(HashMap::new()),
        global_callbacks: Mutex::new(GlobalCallbacksState::default()),
        refs: AtomicIsize::new(1),
    }))
}

/// C-ABI replacement for `signal_handler_destroy`.
///
/// # Safety
/// `handler` must be null or returned by `signal_handler_create`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn signal_handler_destroy(handler: *mut SignalHandler) {
    release_ref(handler, 1);
}

/// C-ABI replacement for `signal_handler_add`.
///
/// # Safety
/// `handler` must be valid and `signal_decl` a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn signal_handler_add(
    handler: *mut SignalHandler,
    signal_decl: *const c_char,
) -> bool {
    if handler.is_null() || signal_decl.is_null() {
        return false;
    }
    let Ok(decl_s) = unsafe { CStr::from_ptr(signal_decl) }.to_str() else {
        return false;
    };
    let Some(parsed) = parse_decl_str(decl_s) else {
        return false;
    };

    let mut map = unsafe { &*handler }.signals.lock().unwrap();
    if map.contains_key(&parsed.name) {
        return false;
    }
    map.insert(
        parsed.name,
        Arc::new(SignalEntry {
            state: Mutex::new(SignalCallbacksState::default()),
        }),
    );
    true
}

unsafe fn connect_internal(
    handler: *mut SignalHandler,
    signal: *const c_char,
    callback: Option<SignalCallbackFn>,
    data: *mut c_void,
    keep_ref: bool,
) {
    if handler.is_null() || signal.is_null() {
        return;
    }
    let Some(callback) = callback else {
        return;
    };
    let Ok(sig_name) = unsafe { CStr::from_ptr(signal) }.to_str() else {
        return;
    };

    let sig = {
        let map = unsafe { &*handler }.signals.lock().unwrap();
        map.get(sig_name).cloned()
    };
    let Some(sig) = sig else {
        return;
    };

    if keep_ref {
        unsafe { &*handler }.refs.fetch_add(1, Ordering::Relaxed);
    }

    let mut st = sig.state.lock().unwrap();
    let exists = st
        .callbacks
        .iter()
        .any(|c| core::ptr::fn_addr_eq(c.callback, callback) && c.data == data);
    if keep_ref || !exists {
        st.callbacks.push(Arc::new(SignalCallbackEntry {
            callback,
            data,
            keep_ref,
            remove: AtomicBool::new(false),
        }));
    }
}

/// C-ABI replacement for `signal_handler_connect`.
///
/// # Safety
/// `handler` must be valid and `signal` a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn signal_handler_connect(
    handler: *mut SignalHandler,
    signal: *const c_char,
    callback: Option<SignalCallbackFn>,
    data: *mut c_void,
) {
    unsafe { connect_internal(handler, signal, callback, data, false) };
}

/// C-ABI replacement for `signal_handler_connect_ref`.
///
/// # Safety
/// `handler` must be valid and `signal` a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn signal_handler_connect_ref(
    handler: *mut SignalHandler,
    signal: *const c_char,
    callback: Option<SignalCallbackFn>,
    data: *mut c_void,
) {
    unsafe { connect_internal(handler, signal, callback, data, true) };
}

/// C-ABI replacement for `signal_handler_disconnect`.
///
/// # Safety
/// `handler` must be valid and `signal` a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn signal_handler_disconnect(
    handler: *mut SignalHandler,
    signal: *const c_char,
    callback: Option<SignalCallbackFn>,
    data: *mut c_void,
) {
    if handler.is_null() || signal.is_null() {
        return;
    }
    let Some(callback) = callback else {
        return;
    };
    let Ok(sig_name) = unsafe { CStr::from_ptr(signal) }.to_str() else {
        return;
    };

    let sig = {
        let map = unsafe { &*handler }.signals.lock().unwrap();
        map.get(sig_name).cloned()
    };
    let Some(sig) = sig else {
        return;
    };

    let mut dec_ref = false;
    {
        let mut st = sig.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = st
            .callbacks
            .iter()
            .position(|c| {
                !c.remove.load(Ordering::Acquire)
                    && core::ptr::fn_addr_eq(c.callback, callback)
                    && c.data == data
            })
        {
            if st.signalling_depth > 0 {
                st.callbacks[pos].remove.store(true, Ordering::Release);
            } else {
                dec_ref = st.callbacks[pos].keep_ref;
                st.callbacks.remove(pos);
            }
        }
    }

    if dec_ref {
        release_ref(handler, 1);
    }
}

/// C-ABI replacement for `signal_handler_remove_current`.
#[unsafe(no_mangle)]
pub extern "C" fn signal_handler_remove_current() {
    CURRENT_REMOVE_FLAG.with(|cell| {
        if let Some(flag_ptr) = cell.get() {
            // SAFETY: `flag_ptr` points into an `Arc` kept alive on the current stack frame.
            unsafe { &*flag_ptr }.store(true, Ordering::Release);
        }
    });
}

/// C-ABI replacement for `signal_handler_signal`.
///
/// # Safety
/// `handler` must be valid and `signal` a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn signal_handler_signal(
    handler: *mut SignalHandler,
    signal: *const c_char,
    params: *mut Calldata,
) {
    if handler.is_null() || signal.is_null() {
        return;
    }
    let Ok(sig_name) = unsafe { CStr::from_ptr(signal) }.to_str() else {
        return;
    };

    // Pin `handler` for the entire duration of `signal_handler_signal` so even if a
    // user callback calls `signal_handler_destroy(handler)` (or disconnects itself via
    // `keep_ref`), `handler` cannot be freed before `global_callbacks` completes.
    unsafe { &*handler }.refs.fetch_add(1, Ordering::AcqRel);

    let sig = {
        let map = unsafe { &*handler }
            .signals
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.get(sig_name).cloned()
    };

    let mut remove_refs = 0isize;
    if let Some(sig) = sig {
        let snapshot = {
            let mut st = sig.state.lock().unwrap_or_else(|e| e.into_inner());
            st.signalling_depth += 1;
            st.callbacks.clone()
        };

        for cb in &snapshot {
            if !cb.remove.load(Ordering::Acquire) {
                let prev = CURRENT_REMOVE_FLAG.with(|c| c.replace(Some(&cb.remove)));
                unsafe {
                    (cb.callback)(cb.data, params);
                }
                CURRENT_REMOVE_FLAG.with(|c| c.set(prev));
            }
        }

        let mut st = sig.state.lock().unwrap_or_else(|e| e.into_inner());
        st.signalling_depth -= 1;
        if st.signalling_depth == 0 {
            st.callbacks.retain(|cb| {
                if cb.remove.load(Ordering::Acquire) {
                    if cb.keep_ref {
                        remove_refs += 1;
                    }
                    false
                } else {
                    true
                }
            });
        }
    }

    let global_snapshot = {
        let mut gst = unsafe { &*handler }
            .global_callbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if gst.callbacks.is_empty() {
            None
        } else {
            gst.signalling_depth += 1;
            Some(gst.callbacks.clone())
        }
    };

    if let Some(global_snapshot) = global_snapshot {
        for cb in &global_snapshot {
            if !cb.remove.load(Ordering::Acquire) {
                let prev = CURRENT_REMOVE_FLAG.with(|c| c.replace(Some(&cb.remove)));
                unsafe {
                    (cb.callback)(cb.data, signal, params);
                }
                CURRENT_REMOVE_FLAG.with(|c| c.set(prev));
            }
        }

        let mut gst = unsafe { &*handler }
            .global_callbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        gst.signalling_depth -= 1;
        if gst.signalling_depth == 0 {
            gst.callbacks.retain(|cb| !cb.remove.load(Ordering::Acquire));
        }
    }

    release_ref(handler, 1 + remove_refs);
}

/// C-ABI replacement for `signal_handler_connect_global`.
///
/// # Safety
/// `handler` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn signal_handler_connect_global(
    handler: *mut SignalHandler,
    callback: Option<GlobalSignalCallbackFn>,
    data: *mut c_void,
) {
    if handler.is_null() {
        return;
    }
    let Some(callback) = callback else {
        return;
    };

    let mut gst = unsafe { &*handler }.global_callbacks.lock().unwrap();
    let exists = gst
        .callbacks
        .iter()
        .any(|c| core::ptr::fn_addr_eq(c.callback, callback) && c.data == data);
    if !exists {
        gst.callbacks.push(Arc::new(GlobalCallbackEntry {
            callback,
            data,
            remove: AtomicBool::new(false),
        }));
    }
}

/// C-ABI replacement for `signal_handler_disconnect_global`.
///
/// # Safety
/// `handler` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn signal_handler_disconnect_global(
    handler: *mut SignalHandler,
    callback: Option<GlobalSignalCallbackFn>,
    data: *mut c_void,
) {
    if handler.is_null() {
        return;
    }
    let Some(callback) = callback else {
        return;
    };

    let mut gst = unsafe { &*handler }.global_callbacks.lock().unwrap();
    if let Some(pos) = gst
        .callbacks
        .iter()
        .position(|c| core::ptr::fn_addr_eq(c.callback, callback) && c.data == data)
    {
        if gst.signalling_depth > 0 {
            gst.callbacks[pos].remove.store(true, Ordering::Release);
        } else {
            gst.callbacks.remove(pos);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::AtomicUsize;

    unsafe extern "C" fn on_ping_once(data: *mut c_void, _cd: *mut Calldata) {
        unsafe { &*data.cast::<AtomicUsize>() }.fetch_add(1, Ordering::Relaxed);
        signal_handler_remove_current();
    }

    #[test]
    fn signal_connect_fire_and_remove_current() {
        let sh = signal_handler_create();
        let hits = AtomicUsize::new(0);
        unsafe {
            assert!(signal_handler_add(sh, c"void ping(int n)".as_ptr()));
            assert!(!signal_handler_add(sh, c"void ping(int n)".as_ptr()));

            signal_handler_connect(
                sh,
                c"ping".as_ptr(),
                Some(on_ping_once),
                (&raw const hits).cast::<c_void>().cast_mut(),
            );
            signal_handler_signal(sh, c"ping".as_ptr(), core::ptr::null_mut());
            signal_handler_signal(sh, c"ping".as_ptr(), core::ptr::null_mut());
            assert_eq!(hits.load(Ordering::Relaxed), 1);

            signal_handler_destroy(sh);
        }
    }

    unsafe extern "C" fn destroy_handler_in_cb(data: *mut c_void, _cd: *mut Calldata) {
        let sh = data.cast::<SignalHandler>();
        unsafe { signal_handler_destroy(sh) };
    }

    #[test]
    fn destroy_during_signal_does_not_uaf() {
        let sh = signal_handler_create();
        unsafe {
            assert!(signal_handler_add(sh, c"void bye()".as_ptr()));
            signal_handler_connect(
                sh,
                c"bye".as_ptr(),
                Some(destroy_handler_in_cb),
                sh.cast::<c_void>(),
            );
            signal_handler_signal(sh, c"bye".as_ptr(), core::ptr::null_mut());
        }
    }
}
