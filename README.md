<div align="center">

<p>
  <strong>🇺🇸 English</strong> · <a href="./README.pt-BR.md">🇧🇷 Português (BR)</a>
</p>

<br />

<img src="./assets/logo/nitiscut-icon.svg" alt="NitisCut" width="76" height="76" />

<h1>NitisCut</h1>

<p>
  <strong>Smart desktop video recorder with motion-triggered auto-cut and magnetic editor.</strong>
</p>

<p>
  <a href="https://github.com/luishperna/nitiscut/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/luishperna/nitiscut/ci.yml?branch=main&style=flat-square&label=CI&labelColor=18181b" alt="CI Status" /></a>
  <a href="https://github.com/luishperna/nitiscut/releases/latest"><img src="https://img.shields.io/github/v/release/luishperna/nitiscut?include_prereleases&style=flat-square&label=Release&labelColor=18181b&color=38bdf8" alt="Latest Release" /></a>
  <a href="./Cargo.toml"><img src="https://img.shields.io/badge/Rust-Workspace-f97316?style=flat-square&logo=rust&logoColor=white&labelColor=18181b" alt="Rust Workspace" /></a>
  <a href="https://slint.dev"><img src="https://img.shields.io/badge/UI-Slint%201.9-2379f4?style=flat-square&labelColor=18181b" alt="Slint 1.9" /></a>
  <a href="./LICENSE"><img src="https://img.shields.io/badge/License-GPL--3.0--only-10b981?style=flat-square&labelColor=18181b" alt="License GPL-3.0-only" /></a>
</p>

<p>
  <a href="https://github.com/luishperna/nitiscut/releases/latest/download/NitisCut-Windows-Setup.exe"><strong>⬇️ Download (Windows)</strong></a> ·
  <a href="https://luishperna.github.io/nitiscut/">Website</a> ·
  <a href="https://luishperna.github.io/nitiscut/guia.html">User Guide</a> ·
  <a href="#architecture">Architecture</a> ·
  <a href="#getting-started">Quick Start</a>
</p>

<!--
  HERO MEDIA (Recommended: 1600x900 or 1280x720 16:9 screenshot/GIF, or native GitHub MP4)
  Option A — Local image or GIF (save in assets/preview.png or assets/demo.gif and uncomment):
  <br />
  <img src="./assets/preview.png" alt="NitisCut Editor Interface" width="100%" />

  Option B — Native GitHub video player:
  Drag and drop an .mp4 file into the GitHub README editor and paste the generated
  https://github.com/user-attachments/assets/... URL on its own line below.
-->

</div>

---

## Overview

**NitisCut** is a native desktop recorder and embedded video editor built in **Rust** for creative workbench workflows — such as **4K miniature painting**, crafting, and tutorials.

It automatically records only when motion happens on screen, cuts dead air with a single click, and exports standard `.mp4` videos ready for **YouTube (16:9 4K/1080p)** and **Reels / TikTok / Kwai (9:16 1080×1920)** — with **zero proprietary project formats** and hardware-accelerated GPU pipelines.

> [!TIP]
> **Ready to try it?** Download the bundled Windows x64 installer (FFmpeg included) from [**Latest Release**](https://github.com/luishperna/nitiscut/releases/latest/download/NitisCut-Windows-Setup.exe) or browse the [**User Guide**](https://luishperna.github.io/nitiscut/guia.html).

---

## Key Features

| Capability | Description |
| :--- | :--- |
| **Motion-Triggered Capture** | Captures up to **4K/60fps** (`nokhwa`) with real-time parallel motion detection (`image` + `rayon`), configurable pre-roll/post-roll buffers, and live mic toggle (`cpal`). |
| **Auto-Edit Engine** | Scans multi-take footage across parallel workers to detect active segments and remove idle pauses automatically. |
| **Magnetic Timeline** | Zero-gap auto-ripple track with 5-frame video filmstrips, drag-and-drop reorder, edge trimming, magnetic snapping guides, and full Undo/Redo. |
| **Interactive Overlays & PiP** | Bottom-to-top **Text**, **Image**, and live **Picture-in-Picture** video layers positioned directly on the viewport, plus contextual and batch clip editing (`Ctrl+A`). |
| **Audio, Voiceover & URL Import** | Dedicated audio track with `3..2..1` synchronized live voiceover recording, local drag-and-drop import, and direct audio import from YouTube, SoundCloud, and Spotify URLs. |
| **Hybrid GPU Export Pipeline** | Lossless `-c copy` fast path for pure cuts, declarative `filter_complex` for full composition, and hardware-aware multi-chunk encoding (`NVENC` → `QuickSync` → `AMF` → `x264`). |
| **Color-Neutral Frameless UI** | Pure grayscale palette calibrated so UI chrome never distorts color perception during painting, paired with signed Ed25519 in-app updates and per-session diagnostic logs. |

---

## Tech Stack

| Layer | Technologies |
| :--- | :--- |
| **Core Language** | Rust (2021 edition, strict workspace lints: `unsafe_code = "deny"`, `unwrap_used = "deny"`) |
| **Desktop UI** | Slint 1.9 (`no-frame`, GPU-accelerated rendering, custom pure-grayscale design tokens) |
| **Video & Audio Capture** | `nokhwa` (Media Foundation / V4L2 / AVFoundation), `cpal`, bounded `crossbeam-channel` fan-out |
| **Motion Analysis** | `image` + `rayon` parallel subsampled grayscale pixel-diffing |
| **Media Processing** | Native `ffmpeg` / `ffprobe` pipelines (HW encoders, `-c copy`, `filter_complex`), on-demand `yt-dlp` |
| **Distribution & Security** | Inno Setup (Windows x64), GitHub Actions CI/CD, Ed25519 (`ed25519-dalek`) + SHA-256 verified self-updater |

---

## Architecture

NitisCut is organized as a **modular Cargo Workspace** following **Domain-Driven Design (DDD)** and **Hexagonal Architecture (Ports & Adapters)**. `nitiscut-domain` and `nitiscut-editor` have zero hardware, UI, or FFmpeg dependencies, making core timeline invariants fully testable in isolation.

```mermaid
flowchart TB
    APP["nitis-cut — Composition Root"]

    subgraph UILayer["Presentation & Application"]
        UI["nitiscut-ui — Slint GPU UI"]
        EDITOR["nitiscut-editor — Magnetic Timeline & Undo/Redo"]
        UI --> EDITOR
    end

    subgraph Adapters["Hardware & Media Adapters"]
        CAPTURE["nitiscut-capture — 4K Camera & Mic Fan-Out"]
        MOTION["nitiscut-motion — Parallel Motion Detection"]
        MEDIAIO["nitiscut-media-io — FFmpeg HW & Voiceover"]
    end

    DOMAIN(["nitiscut-domain — Pure DDD Core & Ports"])

    APP --> UILayer
    APP --> Adapters
    UILayer --> DOMAIN
    Adapters --> DOMAIN
```

### Workspace Structure

```text
nitis-cut/
├── src/                      # Composition Root, thread runtime, updater & diagnostics
├── ui/                       # Frameless Slint UI, theme tokens, views, components & icons
├── crates/
│   ├── nitiscut-domain/      # Pure DDD core: Entities, Value Objects, Events & Ports
│   ├── nitiscut-capture/     # Camera up to 4K/60fps + live mic toggle + zero-copy fan-out
│   ├── nitiscut-motion/      # Parallel motion detector + pre-roll/post-roll state machine
│   ├── nitiscut-media-io/    # FFmpeg HW recorder, hybrid exporter & live voiceover
│   ├── nitiscut-editor/      # Timeline use cases, overlays, batch selection & Undo/Redo
│   └── nitiscut-ui/          # Slint presentation adapter, ViewModels & GPU caches
├── packaging/                # Windows Inno Setup installer & build scripts
└── website/                  # Bilingual product landing page & user guide (GitHub Pages)
```

For architectural decisions (ADRs), backpressure policies, and roadmap details, see [ARCHITECTURE.md](./ARCHITECTURE.md), [ROADMAP.md](./ROADMAP.md), [SECURITY.md](./SECURITY.md), and [CONTRIBUTING.md](./CONTRIBUTING.md).

---

## Getting Started

### For Users (Windows)

1. Download [**NitisCut-Windows-Setup.exe**](https://github.com/luishperna/nitiscut/releases/latest/download/NitisCut-Windows-Setup.exe) (FFmpeg bundled).
2. Run the installer and launch **NitisCut**.
3. Keep up to date directly from **Settings → About → Check for updates** (Ed25519 + SHA-256 verified) or browse [all releases & checksums](https://github.com/luishperna/nitiscut/releases).

### For Developers

#### Prerequisites

- **Rust** stable toolchain (`rustup`, `cargo`, `rustfmt`, `clippy`)
- **FFmpeg** and **FFprobe** available in `PATH`
- **Platform build tools:** Visual Studio C++ Build Tools (Windows), `libv4l-dev` + `libasound2-dev` (Linux), or Xcode CLT (macOS)

#### Run Locally

```bash
# 1. Clone the repository
git clone https://github.com/luishperna/nitiscut.git
cd nitiscut

# 2. Run tests and static checks
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings

# 3. Start the application
cargo run
```

<details>
<summary><strong>Additional developer commands</strong></summary>

```bash
# Check formatting across the workspace
cargo fmt --all -- --check

# Run domain tests in complete isolation (no camera, mic, GPU, or FFmpeg required)
cargo test -p nitiscut-domain -p nitiscut-editor
```

</details>

---

## License

Distributed under the **GNU General Public License v3.0 (`GPL-3.0-only`)**. See [LICENSE](./LICENSE) for details.

---

## Author

<table>
  <tr>
    <td align="center">
      <a href="https://github.com/luishperna">
        <img src="https://avatars.githubusercontent.com/u/96630233?v=4" width="90" alt="Luís Henrique Perna" /><br />
        <sub><strong>Luís Henrique Perna</strong></sub>
      </a><br />
      <sub><a href="https://luishperna.com">Website</a> · <a href="https://linkedin.com/in/luishperna">LinkedIn</a> · <a href="https://github.com/luishperna">GitHub</a></sub>
    </td>
  </tr>
</table>
