//! Pure `yt-dlp` command builder, output telemetry parser, and Spotify metadata parser (TASK-23).
//!
//! Kept free of direct network I/O so argument construction and stdout/HTML parsing
//! are 100% deterministically unit-testable.

use std::path::{Path, PathBuf};

/// Prefix emitted by `yt-dlp` via `--print before_dl:` for the resolved media title.
pub const YTDLP_TITLE_PREFIX: &str = "NITISCUT_TITLE:";
/// Prefix emitted by `yt-dlp` via `--progress-template download:` for percent + ETA updates.
pub const YTDLP_PROGRESS_PREFIX: &str = "NITISCUT_DL:";
/// Prefix emitted by `yt-dlp` via `--print after_move:` for the final converted file path.
pub const YTDLP_FILE_PREFIX: &str = "NITISCUT_FILE:";

/// Structured events parsed from `yt-dlp` stdout lines.
#[derive(Debug, Clone, PartialEq)]
pub enum YtdlpLineEvent {
    /// Resolved human-readable track title.
    Title(String),
    /// Download progress percentage (`0.0..=1.0`) and ETA label.
    DownloadProgress {
        /// Normalized progress fraction (`0.0..=1.0`).
        fraction: f32,
        /// Human-readable ETA string (e.g. `"00:08"` or `""`).
        eta: String,
    },
    /// Audio extraction / FFmpeg conversion phase started.
    ExtractingAudio,
    /// Final audio file path written to disk after extraction/conversion.
    FinalFile(PathBuf),
}

/// Official standalone `yt-dlp` GitHub Releases download URL for the current platform.
#[must_use]
pub const fn ytdlp_official_download_url() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe"
    }
    #[cfg(target_os = "macos")]
    {
        "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_macos"
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp"
    }
}

/// Builds safe, deterministic `yt-dlp` CLI arguments to extract high-quality `.m4a` audio.
///
/// Uses `--no-playlist` and `--` before `target` to prevent flag injection and avoid
/// accidentally downloading entire playlists.
#[must_use]
pub fn build_ytdlp_audio_args(
    target: &str,
    output_template: &Path,
    ffmpeg_binary: Option<&Path>,
    js_runtime: Option<&str>,
) -> Vec<String> {
    let mut args = vec![
        "--no-playlist".to_owned(),
        "--no-warnings".to_owned(),
        "--no-part".to_owned(),
        "--encoding".to_owned(),
        "utf-8".to_owned(),
        "-f".to_owned(),
        "bestaudio/best".to_owned(),
        "-x".to_owned(),
        "--audio-format".to_owned(),
        "m4a".to_owned(),
        "--audio-quality".to_owned(),
        "0".to_owned(),
        "--newline".to_owned(),
        "--progress".to_owned(),
        "--progress-template".to_owned(),
        format!("download:{YTDLP_PROGRESS_PREFIX}%(progress._percent_str)s|%(progress._eta_str)s"),
        "--print".to_owned(),
        format!("before_dl:{YTDLP_TITLE_PREFIX}%(title)s"),
        "--print".to_owned(),
        format!("after_move:{YTDLP_FILE_PREFIX}%(filepath)s"),
        "--no-simulate".to_owned(),
    ];

    if let Some(rt) = js_runtime {
        let trimmed = rt.trim();
        if !trimmed.is_empty() {
            args.push("--js-runtimes".to_owned());
            args.push(trimmed.to_owned());
        }
    }

    if let Some(ffmpeg_path) = ffmpeg_binary {
        // Only pass `--ffmpeg-location` when we resolved an actual path with a parent directory
        // (bundled or explicit override); bare `"ffmpeg"` is already discovered via PATH.
        if let Some(parent) = ffmpeg_path.parent() {
            if !parent.as_os_str().is_empty() {
                args.push("--ffmpeg-location".to_owned());
                args.push(parent.to_string_lossy().into_owned());
            }
        }
    }

    args.push("-o".to_owned());
    args.push(output_template.to_string_lossy().into_owned());
    args.push("--".to_owned());
    args.push(target.to_owned());
    args
}

/// Parses a single stdout line from `yt-dlp` into a structured [`YtdlpLineEvent`].
#[must_use]
pub fn parse_ytdlp_output_line(line: &str) -> Option<YtdlpLineEvent> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }

    if let Some(title) = trimmed.strip_prefix(YTDLP_TITLE_PREFIX) {
        let clean = title.trim();
        if !clean.is_empty() && clean != "NA" {
            return Some(YtdlpLineEvent::Title(clean.to_owned()));
        }
        return None;
    }

    if let Some(file_str) = trimmed.strip_prefix(YTDLP_FILE_PREFIX) {
        let clean = file_str.trim();
        if !clean.is_empty() && clean != "NA" {
            return Some(YtdlpLineEvent::FinalFile(PathBuf::from(clean)));
        }
        return None;
    }

    if let Some(payload) = trimmed.strip_prefix(YTDLP_PROGRESS_PREFIX) {
        let mut parts = payload.splitn(2, '|');
        let pct_raw = parts
            .next()
            .unwrap_or_default()
            .trim()
            .trim_end_matches('%');
        let eta_raw = parts.next().unwrap_or_default().trim();
        let pct_val = pct_raw.trim().parse::<f32>().ok()?;
        let fraction = (pct_val / 100.0).clamp(0.0, 1.0);
        let eta =
            if eta_raw.is_empty() || eta_raw.eq_ignore_ascii_case("unknown") || eta_raw == "NA" {
                String::new()
            } else {
                eta_raw.to_owned()
            };
        return Some(YtdlpLineEvent::DownloadProgress { fraction, eta });
    }

    if trimmed.starts_with("[ExtractAudio]") || trimmed.starts_with("[FixupM4a]") {
        return Some(YtdlpLineEvent::ExtractingAudio);
    }

    None
}

/// Extracts `(display_title, yt_dlp_search_target)` from Spotify public oEmbed JSON and/or
/// track page HTML metadata so the matching audio can be retrieved from YouTube Music.
#[must_use]
pub fn parse_spotify_track_query(
    oembed_json: Option<&str>,
    page_html: Option<&str>,
) -> Option<(String, String)> {
    let html_title_artist = page_html.and_then(extract_spotify_from_html);
    let oembed_title = oembed_json.and_then(extract_json_title);

    let (title, artist) = match (html_title_artist, oembed_title) {
        (Some((t, Some(a))), _) => (t, Some(a)),
        (Some((t, None)), Some(ot)) if ot.len() > t.len() => (ot, None),
        (Some((t, None)), _) => (t, None),
        (None, Some(ot)) => (ot, None),
        (None, None) => return None,
    };

    let display = match &artist {
        Some(a) if !a.is_empty() => format!("{a} - {title}"),
        _ => title.clone(),
    };

    let search_target = format!("ytsearch1:{display} audio");
    Some((display, search_target))
}

fn extract_spotify_from_html(html: &str) -> Option<(String, Option<String>)> {
    // Pattern 1: `<title>Song Name - song and lyrics by Artist | Spotify</title>`
    if let Some(raw_title) = extract_tag_inner_text(html, "<title>", "</title>") {
        let decoded = decode_basic_html_entities(raw_title.trim());
        let without_suffix = decoded
            .strip_suffix("| Spotify")
            .or_else(|| decoded.strip_suffix("- Spotify"))
            .unwrap_or(&decoded)
            .trim();

        for sep in [
            " - song and lyrics by ",
            " - song by ",
            " - música e letra de ",
            " - música de ",
        ] {
            if let Some((song, artist)) = without_suffix.split_once(sep) {
                let song = song.trim();
                let artist = artist.trim();
                if !song.is_empty() && !artist.is_empty() {
                    return Some((song.to_owned(), Some(artist.to_owned())));
                }
            }
        }
    }

    // Pattern 2: OpenGraph `<meta property="og:title" content="Song">` +
    // `<meta property="og:description" content="Artist · Song · 2023">`
    let og_title = extract_meta_content(html, "og:title");
    let og_desc = extract_meta_content(html, "og:description");
    if let Some(song) = og_title {
        let artist = og_desc.and_then(|desc| {
            let first = desc.split(['·', '•']).next()?.trim();
            if !first.is_empty() && !first.eq_ignore_ascii_case("listen to") {
                Some(first.to_owned())
            } else {
                None
            }
        });
        return Some((song, artist));
    }

    None
}

fn extract_json_title(json: &str) -> Option<String> {
    let key = "\"title\"";
    let start = json.find(key)? + key.len();
    let rest = json[start..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '"' => break,
            '\\' => match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('/') => out.push('/'),
                Some('n') => out.push(' '),
                Some('t') => out.push(' '),
                Some('u') => {
                    let hex: String = chars.by_ref().take(4).collect();
                    if let Ok(code) = u32::from_str_radix(&hex, 16) {
                        if let Some(decoded) = char::from_u32(code) {
                            out.push(decoded);
                        }
                    }
                }
                Some(other) => out.push(other),
                None => break,
            },
            other => out.push(other),
        }
    }
    let clean = out.trim();
    if clean.is_empty() {
        None
    } else {
        Some(clean.to_owned())
    }
}

fn extract_tag_inner_text<'a>(html: &'a str, open_tag: &str, close_tag: &str) -> Option<&'a str> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find(open_tag)? + open_tag.len();
    let rel_end = lower[start..].find(close_tag)?;
    Some(&html[start..start + rel_end])
}

fn extract_meta_content(html: &str, property: &str) -> Option<String> {
    let needle = format!("property=\"{property}\"");
    let idx = html.find(&needle)?;
    let tag_start = html[..idx].rfind('<')?;
    let tag_end = html[idx..].find('>')? + idx;
    let tag = &html[tag_start..=tag_end];
    let content_key = "content=\"";
    let c_start = tag.find(content_key)? + content_key.len();
    let c_end = tag[c_start..].find('"')? + c_start;
    let val = decode_basic_html_entities(tag[c_start..c_end].trim());
    if val.is_empty() {
        None
    } else {
        Some(val)
    }
}

fn decode_basic_html_entities(input: &str) -> String {
    input
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&#xB7;", "·")
        .replace("&middot;", "·")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_safe_ytdlp_args_with_separator_and_ffmpeg_location() {
        let args = build_ytdlp_audio_args(
            "https://www.youtube.com/watch?v=abc123",
            Path::new("C:/proj/audios/dl_%(id)s.%(ext)s"),
            Some(Path::new("C:/Program Files/NitisCut/ffmpeg.exe")),
            Some("node"),
        );

        assert!(args.contains(&"--no-playlist".to_owned()));
        assert!(args.contains(&"--audio-format".to_owned()));
        assert!(args.contains(&"m4a".to_owned()));
        assert!(args.contains(&"--ffmpeg-location".to_owned()));
        assert!(args.contains(&"C:/Program Files/NitisCut".to_owned()));
        assert!(args.contains(&"--js-runtimes".to_owned()));
        assert!(args.contains(&"node".to_owned()));

        let sep_pos = args.iter().position(|a| a == "--").expect("separator");
        assert_eq!(args[sep_pos + 1], "https://www.youtube.com/watch?v=abc123");
    }

    #[test]
    fn omits_ffmpeg_location_for_bare_path_binary() {
        let args = build_ytdlp_audio_args(
            "https://youtu.be/xyz",
            Path::new("out.%(ext)s"),
            Some(Path::new("ffmpeg")),
            None,
        );
        assert!(!args.contains(&"--ffmpeg-location".to_owned()));
        assert!(!args.contains(&"--js-runtimes".to_owned()));
    }

    #[test]
    fn parses_ytdlp_telemetry_lines() {
        assert_eq!(
            parse_ytdlp_output_line("NITISCUT_TITLE:Lo-Fi Painting Beats"),
            Some(YtdlpLineEvent::Title("Lo-Fi Painting Beats".to_owned()))
        );
        assert_eq!(
            parse_ytdlp_output_line("NITISCUT_DL: 42.5%|00:07"),
            Some(YtdlpLineEvent::DownloadProgress {
                fraction: 0.425,
                eta: "00:07".to_owned()
            })
        );
        assert_eq!(
            parse_ytdlp_output_line("[ExtractAudio] Destination: track.m4a"),
            Some(YtdlpLineEvent::ExtractingAudio)
        );
        assert_eq!(
            parse_ytdlp_output_line("NITISCUT_FILE:C:/proj/audios/track.m4a"),
            Some(YtdlpLineEvent::FinalFile(PathBuf::from(
                "C:/proj/audios/track.m4a"
            )))
        );
    }

    #[test]
    fn parses_spotify_html_title_and_artist() {
        let html = r#"<html><head><title>Midnight City - song and lyrics by M83 | Spotify</title></head></html>"#;
        let parsed = parse_spotify_track_query(None, Some(html)).expect("spotify parsed");
        assert_eq!(parsed.0, "M83 - Midnight City");
        assert_eq!(parsed.1, "ytsearch1:M83 - Midnight City audio");
    }

    #[test]
    fn falls_back_to_spotify_oembed_json() {
        let json = r#"{"title":"Weightless & Calm","provider_name":"Spotify"}"#;
        let parsed = parse_spotify_track_query(Some(json), None).expect("oembed parsed");
        assert_eq!(parsed.0, "Weightless & Calm");
        assert_eq!(parsed.1, "ytsearch1:Weightless & Calm audio");
    }
}
