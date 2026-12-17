//! Memory allocator bridge routing `obs_ffi` directly to `crate::bmem`.
//!
//! All buffers returned across the C ABI use `bmem` (`mimalloc`, 32-byte aligned)
//! so both C/C++ callers (`bfree()`) and Rust tests share one exact allocator.

pub(crate) use crate::bmem::{bfree, bmalloc, bmemdup, brealloc};
