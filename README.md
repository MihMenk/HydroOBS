# HydroOBS

Ultra-lite Windows build of **OBS Studio 33.0.1** (`x64`) with hot core subsystems of `libobs` ported to **Rust** (`obs-rust-core`) via zero-overhead C-ABI exports, trimmed heavy plugins, NVENC startup caching, AVX2 SIMD audio/video pipelines, and MSVC `/GL` + `/Gw` + PGO optimizations.

## Key Changes vs Stock OBS Studio

- **Rust Core (`rust/obs-rust-core`) integrated into `libobs` (`cmake/common/rust.cmake`)** — 494 exported C-ABI symbols verified by `dumpbin /EXPORTS`:
  - **Memory, Strings & Parsing:** `bmem`, `dstr`, `utf8` (Win32 `MultiByteToWideChar` / `WideCharToMultiByte`), `lexer`, `cf_lexer`, `cf_parser`, `decl`, `text_lookup`, `config_file`, `shader_parser`
  - **Data & Serialization (`obs_data`):** Pure-Rust replacement for `obs-data.c` (`jansson` + `uthash` removed from `obs-data`) with intrusive doubly-linked lists, `HashMap` lookup, atomic refcounting, and custom RFC 8259 JSON parser/serializer
  - **Media & Video/Audio I/O:** `video_io`, `audio_io` (SIMD mixing/clamping), `obs_audio_controls` (SIMD peak/RMS + faders), `format_conversion` (NV12 / I420 / UYVX), `video_frame`, `video_matrices`, `video_fourcc`, `nal` (SWAR), `avc`, `hevc`, `av1`
  - **Runtime & Math:** `signal`, `proc`, `calldata`, `task`, `profiler`, `crc32`, `bitstream`, `array_serializer`, `file_serializer`, `buffered_file_serializer`, `math`
- **NVENC Startup Cache (`plugins/obs-nvenc/nvenc-helpers.c`):**
  - Caches `obs-nvenc-test.exe` capability probes inside `nvenc_caps_cache.ini`, keyed by `nvEncodeAPI64.dll` and `obs-nvenc-test.exe` file size and `LastWriteTime` (cutting `nvenc_check` from ~180 ms to `< 1 ms` on warm starts).
- **Lean Windows Build (`cmake/windows/compilerconfig.cmake`):**
  - Whole-program link-time code generation (`/GL`, `/LTCG`), `/Gw` global data COMDAT folding, AVX2 enhancement.
  - Designed to build cleanly without Chromium/CEF (`-DENABLE_BROWSER=OFF`), WebSocket (`-DENABLE_WEBSOCKET=OFF`), WebRTC (`-DENABLE_WEBRTC=OFF`), VST (`-DENABLE_VST=OFF`), VLC (`-DENABLE_VLC=OFF`), or Scripting (`-DENABLE_SCRIPTING=OFF`).
- **Custom Branding & WIP Theme:**
  - Custom OBS-Rust gear/crab icon (`frontend/cmake/windows/*.ico`, `frontend/forms/images/obs.png`).
  - Default theme uses stock `com.obsproject.Yami.Original`; an experimental `Yami_LiquidGlass.ovt` theme is included in `frontend/data/themes/` for future UI iterations.

## Testing & Verification

Run the Rust core unit test suite (`47` tests):

```powershell
cargo test --manifest-path .\rust\Cargo.toml --all-targets
```

## License

Based on [OBS Studio](https://github.com/obsproject/obs-studio) and licensed under **GPLv2** (see [COPYING](COPYING)).
