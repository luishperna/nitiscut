//! Pure domain model and validation for importing audio from external URLs (TASK-23).
//!
//! This module performs strictly pure parsing, source classification, and filename
//! sanitization with zero network, filesystem, or external process dependencies.

use crate::error::DomainError;
use std::path::PathBuf;

/// Classified origin of a user-provided audio URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioUrlSource {
    /// YouTube or YouTube Music URL (`youtube.com`, `youtu.be`, `music.youtube.com`).
    YouTube,
    /// SoundCloud URL (`soundcloud.com`, `on.soundcloud.com`).
    SoundCloud,
    /// Spotify track URL (`open.spotify.com/track/...`), resolved via public metadata + YouTube Music.
    Spotify,
    /// Direct HTTP/HTTPS link to an audio file (`.mp3`, `.wav`, `.m4a`, `.aac`, `.ogg`, `.flac`, `.opus`).
    DirectAudioFile,
    /// Any other HTTP/HTTPS platform supported by `yt-dlp` (TikTok, Bandcamp, Instagram, Vimeo, etc.).
    SupportedPlatform,
}

impl AudioUrlSource {
    /// Human-readable label shown in the UI.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::YouTube => "YouTube",
            Self::SoundCloud => "SoundCloud",
            Self::Spotify => "Spotify (via YouTube Music)",
            Self::DirectAudioFile => "Arquivo de áudio direto",
            Self::SupportedPlatform => "Link de mídia (yt-dlp)",
        }
    }
}

/// Validated and classified external audio URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedAudioUrl {
    /// Original trimmed input provided by the user.
    pub raw: String,
    /// Normalized URL with lowercase scheme (`http://` or `https://`).
    pub normalized: String,
    /// Detected audio source category.
    pub source: AudioUrlSource,
    /// Normalized lowercase hostname without port.
    pub host: String,
    /// Audio file extension when `source == AudioUrlSource::DirectAudioFile` (e.g. `"mp3"`).
    pub direct_extension: Option<&'static str>,
}

/// Live progress telemetry emitted while downloading and preparing a remote audio clip.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioUrlProgress {
    /// Human-readable stage description (e.g. `"Baixando áudio..."`).
    pub stage: String,
    /// Optional resolved track title once known.
    pub title: Option<String>,
    /// Normalized progress in `0.0..=1.0`.
    pub progress: f32,
    /// Human-readable ETA or status detail (e.g. `"00:04 restantes"`).
    pub eta_label: String,
}

/// Finalized local audio asset produced by a remote audio import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadedAudio {
    /// Local path inside the project's `audios/` directory.
    pub file_path: PathBuf,
    /// Display title of the downloaded audio.
    pub title: String,
    /// Probed duration in milliseconds.
    pub duration_ms: u64,
    /// Original classified source.
    pub source: AudioUrlSource,
}

/// Validates and classifies a user-entered audio URL.
///
/// Rejects empty strings, control characters, non-HTTP(S) schemes, malformed hosts,
/// and non-track Spotify URLs (playlists, albums, artists) with actionable Portuguese messages.
pub fn parse_audio_url(raw: &str) -> Result<ParsedAudioUrl, DomainError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(DomainError::PortFailure(
            "Cole uma URL válida para importar o áudio.".to_owned(),
        ));
    }
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(DomainError::PortFailure(
            "A URL contém espaços ou caracteres inválidos.".to_owned(),
        ));
    }

    let (scheme, rest) = if let Some(after) = strip_ascii_prefix_ignore_case(trimmed, "https://") {
        ("https://", after)
    } else if let Some(after) = strip_ascii_prefix_ignore_case(trimmed, "http://") {
        ("http://", after)
    } else {
        return Err(DomainError::PortFailure(
            "Use um link completo começando com https:// ou http://.".to_owned(),
        ));
    };

    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let path_and_query = &rest[authority_end..];

    if authority.is_empty() || authority.contains('@') {
        return Err(DomainError::PortFailure(
            "O endereço do site na URL é inválido.".to_owned(),
        ));
    }

    let host_raw = if authority.starts_with('[') {
        authority
            .split(']')
            .next()
            .map(|h| format!("{h}]"))
            .unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or_default().to_owned()
    };
    let host = host_raw.to_ascii_lowercase();

    if host.is_empty()
        || host.starts_with('-')
        || host.starts_with('.')
        || !host.contains('.')
        || !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '[' | ']' | ':'))
    {
        return Err(DomainError::PortFailure(
            "Domínio inválido na URL informada.".to_owned(),
        ));
    }

    let normalized = format!("{scheme}{rest}");
    let path_only = path_and_query
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();

    let (source, direct_extension) = classify_host_and_path(&host, &path_only)?;

    Ok(ParsedAudioUrl {
        raw: trimmed.to_owned(),
        normalized,
        source,
        host,
        direct_extension,
    })
}

fn classify_host_and_path(
    host: &str,
    path_lower: &str,
) -> Result<(AudioUrlSource, Option<&'static str>), DomainError> {
    if host_matches(host, "youtube.com") || host_matches(host, "youtu.be") {
        return Ok((AudioUrlSource::YouTube, None));
    }

    if host_matches(host, "soundcloud.com") {
        return Ok((AudioUrlSource::SoundCloud, None));
    }

    if host_matches(host, "spotify.com") || host_matches(host, "spotify.link") {
        if path_lower.contains("/playlist/")
            || path_lower.contains("/album/")
            || path_lower.contains("/artist/")
            || path_lower.contains("/show/")
            || path_lower.contains("/collection/")
        {
            return Err(DomainError::PortFailure(
                "Cole o link de uma música específica do Spotify (não playlist, álbum ou artista)."
                    .to_owned(),
            ));
        }
        return Ok((AudioUrlSource::Spotify, None));
    }

    if let Some(ext) = extract_direct_audio_extension(path_lower) {
        return Ok((AudioUrlSource::DirectAudioFile, Some(ext)));
    }

    Ok((AudioUrlSource::SupportedPlatform, None))
}

/// Extracts a supported audio file extension from a URL path (without query/fragment).
#[must_use]
pub fn extract_direct_audio_extension(url_path_lower: &str) -> Option<&'static str> {
    let clean = url_path_lower.split(['?', '#']).next().unwrap_or_default();
    let last_segment = clean.rsplit('/').next().unwrap_or_default();
    let (_, ext) = last_segment.rsplit_once('.')?;
    match ext {
        "mp3" => Some("mp3"),
        "wav" => Some("wav"),
        "m4a" => Some("m4a"),
        "aac" => Some("aac"),
        "mpeg" => Some("mpeg"),
        "mpga" => Some("mpga"),
        "ogg" => Some("ogg"),
        "oga" => Some("oga"),
        "flac" => Some("flac"),
        "opus" => Some("opus"),
        _ => None,
    }
}

/// Converts an arbitrary track title into a cross-platform safe filename stem (without extension).
#[must_use]
pub fn sanitize_audio_filename(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                ' '
            } else {
                c
            }
        })
        .collect();

    let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim_matches(|c| c == '.' || c == ' ');
    let limited: String = trimmed.chars().take(72).collect();
    let final_stem = limited.trim_matches(|c| c == '.' || c == ' ');

    if final_stem.is_empty() || is_windows_reserved_name(final_stem) {
        "audio_importado".to_owned()
    } else {
        final_stem.to_owned()
    }
}

fn host_matches(host: &str, domain: &str) -> bool {
    host == domain || host.ends_with(&format!(".{domain}"))
}

fn strip_ascii_prefix_ignore_case<'a>(input: &'a str, prefix: &str) -> Option<&'a str> {
    let head = input.get(..prefix.len())?;
    if head.eq_ignore_ascii_case(prefix) {
        Some(&input[prefix.len()..])
    } else {
        None
    }
}

fn is_windows_reserved_name(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_youtube_variants() {
        let a = parse_audio_url("https://www.youtube.com/watch?v=dQw4w9WgXcQ").unwrap();
        assert_eq!(a.source, AudioUrlSource::YouTube);
        assert_eq!(a.direct_extension, None);

        let b = parse_audio_url("https://youtu.be/dQw4w9WgXcQ?t=12").unwrap();
        assert_eq!(b.source, AudioUrlSource::YouTube);

        let c = parse_audio_url("https://music.youtube.com/watch?v=abc123").unwrap();
        assert_eq!(c.source, AudioUrlSource::YouTube);
    }

    #[test]
    fn classifies_soundcloud_and_other_platforms() {
        let sc = parse_audio_url("https://soundcloud.com/artist/lofi-beat").unwrap();
        assert_eq!(sc.source, AudioUrlSource::SoundCloud);

        let tt = parse_audio_url("https://www.tiktok.com/@creator/video/123456").unwrap();
        assert_eq!(tt.source, AudioUrlSource::SupportedPlatform);
    }

    #[test]
    fn classifies_spotify_track_and_rejects_playlists() {
        let track = parse_audio_url("https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT?si=abc")
            .unwrap();
        assert_eq!(track.source, AudioUrlSource::Spotify);

        let playlist = parse_audio_url("https://open.spotify.com/playlist/37i9dQZF1DXcBWIGoYBM5M");
        assert!(playlist.is_err());

        let album = parse_audio_url("https://open.spotify.com/album/1ATL5GLyefJaxhQzSPVrLX");
        assert!(album.is_err());
    }

    #[test]
    fn classifies_direct_audio_links() {
        let mp3 = parse_audio_url("https://cdn.example.com/music/track_01.mp3?token=xyz").unwrap();
        assert_eq!(mp3.source, AudioUrlSource::DirectAudioFile);
        assert_eq!(mp3.direct_extension, Some("mp3"));

        let wav = parse_audio_url("HTTP://files.example.org/sfx/swoosh.WAV").unwrap();
        assert_eq!(wav.source, AudioUrlSource::DirectAudioFile);
        assert_eq!(wav.direct_extension, Some("wav"));
        assert!(wav.normalized.starts_with("http://"));
    }

    #[test]
    fn rejects_invalid_or_unsafe_urls() {
        assert!(parse_audio_url("").is_err());
        assert!(parse_audio_url("   ").is_err());
        assert!(parse_audio_url("file:///C:/Windows/win.ini").is_err());
        assert!(parse_audio_url("javascript:alert(1)").is_err());
        assert!(parse_audio_url("https://youtube.com/watch?v=1\n--exec").is_err());
        assert!(parse_audio_url("https://-malicious.com/a").is_err());
        assert!(parse_audio_url("https://localhost/audio.mp3").is_err());
    }

    #[test]
    fn sanitizes_audio_filenames_safely() {
        assert_eq!(
            sanitize_audio_filename("  Lo-Fi: Chill / Beats? *2026*  "),
            "Lo-Fi Chill Beats 2026"
        );
        assert_eq!(sanitize_audio_filename("CON"), "audio_importado");
        assert_eq!(sanitize_audio_filename("..."), "audio_importado");
        let long = "a".repeat(120);
        assert_eq!(sanitize_audio_filename(&long).chars().count(), 72);
    }
}
