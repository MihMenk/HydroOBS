//! Procedure handler replacing `libobs/callback/proc.c`.

use core::ffi::{CStr, c_char, c_void};
use std::collections::HashMap;
use std::sync::Mutex;

use crate::calldata::Calldata;
use crate::decl::parse_decl_str;

pub type ProcHandlerProc = unsafe extern "C" fn(*mut c_void, *mut Calldata);

#[derive(Copy, Clone)]
struct ProcEntry {
    callback: ProcHandlerProc,
    data: *mut c_void,
}

// SAFETY: `ProcHandlerProc` and `data` are synchronized by OBS callers, matching `proc.c`.
unsafe impl Send for ProcEntry {}

pub struct ProcHandler {
    procs: Mutex<HashMap<String, ProcEntry>>,
}

/// C-ABI replacement for `proc_handler_create`.
#[unsafe(no_mangle)]
pub extern "C" fn proc_handler_create() -> *mut ProcHandler {
    Box::into_raw(Box::new(ProcHandler {
        procs: Mutex::new(HashMap::new()),
    }))
}

/// C-ABI replacement for `proc_handler_destroy`.
///
/// # Safety
/// `handler` must be null or returned by `proc_handler_create`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn proc_handler_destroy(handler: *mut ProcHandler) {
    if !handler.is_null() {
        unsafe {
            drop(Box::from_raw(handler));
        }
    }
}

/// C-ABI replacement for `proc_handler_add`.
///
/// # Safety
/// `handler` must be valid, `decl_string` a valid NUL-terminated string, and `proc` valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn proc_handler_add(
    handler: *mut ProcHandler,
    decl_string: *const c_char,
    proc: Option<ProcHandlerProc>,
    data: *mut c_void,
) {
    if handler.is_null() || decl_string.is_null() {
        return;
    }
    let Some(callback) = proc else {
        return;
    };
    let Ok(decl_s) = unsafe { CStr::from_ptr(decl_string) }.to_str() else {
        return;
    };
    let Some(parsed) = parse_decl_str(decl_s) else {
        return;
    };

    let mut map = unsafe { &*handler }
        .procs
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    map.entry(parsed.name)
        .or_insert(ProcEntry { callback, data });
}

/// C-ABI replacement for `proc_handler_call`.
///
/// # Safety
/// `handler` must be valid and `name` must be a valid NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn proc_handler_call(
    handler: *mut ProcHandler,
    name: *const c_char,
    params: *mut Calldata,
) -> bool {
    if handler.is_null() || name.is_null() {
        return false;
    }
    let Ok(name_s) = unsafe { CStr::from_ptr(name) }.to_str() else {
        return false;
    };

    let entry = {
        let map = unsafe { &*handler }
            .procs
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.get(name_s).copied()
    };

    let Some(entry) = entry else {
        return false;
    };
    unsafe {
        (entry.callback)(entry.data, params);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calldata::{calldata_get_data, calldata_set_data};
    use crate::obs_ffi::bfree;

    unsafe extern "C" fn add_one(data: *mut c_void, cd: *mut Calldata) {
        let delta = unsafe { *data.cast::<i64>() };
        let mut cur: i64 = 0;
        unsafe {
            calldata_get_data(
                cd,
                c"val".as_ptr(),
                (&raw mut cur).cast::<c_void>(),
                core::mem::size_of::<i64>(),
            );
            let out = cur + delta;
            calldata_set_data(
                cd,
                c"return".as_ptr(),
                (&raw const out).cast::<c_void>(),
                core::mem::size_of::<i64>(),
            );
        }
    }

    #[test]
    fn register_and_call_procedure() {
        let ph = proc_handler_create();
        let mut delta: i64 = 10;
        let mut cd = Calldata {
            stack: core::ptr::null_mut(),
            size: 0,
            capacity: 0,
            fixed: false,
        };
        unsafe {
            proc_handler_add(
                ph,
                c"int add_delta(int val)".as_ptr(),
                Some(add_one),
                (&raw mut delta).cast::<c_void>(),
            );
            let v: i64 = 32;
            calldata_set_data(
                &mut cd,
                c"val".as_ptr(),
                (&raw const v).cast::<c_void>(),
                core::mem::size_of::<i64>(),
            );
            assert!(proc_handler_call(ph, c"add_delta".as_ptr(), &mut cd));
            assert!(!proc_handler_call(ph, c"missing".as_ptr(), &mut cd));

            let mut ret: i64 = 0;
            assert!(calldata_get_data(
                &cd,
                c"return".as_ptr(),
                (&raw mut ret).cast::<c_void>(),
                core::mem::size_of::<i64>(),
            ));
            assert_eq!(ret, 42);

            bfree(cd.stack.cast::<c_void>());
            proc_handler_destroy(ph);
        }
    }
}
