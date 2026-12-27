# Changelog

All notable changes to **NitisCut** will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.3.3] - 2026-12-27

### Added
- **Editable Export Filename:** added an inline **Nome do arquivo** input (with automatic `.mp4` suffix and filename sanitization) directly in the Export modal so you can export multiple named versions without overwriting previous files.

### Fixed
- **Persistent Export Destination Folder:** selecting a custom export folder now persists in local settings and is reused automatically across subsequent exports, projects, and app restarts (falling back cleanly to the project's `exports/` folder if the directory no longer exists).

## [0.3.2] - 2026-12-27

### Fixed
- **Split & Trimmed Audio Preview Playback:** fixed editor playback ignoring `source_start_ms` on audio clips, so the second half of a split song (or a left-trimmed audio clip) now plays from the exact cut point instead of restarting from `0:00`.
- **Audio Edge Trim Stability:** replaced incremental handle-relative deltas on audio trim handles (and overlay left trim) with absolute cursor-time trimming so dragging left or right edges never oscillates back and forth.
- **Magnetic Snapping & Visual Alignment Guide:** added zoom-aware magnetic snapping with a full-height vertical alignment guide for playhead scrubbing, audio clip dragging (both start and end edges), and audio edge trimming against `0:00`, video take cuts, the exact end of the video, the playhead, and adjacent audio clips (hold `Shift` to bypass snapping).
- **Direct Split at End of Video:** clicking the scissors button when the playhead is aligned to the end of the video now automatically splits an underlying unlocked audio clip and selects the trailing tail for instant deletion.

## [0.3.0] - 2026-12-27

### Added
- **Import Audio from URL (`TASK-23`):** download music and sound effects directly into the active project's `audios/` folder from YouTube, YouTube Music, SoundCloud, TikTok, Bandcamp, direct audio links (`.mp3`, `.wav`, `.m4a`, `.mpeg`, `.ogg`, `.opus`, `.flac`, `.aac`), and Spotify track links (resolved via public metadata on YouTube Music), with live progress, cancellation, automatic on-demand `yt-dlp` setup, and automatic insertion into the audio track with waveform extraction.
- **Audio Import Source Popover:** clicking the music icon in the Edit toolbar now opens a compact floating popover to choose between **Do computador** (local file dialog) and **Por URL**.
- **Expanded Audio Format Support:** added `.mpeg`, `.mpga`, `.opus`, `.oga`, `.wma`, `.weba`, `.amr`, and `.aiff`/`.aif` (including WhatsApp and mobile audio files) to the local file picker, OS drag-and-drop timeline import, and direct URL import.

## [0.2.8] - 2026-12-27

### Added
- Subsystem-separated diagnostic logging stored in per-session folders (`system.log`, `export.log`, `auto_edit.log`, `updater.log`, and `capture.log`), with **Settings → General → Open Logs** opening the active session directory directly.
- Detailed lifecycle and memory telemetry for Auto-Edit, Export, Capture/Voiceover, and Self-Updater runs, including Inno Setup's own install log (`inno_setup.log`) inside the active session folder.

### Fixed
- Fixed the Windows self-updater installer being terminated prematurely when NitisCut closes for upgrade by allowing the spawned installer to break away from the application's Windows Job Object.

## [0.2.7] - 2026-12-27

### Added
- Persistent diagnostic file logging with hardware telemetry (CPU, GPU, RAM, FFmpeg binaries/encoders) and a one-click **Open Logs** button in Settings.

### Performance
- Dynamic hardware-aware worker scaling for multi-chunk GPU/CPU exports based on available RAM, CPU cores, and GPU encoder capacity.
- Added VBR bitrate caps (`maxrate`/`bufsize`) on hardware encoders to keep 4K60 exports crisp while significantly reducing output file size.
- Smoothed ETA estimator refresh intervals and average rate blending for steadier remaining-time readouts.

### Fixed
- Fixed a critical export bug where trimmed clips passed full source duration instead of clip duration to FFmpeg, preventing memory exhaustion and hangs on multi-take 4K timelines.

## [0.2.6] - 2026-12-27

### Performance
- Accelerated 4K timelapse exports with frame-skipping decode (`fps` before scaling), rotation-aware parallel probing, and metadata caching.

### Changed
- Improved subtle text contrast, added typography tokens, and polished toolbar and record level meters.
- Replaced technical FFmpeg export hints with user-friendly descriptions.

### Fixed
- Framed the editor preview canvas cleanly across aspect ratios (16:9 and 9:16) and prevented the playhead scissors control from overlapping the time ruler.
- Fixed UTF-8 character encoding (mojibake) issues in UI strings.
- Reset the Record mode timecode when switching back from the Editor.

## [0.2.5] - 2026-12-27

### Added
- Smart OS keep-awake guard and Windows EcoQoS/power-throttling prevention during recording, playback, Auto-Edit, and video export.
- Anti-jitter smoothed ETA estimator for long-running Auto-Edit and export operations.

### Performance
- Unified chunked worker pool for Auto-Edit motion scanning to keep all workers busy across short and long takes.
- Weighted per-chunk export progress and capped concurrent 4K GPU sessions to prevent VRAM exhaustion.

### Fixed
- Early detection and fallback for sparse keyframes during fast Auto-Edit scanning.

## [0.2.4] - 2026-12-26

### Performance
- Upgraded editor preview resolution to 720p and accelerated high-speed timeline playback.
- Skipped non-keyframe packets at the demuxer level (`-discard nokey`) for significantly faster motion scans on large 4K files.

### Fixed
- Launched the Windows update installer directly without `cmd.exe` quoting issues.

### Changed
- Aligned the website brand wordmark with the desktop application logo.

## [0.2.3] - 2026-12-26

### Added
- Bilingual product landing page and end-user documentation site with smooth scrolling and dedicated GitHub Pages CI deployment.
- Active hardware/software encoder badge displayed in the export modal.

### Performance
- Parallelized multi-take Auto-Edit motion scanning and 4K60 GPU chunked exports.
- Switched motion sample range scoring to binary search (`O(log n)`).

## [0.2.2] - 2026-12-26

### Fixed
- Replaced removed FFmpeg 8 flags (`-filter_complex_script` and `-vsync`) with compatible equivalents.
- Improved project opening responsiveness with a loading overlay and switched the export modal to a native folder picker.

## [0.2.1] - 2026-12-26

### Fixed
- Launched the Inno Setup updater via `ShellExecute` with explicit install scope and silent relaunch support.

### Changed
- Updated CI workflow to cancel superseded runs and skip builds on documentation-only commits.

## [0.2.0] - 2026-12-26

### Added
- **Local Automatic Editing (Auto-Timelapse & Speed Drawing):** offline FFmpeg motion analysis, stratified highlight selection, configurable speed/target duration/sensitivity, per-take scope targeting, and single-step Undo.
- **Redesigned Export Modal:** independent Resolution, FPS, and Video Codec (H.264 / HEVC) selectors with live remaining-time (ETA) display.
- **OS Drag-and-Drop Import:** drop video, image, and audio files directly onto the timeline with compact visual drop feedback.
- Automatic horizontal timeline scrolling while scrubbing near viewport edges or seeking off-screen.
- Automated semantic version bump script (`scripts/bump-version.ps1`) and release versioning documentation (`docs/VERSIONING.md`).

### Performance
- Accelerated MP4 exports with GPU HEVC support, crop-before-scale pipelines, and multithreaded processing.
- Cached Auto-Edit motion telemetry per source file and introduced parallel chunked keyframe scanning.

### Fixed
- Handled user-initiated export cancellation cleanly without displaying an error banner.
- Fixed FFprobe stream FPS parsing and MP4 HEVC tagging (`hvc1`).
- Preserved spaces in project folder names and improved playhead/dropdown UI interactions.

## [0.1.0-alpha] - 2026-12-23

### Added
- Initial public Windows x64 alpha release of **NitisCut** (bundled with FFmpeg).
- Frameless color-neutral 3-mode desktop UI (`Projects` / `Record` / `Edit`) built with Slint 1.x and Rust DDD workspace architecture.
- Motion-triggered auto-cut camera recording (up to 4K60) with pre-roll, post-roll, and live microphone toggle (`RF09`).
- Magnetic timeline (`RF01`) with progressive video filmstrips, audio waveforms, drag-and-drop reordering, edge trimming, interactive Text/Image/PiP overlays (`RF05`–`RF07`), batch clip editing (`RF04`), and synchronized live voiceover (`RF08`, `RF10`).
- Signed GitHub Releases self-updater verified with Ed25519 signatures and SHA-256 checksums (`TASK-21`).

[Unreleased]: https://github.com/luishperna/nitiscut/compare/v0.3.3...HEAD
[0.3.3]: https://github.com/luishperna/nitiscut/compare/v0.3.2...v0.3.3
[0.3.2]: https://github.com/luishperna/nitiscut/compare/v0.3.0...v0.3.2
[0.3.0]: https://github.com/luishperna/nitiscut/compare/v0.2.8...v0.3.0
[0.2.8]: https://github.com/luishperna/nitiscut/compare/v0.2.7...v0.2.8
[0.2.7]: https://github.com/luishperna/nitiscut/compare/v0.2.6...v0.2.7
[0.2.6]: https://github.com/luishperna/nitiscut/compare/v0.2.5...v0.2.6
[0.2.5]: https://github.com/luishperna/nitiscut/compare/v0.2.4...v0.2.5
[0.2.4]: https://github.com/luishperna/nitiscut/compare/v0.2.3...v0.2.4
[0.2.3]: https://github.com/luishperna/nitiscut/compare/v0.2.2...v0.2.3
[0.2.2]: https://github.com/luishperna/nitiscut/compare/v0.2.1...v0.2.2
[0.2.1]: https://github.com/luishperna/nitiscut/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/luishperna/nitiscut/compare/v0.1.0-alpha...v0.2.0
[0.1.0-alpha]: https://github.com/luishperna/nitiscut/releases/tag/v0.1.0-alpha
