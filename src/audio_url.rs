//! Remote audio URL downloader adapter (TASK-23).
//!
//! Supports:
//! - Direct HTTP(S) audio links (`.mp3`, `.wav`, `.m4a`, `.aac`, `.ogg`, `.flac`, `.opus`) via `ureq`.
//! - YouTube, YouTube Music, SoundCloud, TikTok, Bandcamp, Instagram, Vimeo, etc. via `yt-dlp` + `ffmpeg`.
//! - Spotify track URLs resolved via public track metadata (HTML / oEmbed) → YouTube Music search.
//! - Automatic on-demand download of the official standalone `yt-dlp` binary on first use.

use crossbeam_channel::{bounded, RecvTimeoutError};
use nitiscut_domain::{
    sanitize_audio_filename, AudioUrlProgress, AudioUrlSource, DomainError, DownloadedAudio,
    ParsedAudioUrl, RemoteAudioDownloader,
};
use nitiscut_media_io::{
    background_command, build_ytdlp_audio_args, ffprobe_command, managed_tools_dir,
    managed_ytdlp_path, parse_spotify_track_query, parse_ytdlp_output_line, resolve_ffmpeg_binary,
    resolve_ytdlp_binary, ytdlp_official_download_url, YtdlpLineEvent,
};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(12);
const METADATA_READ_TIMEOUT: Duration = Duration::from_secs(15);
const STREAM_READ_TIMEOUT: Duration = Duration::from_secs(180);
const MAX_DIRECT_AUDIO_BYTES: u64 = 250 * 1024 * 1024;
const MAX_YTDLP_BINARY_BYTES: u64 = 64 * 1024 * 1024;
const MAX_METADATA_BYTES: usize = 512 * 1024;

/// Concrete [`RemoteAudioDownloader`] combining `ureq`, `yt-dlp`, and `ffprobe`.
#[derive(Debug, Default, Clone, Copy)]
pub struct LocalRemoteAudioDownloader;

impl RemoteAudioDownloader for LocalRemoteAudioDownloader {
    fn download_audio(
        &self,
        parsed: &ParsedAudioUrl,
        destination_dir: &Path,
        cancel: &AtomicBool,
        on_progress: &mut dyn FnMut(AudioUrlProgress),
    ) -> Result<DownloadedAudio, DomainError> {
        if cancel.load(Ordering::Relaxed) {
            return Err(DomainError::PortFailure("Importação cancelada.".to_owned()));
        }

        fs::create_dir_all(destination_dir).map_err(|err| {
            DomainError::PortFailure(format!(
                "Não foi possível criar a pasta de áudios do projeto: {err}"
            ))
        })?;

        match parsed.source {
            AudioUrlSource::DirectAudioFile => {
                download_direct_audio(parsed, destination_dir, cancel, on_progress)
            }
            AudioUrlSource::YouTube
            | AudioUrlSource::SoundCloud
            | AudioUrlSource::Spotify
            | AudioUrlSource::SupportedPlatform => {
                download_via_ytdlp(parsed, destination_dir, cancel, on_progress)
            }
        }
    }
}

fn build_http_agent(read_timeout: Duration) -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(CONNECT_TIMEOUT)
        .timeout_read(read_timeout)
        .user_agent(&format!("NitisCut/{}", env!("CARGO_PKG_VERSION")))
        .build()
}

fn download_direct_audio(
    parsed: &ParsedAudioUrl,
    destination_dir: &Path,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(AudioUrlProgress),
) -> Result<DownloadedAudio, DomainError> {
    let ext = parsed.direct_extension.unwrap_or("mp3");
    let raw_stem = extract_url_filename_stem(&parsed.normalized);
    let display_title = if raw_stem.is_empty() {
        "Áudio importado".to_owned()
    } else {
        raw_stem.clone()
    };

    on_progress(AudioUrlProgress {
        stage: "Conectando ao arquivo de áudio...".to_owned(),
        title: Some(display_title.clone()),
        progress: 0.05,
        eta_label: "Aguardando resposta...".to_owned(),
    });

    let agent = build_http_agent(STREAM_READ_TIMEOUT);
    let response = agent
        .get(&parsed.normalized)
        .call()
        .map_err(map_http_error)?;

    let total_bytes = response
        .header("Content-Length")
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&b| b > 0);

    if let Some(total) = total_bytes {
        if total > MAX_DIRECT_AUDIO_BYTES {
            return Err(DomainError::PortFailure(
                "O arquivo de áudio excede o limite de 250 MB.".to_owned(),
            ));
        }
    }

    let final_path = allocate_unique_audio_path(destination_dir, &display_title, ext);
    let part_path = destination_dir.join(format!(".nitiscut_dl_{}.part", unique_timestamp_nonce()));

    let mut out_file = File::create(&part_path).map_err(|err| {
        DomainError::PortFailure(format!("Falha ao criar arquivo temporário: {err}"))
    })?;

    let mut reader = response.into_reader();
    let mut buf = [0_u8; 32 * 1024];
    let mut downloaded: u64 = 0;

    loop {
        if cancel.load(Ordering::Relaxed) {
            drop(out_file);
            let _ = fs::remove_file(&part_path);
            return Err(DomainError::PortFailure("Importação cancelada.".to_owned()));
        }

        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) => {
                drop(out_file);
                let _ = fs::remove_file(&part_path);
                return Err(DomainError::PortFailure(format!(
                    "Falha durante o download do áudio: {err}"
                )));
            }
        };

        downloaded = downloaded.saturating_add(n as u64);
        if downloaded > MAX_DIRECT_AUDIO_BYTES {
            drop(out_file);
            let _ = fs::remove_file(&part_path);
            return Err(DomainError::PortFailure(
                "O arquivo de áudio excede o limite de 250 MB.".to_owned(),
            ));
        }

        if let Err(err) = out_file.write_all(&buf[..n]) {
            drop(out_file);
            let _ = fs::remove_file(&part_path);
            return Err(DomainError::PortFailure(format!(
                "Falha ao gravar áudio em disco: {err}"
            )));
        }

        let (progress, eta_label) = match total_bytes {
            Some(total) => {
                let frac = (downloaded as f32 / total as f32).clamp(0.0, 1.0);
                let pct = (frac * 100.0).round() as u32;
                (0.08 + frac * 0.84, format!("{pct}%"))
            }
            None => (
                0.5,
                format!("{:.1} MB baixados", downloaded as f64 / (1024.0 * 1024.0)),
            ),
        };

        on_progress(AudioUrlProgress {
            stage: "Baixando arquivo de áudio...".to_owned(),
            title: Some(display_title.clone()),
            progress,
            eta_label,
        });
    }

    if let Err(err) = out_file.flush() {
        drop(out_file);
        let _ = fs::remove_file(&part_path);
        return Err(DomainError::PortFailure(format!(
            "Falha ao finalizar gravação do áudio: {err}"
        )));
    }
    drop(out_file);

    if downloaded == 0 {
        let _ = fs::remove_file(&part_path);
        return Err(DomainError::PortFailure(
            "O link retornou um arquivo vazio.".to_owned(),
        ));
    }

    on_progress(AudioUrlProgress {
        stage: "Validando áudio baixado...".to_owned(),
        title: Some(display_title.clone()),
        progress: 0.95,
        eta_label: "Quase pronto...".to_owned(),
    });

    let Some(duration_ms) = probe_audio_duration_ms(&part_path) else {
        let _ = fs::remove_file(&part_path);
        return Err(DomainError::PortFailure(
            "O arquivo baixado não é um áudio válido ou está corrompido.".to_owned(),
        ));
    };

    move_file_cleanly(&part_path, &final_path)?;

    on_progress(AudioUrlProgress {
        stage: "Áudio pronto!".to_owned(),
        title: Some(display_title.clone()),
        progress: 1.0,
        eta_label: "Concluído".to_owned(),
    });

    Ok(DownloadedAudio {
        file_path: final_path,
        title: display_title,
        duration_ms: duration_ms.max(250),
        source: parsed.source,
    })
}

fn download_via_ytdlp(
    parsed: &ParsedAudioUrl,
    destination_dir: &Path,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(AudioUrlProgress),
) -> Result<DownloadedAudio, DomainError> {
    let mut resolved_title: Option<String> = None;

    let effective_target = if parsed.source == AudioUrlSource::Spotify {
        on_progress(AudioUrlProgress {
            stage: "Identificando música no Spotify...".to_owned(),
            title: None,
            progress: 0.05,
            eta_label: "Consultando metadados...".to_owned(),
        });
        let (display, search_target) = resolve_spotify_track_target(&parsed.normalized)?;
        resolved_title = Some(display.clone());
        on_progress(AudioUrlProgress {
            stage: "Buscando faixa no YouTube Music...".to_owned(),
            title: Some(display),
            progress: 0.12,
            eta_label: "Localizando áudio...".to_owned(),
        });
        search_target
    } else {
        parsed.normalized.clone()
    };

    if cancel.load(Ordering::Relaxed) {
        return Err(DomainError::PortFailure("Importação cancelada.".to_owned()));
    }

    let ytdlp_bin = ensure_ytdlp_binary(cancel, on_progress)?;

    if cancel.load(Ordering::Relaxed) {
        return Err(DomainError::PortFailure("Importação cancelada.".to_owned()));
    }

    on_progress(AudioUrlProgress {
        stage: "Obtendo informações do link...".to_owned(),
        title: resolved_title.clone(),
        progress: 0.16,
        eta_label: "Conectando...".to_owned(),
    });

    let nonce = unique_timestamp_nonce();
    let temp_prefix = format!(".nitiscut_dl_{nonce}_");
    let output_template = destination_dir.join(format!("{temp_prefix}%(id)s.%(ext)s"));
    let ffmpeg_bin = resolve_ffmpeg_binary();
    let js_runtime = detect_available_js_runtime();
    let args = build_ytdlp_audio_args(
        &effective_target,
        &output_template,
        Some(&ffmpeg_bin),
        js_runtime,
    );

    tracing::info!(
        target: "nitiscut::audio_url",
        source = parsed.source.display_name(),
        ytdlp = %ytdlp_bin.display(),
        js_runtime = ?js_runtime,
        "spawning yt-dlp audio extraction"
    );

    let mut child = background_command(&ytdlp_bin)
        .args(&args)
        .env("PYTHONUTF8", "1")
        .env("PYTHONIOENCODING", "utf-8")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| {
            DomainError::PortFailure(format!(
                "Não foi possível iniciar o motor de download (yt-dlp): {err}"
            ))
        })?;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let (line_tx, line_rx) = bounded::<String>(128);
    let stdout_handle = stdout.map(|out| {
        thread::Builder::new()
            .name("nitiscut-ytdlp-stdout".to_owned())
            .spawn(move || {
                for_each_lossy_line(out, |line| line_tx.send(line).is_ok());
            })
            .ok()
    });

    let stderr_handle = stderr.map(|err_pipe| {
        thread::Builder::new()
            .name("nitiscut-ytdlp-stderr".to_owned())
            .spawn(move || {
                let mut lines: Vec<String> = Vec::new();
                for_each_lossy_line(err_pipe, |line| {
                    if lines.len() >= 25 {
                        lines.remove(0);
                    }
                    lines.push(line);
                    true
                });
                lines.join("\n")
            })
            .ok()
    });

    let mut reported_file: Option<PathBuf> = None;
    let mut cancelled = false;

    loop {
        if cancel.load(Ordering::Relaxed) {
            cancelled = true;
            let _ = child.kill();
            break;
        }

        match line_rx.recv_timeout(Duration::from_millis(120)) {
            Ok(line) => {
                if let Some(ev) = parse_ytdlp_output_line(&line) {
                    match ev {
                        YtdlpLineEvent::Title(t) => {
                            if resolved_title.is_none() || parsed.source != AudioUrlSource::Spotify
                            {
                                resolved_title = Some(t);
                            }
                            on_progress(AudioUrlProgress {
                                stage: "Baixando áudio...".to_owned(),
                                title: resolved_title.clone(),
                                progress: 0.22,
                                eta_label: "Iniciando transferência...".to_owned(),
                            });
                        }
                        YtdlpLineEvent::DownloadProgress { fraction, eta } => {
                            let pct = (fraction * 100.0).round() as u32;
                            let eta_label = if eta.is_empty() {
                                format!("{pct}%")
                            } else {
                                format!("{pct}% · ETA {eta}")
                            };
                            on_progress(AudioUrlProgress {
                                stage: "Baixando áudio...".to_owned(),
                                title: resolved_title.clone(),
                                progress: 0.22 + fraction * 0.62,
                                eta_label,
                            });
                        }
                        YtdlpLineEvent::ExtractingAudio => {
                            on_progress(AudioUrlProgress {
                                stage: "Convertendo áudio para o projeto...".to_owned(),
                                title: resolved_title.clone(),
                                progress: 0.88,
                                eta_label: "Processando com FFmpeg...".to_owned(),
                            });
                        }
                        YtdlpLineEvent::FinalFile(path) => {
                            reported_file = Some(path);
                        }
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }

    let exit_status = child.wait().ok();
    if let Some(Some(h)) = stdout_handle {
        let _ = h.join();
    }
    let stderr_summary = stderr_handle
        .flatten()
        .and_then(|h| h.join().ok())
        .unwrap_or_default();

    if cancelled || cancel.load(Ordering::Relaxed) {
        cleanup_temp_prefix_files(destination_dir, &temp_prefix);
        return Err(DomainError::PortFailure("Importação cancelada.".to_owned()));
    }

    let succeeded = exit_status.is_some_and(|s| s.success());
    if !succeeded {
        cleanup_temp_prefix_files(destination_dir, &temp_prefix);
        tracing::warn!(
            target: "nitiscut::audio_url",
            stderr = %stderr_summary,
            "yt-dlp failed to download audio"
        );
        return Err(DomainError::PortFailure(friendly_ytdlp_error(
            &stderr_summary,
        )));
    }

    let produced_path = reported_file
        .filter(|p| p.is_file())
        .or_else(|| find_temp_prefix_file(destination_dir, &temp_prefix))
        .ok_or_else(|| {
            cleanup_temp_prefix_files(destination_dir, &temp_prefix);
            DomainError::PortFailure(
                "O download terminou, mas o arquivo de áudio não foi encontrado.".to_owned(),
            )
        })?;

    let display_title = resolved_title
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| "Áudio importado".to_owned());

    let ext = produced_path
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty())
        .unwrap_or("m4a");

    let final_path = allocate_unique_audio_path(destination_dir, &display_title, ext);
    move_file_cleanly(&produced_path, &final_path)?;
    cleanup_temp_prefix_files(destination_dir, &temp_prefix);

    on_progress(AudioUrlProgress {
        stage: "Finalizando importação...".to_owned(),
        title: Some(display_title.clone()),
        progress: 0.96,
        eta_label: "Lendo duração...".to_owned(),
    });

    let duration_ms = probe_audio_duration_ms(&final_path).unwrap_or(10_000);

    on_progress(AudioUrlProgress {
        stage: "Áudio pronto!".to_owned(),
        title: Some(display_title.clone()),
        progress: 1.0,
        eta_label: "Concluído".to_owned(),
    });

    Ok(DownloadedAudio {
        file_path: final_path,
        title: display_title,
        duration_ms: duration_ms.max(250),
        source: parsed.source,
    })
}

fn ensure_ytdlp_binary(
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(AudioUrlProgress),
) -> Result<PathBuf, DomainError> {
    let resolved = resolve_ytdlp_binary();
    if resolved.is_file() {
        return Ok(resolved);
    }

    // Check if `yt-dlp` is already reachable on the system PATH.
    if let Ok(output) = background_command(&resolved)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
    {
        if output.success() {
            return Ok(resolved);
        }
    }

    // Download the official standalone binary on demand into NitisCut's managed tools folder.
    let tools_dir = managed_tools_dir();
    fs::create_dir_all(&tools_dir).map_err(|err| {
        DomainError::PortFailure(format!(
            "Não foi possível preparar pasta de ferramentas do NitisCut: {err}"
        ))
    })?;

    let target_path = managed_ytdlp_path();
    let part_path = tools_dir.join(format!(".yt-dlp_{}.part", unique_timestamp_nonce()));
    let download_url = ytdlp_official_download_url();

    tracing::info!(
        target: "nitiscut::audio_url",
        url = download_url,
        dest = %target_path.display(),
        "downloading official standalone yt-dlp binary on first use"
    );

    on_progress(AudioUrlProgress {
        stage: "Preparando motor de download (primeira vez)...".to_owned(),
        title: None,
        progress: 0.04,
        eta_label: "Baixando yt-dlp oficial...".to_owned(),
    });

    let agent = build_http_agent(STREAM_READ_TIMEOUT);
    let response = agent.get(download_url).call().map_err(|err| {
        DomainError::PortFailure(format!(
            "Não foi possível baixar o motor yt-dlp: {}",
            map_http_error_text(err)
        ))
    })?;

    let total_bytes = response
        .header("Content-Length")
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|&b| b > 0);

    let mut out_file = File::create(&part_path)
        .map_err(|err| DomainError::PortFailure(format!("Falha ao salvar motor yt-dlp: {err}")))?;

    let mut reader = response.into_reader();
    let mut buf = [0_u8; 64 * 1024];
    let mut downloaded: u64 = 0;

    loop {
        if cancel.load(Ordering::Relaxed) {
            drop(out_file);
            let _ = fs::remove_file(&part_path);
            return Err(DomainError::PortFailure("Importação cancelada.".to_owned()));
        }

        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) => {
                drop(out_file);
                let _ = fs::remove_file(&part_path);
                return Err(DomainError::PortFailure(format!(
                    "Falha ao baixar motor yt-dlp: {err}"
                )));
            }
        };

        downloaded = downloaded.saturating_add(n as u64);
        if downloaded > MAX_YTDLP_BINARY_BYTES {
            drop(out_file);
            let _ = fs::remove_file(&part_path);
            return Err(DomainError::PortFailure(
                "Tamanho inesperado ao baixar o motor yt-dlp.".to_owned(),
            ));
        }

        if let Err(err) = out_file.write_all(&buf[..n]) {
            drop(out_file);
            let _ = fs::remove_file(&part_path);
            return Err(DomainError::PortFailure(format!(
                "Falha ao gravar motor yt-dlp em disco: {err}"
            )));
        }

        let frac = total_bytes
            .map(|t| (downloaded as f32 / t as f32).clamp(0.0, 1.0))
            .unwrap_or(0.5);
        let pct = (frac * 100.0).round() as u32;
        on_progress(AudioUrlProgress {
            stage: "Preparando motor de download (primeira vez)...".to_owned(),
            title: None,
            progress: 0.04 + frac * 0.12,
            eta_label: format!("yt-dlp · {pct}%"),
        });
    }

    if let Err(err) = out_file.flush() {
        drop(out_file);
        let _ = fs::remove_file(&part_path);
        return Err(DomainError::PortFailure(format!(
            "Falha ao finalizar gravação do motor yt-dlp: {err}"
        )));
    }
    drop(out_file);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&part_path, fs::Permissions::from_mode(0o755));
    }

    move_file_cleanly(&part_path, &target_path)?;
    Ok(target_path)
}

fn resolve_spotify_track_target(spotify_url: &str) -> Result<(String, String), DomainError> {
    let agent = build_http_agent(METADATA_READ_TIMEOUT);

    let encoded_url = percent_encode_query_value(spotify_url);
    let oembed_url = format!("https://open.spotify.com/oembed?url={encoded_url}");
    let oembed_json = fetch_small_text(&agent, &oembed_url).ok();
    let page_html = fetch_small_text(&agent, spotify_url).ok();

    parse_spotify_track_query(oembed_json.as_deref(), page_html.as_deref()).ok_or_else(|| {
        DomainError::PortFailure(
            "Não foi possível ler o título da faixa no Spotify. Tente colar o link diretamente do YouTube ou YouTube Music.".to_owned(),
        )
    })
}

fn fetch_small_text(agent: &ureq::Agent, url: &str) -> Result<String, DomainError> {
    let response = agent.get(url).call().map_err(map_http_error)?;
    let mut reader = response.into_reader().take(MAX_METADATA_BYTES as u64);
    let mut bytes = Vec::new();
    reader
        .read_to_end(&mut bytes)
        .map_err(|err| DomainError::PortFailure(format!("Falha ao ler metadados: {err}")))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

fn percent_encode_query_value(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{:02X}", byte));
        }
    }
    out
}

fn extract_url_filename_stem(url: &str) -> String {
    let without_query = url.split(['?', '#']).next().unwrap_or_default();
    let segment = without_query.rsplit('/').next().unwrap_or_default();
    let stem = segment.rsplit_once('.').map(|(s, _)| s).unwrap_or(segment);
    let decoded = percent_decode_lossy(stem);
    sanitize_audio_filename(&decoded)
}

fn percent_decode_lossy(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex_str, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn allocate_unique_audio_path(dir: &Path, title: &str, ext: &str) -> PathBuf {
    let stem = sanitize_audio_filename(title);
    let clean_ext = ext
        .trim_start_matches('.')
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>();
    let clean_ext = if clean_ext.is_empty() {
        "m4a".to_owned()
    } else {
        clean_ext.to_ascii_lowercase()
    };

    let candidate = dir.join(format!("{stem}.{clean_ext}"));
    if !candidate.exists() {
        return candidate;
    }
    for n in 2..1000 {
        let next = dir.join(format!("{stem}_{n}.{clean_ext}"));
        if !next.exists() {
            return next;
        }
    }
    dir.join(format!("{stem}_{}.{clean_ext}", unique_timestamp_nonce()))
}

fn move_file_cleanly(from: &Path, to: &Path) -> Result<(), DomainError> {
    if to.exists() {
        let _ = fs::remove_file(to);
    }
    match fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(_) => {
            fs::copy(from, to).map_err(|err| {
                DomainError::PortFailure(format!(
                    "Falha ao salvar áudio na pasta do projeto: {err}"
                ))
            })?;
            let _ = fs::remove_file(from);
            Ok(())
        }
    }
}

fn find_temp_prefix_file(dir: &Path, prefix: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            if name.starts_with(prefix) && !name.ends_with(".part") {
                return Some(path);
            }
        }
    }
    None
}

fn cleanup_temp_prefix_files(dir: &Path, prefix: &str) {
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                if name.starts_with(prefix) {
                    let _ = fs::remove_file(path);
                }
            }
        }
    }
}

fn probe_audio_duration_ms(path: &Path) -> Option<u64> {
    let out = ffprobe_command()
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "default=noprint_wrappers=1:nokey=1",
        ])
        .arg(path)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let secs: f64 = text.trim().parse().ok()?;
    if !secs.is_finite() || secs <= 0.0 {
        return None;
    }
    Some((secs * 1000.0).round() as u64)
}

fn unique_timestamp_nonce() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn map_http_error(err: ureq::Error) -> DomainError {
    DomainError::PortFailure(map_http_error_text(err))
}

fn map_http_error_text(err: ureq::Error) -> String {
    match err {
        ureq::Error::Status(404, _) => "Conteúdo não encontrado (HTTP 404).".to_owned(),
        ureq::Error::Status(403, _) => "Acesso negado pelo servidor (HTTP 403).".to_owned(),
        ureq::Error::Status(code, _) => format!("O servidor respondeu com erro HTTP {code}."),
        ureq::Error::Transport(_) => {
            "Sem conexão com a internet ou o servidor não respondeu.".to_owned()
        }
    }
}

fn for_each_lossy_line<R: Read>(reader: R, mut on_line: impl FnMut(String) -> bool) {
    let mut buf_reader = BufReader::new(reader);
    let mut raw = Vec::with_capacity(256);
    loop {
        raw.clear();
        match buf_reader.read_until(b'\n', &mut raw) {
            Ok(0) => break,
            Ok(_) => {
                while matches!(raw.last(), Some(b'\n' | b'\r')) {
                    raw.pop();
                }
                let line = String::from_utf8_lossy(&raw).into_owned();
                if !on_line(line) {
                    break;
                }
            }
            Err(_) => break,
        }
    }
}

fn detect_available_js_runtime() -> Option<&'static str> {
    if is_command_available("deno", "--version") {
        return Some("deno");
    }
    if is_command_available("node", "--version") {
        return Some("node");
    }
    None
}

fn is_command_available(program: &str, version_flag: &str) -> bool {
    background_command(Path::new(program))
        .arg(version_flag)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

fn friendly_ytdlp_error(stderr: &str) -> String {
    let lower = stderr.to_ascii_lowercase();
    if lower.contains("not a bot") || lower.contains("sign in to confirm") {
        return "O YouTube solicitou confirmação de conta (anti-robô) para este link. Tente outro link (ex.: SoundCloud, Bandcamp ou link direto .mp3/.wav) ou tente novamente mais tarde."
            .to_owned();
    }
    if lower.contains("private video") {
        return "Este vídeo é privado e não pode ser baixado.".to_owned();
    }
    if lower.contains("video unavailable") || lower.contains("not available") {
        return "Este conteúdo está indisponível ou restrito por região.".to_owned();
    }
    if lower.contains("age-restricted") || lower.contains("confirm your age") {
        return "Este vídeo possui restrição de idade na plataforma.".to_owned();
    }
    if lower.contains("unsupported url") {
        return "Este site ou formato de link não é suportado para importação de áudio.".to_owned();
    }
    if lower.contains("getaddrinfo") || lower.contains("timed out") || lower.contains("network") {
        return "Falha de conexão durante o download. Verifique sua internet e tente novamente."
            .to_owned();
    }
    let last_err_line = stderr
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("erro desconhecido");
    let cleaned = last_err_line
        .trim()
        .strip_prefix("ERROR:")
        .unwrap_or(last_err_line.trim())
        .trim();
    let compact: String = cleaned.chars().take(180).collect();
    format!("Não foi possível baixar o áudio: {compact}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lossy_line_reader_handles_windows_1252_bytes_without_truncating() {
        let payload =
            b"WARNING: test\r\nERROR: [youtube] id: Sign in to confirm you\x92re not a bot.\r\n";
        let mut collected = Vec::new();
        for_each_lossy_line(&payload[..], |line| {
            collected.push(line);
            true
        });
        assert_eq!(collected.len(), 2);
        let msg = friendly_ytdlp_error(&collected.join("\n"));
        assert!(msg.contains("anti-robô"));
    }
}
