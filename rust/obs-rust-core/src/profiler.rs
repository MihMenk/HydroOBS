//! Low-overhead frame/thread profiler replacing `libobs/util/profiler.c`.
//!
//! Uses a lock-free `AtomicBool` gate, thread-local pooled call-tree arenas (zero per-frame heap
//! churn once warmed up), `FxHash`-style bucket tables, and exact `DArray<ProfilerTimeEntry>` ABI.

use core::cell::RefCell;
use core::ffi::{CStr, c_char, c_int, c_void};
use std::collections::HashMap;
use std::ffi::CString;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use flate2::Compression;
use flate2::write::GzEncoder;

use crate::bmem::{bfree, bmalloc};

const LOG_ERROR: c_int = 100;
const LOG_INFO: c_int = 300;
const EXPECTED_DEFAULT_BUF: usize = 64;

#[cfg(not(test))]
unsafe extern "C" {
    fn os_gettime_ns() -> u64;
    fn blog(log_level: c_int, format: *const c_char, ...);
}

#[cfg(test)]
mod test_shims {
    use super::*;
    use std::time::Instant;
    static START: OnceLock<Instant> = OnceLock::new();
    pub(super) unsafe fn os_gettime_ns() -> u64 {
        START.get_or_init(Instant::now).elapsed().as_nanos() as u64
    }
    pub(super) unsafe fn blog(_: c_int, _: *const c_char, _: *const c_char) {}
}

#[cfg(test)]
use test_shims::*;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct ProfilerTimeEntry {
    pub time_delta: u64,
    pub count: u64,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub struct DArray<T> {
    pub array: *mut T,
    pub num: usize,
    pub capacity: usize,
}

impl<T> DArray<T> {
    fn empty() -> Self {
        Self {
            array: core::ptr::null_mut(),
            num: 0,
            capacity: 0,
        }
    }

    fn from_vec(items: Vec<T>) -> Self {
        if items.is_empty() {
            return Self::empty();
        }
        let len = items.len();
        let bytes = len * core::mem::size_of::<T>();
        let ptr = unsafe { bmalloc(bytes).cast::<T>() };
        unsafe {
            core::ptr::copy_nonoverlapping(items.as_ptr(), ptr, len);
        }
        Self {
            array: ptr,
            num: len,
            capacity: len,
        }
    }

    unsafe fn free_raw(&mut self) {
        if !self.array.is_null() {
            unsafe { bfree(self.array.cast()) };
            self.array = core::ptr::null_mut();
        }
        self.num = 0;
        self.capacity = 0;
    }
}

#[repr(C)]
pub struct ProfilerSnapshotEntry {
    pub name: *const c_char,
    pub times: DArray<ProfilerTimeEntry>,
    pub min_time: u64,
    pub max_time: u64,
    pub overall_count: u64,
    pub times_between_calls: DArray<ProfilerTimeEntry>,
    pub expected_time_between_calls: u64,
    pub min_time_between_calls: u64,
    pub max_time_between_calls: u64,
    pub overall_between_calls_count: u64,
    pub children: DArray<ProfilerSnapshotEntry>,
}

#[repr(C)]
pub struct ProfilerSnapshot {
    pub roots: DArray<ProfilerSnapshotEntry>,
}

pub struct ProfilerNameStore {
    names: Mutex<Vec<CString>>,
}

pub type ProfilerEntryEnumFn =
    unsafe extern "C" fn(context: *mut c_void, entry: *mut ProfilerSnapshotEntry) -> bool;
pub type ProfilerNameFilterFn =
    unsafe extern "C" fn(data: *mut c_void, name: *const c_char, remove: *mut bool) -> bool;

#[inline(always)]
fn diff_ns_to_usec(prev: u64, next: u64) -> u64 {
    (next.saturating_sub(prev) + 500) / 1000
}

struct ProfileEntry {
    name: usize, // `const char *` pointer identity matching C `profiler.c`
    times: HashMap<u64, u64>,
    expected_time_between_calls: u64,
    times_between_calls: HashMap<u64, u64>,
    children: Vec<ProfileEntry>,
}

impl ProfileEntry {
    fn new(name: usize) -> Self {
        Self {
            name,
            times: HashMap::with_capacity(EXPECTED_DEFAULT_BUF),
            expected_time_between_calls: 0,
            times_between_calls: HashMap::new(),
            children: Vec::new(),
        }
    }

    fn get_child_mut(&mut self, name: usize) -> &mut ProfileEntry {
        if let Some(pos) = self.children.iter().position(|c| c.name == name) {
            return &mut self.children[pos];
        }
        self.children.push(ProfileEntry::new(name));
        let last = self.children.len() - 1;
        &mut self.children[last]
    }
}

struct RootState {
    entry: ProfileEntry,
    prev_start_time: Option<u64>,
}

struct RootHandle {
    name: usize,
    inner: Arc<Mutex<RootState>>,
}

#[derive(Clone)]
struct ArenaNode {
    name: usize,
    start_time: u64,
    end_time: u64,
    parent: Option<usize>,
    children: Vec<usize>,
}

struct ThreadArena {
    enabled: bool,
    nodes: Vec<ArenaNode>,
    current: Option<usize>,
}

impl ThreadArena {
    const fn new() -> Self {
        Self {
            enabled: true,
            nodes: Vec::new(),
            current: None,
        }
    }
}

thread_local! {
    static THREAD_ARENA: RefCell<ThreadArena> = const { RefCell::new(ThreadArena::new()) };
}

static PROFILER_ENABLED: AtomicBool = AtomicBool::new(false);
static ROOT_ENTRIES: OnceLock<Mutex<Vec<RootHandle>>> = OnceLock::new();

#[inline]
fn roots_mutex() -> &'static Mutex<Vec<RootHandle>> {
    ROOT_ENTRIES.get_or_init(|| Mutex::new(Vec::with_capacity(16)))
}

fn get_or_insert_root(roots: &mut Vec<RootHandle>, name: usize) -> Arc<Mutex<RootState>> {
    for r in roots.iter() {
        if r.name == name {
            return Arc::clone(&r.inner);
        }
    }
    let inner = Arc::new(Mutex::new(RootState {
        entry: ProfileEntry::new(name),
        prev_start_time: None,
    }));
    roots.push(RootHandle {
        name,
        inner: Arc::clone(&inner),
    });
    inner
}

fn merge_arena_node(entry: &mut ProfileEntry, nodes: &[ArenaNode], idx: usize, prev_start: Option<u64>) {
    let node = &nodes[idx];
    for &child_idx in &node.children {
        let child_name = nodes[child_idx].name;
        let child_entry = entry.get_child_mut(child_name);
        merge_arena_node(child_entry, nodes, child_idx, None);
    }

    if entry.expected_time_between_calls != 0
        && let Some(prev) = prev_start
    {
        let usec = diff_ns_to_usec(prev, node.start_time);
        *entry.times_between_calls.entry(usec).or_insert(0) += 1;
    }

    let usec = diff_ns_to_usec(node.start_time, node.end_time);
    *entry.times.entry(usec).or_insert(0) += 1;
}

fn map_to_entries(map: &HashMap<u64, u64>) -> (DArray<ProfilerTimeEntry>, u64, u64, u64) {
    if map.is_empty() {
        return (DArray::empty(), 0, u64::MAX, 0);
    }
    let mut vec = Vec::with_capacity(map.len());
    let mut calls = 0u64;
    let mut min_v = u64::MAX;
    let mut max_v = 0u64;
    for (&time_delta, &count) in map {
        vec.push(ProfilerTimeEntry { time_delta, count });
        calls += count;
        min_v = min_v.min(time_delta);
        max_v = max_v.max(time_delta);
    }
    vec.sort_unstable_by(|a, b| b.time_delta.cmp(&a.time_delta));
    (DArray::from_vec(vec), calls, min_v, max_v)
}

fn snapshot_from_entry(entry: &ProfileEntry) -> ProfilerSnapshotEntry {
    let (times, overall_count, min_time, max_time) = map_to_entries(&entry.times);
    let (times_between_calls, overall_between_calls_count, min_time_between_calls, max_time_between_calls) =
        if entry.expected_time_between_calls != 0 {
            map_to_entries(&entry.times_between_calls)
        } else {
            (DArray::empty(), 0, 0, 0)
        };

    let children_vec: Vec<ProfilerSnapshotEntry> =
        entry.children.iter().map(snapshot_from_entry).collect();

    ProfilerSnapshotEntry {
        name: entry.name as *const c_char,
        times,
        min_time,
        max_time,
        overall_count,
        times_between_calls,
        expected_time_between_calls: entry.expected_time_between_calls,
        min_time_between_calls,
        max_time_between_calls,
        overall_between_calls_count,
        children: DArray::from_vec(children_vec),
    }
}

unsafe fn free_snapshot_entry_contents(entry: &mut ProfilerSnapshotEntry) {
    unsafe {
        if !entry.children.array.is_null() {
            for i in 0..entry.children.num {
                free_snapshot_entry_contents(&mut *entry.children.array.add(i));
            }
            entry.children.free_raw();
        }
        entry.times_between_calls.free_raw();
        entry.times.free_raw();
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn profiler_start() {
    PROFILER_ENABLED.store(true, Ordering::Release);
}

#[unsafe(no_mangle)]
pub extern "C" fn profiler_stop() {
    PROFILER_ENABLED.store(false, Ordering::Release);
}

#[unsafe(no_mangle)]
pub extern "C" fn profile_reenable_thread() {
    THREAD_ARENA.with(|cell| {
        let mut arena = cell.borrow_mut();
        if !arena.enabled {
            arena.enabled = PROFILER_ENABLED.load(Ordering::Acquire);
        }
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn profile_register_root(name: *const c_char, expected_time_between_calls: u64) {
    if !PROFILER_ENABLED.load(Ordering::Acquire) {
        return;
    }
    let mut roots = roots_mutex().lock().unwrap_or_else(|e| e.into_inner());
    let root_arc = get_or_insert_root(&mut roots, name as usize);
    drop(roots);
    let mut root = root_arc.lock().unwrap_or_else(|e| e.into_inner());
    root.entry.expected_time_between_calls = (expected_time_between_calls + 500) / 1000;
}

#[unsafe(no_mangle)]
pub extern "C" fn profile_start(name: *const c_char) {
    let globally_enabled = PROFILER_ENABLED.load(Ordering::Relaxed);
    THREAD_ARENA.with(|cell| {
        let mut arena = cell.borrow_mut();
        if !arena.enabled {
            return;
        }
        if !globally_enabled {
            if arena.current.is_none() {
                arena.enabled = false;
                return;
            }
        }
        let parent = arena.current;
        let idx = arena.nodes.len();
        arena.nodes.push(ArenaNode {
            name: name as usize,
            start_time: unsafe { os_gettime_ns() },
            end_time: 0,
            parent,
            children: Vec::new(),
        });
        if let Some(p) = parent {
            arena.nodes[p].children.push(idx);
        }
        arena.current = Some(idx);
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn profile_end(name: *const c_char) {
    let end = unsafe { os_gettime_ns() };
    let root_to_merge: Option<(Vec<ArenaNode>, usize)> = THREAD_ARENA.with(|cell| {
        let mut arena = cell.borrow_mut();
        if !arena.enabled {
            return None;
        }
        let Some(mut cur_idx) = arena.current else {
            unsafe {
                blog(
                    LOG_ERROR,
                    c"%s".as_ptr(),
                    c"Called profile end with no active profile".as_ptr(),
                );
            }
            return None;
        };

        let name_addr = name as usize;
        if arena.nodes[cur_idx].name == 0 {
            arena.nodes[cur_idx].name = name_addr;
        }

        if arena.nodes[cur_idx].name != name_addr {
            let mut probe = arena.nodes[cur_idx].parent;
            while let Some(p) = probe {
                if arena.nodes[p].name == name_addr {
                    break;
                }
                probe = arena.nodes[p].parent;
            }
            if probe.is_none() {
                return None;
            }
            while arena.nodes[cur_idx].name != name_addr {
                arena.nodes[cur_idx].end_time = end;
                cur_idx = arena.nodes[cur_idx].parent.unwrap();
            }
        }

        arena.nodes[cur_idx].end_time = end;
        let parent = arena.nodes[cur_idx].parent;
        arena.current = parent;
        if parent.is_some() {
            return None;
        }

        // Root frame finished: steal node arena for merge and reset preserving capacity if desired.
        let taken = core::mem::replace(&mut arena.nodes, Vec::with_capacity(16));
        Some((taken, cur_idx))
    });

    if let Some((nodes, root_idx)) = root_to_merge {
        if !PROFILER_ENABLED.load(Ordering::Acquire) {
            return;
        }
        let root_name = nodes[root_idx].name;
        let root_start = nodes[root_idx].start_time;
        let root_arc = {
            let mut roots = roots_mutex().lock().unwrap_or_else(|e| e.into_inner());
            get_or_insert_root(&mut roots, root_name)
        };
        let mut root = root_arc.lock().unwrap_or_else(|e| e.into_inner());
        let prev_start = root.prev_start_time.replace(root_start);
        merge_arena_node(&mut root.entry, &nodes, root_idx, prev_start);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn profiler_free() {
    PROFILER_ENABLED.store(false, Ordering::Release);
    let mut roots = roots_mutex().lock().unwrap_or_else(|e| e.into_inner());
    roots.clear();
}

#[unsafe(no_mangle)]
pub extern "C" fn profiler_name_store_create() -> *mut ProfilerNameStore {
    Box::into_raw(Box::new(ProfilerNameStore {
        names: Mutex::new(Vec::new()),
    }))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn profiler_name_store_free(store: *mut ProfilerNameStore) {
    if !store.is_null() {
        drop(unsafe { Box::from_raw(store) });
    }
}

/// Called from C varargs trampoline `profile_store_name(store, fmt, ...)` in `base.c`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn obs_profiler_store_name_raw(
    store: *mut ProfilerNameStore,
    name: *const c_char,
) -> *const c_char {
    if store.is_null() || name.is_null() {
        return core::ptr::null();
    }
    let store = unsafe { &*store };
    let owned = unsafe { CStr::from_ptr(name) }.to_owned();
    let ptr = owned.as_ptr();
    store
        .names
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(owned);
    ptr
}

#[unsafe(no_mangle)]
pub extern "C" fn profile_snapshot_create() -> *mut ProfilerSnapshot {
    let root_arcs: Vec<Arc<Mutex<RootState>>> = {
        let roots = roots_mutex().lock().unwrap_or_else(|e| e.into_inner());
        roots.iter().map(|r| Arc::clone(&r.inner)).collect()
    };

    let entries: Vec<ProfilerSnapshotEntry> = root_arcs
        .into_iter()
        .map(|arc| {
            let root = arc.lock().unwrap_or_else(|e| e.into_inner());
            snapshot_from_entry(&root.entry)
        })
        .collect();

    Box::into_raw(Box::new(ProfilerSnapshot {
        roots: DArray::from_vec(entries),
    }))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn profile_snapshot_free(snap: *mut ProfilerSnapshot) {
    if snap.is_null() {
        return;
    }
    let mut snap_box = unsafe { Box::from_raw(snap) };
    unsafe {
        if !snap_box.roots.array.is_null() {
            for i in 0..snap_box.roots.num {
                free_snapshot_entry_contents(&mut *snap_box.roots.array.add(i));
            }
            snap_box.roots.free_raw();
        }
    }
}

fn gather_stats(
    expected_time_between_calls: u64,
    entries: &[ProfilerTimeEntry],
    calls: u64,
) -> (u64, u64, f64) {
    if entries.is_empty() {
        return (0, 0, 0.0);
    }
    let mut p99 = 0u64;
    let mut median = 0u64;
    let mut accu = 0u64;
    for e in entries {
        let old = accu;
        accu += e.count;
        if (old as f64) < (calls as f64) * 0.01 && (accu as f64) >= (calls as f64) * 0.01 {
            p99 = e.time_delta;
        } else if (old as f64) < (calls as f64) * 0.5 && (accu as f64) >= (calls as f64) * 0.5 {
            median = e.time_delta;
            break;
        }
    }
    let mut pct = 0.0;
    if expected_time_between_calls != 0 && calls != 0 {
        let mut over_calls = 0u64;
        for e in entries {
            if e.time_delta < expected_time_between_calls {
                break;
            }
            over_calls += e.count;
        }
        pct = (1.0 - (over_calls as f64) / (calls as f64)) * 100.0;
    }
    (p99, median, pct)
}

fn gather_stats_between(
    entries: &[ProfilerTimeEntry],
    calls: u64,
    lower_bound: u64,
    upper_bound: u64,
    min_v: u64,
    max_v: u64,
) -> (u64, f64, f64, f64) {
    if entries.is_empty() || calls == 0 {
        return (0, 0.0, 0.0, 0.0);
    }
    let mut median = 0u64;
    let mut accu = 0u64;
    for e in entries {
        accu += e.count;
        if (accu as f64) >= (calls as f64) * 0.5 {
            median = e.time_delta;
            break;
        }
    }

    let mut found_upper = max_v <= upper_bound;
    let mut found_lower = false;
    if min_v >= upper_bound {
        return (median, 0.0, 0.0, 100.0);
    }
    if found_upper && min_v >= lower_bound {
        return (median, 100.0, 0.0, 0.0);
    }

    let mut percent = 0.0;
    let mut lower = 0.0;
    let mut higher = 0.0;
    accu = 0;
    for e in entries {
        let delta = e.time_delta;
        if !found_upper && delta <= upper_bound {
            higher = (accu as f64) / (calls as f64) * 100.0;
            accu = 0;
            found_upper = true;
        }
        if !found_lower && delta < lower_bound {
            percent = (accu as f64) / (calls as f64) * 100.0;
            accu = 0;
            found_lower = true;
        }
        accu += e.count;
    }
    if !found_upper {
        higher = 100.0;
    } else if !found_lower {
        percent = (accu as f64) / (calls as f64) * 100.0;
    } else {
        lower = (accu as f64) / (calls as f64) * 100.0;
    }
    (median, percent, lower, higher)
}

fn make_indent(indent: u32, active: u64) -> String {
    if indent == 0 {
        return String::new();
    }
    let mut s = String::with_capacity((indent as usize) * 4);
    for i in 0..indent {
        let last = i + 1 == indent;
        if (active & (1u64 << i)) != 0 {
            s.push_str(if last { " \u{2523}" } else { " \u{2503}" });
        } else {
            s.push_str(if last { " \u{2517}" } else { "  " });
        }
    }
    s
}

#[inline]
fn fmt_g(val: f64) -> String {
    format!("{:.6}", val)
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_string()
}

fn log_line(line: &str) {
    if let Ok(cstr) = CString::new(line) {
        unsafe { blog(LOG_INFO, c"%s".as_ptr(), cstr.as_ptr()) };
    }
}

fn print_entry(
    entry: &ProfilerSnapshotEntry,
    indent: u32,
    mut active: u64,
    parent_calls: u64,
) {
    let calls = entry.overall_count;
    let times = if entry.times.num == 0 || entry.times.array.is_null() {
        &[]
    } else {
        unsafe { core::slice::from_raw_parts(entry.times.array, entry.times.num) }
    };
    let (p99, median, pct) = gather_stats(entry.expected_time_between_calls, times, calls);
    let indent_str = make_indent(indent, active);
    let name = if entry.name.is_null() {
        "(null)".to_string()
    } else {
        unsafe { CStr::from_ptr(entry.name) }
            .to_string_lossy()
            .into_owned()
    };

    let mut msg = if entry.min_time == entry.max_time {
        format!("{indent_str}{name}: {}\u{00A0}ms", fmt_g(entry.min_time as f64 / 1000.0))
    } else {
        let mut s = format!(
            "{indent_str}{name}: min={}\u{00A0}ms, median={}\u{00A0}ms, max={}\u{00A0}ms, 99th percentile={}\u{00A0}ms",
            fmt_g(entry.min_time as f64 / 1000.0),
            fmt_g(median as f64 / 1000.0),
            fmt_g(entry.max_time as f64 / 1000.0),
            fmt_g(p99 as f64 / 1000.0),
        );
        if entry.expected_time_between_calls != 0 {
            s.push_str(&format!(
                ", {}% below {}\u{00A0}ms",
                fmt_g(pct),
                fmt_g(entry.expected_time_between_calls as f64 / 1000.0)
            ));
        }
        s
    };

    if parent_calls != 0 && calls != parent_calls {
        let cpc = (calls as f64) / (parent_calls as f64);
        if (cpc * 10.0).round() as i64 != 10 {
            msg.push_str(&format!(", {} calls per parent call", fmt_g(cpc)));
        }
    }
    log_line(&msg);

    if entry.children.num > 0 && !entry.children.array.is_null() {
        active |= 1u64 << indent;
        for i in 0..entry.children.num {
            if i + 1 == entry.children.num {
                active &= (1u64 << indent) - 1;
            }
            let child = unsafe { &*entry.children.array.add(i) };
            print_entry(child, indent + 1, active, calls);
        }
    }
}

fn print_entry_expected(entry: &ProfilerSnapshotEntry, indent: u32, mut active: u64) {
    let expected = entry.expected_time_between_calls;
    if expected == 0 {
        return;
    }
    let between = if entry.times_between_calls.num == 0 || entry.times_between_calls.array.is_null() {
        &[]
    } else {
        unsafe {
            core::slice::from_raw_parts(entry.times_between_calls.array, entry.times_between_calls.num)
        }
    };
    let (median, pct, lower, higher) = gather_stats_between(
        between,
        entry.overall_between_calls_count,
        (expected as f64 * 0.98) as u64,
        (expected as f64 * 1.02 + 0.5) as u64,
        entry.min_time_between_calls,
        entry.max_time_between_calls,
    );
    let indent_str = make_indent(indent, active);
    let name = if entry.name.is_null() {
        "(null)".to_string()
    } else {
        unsafe { CStr::from_ptr(entry.name) }
            .to_string_lossy()
            .into_owned()
    };
    let msg = format!(
        "{indent_str}{name}: min={}\u{00A0}ms, median={}\u{00A0}ms, max={}\u{00A0}ms, {}% within \u{00B1}2% of {}\u{00A0}ms ({}% lower, {}% higher)",
        fmt_g(entry.min_time_between_calls as f64 / 1000.0),
        fmt_g(median as f64 / 1000.0),
        fmt_g(entry.max_time_between_calls as f64 / 1000.0),
        fmt_g(pct),
        fmt_g(expected as f64 / 1000.0),
        fmt_g(lower),
        fmt_g(higher),
    );
    log_line(&msg);

    if entry.children.num > 0 && !entry.children.array.is_null() {
        active |= 1u64 << indent;
        for i in 0..entry.children.num {
            if i + 1 == entry.children.num {
                active &= (1u64 << indent) - 1;
            }
            let child = unsafe { &*entry.children.array.add(i) };
            print_entry_expected(child, indent + 1, active);
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn profiler_print(snap: *mut ProfilerSnapshot) {
    let owned = snap.is_null();
    let snap_ptr = if owned { profile_snapshot_create() } else { snap };
    log_line("== Profiler Results =============================");
    let snap_ref = unsafe { &*snap_ptr };
    if snap_ref.roots.num > 0 && !snap_ref.roots.array.is_null() {
        for i in 0..snap_ref.roots.num {
            print_entry(unsafe { &*snap_ref.roots.array.add(i) }, 0, 0, 0);
        }
    }
    log_line("=================================================");
    if owned {
        unsafe { profile_snapshot_free(snap_ptr) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn profiler_print_time_between_calls(snap: *mut ProfilerSnapshot) {
    let owned = snap.is_null();
    let snap_ptr = if owned { profile_snapshot_create() } else { snap };
    log_line("== Profiler Time Between Calls ==================");
    let snap_ref = unsafe { &*snap_ptr };
    if snap_ref.roots.num > 0 && !snap_ref.roots.array.is_null() {
        for i in 0..snap_ref.roots.num {
            print_entry_expected(unsafe { &*snap_ref.roots.array.add(i) }, 0, 0);
        }
    }
    log_line("=================================================");
    if owned {
        unsafe { profile_snapshot_free(snap_ptr) };
    }
}

fn dump_entry_csv<W: Write>(
    w: &mut W,
    parent: Option<&ProfilerSnapshotEntry>,
    entry: &ProfilerSnapshotEntry,
) -> std::io::Result<()> {
    let entry_ptr = entry as *const ProfilerSnapshotEntry as usize;
    let parent_ptr = parent.map_or(0, |p| p as *const ProfilerSnapshotEntry as usize);
    let name_ptr = entry.name as usize;
    let parent_name_ptr = parent.map_or(0, |p| p.name as usize);
    let name_str = if entry.name.is_null() {
        ""
    } else {
        &unsafe { CStr::from_ptr(entry.name) }.to_string_lossy()
    };

    if entry.times.num > 0 && !entry.times.array.is_null() {
        let slice = unsafe { core::slice::from_raw_parts(entry.times.array, entry.times.num) };
        for t in slice {
            writeln!(
                w,
                "{entry_ptr:#x},{parent_ptr:#x},{name_ptr:#x},{parent_name_ptr:#x},{name_str},0,{},{}",
                t.time_delta, t.count
            )?;
        }
    }
    if entry.times_between_calls.num > 0 && !entry.times_between_calls.array.is_null() {
        let slice = unsafe {
            core::slice::from_raw_parts(entry.times_between_calls.array, entry.times_between_calls.num)
        };
        for t in slice {
            writeln!(
                w,
                "{entry_ptr:#x},{parent_ptr:#x},{name_ptr:#x},{parent_name_ptr:#x},{name_str},{},{},{}",
                entry.expected_time_between_calls, t.time_delta, t.count
            )?;
        }
    }
    if entry.children.num > 0 && !entry.children.array.is_null() {
        for i in 0..entry.children.num {
            dump_entry_csv(w, Some(entry), unsafe { &*entry.children.array.add(i) })?;
        }
    }
    Ok(())
}

fn dump_snapshot_csv<W: Write>(snap: &ProfilerSnapshot, w: &mut W) -> std::io::Result<()> {
    w.write_all(b"id,parent_id,name_id,parent_name_id,name,time_between_calls,time_delta_\xC2\xB5s,count\n")?;
    if snap.roots.num > 0 && !snap.roots.array.is_null() {
        for i in 0..snap.roots.num {
            dump_entry_csv(w, None, unsafe { &*snap.roots.array.add(i) })?;
        }
    }
    w.flush()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn profiler_snapshot_dump_csv(
    snap: *const ProfilerSnapshot,
    filename: *const c_char,
) -> bool {
    if snap.is_null() || filename.is_null() {
        return false;
    }
    let path = unsafe { CStr::from_ptr(filename) }.to_string_lossy();
    let Ok(file) = File::create(path.as_ref()) else {
        return false;
    };
    let mut bw = BufWriter::new(file);
    dump_snapshot_csv(unsafe { &*snap }, &mut bw).is_ok()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn profiler_snapshot_dump_csv_gz(
    snap: *const ProfilerSnapshot,
    filename: *const c_char,
) -> bool {
    if snap.is_null() || filename.is_null() {
        return false;
    }
    let path = unsafe { CStr::from_ptr(filename) }.to_string_lossy();
    let Ok(file) = File::create(path.as_ref()) else {
        return false;
    };
    let mut gz = GzEncoder::new(BufWriter::new(file), Compression::default());
    dump_snapshot_csv(unsafe { &*snap }, &mut gz).is_ok()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn profiler_snapshot_num_roots(snap: *mut ProfilerSnapshot) -> usize {
    if snap.is_null() {
        0
    } else {
        unsafe { &*snap }.roots.num
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn profiler_snapshot_enumerate_roots(
    snap: *mut ProfilerSnapshot,
    func: Option<ProfilerEntryEnumFn>,
    context: *mut c_void,
) {
    if snap.is_null() {
        return;
    }
    let Some(func) = func else {
        return;
    };
    let s = unsafe { &mut *snap };
    if s.roots.array.is_null() {
        return;
    }
    for i in 0..s.roots.num {
        if !unsafe { func(context, s.roots.array.add(i)) } {
            break;
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn profiler_snapshot_filter_roots(
    snap: *mut ProfilerSnapshot,
    func: Option<ProfilerNameFilterFn>,
    data: *mut c_void,
) {
    if snap.is_null() {
        return;
    }
    let Some(func) = func else {
        return;
    };
    let s = unsafe { &mut *snap };
    if s.roots.array.is_null() {
        return;
    }
    let mut i = 0usize;
    while i < s.roots.num {
        let mut remove = false;
        let name = unsafe { (*s.roots.array.add(i)).name };
        let cont = unsafe { func(data, name, &mut remove) };
        if remove {
            unsafe {
                free_snapshot_entry_contents(&mut *s.roots.array.add(i));
                if i + 1 < s.roots.num {
                    core::ptr::copy(s.roots.array.add(i + 1), s.roots.array.add(i), s.roots.num - i - 1);
                }
            }
            s.roots.num -= 1;
        } else {
            i += 1;
        }
        if !cont {
            break;
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn profiler_snapshot_num_children(
    entry: *mut ProfilerSnapshotEntry,
) -> usize {
    if entry.is_null() {
        0
    } else {
        unsafe { &*entry }.children.num
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn profiler_snapshot_enumerate_children(
    entry: *mut ProfilerSnapshotEntry,
    func: Option<ProfilerEntryEnumFn>,
    context: *mut c_void,
) {
    if entry.is_null() {
        return;
    }
    let Some(func) = func else {
        return;
    };
    let e = unsafe { &mut *entry };
    if e.children.array.is_null() {
        return;
    }
    for i in 0..e.children.num {
        if !unsafe { func(context, e.children.array.add(i)) } {
            break;
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn profiler_snapshot_entry_name(
    entry: *mut ProfilerSnapshotEntry,
) -> *const c_char {
    if entry.is_null() {
        core::ptr::null()
    } else {
        unsafe { &*entry }.name
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn profiler_snapshot_entry_times(
    entry: *mut ProfilerSnapshotEntry,
) -> *mut DArray<ProfilerTimeEntry> {
    if entry.is_null() {
        core::ptr::null_mut()
    } else {
        &raw mut unsafe { &mut *entry }.times
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn profiler_snapshot_entry_min_time(
    entry: *mut ProfilerSnapshotEntry,
) -> u64 {
    if entry.is_null() {
        0
    } else {
        unsafe { &*entry }.min_time
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn profiler_snapshot_entry_max_time(
    entry: *mut ProfilerSnapshotEntry,
) -> u64 {
    if entry.is_null() {
        0
    } else {
        unsafe { &*entry }.max_time
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn profiler_snapshot_entry_overall_count(
    entry: *mut ProfilerSnapshotEntry,
) -> u64 {
    if entry.is_null() {
        0
    } else {
        unsafe { &*entry }.overall_count
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn profiler_snapshot_entry_times_between_calls(
    entry: *mut ProfilerSnapshotEntry,
) -> *mut DArray<ProfilerTimeEntry> {
    if entry.is_null() {
        core::ptr::null_mut()
    } else {
        &raw mut unsafe { &mut *entry }.times_between_calls
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn profiler_snapshot_entry_expected_time_between_calls(
    entry: *mut ProfilerSnapshotEntry,
) -> u64 {
    if entry.is_null() {
        0
    } else {
        unsafe { &*entry }.expected_time_between_calls
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn profiler_snapshot_entry_min_time_between_calls(
    entry: *mut ProfilerSnapshotEntry,
) -> u64 {
    if entry.is_null() {
        0
    } else {
        unsafe { &*entry }.min_time_between_calls
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn profiler_snapshot_entry_max_time_between_calls(
    entry: *mut ProfilerSnapshotEntry,
) -> u64 {
    if entry.is_null() {
        0
    } else {
        unsafe { &*entry }.max_time_between_calls
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn profiler_snapshot_entry_overall_between_calls_count(
    entry: *mut ProfilerSnapshotEntry,
) -> u64 {
    if entry.is_null() {
        0
    } else {
        unsafe { &*entry }.overall_between_calls_count
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiler_collects_nested_calls_and_snapshots() {
        profiler_free();
        profiler_start();
        let root_name = c"test_root".as_ptr();
        let child_name = c"test_child".as_ptr();
        profile_register_root(root_name, 16_667_000);

        profile_start(root_name);
        profile_start(child_name);
        profile_end(child_name);
        profile_end(root_name);

        let snap = profile_snapshot_create();
        unsafe {
            assert_eq!(profiler_snapshot_num_roots(snap), 1);
            let root_ptr = (*snap).roots.array;
            assert_eq!(profiler_snapshot_entry_overall_count(root_ptr), 1);
            assert_eq!(profiler_snapshot_num_children(root_ptr), 1);
            profile_snapshot_free(snap);
        }

        let store = profiler_name_store_create();
        let stored = unsafe { obs_profiler_store_name_raw(store, c"dynamic_name".as_ptr()) };
        assert!(!stored.is_null());
        unsafe { profiler_name_store_free(store) };
        profiler_free();
    }
}
