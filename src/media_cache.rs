//! Fast MP4 header probing & persistent disk cache for thumbnails and filmstrips.
//!
//! Eliminates redundant `ffprobe` / `ffmpeg` process spawns on startup and project open:
//! - Parses ISO BMFF (`moov` -> `mvhd` & `trak/tkhd`) directly in Rust (<0.5ms per file).
//! - Persists decoded RGB24 thumbnails and clip filmstrips as standard PPM (P6) files
//!   under the OS cache directory, automatically invalidated by `(file_size, mtime)`.

use slint::{Rgb8Pixel, SharedPixelBuffer};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Lightweight metadata parsed directly from an MP4 container header.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mp4Metadata {
    pub duration_ms: Option<u64>,
    pub resolution: Option<(u32, u32)>,
}

/// Parses duration and video track resolution from an ISO BMFF (`.mp4` / `.mov`) header
/// without reading `mdat` payloads or spawning `ffprobe`.
pub fn probe_mp4_metadata_fast(path: &Path) -> Option<Mp4Metadata> {
    let mut file = File::open(path).ok()?;
    let file_len = file.metadata().ok()?.len();
    if file_len < 16 {
        return None;
    }

    let mut meta = Mp4Metadata::default();
    let mut pos: u64 = 0;

    while pos + 8 <= file_len {
        let Some((box_type, content_start, box_end)) = read_box_header(&mut file, pos, file_len)
        else {
            break;
        };

        if &box_type == b"moov" {
            parse_moov(&mut file, content_start, box_end, &mut meta);
            break;
        }

        if box_end <= pos {
            break;
        }
        pos = box_end;
    }

    if meta.duration_ms.is_some() || meta.resolution.is_some() {
        Some(meta)
    } else {
        None
    }
}

fn read_box_header(file: &mut File, pos: u64, limit: u64) -> Option<([u8; 4], u64, u64)> {
    if pos + 8 > limit {
        return None;
    }
    file.seek(SeekFrom::Start(pos)).ok()?;
    let mut header = [0_u8; 8];
    file.read_exact(&mut header).ok()?;

    let size32 = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
    let box_type = [header[4], header[5], header[6], header[7]];

    let (content_start, box_end) = match size32 {
        0 => (pos + 8, limit),
        1 => {
            if pos + 16 > limit {
                return None;
            }
            let mut ext = [0_u8; 8];
            file.read_exact(&mut ext).ok()?;
            let size64 = u64::from_be_bytes(ext);
            if size64 < 16 {
                return None;
            }
            (pos + 16, pos.saturating_add(size64).min(limit))
        }
        n if n >= 8 => (pos + 8, pos.saturating_add(u64::from(n)).min(limit)),
        _ => return None,
    };

    if content_start > box_end {
        return None;
    }
    Some((box_type, content_start, box_end))
}

fn parse_moov(file: &mut File, start: u64, end: u64, meta: &mut Mp4Metadata) {
    let mut pos = start;
    while pos + 8 <= end {
        let Some((box_type, content_start, box_end)) = read_box_header(file, pos, end) else {
            break;
        };

        match &box_type {
            b"mvhd" => {
                if let Some(dur) = parse_mvhd(file, content_start, box_end) {
                    meta.duration_ms = Some(dur);
                }
            }
            b"trak" => {
                if let Some((w, h)) = parse_trak_resolution(file, content_start, box_end) {
                    let is_larger = match meta.resolution {
                        Some((pw, ph)) => {
                            u64::from(w) * u64::from(h) > u64::from(pw) * u64::from(ph)
                        }
                        None => true,
                    };
                    if is_larger {
                        meta.resolution = Some((w, h));
                    }
                }
            }
            _ => {}
        }

        if box_end <= pos {
            break;
        }
        pos = box_end;
    }
}

fn parse_mvhd(file: &mut File, start: u64, end: u64) -> Option<u64> {
    let len = end.saturating_sub(start);
    if len < 20 {
        return None;
    }
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut version_flags = [0_u8; 4];
    file.read_exact(&mut version_flags).ok()?;
    let version = version_flags[0];

    let (timescale, duration): (u64, u64) = match version {
        0 => {
            if len < 20 {
                return None;
            }
            let mut buf = [0_u8; 16];
            file.read_exact(&mut buf).ok()?;
            let ts = u32::from_be_bytes([buf[8], buf[9], buf[10], buf[11]]);
            let dur = u32::from_be_bytes([buf[12], buf[13], buf[14], buf[15]]);
            (u64::from(ts), u64::from(dur))
        }
        1 => {
            if len < 32 {
                return None;
            }
            let mut buf = [0_u8; 28];
            file.read_exact(&mut buf).ok()?;
            let ts = u32::from_be_bytes([buf[16], buf[17], buf[18], buf[19]]);
            let dur = u64::from_be_bytes([
                buf[20], buf[21], buf[22], buf[23], buf[24], buf[25], buf[26], buf[27],
            ]);
            (u64::from(ts), dur)
        }
        _ => return None,
    };

    if timescale == 0 || duration == 0 {
        return None;
    }
    let ms = (u128::from(duration) * 1_000 + u128::from(timescale / 2)) / u128::from(timescale);
    u64::try_from(ms).ok().filter(|&v| v > 0)
}

fn parse_trak_resolution(file: &mut File, start: u64, end: u64) -> Option<(u32, u32)> {
    let mut pos = start;
    while pos + 8 <= end {
        let Some((box_type, content_start, box_end)) = read_box_header(file, pos, end) else {
            break;
        };
        if &box_type == b"tkhd" {
            return parse_tkhd_dimensions(file, content_start, box_end);
        }
        if box_end <= pos {
            break;
        }
        pos = box_end;
    }
    None
}

fn parse_tkhd_dimensions(file: &mut File, start: u64, end: u64) -> Option<(u32, u32)> {
    let len = end.saturating_sub(start);
    if len < 84 {
        return None;
    }
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut version_flags = [0_u8; 4];
    file.read_exact(&mut version_flags).ok()?;
    let version = version_flags[0];

    let dims_offset: u64 = match version {
        0 => 76,
        1 => 88,
        _ => return None,
    };
    if len < dims_offset + 8 {
        return None;
    }

    file.seek(SeekFrom::Start(start + dims_offset)).ok()?;
    let mut buf = [0_u8; 8];
    file.read_exact(&mut buf).ok()?;
    // Fixed-point 16.16 big-endian width & height
    let w = u32::from(u16::from_be_bytes([buf[0], buf[1]]));
    let h = u32::from(u16::from_be_bytes([buf[4], buf[5]]));
    if w == 0 || h == 0 {
        return None;
    }

    // Read 3x3 transformation matrix (36 bytes immediately before width/height) to detect 90°/270° rotation
    // on vertical phone videos (ISO 14496-12 tkhd matrix: [a, b, u, c, d, v, x, y, w]).
    let matrix_offset = dims_offset.saturating_sub(36);
    if file.seek(SeekFrom::Start(start + matrix_offset)).is_ok() {
        let mut mat = [0_u8; 20];
        if file.read_exact(&mut mat).is_ok() {
            let a = i32::from_be_bytes([mat[0], mat[1], mat[2], mat[3]]);
            let b = i32::from_be_bytes([mat[4], mat[5], mat[6], mat[7]]);
            let c = i32::from_be_bytes([mat[12], mat[13], mat[14], mat[15]]);
            let d = i32::from_be_bytes([mat[16], mat[17], mat[18], mat[19]]);
            if a == 0 && d == 0 && b != 0 && c != 0 {
                return Some((h, w));
            }
        }
    }

    Some((w, h))
}

/// Returns the OS-appropriate persistent cache directory for NitisCut thumbnails & filmstrips.
fn cache_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        return PathBuf::from(local).join("NitisCut").join("cache");
    }
    #[cfg(not(target_os = "windows"))]
    if let Ok(xdg) = std::env::var("XDG_CACHE_HOME") {
        return PathBuf::from(xdg).join("nitiscut");
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join(".cache").join("nitiscut");
    }
    std::env::temp_dir().join("nitiscut-cache")
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn cache_entry_path(media_path: &Path, kind: &str, w: u32, h: u32) -> Option<PathBuf> {
    let meta = fs::metadata(media_path).ok()?;
    let file_len = meta.len();
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);

    let key_input = format!(
        "{kind}|{w}x{h}|{file_len}|{mtime_nanos}|{}",
        media_path.to_string_lossy()
    );
    let hash = fnv1a_64(key_input.as_bytes());
    Some(cache_dir().join(format!("{kind}_{hash:016x}.ppm")))
}

/// Loads a cached RGB24 pixel buffer from disk if present and matching `(size, mtime)`.
pub fn load_cached_rgb_buffer(
    media_path: &Path,
    kind: &str,
    expected_w: u32,
    expected_h: u32,
) -> Option<SharedPixelBuffer<Rgb8Pixel>> {
    let cache_path = cache_entry_path(media_path, kind, expected_w, expected_h)?;
    let bytes = fs::read(&cache_path).ok()?;
    let header = format!("P6\n{expected_w} {expected_h}\n255\n");
    let header_bytes = header.as_bytes();
    let expected_pixels = (expected_w as usize)
        .checked_mul(expected_h as usize)?
        .checked_mul(3)?;

    if bytes.len() != header_bytes.len() + expected_pixels {
        return None;
    }
    if !bytes.starts_with(header_bytes) {
        return None;
    }

    Some(SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
        &bytes[header_bytes.len()..],
        expected_w,
        expected_h,
    ))
}

/// Maximum persistent thumbnail/filmstrip disk cache size (256 MiB).
const MAX_CACHE_BYTES: u64 = 256 * 1024 * 1024;
/// Target size after LRU eviction (192 MiB) to avoid pruning on every write.
const PRUNE_TARGET_BYTES: u64 = 192 * 1024 * 1024;

fn prune_cache_dir_if_needed(dir: &Path, max_bytes: u64, target_bytes: u64) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(PathBuf, u64, std::time::SystemTime)> = Vec::new();
    let mut total_bytes: u64 = 0;

    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("ppm") {
            continue;
        }
        if let Ok(meta) = entry.metadata() {
            if meta.is_file() {
                let len = meta.len();
                let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
                total_bytes = total_bytes.saturating_add(len);
                files.push((path, len, mtime));
            }
        }
    }

    if total_bytes <= max_bytes {
        return;
    }

    // Evict oldest files first until total size fits under target_bytes
    files.sort_by_key(|(_, _, mtime)| *mtime);
    for (path, len, _) in files {
        if total_bytes <= target_bytes {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            total_bytes = total_bytes.saturating_sub(len);
        }
    }
}

/// Atomically persists an RGB24 pixel buffer to the disk cache as a standard PPM (P6) image.
pub fn save_cached_rgb_buffer(media_path: &Path, kind: &str, buf: &SharedPixelBuffer<Rgb8Pixel>) {
    let w = buf.width();
    let h = buf.height();
    let Some(cache_path) = cache_entry_path(media_path, kind, w, h) else {
        return;
    };
    if let Some(parent) = cache_path.parent() {
        let _ = fs::create_dir_all(parent);
    }

    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = cache_path.with_extension(format!("tmp.{}.{seq}", std::process::id()));
    let header = format!("P6\n{w} {h}\n255\n");
    let Ok(mut f) = File::create(&tmp_path) else {
        return;
    };
    if f.write_all(header.as_bytes()).is_ok() && f.write_all(buf.as_bytes()).is_ok() {
        drop(f);
        let _ = fs::rename(&tmp_path, &cache_path);
        if seq.is_multiple_of(32) {
            if let Some(parent) = cache_path.parent() {
                prune_cache_dir_if_needed(parent, MAX_CACHE_BYTES, PRUNE_TARGET_BYTES);
            }
        }
    } else {
        drop(f);
        let _ = fs::remove_file(&tmp_path);
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn build_box(box_type: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let total = (8 + payload.len()) as u32;
        let mut out = Vec::with_capacity(total as usize);
        out.extend_from_slice(&total.to_be_bytes());
        out.extend_from_slice(box_type);
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn parses_mp4_v0_mvhd_and_tkhd_without_ffprobe() {
        // mvhd version 0: 4 (ver/flags) + 4 (ctime) + 4 (mtime) + 4 (timescale) + 4 (duration)
        let mut mvhd = vec![0_u8; 20];
        mvhd[12..16].copy_from_slice(&1_000_u32.to_be_bytes());
        mvhd[16..20].copy_from_slice(&12_345_u32.to_be_bytes());

        // tkhd version 0: 84 bytes, width/height 16.16 at offset 76..84
        let mut tkhd = vec![0_u8; 84];
        tkhd[76..78].copy_from_slice(&3840_u16.to_be_bytes());
        tkhd[80..82].copy_from_slice(&2160_u16.to_be_bytes());

        let trak = build_box(b"trak", &build_box(b"tkhd", &tkhd));
        let mut moov_payload = build_box(b"mvhd", &mvhd);
        moov_payload.extend_from_slice(&trak);
        let moov = build_box(b"moov", &moov_payload);
        let ftyp = build_box(b"ftyp", b"isom\0\0\0\0");

        let path =
            std::env::temp_dir().join(format!("nitiscut_mp4_test_{}.mp4", std::process::id()));
        let mut bytes = ftyp;
        bytes.extend_from_slice(&moov);
        fs::write(&path, &bytes).expect("write test mp4");

        let parsed = probe_mp4_metadata_fast(&path).expect("should parse synthetic mp4");
        assert_eq!(parsed.duration_ms, Some(12_345));
        assert_eq!(parsed.resolution, Some((3840, 2160)));

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn roundtrips_ppm_rgb_cache_and_invalidates_on_change() {
        let media =
            std::env::temp_dir().join(format!("nitiscut_cache_test_{}.mp4", std::process::id()));
        fs::write(&media, b"dummy-video-v1").expect("write dummy media");

        let pixels = vec![10_u8, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120];
        let buf = SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(&pixels, 2, 2);
        save_cached_rgb_buffer(&media, "test_thumb", &buf);

        let loaded =
            load_cached_rgb_buffer(&media, "test_thumb", 2, 2).expect("should hit disk cache");
        assert_eq!(loaded.as_bytes(), pixels.as_slice());

        // Changing file size invalidates the cache key automatically
        fs::write(&media, b"dummy-video-v2-longer").expect("update dummy media");
        assert!(load_cached_rgb_buffer(&media, "test_thumb", 2, 2).is_none());

        let _ = fs::remove_file(&media);
    }

    #[test]
    fn swaps_resolution_for_90_degree_rotated_portrait_mp4() {
        let mut tkhd = vec![0_u8; 84];
        // 90° rotation matrix at offset 40..76: a=0, b=0x00010000, c=-0x00010000, d=0
        tkhd[44..48].copy_from_slice(&0x0001_0000_i32.to_be_bytes());
        tkhd[52..56].copy_from_slice(&(-0x0001_0000_i32).to_be_bytes());
        tkhd[76..78].copy_from_slice(&1920_u16.to_be_bytes());
        tkhd[80..82].copy_from_slice(&1080_u16.to_be_bytes());

        let moov = build_box(b"moov", &build_box(b"trak", &build_box(b"tkhd", &tkhd)));
        let mut bytes = build_box(b"ftyp", b"isom\0\0\0\0");
        bytes.extend_from_slice(&moov);

        let path =
            std::env::temp_dir().join(format!("nitiscut_rot_test_{}.mp4", std::process::id()));
        fs::write(&path, &bytes).expect("write rotated mp4");
        let parsed = probe_mp4_metadata_fast(&path).expect("should parse rotated mp4");
        assert_eq!(parsed.resolution, Some((1080, 1920)));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn prunes_oldest_ppm_cache_entries_when_over_limit() {
        let dir = std::env::temp_dir().join(format!("nitiscut_prune_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp cache dir");

        fs::write(dir.join("a.ppm"), vec![0_u8; 60]).expect("write a");
        fs::write(dir.join("b.ppm"), vec![0_u8; 60]).expect("write b");
        fs::write(dir.join("c.ppm"), vec![0_u8; 60]).expect("write c");

        prune_cache_dir_if_needed(&dir, 100, 70);

        let remaining: u64 = fs::read_dir(&dir)
            .expect("read dir")
            .flatten()
            .filter_map(|e| e.metadata().ok().map(|m| m.len()))
            .sum();
        assert!(remaining <= 70);
        let _ = fs::remove_dir_all(&dir);
    }
}
