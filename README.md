# NitisCut

> **Smart desktop video recorder with motion-triggered auto-cut and embedded magnetic editor**, built in Rust with Domain-Driven Design (DDD), GPU-accelerated Slint UI, and native FFmpeg hardware pipelines.

[![CI](https://github.com/luishperna/nitiscut/actions/workflows/ci.yml/badge.svg)](https://github.com/luishperna/nitiscut/actions/workflows/ci.yml)
[![Latest Release](https://img.shields.io/github/v/release/luishperna/nitiscut?include_prereleases&label=Release)](https://github.com/luishperna/nitiscut/releases/latest)
[![License: GPL-3.0-only](https://img.shields.io/badge/License-GPL--3.0--only-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-Workspace-orange.svg)](Cargo.toml)

**NitisCut** (`luishperna/nitiscut`) is designed for creative workflows such as **4K miniature painting**, crafting, and tutorials — automatically recording only when motion happens on your workbench (with configurable pre-roll & post-roll) and letting you trim, stack layers, record live voiceover, and export directly to **YouTube (16:9 4K/1080p 30/60fps)** and **Instagram Reels / TikTok / Kwai (9:16 1080x1920 30/60fps)** in standard `.mp4` with **zero proprietary formats**.

---

## Download

- **Windows (x64 Installer — bundled with FFmpeg):** [**Download Latest (`NitisCut-Windows-Setup.exe`)**](https://github.com/luishperna/nitiscut/releases/latest/download/NitisCut-Windows-Setup.exe)
- **All Releases & Checksums:** [GitHub Releases](https://github.com/luishperna/nitiscut/releases) · [Changelog](CHANGELOG.md)
- **In-App Updates:** Open **Settings → Sobre → Verificar atualizações** (verified via Ed25519 signature + SHA-256; see [SECURITY.md](SECURITY.md)).

---

## Key Features (`RF01` – `RF10`)

- **3-Mode Frameless Desktop UI (`[ Projetos ] | [ Gravar ] | [ Editar ]`):** Color-neutral pure grayscale palette (`ui/theme.slint`) calibrated so interface chrome never distorts color perception during miniature painting, with custom SVG icons (`ui/icons/`), native window controls, and high-visibility status badges (`REC`, `STANDBY`, `EXPORTED`).
- **Folder-Based Projects Hub (Zero Proprietary Formats):** Fast two-phase project scanning with thumbnails, resolution probing, real-time search, inline renaming, delete confirmation, and direct OS folder access (`takes/take_NNN.mp4`, `voiceovers/`, `exports/`).
- **On-Demand Camera Capture (Up to 4K/60fps) & Live Mic Toggle (`RF09`):** Hardware opens strictly in `[ Gravar ]` mode via `nokhwa` (Media Foundation / V4L2 / AVFoundation) + `cpal` microphone toggle before and during recording, backed by zero-copy `Arc<[u8]>` bounded fan-out and continuous multi-take recording.
- **Parallel Motion Detection (`image` + `rayon`):** Subsampled grayscale pixel-diffing with configurable sensitivity, pre-roll circular buffer, and post-roll grace window.
- **Pro Magnetic Timeline (`RF01`) & Collapsible Inspector (`RF02`):**
  - **Video Filmstrip Clips:** Each base clip renders a 5-frame horizontal video filmstrip with filename header and whole-second duration labels (`4s`, `23s`).
  - **Drag-and-Drop Reorder & Edge Trimming:** Drag any take horizontally to reorder magnetically (zero gaps) or drag its left/right edges to shrink/extend within original source bounds (`0..=source_duration_ms`).
  - **Full-Height Playhead + Quick-Split:** Continuous vertical playhead with an attached scissors button for 1-click cuts, whole-second SMPTE ruler ticks (`00:00:00:00`, `00:00:01:00`, ...), and **uninterrupted playback while scrubbing**.
  - **Per-Track Lock & Visibility Controls:** Lock (`lock`) any track to prevent edits or hide (`eye`) it from the viewport preview.
- **Interactive Overlays & Live PiP Preview (`RF05`, `RF06`, `RF07`):** Add **Text**, **Image** (native file picker), or **PiP Video** (real-time decoded secondary video stream) on upper layers stacked strictly bottom-to-top; drag overlays directly on the viewport or timeline and edit text, font size, duration, and scale in the contextual inspector.
- **Contextual & Batch Clip Editing (`RF03`, `RF04`):** Click any clip or press `Ctrl+A` (`Selecionar Todos`) to batch-edit Speed (`0.5x`–`4.0x`), Zoom/Framing (`16:9` / `9:16`), Mute/Volume, and Delete with full Undo/Redo.
- **Synchronized Live Voiceover (`RF08`, `RF10`):** `3..2..1` countdown records microphone narration directly into the dedicated bottom audio track.
- **Hybrid FFmpeg Pipeline:** Hardware-accelerated `.mp4` recording (`h264_nvenc` → `h264_qsv` → `h264_amf` → `libx264`), lossless `-c copy` fast path for pure cuts, and declarative `filter_complex` for full composition.

---

## Architecture (Cargo Workspace + DDD)

```text
nitis-cut/
├── src/                      # Composition Root (`main.rs`, `runtime.rs`)
├── ui/                       # Slint 1.x frameless UI, `theme.slint`, `views/`, `components/`, `icons/`
└── crates/
    ├── nitiscut-domain/      # Pure DDD core: Entities, VOs, ProjectWorkspace, Events, Ports (Traits)
    ├── nitiscut-capture/     # `nokhwa` video + `cpal` audio toggle + bounded fan-out
    ├── nitiscut-motion/      # Parallel `image` + `rayon` motion engine + pre/post-roll
    ├── nitiscut-media-io/    # FFmpeg HW recorder, hybrid exporter, live voiceover
    ├── nitiscut-editor/      # Application use cases, trim/reorder, overlays, batch selection, Undo/Redo
    └── nitiscut-ui/          # Slint presentation adapter, ViewModels & GPU image caches
```

See [ARCHITECTURE.md](ARCHITECTURE.md), [ROADMAP.md](ROADMAP.md), and [GEMINI.md](GEMINI.md) for ADRs, concurrency policies, and design rules.

---

## Quick Start

### Prerequisites
- **Rust** stable toolchain (`rustup`, `cargo`, `rustfmt`, `clippy`)
- **FFmpeg** available in `PATH`
- **Platform SDKs:** Visual Studio C++ Build Tools (Windows), `libv4l-dev` + `libasound2-dev` (Linux), Xcode CLT (macOS)

### Build, Test & Run
```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo run
```

---

## License

Licensed under the **GNU General Public License v3.0 (`GPL-3.0-only`)**. See [LICENSE](LICENSE) for full details.
