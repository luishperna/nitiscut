# NitisCut

> **Smart desktop video recorder with motion-triggered auto-cut and embedded magnetic editor**, built in Rust with Domain-Driven Design (DDD), GPU-accelerated Slint UI, and native FFmpeg hardware pipelines.

[![License: GPL-3.0-only](https://img.shields.io/badge/License-GPL--3.0--only-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-Workspace-orange.svg)](Cargo.toml)

**NitisCut** (`luishperna/nitis-cut`) is designed for creative workflows such as **4K miniature painting**, crafting, and tutorials — automatically recording only when motion happens on your workbench (with configurable pre-roll & post-roll) and letting you trim, stack layers, record live voiceover, and export directly to **YouTube (16:9 4K/1080p 30/60fps)** and **Instagram Reels / TikTok / Kwai (9:16 1080x1920 30/60fps)** in standard `.mp4` with **zero proprietary formats**.

---

## Key Features (`RF01` – `RF10`)

- **2-Mode Frameless Desktop UI (`[ Gravar ] | [ Editar ]`):** Color-neutral pure grayscale palette (`ui/theme.slint`) calibrated so interface chrome never distorts color perception during miniature painting, with high-visibility status badges (`REC`, `STANDBY`, `EXPORTED`).
- **Up to 4K/60fps Camera Capture & Live Mic Toggle (`RF09`):** Native capture via `nokhwa` (Media Foundation / V4L2 / AVFoundation) + `cpal` microphone toggle before and during recording, backed by zero-copy `Arc<[u8]>` bounded fan-out.
- **Parallel Motion Detection (`image` + `rayon`):** Subsampled grayscale pixel-diffing with configurable sensitivity, pre-roll circular buffer, and post-roll grace window.
- **Magnetic Timeline (`RF01`) & Collapsible Inspector (`RF02`):** Splitting, deleting, or reordering clips closes gaps automatically; 1-click collapsible right inspector maximizes viewport area.
- **Contextual & Batch Clip Editing (`RF03`, `RF04`, `RF05`):** Click any clip or press `Ctrl+A` (`Selecionar Todos`) to batch-edit Speed (`0.5x`–`4.0x`), Zoom/Framing (`16:9` / `9:16`), Mute/Volume, and Overlays (`Text`, `Image`, `PiP Video`) with full Undo/Redo.
- **Strict Bottom-to-Top Layer Stack (`RF06`, `RF07`, `RF08`):** Base video stays on the magnetic track; overlays stack cleanly above it; dedicated audio/voiceover track sits at the bottom.
- **Synchronized Live Voiceover (`RF10`):** `3..2..1` countdown records microphone narration directly into the dedicated audio track.
- **Hybrid FFmpeg Pipeline:** Hardware-accelerated `.mp4` recording (`h264_nvenc` → `h264_qsv` → `h264_amf` → `libx264`), lossless `-c copy` fast path for pure cuts, and declarative `filter_complex` for full composition.

---

## Architecture (Cargo Workspace + DDD)

```text
nitis-cut/
├── src/                      # Composition Root (`nitis-cut` binary)
├── ui/                       # Slint 1.x frameless UI & `theme.slint` tokens
└── crates/
    ├── nitiscut-domain/      # Pure DDD core: Entities, VOs, Events, Ports (Traits)
    ├── nitiscut-capture/     # `nokhwa` video + `cpal` audio toggle + bounded fan-out
    ├── nitiscut-motion/      # Parallel `image` + `rayon` motion engine + pre/post-roll
    ├── nitiscut-media-io/    # FFmpeg HW recorder, hybrid exporter, live voiceover
    ├── nitiscut-editor/      # Application use cases, batch selection, Undo/Redo
    └── nitiscut-ui/          # Slint presentation adapter & ViewModels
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
