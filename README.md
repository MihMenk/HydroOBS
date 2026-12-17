# HydroOBS

Облегчённая сборка **OBS Studio 33.0.1** (`Windows x64`) с переписанными на **Rust** (`obs-rust-core`) горячими подсистемами `libobs`, вырезанными тяжёлыми плагинами (CEF/Chromium, WebSocket, WebRTC и др.), кэшированием проверки NVENC при старте, AVX2/SIMD-конвейерами и оптимизацией компиляции MSVC (`/GL`, `/Gw`, PGO).

---

## Быстрый старт (готовая сборка)

1. Перейдите в раздел **[Releases](https://github.com/MihMenk/HydroOBS/releases/tag/v1.0.0)** и скачайте **`HydroOBS-v1.0.0-win64-portable.zip`** (~38.5 МБ).
2. Распакуйте архив в любую удобную папку (например, `C:\HydroOBS`).
3. Запустите **`Start HydroOBS.bat`** (или `bin\64bit\obs64.exe --portable`).
   - Программа работает в **portable-режиме** и хранит настройки рядом в папке `config/`, не затрагивая обычный OBS, если он уже установлен в системе.

---

## Что оптимизировано и переписано на Rust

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
  - По умолчанию используется стандартная тема OBS (`com.obsproject.Yami.Original`) с фирменной иконкой OBS-Rust.
  - В `frontend/data/themes/Yami_LiquidGlass.ovt` добавлена экспериментальная заготовка темы **Liquid Glass**.

---

## Сборка из исходников и тесты (Windows x64)

### Требования
- Windows 10/11 (x64)
- Visual Studio 2022/2026 Build Tools (Desktop C++ + Windows SDK)
- CMake, Ninja/MSBuild, Rust (`rustup` / `cargo` с тулчейном `x86_64-pc-windows-msvc`)
- Предсобранные зависимости OBS (`obs-deps` и `obs-deps-qt6` в `.deps/`)

### Запуск модульных тестов Rust-ядра

```powershell
cargo test --manifest-path .\rust\Cargo.toml --all-targets
```

### Конфигурация CMake и сборка `Release`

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

## English Summary

Ultra-lite Windows (`x64`) build of **OBS Studio 33.0.1** with core `libobs` subsystems ported to **Rust** (`obs-rust-core`, 494 exported C-ABI symbols), NVENC startup capability caching, SIMD audio/video processing, trimmed plugins, and MSVC `/GL` + `/Gw` + PGO optimizations. Download the ready-to-run portable archive from [Releases](https://github.com/MihMenk/HydroOBS/releases/tag/v1.0.0) and run `Start HydroOBS.bat`.

## License

Based on [OBS Studio](https://github.com/obsproject/obs-studio) and licensed under **GPLv2** (see [COPYING](COPYING)).
