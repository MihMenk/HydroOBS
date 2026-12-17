//! Background task queue replacing `libobs/util/task.c`.
//!
//! Replaces C `pthread_mutex` + `os_sem` + `os_event` + heap `deque` with native
//! Rust `Mutex`/`Condvar` + `VecDeque` while keeping exact C ABI and wait/stop ordering.

use core::cell::Cell;
#[cfg(not(test))]
use core::ffi::c_char;
use core::ffi::c_void;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

pub type OsTaskFn = unsafe extern "C" fn(param: *mut c_void);

static THREAD_ID_COUNTER: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static CURRENT_QUEUE_ID: Cell<u64> = const { Cell::new(0) };
}

#[cfg(not(test))]
unsafe extern "C" {
    fn os_set_thread_name(name: *const c_char);
}

#[derive(Copy, Clone)]
struct SendPtr(*mut c_void);
unsafe impl Send for SendPtr {}

enum TaskEntry {
    Run { task: OsTaskFn, param: SendPtr },
    Wait(Arc<(Mutex<bool>, Condvar)>),
    Stop,
}

struct QueueState {
    tasks: VecDeque<TaskEntry>,
    waiting: bool,
    tasks_processed: bool,
    stopped: bool,
}

struct QueueInner {
    id: u64,
    lock: Mutex<QueueState>,
    cv: Condvar,
}

/// Opaque C handle `os_task_queue_t`.
pub struct OsTaskQueue {
    inner: Arc<QueueInner>,
    thread: Option<JoinHandle<()>>,
}

fn worker_loop(inner: Arc<QueueInner>) {
    CURRENT_QUEUE_ID.with(|cell| cell.set(inner.id));
    #[cfg(not(test))]
    unsafe {
        os_set_thread_name(c"tiny_tubular_task_thread".as_ptr());
    }

    loop {
        let entry = {
            let mut guard = inner.lock.lock().unwrap_or_else(|e| e.into_inner());
            while guard.tasks.is_empty() && !guard.stopped {
                guard = inner.cv.wait(guard).unwrap_or_else(|e| e.into_inner());
            }
            if guard.stopped && guard.tasks.is_empty() {
                break;
            }

            let mut item = guard.tasks.pop_front().unwrap();
            // Match upstream `task.c`: defer Wait/Stop sentinels while real tasks remain queued.
            if !guard.tasks.is_empty() && matches!(item, TaskEntry::Wait(_)) {
                guard.tasks.push_back(item);
                item = guard.tasks.pop_front().unwrap();
            }
            if !guard.tasks.is_empty() && matches!(item, TaskEntry::Stop) {
                guard.tasks.push_back(item);
                item = guard.tasks.pop_front().unwrap();
            }

            if guard.waiting {
                if matches!(item, TaskEntry::Wait(_)) {
                    guard.waiting = false;
                } else if matches!(item, TaskEntry::Run { .. }) {
                    guard.tasks_processed = true;
                }
            }

            item
        };

        match entry {
            TaskEntry::Run { task, param } => unsafe {
                task(param.0);
            },
            TaskEntry::Wait(done) => {
                let (lock, cv) = &*done;
                let mut signaled = lock.lock().unwrap_or_else(|e| e.into_inner());
                *signaled = true;
                cv.notify_all();
            }
            TaskEntry::Stop => {
                let mut guard = inner.lock.lock().unwrap_or_else(|e| e.into_inner());
                guard.stopped = true;
                break;
            }
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn os_task_queue_create() -> *mut OsTaskQueue {
    let id = THREAD_ID_COUNTER.fetch_add(1, Ordering::Relaxed);
    let inner = Arc::new(QueueInner {
        id,
        lock: Mutex::new(QueueState {
            tasks: VecDeque::with_capacity(16),
            waiting: false,
            tasks_processed: false,
            stopped: false,
        }),
        cv: Condvar::new(),
    });

    let worker_inner = Arc::clone(&inner);
    let Ok(thread) = std::thread::Builder::new()
        .name(format!("obs-task-{id}"))
        .spawn(move || worker_loop(worker_inner))
    else {
        return core::ptr::null_mut();
    };

    Box::into_raw(Box::new(OsTaskQueue {
        inner,
        thread: Some(thread),
    }))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn os_task_queue_queue_task(
    tq: *mut OsTaskQueue,
    task: Option<OsTaskFn>,
    param: *mut c_void,
) -> bool {
    if tq.is_null() {
        return false;
    }
    let Some(task) = task else {
        return false;
    };

    let tq = unsafe { &*tq };
    let mut guard = tq.inner.lock.lock().unwrap_or_else(|e| e.into_inner());
    guard.tasks.push_back(TaskEntry::Run {
        task,
        param: SendPtr(param),
    });
    tq.inner.cv.notify_one();
    true
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn os_task_queue_destroy(tq: *mut OsTaskQueue) {
    if tq.is_null() {
        return;
    }

    let mut tq = unsafe { Box::from_raw(tq) };
    {
        let mut guard = tq.inner.lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.tasks.push_back(TaskEntry::Stop);
        tq.inner.cv.notify_one();
    }
    if let Some(handle) = tq.thread.take() {
        let _ = handle.join();
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn os_task_queue_wait(tq: *mut OsTaskQueue) -> bool {
    if tq.is_null() {
        return false;
    }
    let tq = unsafe { &*tq };

    let done = Arc::new((Mutex::new(false), Condvar::new()));
    {
        let mut guard = tq.inner.lock.lock().unwrap_or_else(|e| e.into_inner());
        guard.waiting = true;
        guard.tasks_processed = false;
        guard.tasks.push_back(TaskEntry::Wait(Arc::clone(&done)));
        tq.inner.cv.notify_one();
    }

    let (lock, cv) = &*done;
    let mut signaled = lock.lock().unwrap_or_else(|e| e.into_inner());
    while !*signaled {
        signaled = cv.wait(signaled).unwrap_or_else(|e| e.into_inner());
    }

    let guard = tq.inner.lock.lock().unwrap_or_else(|e| e.into_inner());
    guard.tasks_processed
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn os_task_queue_inside(tq: *const OsTaskQueue) -> bool {
    if tq.is_null() {
        return false;
    }
    let tq = unsafe { &*tq };
    CURRENT_QUEUE_ID.with(|cell| cell.get() == tq.inner.id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::sync::atomic::AtomicUsize;

    extern "C" fn increment_task(param: *mut c_void) {
        let counter = unsafe { &*(param.cast::<AtomicUsize>()) };
        counter.fetch_add(1, Ordering::SeqCst);
    }

    #[test]
    fn executes_tasks_waits_and_reports_inside() {
        let counter = AtomicUsize::new(0);
        unsafe {
            let tq = os_task_queue_create();
            assert!(!tq.is_null());
            assert!(!os_task_queue_inside(tq));

            for _ in 0..8 {
                assert!(os_task_queue_queue_task(
                    tq,
                    Some(increment_task),
                    (&raw const counter as *mut AtomicUsize).cast(),
                ));
            }
            assert!(os_task_queue_wait(tq));
            assert_eq!(counter.load(Ordering::SeqCst), 8);
            assert!(!os_task_queue_wait(tq));

            os_task_queue_destroy(tq);
        }
    }
}
