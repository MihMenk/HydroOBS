# HydroOBS

[Русский](#русский) · [English](#english)

---

## Русский

Облегчённая сборка **OBS Studio 33.0.1** (`Windows x64`) с переписанными на **Rust** (`obs-rust-core`) горячими подсистемами `libobs`, вырезанными тяжёлыми плагинами (CEF/Chromium, WebSocket, WebRTC и др.), кэшированием проверки NVENC при старте, AVX2/SIMD-конвейерами и оптимизацией компиляции MSVC (`/GL`, `/LTCG`, `/Gw`, PGO).

### Быстрый старт (готовая portable-сборка)

1. Перейдите в раздел **[Releases](https://github.com/MihMenk/HydroOBS/releases)** и выберите нужный вариант:
   - **`HydroOBS-v1.1.0-win64-liquid-glass.zip`** — сборка со стилем **Liquid Glass** по умолчанию (тёмный обсидиан `#08090A`/`#121315`, стеклянные капсулы и нативная рамка Windows 11).
   - **`HydroOBS-v1.1.0-win64-stock.zip`** (или `v1.0.0`) — классический стоковый интерфейс OBS (переписать на Rust + оптимизации без изменения дизайна).
2. Распакуйте архив в любую удобную папку (например, `C:\HydroOBS`).
3. Запустите **`Start HydroOBS.bat`** (или `bin\64bit\obs64.exe --portable`).
   - Программа запускается в **portable-режиме** и хранит настройки рядом в папке `config/`, не затрагивая обычный OBS, если он уже установлен в системе.

### Что оптимизировано и переписано на Rust

- **Ядро `obs-rust-core` (`rust/obs-rust-core`) в составе `libobs` (`cmake/common/rust.cmake`)** — 494 экспортируемых C-ABI символа:
  - **Память, строки и парсеры:** `bmem`, `dstr`, `utf8` (`MultiByteToWideChar` / `WideCharToMultiByte`), `lexer`, `cf_lexer`, `cf_parser`, `decl`, `text_lookup`, `config_file`, `shader_parser`.
  - **Хранение данных и JSON (`obs_data`):** замена `obs-data.c` на Rust (убраны `jansson` и `uthash` внутри `obs-data`) — интрузивные двусвязные списки + `HashMap`, атомарный подсчёт ссылок, встроенный RFC 8259 JSON-парсер и сериализатор.
  - **Видео, аудио и SIMD:** `video_io`, `audio_io` (SIMD-микширование и клиппинг), `obs_audio_controls` (SIMD peak/RMS), `format_conversion` (`NV12` / `I420` / `UYVX`), `video_frame`, `video_matrices`, `video_fourcc`, `nal` (SWAR), `avc`, `hevc`, `av1`.
  - **Инфраструктура и математика:** `signal`, `proc`, `calldata`, `task`, `profiler`, `crc32`, `bitstream`, `array_serializer`, `file_serializer`, `buffered_file_serializer`, `math`.
- **Кэш запуска NVENC (`plugins/obs-nvenc/nvenc-helpers.c`):**
  - Результаты проверки `obs-nvenc-test.exe` сохраняются в `nvenc_caps_cache.ini` с привязкой к размеру и времени изменения `nvEncodeAPI64.dll` и `obs-nvenc-test.exe` (повторный старт `nvenc_check` занимает `< 1 мс` вместо ~180 мс).
- **Урезанные модули и флаги компиляции:**
  - Отключены встроенный браузер Chromium/CEF (`ENABLE_BROWSER=OFF`), WebSocket, WebRTC, VST, VLC, Scripting и лишние локали (оставлены `en-US` и `ru-RU`).
  - Включены `/GL`, `/LTCG`, `/Gw` (`cmake/windows/compilerconfig.cmake`), AVX2 и профильная оптимизация MSVC PGO.
- **Темы и брендинг:**
  - По умолчанию активна тема **Liquid Glass** (`com.obsproject.Yami.LiquidGlass`, [Yami_LiquidGlass.ovt](frontend/data/themes/Yami_LiquidGlass.ovt)) с тёмным заголовком и рамкой Windows 11 DWM + фирменной иконкой OBS-Rust.
  - Классическая тема OBS (`Default` / `com.obsproject.Yami.Original`) также доступна в настройках оформления и отдельным стоковым архивом в Releases.

### Сборка из исходников и тесты (Windows x64)

#### Требования
- Windows 10/11 (x64)
- Visual Studio 2022/2026 Build Tools (Desktop C++ + Windows SDK)
- CMake, Rust (`rustup` / `cargo` с тулчейном `x86_64-pc-windows-msvc`)
- Предсобранные зависимости OBS (`obs-deps` и `obs-deps-qt6` в `.deps/`)

#### Запуск модульных тестов Rust-ядра (`47` тестов)

```powershell
cargo test --manifest-path .\rust\Cargo.toml --all-targets
```

#### Конфигурация CMake и сборка `Release`

```powershell
cmake -S . -B build_x64 -G "Visual Studio 18 2026" -A x64 `
  -DENABLE_BROWSER=OFF `
  -DENABLE_WEBSOCKET=OFF `
  -DENABLE_WEBRTC=OFF `
  -DENABLE_VST=OFF `
  -DENABLE_VLC=OFF `
  -DENABLE_SCRIPTING=OFF `
  -DENABLE_AJA=OFF `
  -DENABLE_DECKLINK=OFF `
  -DENABLE_QSV11=OFF

cmake --build build_x64 --config Release --parallel
```

---

## English

Ultra-lite Windows (`x64`) build of **OBS Studio 33.0.1** with hot `libobs` core subsystems ported to **Rust** (`obs-rust-core`) via zero-overhead C-ABI exports, trimmed heavy plugins (CEF/Chromium, WebSocket, WebRTC, etc.), NVENC startup capability caching, AVX2/SIMD audio/video pipelines, and MSVC `/GL` + `/LTCG` + `/Gw` + PGO optimizations.

### Quick Start (Prebuilt Portable Release)

1. Go to **[Releases](https://github.com/MihMenk/HydroOBS/releases)** and pick an edition:
   - **`HydroOBS-v1.1.0-win64-liquid-glass.zip`** — features the **Liquid Glass** theme by default (obsidian `#08090A`/`#121315`, specular capsule controls, and native Windows 11 dark frame).
   - **`HydroOBS-v1.1.0-win64-stock.zip`** (or `v1.0.0`) — classic stock OBS Studio look with all Rust-core and performance optimizations.
2. Extract the archive to any folder (e.g. `C:\HydroOBS`).
3. Run **`Start HydroOBS.bat`** (or `bin\64bit\obs64.exe --portable`).
   - Runs in **portable mode**, storing configuration in a local `config/` directory alongside the binaries without modifying any existing system OBS installation.

### Key Changes & Rust Optimizations

- **Rust Core (`rust/obs-rust-core`) linked into `libobs` (`cmake/common/rust.cmake`)** — 494 exported C-ABI symbols:
  - **Memory, Strings & Parsers:** `bmem`, `dstr`, `utf8` (Win32 `MultiByteToWideChar` / `WideCharToMultiByte`), `lexer`, `cf_lexer`, `cf_parser`, `decl`, `text_lookup`, `config_file`, `shader_parser`.
  - **Data & JSON (`obs_data`):** Pure-Rust replacement for `obs-data.c` (removes `jansson` and `uthash` from `obs-data`) using intrusive doubly-linked lists + `HashMap` lookup, atomic refcounting, and a custom RFC 8259 JSON parser/serializer.
  - **Media, Video & Audio SIMD:** `video_io`, `audio_io` (SIMD mixing and clamping), `obs_audio_controls` (SIMD peak/RMS + faders), `format_conversion` (`NV12` / `I420` / `UYVX`), `video_frame`, `video_matrices`, `video_fourcc`, `nal` (SWAR), `avc`, `hevc`, `av1`.
  - **Runtime & Math:** `signal`, `proc`, `calldata`, `task`, `profiler`, `crc32`, `bitstream`, `array_serializer`, `file_serializer`, `buffered_file_serializer`, `math`.
- **NVENC Startup Cache (`plugins/obs-nvenc/nvenc-helpers.c`):**
  - Caches `obs-nvenc-test.exe` capability probe results inside `nvenc_caps_cache.ini`, keyed by `nvEncodeAPI64.dll` and `obs-nvenc-test.exe` file size and `LastWriteTime` (cutting warm `nvenc_check` time from ~180 ms down to `< 1 ms`).
- **Trimmed Modules & Compiler Flags:**
  - Disables embedded Chromium/CEF (`ENABLE_BROWSER=OFF`), WebSocket, WebRTC, VST, VLC, Scripting, and unused locale `.ini` files (keeping `en-US` and `ru-RU`).
  - Enables `/GL`, `/LTCG`, `/Gw` (`cmake/windows/compilerconfig.cmake`), AVX2, and MSVC Profile-Guided Optimization (PGO).
- **Branding & Themes:**
  - Ships with **Liquid Glass** (`com.obsproject.Yami.LiquidGlass`, [Yami_LiquidGlass.ovt](frontend/data/themes/Yami_LiquidGlass.ovt)) as the default theme paired with a Windows 11 DWM dark obsidian frame and custom OBS-Rust icon.
  - Classic stock OBS (`Default` / `com.obsproject.Yami.Original`) remains selectable under Appearance settings and as a dedicated Stock release archive.

### Building from Source & Testing (Windows x64)

#### Prerequisites
- Windows 10/11 (x64)
- Visual Studio 2022/2026 Build Tools (Desktop C++ workload + Windows SDK)
- CMake, Rust (`rustup` / `cargo` with `x86_64-pc-windows-msvc` toolchain)
- Prebuilt OBS dependencies (`obs-deps` and `obs-deps-qt6` under `.deps/`)

#### Run Rust Core Unit Tests (`47` tests)

```powershell
cargo test --manifest-path .\rust\Cargo.toml --all-targets
```

#### Configure & Build `Release`

```powershell
cmake -S . -B build_x64 -G "Visual Studio 18 2026" -A x64 `
  -DENABLE_BROWSER=OFF `
  -DENABLE_WEBSOCKET=OFF `
  -DENABLE_WEBRTC=OFF `
  -DENABLE_VST=OFF `
  -DENABLE_VLC=OFF `
  -DENABLE_SCRIPTING=OFF `
  -DENABLE_AJA=OFF `
  -DENABLE_DECKLINK=OFF `
  -DENABLE_QSV11=OFF

cmake --build build_x64 --config Release --parallel
```

---

## License

Based on [OBS Studio](https://github.com/obsproject/obs-studio) and licensed under **GPLv2** (see [COPYING](COPYING)).
