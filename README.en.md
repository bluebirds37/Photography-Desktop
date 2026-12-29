# Timelapse Assistant

A standalone timelapse post-production suite built with **Rust + GPUI**. It combines sequence analysis, keyframe grading, exposure transitions, visual deflicker, XMP sidecars and video rendering in one desktop application — no external editor or Java runtime required.

[简体中文](README.md) · **English**

![Main window](docs/assets/screenshots/overview.png)

## Features

- **Sequence import** for JPEG / PNG / TIFF / DNG / CR2 / CR3 / NEF / ARW / RAF / ORF / RW2 / SRW / PEF, with EXIF parsing and natural or capture-time ordering.
- **RAW handling**: embedded JPEG previews for fast thumbnails and analysis; supported raw files are demosaiced with pure-Rust `rawler`, with automatic fallback to the embedded preview.
- **Keyframes**: choose a target count for automatic selection, mark frames manually, navigate between keys or mark frames while editing.
- **Holy Grail wizard**: compensates exposure/brightness steps during day-to-night shoots. Offset, stretch, rotate and initial smoothing controls, plus a 352-evaluation auto-optimizer.
- **Auto transition**: interpolate creative adjustments including HSL, curves and composition between keyframes.
- **Visual deflicker**: renders graded thumbnails, measures luminance, applies LOESS smoothing and writes EV corrections. Accuracy, smoothing, multi-pass and constant modes.
- **XMP sidecars**: Adobe Camera Raw compatible `crs:*` fields plus this project's workflow markers; unrelated metadata in existing sidecars is preserved.
- **Rendering**: parallel frame rendering, 1080p/4K/vertical, 24/25/30/60 fps, H.264/H.265/ProRes. Advanced export supports CRF quality mode or target bitrate (VBR), fast/balanced/high-quality encoder presets, motion blur, sharpening and optional frame export.
- **Video components**: use the system FFmpeg directly. Windows installs it automatically when missing.
- **Dark chrome**: custom titlebar with native window controls (minimize/maximize/close).
- **Project persistence**: `.lrtassist/project.json` and thumbnail cache under `.lrtassist/thumbs`.
- **Headless CLI** (`tlcore`) for batch processing, automated tests and CI rendering.

## Quick start

Requirements:

- macOS 11+ or Windows 10/11 (64-bit)
- Stable Rust (when building from source)
- Windows can install FFmpeg automatically. Install a system build on macOS or Linux.

Download a prebuilt package or build from source:

- [Windows x64](https://github.com/bluebirds37/Photography-Desktop/releases/tag/v0.1.2) · [macOS arm64](https://github.com/bluebirds37/Photography-Desktop/releases/tag/v0.1.0)
- The macOS app is unsigned. Right-click and choose Open on first launch.

Build from source:

```bash
cargo build --release
```

Open the app, optionally with a sequence folder:

```bash
# macOS (app bundle)
open "dist/Timelapse Assistant.app" --args "/path/to/my-timelapse"

# macOS (terminal)
target/release/timelapse_assistant "/path/to/my-timelapse"

# Windows
target\release\timelapse_assistant.exe "D:\photos\my-timelapse"
```

Launch arguments: `[folder] [--tab adjust|tools|render|settings] [--frame N]`.

Run the full pipeline on a synthetic sequence:

```bash
tlcore demo ./.demo
tlcore analyze ./.demo
tlcore hg ./.demo
tlcore keyframes ./.demo
tlcore transition ./.demo
tlcore deflicker ./.demo
tlcore xmp ./.demo
tlcore render ./.demo ./out.mp4
```

## Recommended workflow

1. **Open a folder**: every frame is analyzed and thumbnailed.
2. **Mark keyframes**: enter a count in Tools and select Auto mark. The Adjust tab also supports marking frames while editing.
3. **Holy Grail wizard**: auto-optimize or apply manual parameters to flatten camera exposure steps.
4. **Grade keyframes**: set exposure, temperature, contrast and other creative parameters at the first and last keyframes.
5. **Auto transition**: interpolate all creative columns between keyframes.
6. **Visual deflicker**: render graded previews, measure luminance, apply LOESS and write EV corrections; optionally multiple passes.
7. **Render**: choose resolution, fps, codec and rate control; XMP sidecars are written automatically unless disabled.
8. **Deliver**: export MP4/MOV or use the XMP sidecars in another XMP-aware application.

## UI

- **Top bar**: open folder, save, rescan, workflow status, render and settings.
- **Left panel**: search filenames, browse thumbnails, exclude or restore images.
- **Center**: preview, luminance/exposure curves, keyframe markers, playback and frame navigation.
- **Right panel**: Adjust, Tools and Render pages; Settings opens as a modal from the top-right gear.
- **Settings**: agent API, video components and keyboard shortcuts. Press Ctrl + / for the shortcut overview.

## Documentation

Complete, screenshot-illustrated documentation in both languages:

- [English documentation](docs/en/README.md)
- [中文文档](docs/zh/README.md)
- [Documentation index](docs/README.md)

Ten pages cover installation, interface, sequences and keyframes, adjustments, tools, rendering, settings and FFmpeg, CLI and file formats, architecture and troubleshooting. Older docs are archived under [`docs/archive/`](docs/archive/README.md).

## FFmpeg components

Components live next to the executable in `components/ffmpeg/`. If the install directory is read-only, the app falls back to:

```text
%LOCALAPPDATA%\TimelapseAssistant\components      # Windows
<temp dir>/TimelapseAssistant/components           # macOS / Linux when LOCALAPPDATA is unset
```

Each version is stored in `components/ffmpeg/<version>/` with `ffmpeg` (`ffmpeg.exe` on Windows), `ffprobe` and sibling DLLs. `versions.json` tracks the selected version, installed versions and first-run state.

First launch:

1. Use the system FFmpeg directly from PATH or a common installation directory.
2. On Windows, missing FFmpeg triggers a mirror download with an official fallback.
3. Windows Settings supports downloading, installing from ZIP/TGZ, switching and uninstalling managed builds.

## CLI

```text
tlcore demo <folder>         create a synthetic test sequence
tlcore analyze <folder>      import, EXIF, thumbnails and luminance analysis
tlcore hg <folder>           apply the Holy Grail wizard with saved settings
tlcore hgopt <folder>        auto-search stretch/rotate
tlcore keyframes <folder>    mark first/middle/last keyframes (testing)
tlcore transition <folder>   transition exposure/temperature/tint between keyframes
tlcore deflicker <folder>    visual-preview deflicker
tlcore report <folder>       print flicker score and exposure range
tlcore xmp <folder>          write XMP sidecars
tlcore render <folder> [out] render and encode
tlcore ffmpeg-status         show the active component and installed versions
tlcore ffmpeg-import         import the system FFmpeg
tlcore ffmpeg-install        fast mirror install
tlcore ffmpeg-install-latest download the latest official build
tlcore ffmpeg-use <version>  switch managed version
tlcore ffmpeg-system         fall back to system FFmpeg
tlcore ffmpeg-uninstall <v>  uninstall a managed version
```

> The CLI `transition` currently interpolates exposure, temperature and tint only. **Apply auto transition** in the UI handles all ten columns. Use the UI for a complete transition; see the [CLI documentation](docs/en/08-cli-and-files.md).

## Layout

```text
src/
  main.rs                 GPUI desktop entry point
  lib.rs
  core/
    model.rs              sequence, adjustments, settings and project persistence
    analysis.rs           scanning, EXIF, preview/RAW decoding, thumbnails, visual luma
    loess.rs              tricube local linear regression (LOESS)
    deflicker.rs          visual deflicker
    holy_grail.rs         exposure curve and auto-optimizer
    transition.rs         keyframe interpolation
    xmp.rs                XMP sidecar read/write
    ffmpeg.rs             FFmpeg component install and version management
    image_pipeline.rs     exposure, white balance, tone and color
    render.rs             parallel rendering and ffmpeg encoding
  ui/
    app.rs                GPUI main window
    graph.rs              luminance/exposure graph
    icons.rs              embedded icons
  bin/tlcore.rs           headless CLI
docs/
  README.md               documentation index
  zh/  en/                Chinese and English docs
  assets/screenshots/     documentation images
  archive/                older documentation
```

## Data layout

Per sequence folder:

```text
.lrtassist/
  project.json            adjustments, keyframes, render settings, workflow state
  thumbs/                 640px thumbnail cache
  render/frames/          temporary render frames (cleaned after encoding)
  exported_frames/        frames when "keep output frames" is enabled
```

The video output path can be changed on the Render page. By default videos are written to the sequence folder with a timestamped name.

## Known limits

- The tone pipeline is a compact in-house implementation, not a full commercial color engine.
- Visual deflicker analyzes 640px thumbnails rather than full-resolution previews; local extreme adjustments can differ.
- RAW decoding depends on `rawler` camera support; unsupported compression falls back to the embedded JPEG preview.
- No external catalog sync, HDR merge, local masks, lens correction, stabilization or advanced motion blur yet.
- Target bitrate is a VBR average and may undershoot on simple footage; use CRF when an exact rate is not required.
- The fast mirror installs FFmpeg 4.1.0 on Windows. Use Settings to download a newer build when needed.

## Third-party dependencies

- [GPUI](https://github.com/zed-industries/zed) — desktop UI framework
- [image](https://github.com/image-rs/image) — image codecs
- [rawler](https://github.com/dnglab/dnglab) — RAW decoding
- [rayon](https://github.com/rayon-rs/rayon) — data parallelism
- [FFmpeg](https://ffmpeg.org/) — video encoding, installed at runtime, under its own license

Refer to each project and the versions pinned in `Cargo.lock` for exact license terms.
