//! Core Rust replacements for `libobs` modules.
//!
//! All exported symbols preserve the exact C ABI defined in `libobs` headers
//! so existing C/C++ callers and plugins continue to work transparently.

#[global_allocator]
static GLOBAL_ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

pub mod array_serializer;
pub mod audio_io;
pub mod av1;
pub mod avc;
pub mod bitstream;
pub mod bmem;
pub mod buffered_file_serializer;
pub mod calldata;
pub mod cf_lexer;
pub mod cf_parser;
pub mod config_file;
pub mod crc32;
pub mod decl;
pub mod dstr;
pub mod file_serializer;
pub mod format_conversion;
pub mod hevc;
pub mod lexer;
pub mod math;
pub mod nal;
pub mod obs_audio_controls;
pub mod obs_data;
mod obs_ffi;
pub mod proc;
pub mod profiler;
pub mod shader_parser;
pub mod signal;
pub mod task;
pub mod text_lookup;
pub mod utf8;
pub mod video_fourcc;
pub mod video_frame;
pub mod video_io;
pub mod video_matrices;
