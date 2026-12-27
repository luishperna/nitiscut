//! Secure self-updater adapter backed by GitHub Releases (TASK-21).
//!
//! Security model:
//! 1. Fetches `latest.json` and `latest.json.sig` strictly over HTTPS from the official
//!    GitHub repository (`luishperna/nitiscut`).
//! 2. Verifies the Ed25519 signature (`verify_strict`) of the exact raw bytes of
//!    `latest.json` against the embedded public key **before** trusting any field.
//! 3. Enforces SemVer monotonicity (`remote > current`) to block downgrade attacks.
//! 4. Validates that the installer URL points strictly via HTTPS to GitHub Releases.
//! 5. Streams the installer to `%TEMP%/NitisCut-Updates/` while computing SHA-256 and
//!    deletes the file immediately if the digest does not match.
//! 6. Launches Inno Setup with `/SILENT /CLOSEAPPLICATIONS /RESTARTAPPLICATIONS`.

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use ed25519_dalek::{Signature, VerifyingKey};
use nitiscut_domain::{
    evaluate_manifest, AppUpdater, DomainError, DownloadProgress, ReleaseManifest,
    UpdateCheckResult, UpdateInfo, OFFICIAL_GITHUB_REPO,
};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Base64-encoded 32-byte Ed25519 public key used to verify `latest.json.sig`.
///
/// Generate your keypair once with:
/// `cargo run --example release_signer -- keygen`
///
/// Then paste the public key here (safe to commit in open source!) and save the private
/// key as the `NITISCUT_UPDATE_PRIVATE_KEY` secret in GitHub Actions.
/// Can also be overridden at compile time via the `NITISCUT_UPDATE_PUBLIC_KEY` env var.
const EMBEDDED_UPDATE_PUBLIC_KEY_B64: &str = "CRvEtkJnMvJUtQHC5YhEDXSUCht5JhWYN+nNfFwSChM=";

const MANIFEST_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_MANIFEST_BYTES: usize = 64 * 1024;
const UPDATES_TEMP_SUBDIR: &str = "NitisCut-Updates";

/// Returns the active base64 Ed25519 public key (compile-time env override or embedded constant).
fn configured_public_key_b64() -> &'static str {
    match option_env!("NITISCUT_UPDATE_PUBLIC_KEY") {
        Some(val) if !val.trim().is_empty() => val,
        _ => EMBEDDED_UPDATE_PUBLIC_KEY_B64,
    }
}

/// Concrete [`AppUpdater`] backed by GitHub Releases + Ed25519 + SHA-256.
#[derive(Debug, Clone)]
pub struct GitHubReleaseUpdater {
    repo: String,
    public_key_b64: String,
}

impl Default for GitHubReleaseUpdater {
    fn default() -> Self {
        Self::new(OFFICIAL_GITHUB_REPO, configured_public_key_b64())
    }
}

impl GitHubReleaseUpdater {
    /// Creates an updater bound to `repo` (`owner/repo`) and an Ed25519 base64 public key.
    #[must_use]
    pub fn new(repo: impl Into<String>, public_key_b64: impl Into<String>) -> Self {
        Self {
            repo: repo.into(),
            public_key_b64: public_key_b64.into(),
        }
    }

    fn manifest_url(&self) -> String {
        format!(
            "https://github.com/{}/releases/latest/download/latest.json",
            self.repo
        )
    }

    fn signature_url(&self) -> String {
        format!(
            "https://github.com/{}/releases/latest/download/latest.json.sig",
            self.repo
        )
    }

    fn build_agent(timeout: Duration) -> ureq::Agent {
        ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .timeout_read(timeout)
            .user_agent(&format!("NitisCut/{}", env!("CARGO_PKG_VERSION")))
            .build()
    }

    fn parse_public_key(&self) -> Result<VerifyingKey, DomainError> {
        let trimmed = self.public_key_b64.trim();
        if trimmed.is_empty() {
            return Err(DomainError::PortFailure(
                "Chave pública de atualização ainda não configurada nesta build.".to_owned(),
            ));
        }
        decode_verifying_key(trimmed)
    }
}

impl AppUpdater for GitHubReleaseUpdater {
    fn check_for_updates(&self, current_version: &str) -> Result<UpdateCheckResult, DomainError> {
        let verifying_key = self.parse_public_key()?;
        let agent = Self::build_agent(MANIFEST_TIMEOUT);
        let manifest_url = self.manifest_url();
        let sig_url = self.signature_url();

        tracing::info!(
            target: "nitiscut::updater",
            %current_version,
            %manifest_url,
            %sig_url,
            "fetching remote update manifest and Ed25519 signature"
        );

        let manifest_bytes = fetch_small_bytes(&agent, &manifest_url, MAX_MANIFEST_BYTES)?;
        let sig_bytes = fetch_small_bytes(&agent, &sig_url, 1024)?;
        let sig_b64 = std::str::from_utf8(&sig_bytes).map_err(|_| {
            DomainError::PortFailure(
                "Assinatura da release corrompida (UTF-8 inválido).".to_owned(),
            )
        })?;

        verify_manifest_signature(&verifying_key, &manifest_bytes, sig_b64)?;
        tracing::info!(
            target: "nitiscut::updater",
            manifest_bytes = manifest_bytes.len(),
            "Ed25519 manifest signature verified strictly"
        );

        let manifest: ReleaseManifest = serde_json::from_slice(&manifest_bytes).map_err(|err| {
            DomainError::PortFailure(format!("Manifesto de atualização inválido: {err}"))
        })?;

        tracing::info!(
            target: "nitiscut::updater",
            remote_version = %manifest.version,
            %current_version,
            "evaluated remote release manifest"
        );
        evaluate_manifest(&manifest, current_version, &self.repo)
    }

    fn download_and_verify(
        &self,
        info: &UpdateInfo,
        on_progress: &mut dyn FnMut(DownloadProgress),
    ) -> Result<PathBuf, DomainError> {
        let started = std::time::Instant::now();
        // Re-validate URL and SHA-256 defensively before touching disk or network.
        nitiscut_domain::validate_release_download_url(&info.download_url, &self.repo)?;
        let expected_sha256 = nitiscut_domain::normalize_sha256_hex(&info.sha256)?;

        let target_dir = updates_temp_dir();
        fs::create_dir_all(&target_dir).map_err(|err| {
            DomainError::PortFailure(format!(
                "Não foi possível preparar pasta temporária de atualização: {err}"
            ))
        })?;

        let safe_version: String = info
            .version
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
            .collect();
        let file_name = format!("NitisCut-{safe_version}-windows-x64-setup.exe");
        let partial_path = target_dir.join(format!("{file_name}.part"));
        let final_path = target_dir.join(file_name);

        tracing::info!(
            target: "nitiscut::updater",
            version = %info.version,
            url = %info.download_url,
            dest = %final_path.display(),
            "starting verified installer download"
        );

        let agent = Self::build_agent(DOWNLOAD_TIMEOUT);
        let response = agent
            .get(&info.download_url)
            .call()
            .map_err(map_ureq_error)?;

        let content_length = response
            .header("Content-Length")
            .and_then(|v| v.parse::<u64>().ok())
            .or(info.size_bytes);
        tracing::info!(
            target: "nitiscut::updater",
            http_status = response.status(),
            content_length = ?content_length,
            "installer HTTP stream opened"
        );

        let mut reader = response.into_reader();
        let mut out_file = File::create(&partial_path).map_err(|err| {
            DomainError::PortFailure(format!("Falha ao criar arquivo temporário: {err}"))
        })?;

        let mut hasher = Sha256::new();
        let mut buf = [0_u8; 64 * 1024];
        let mut downloaded: u64 = 0;

        loop {
            let n = match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(err) => {
                    drop(out_file);
                    let _ = fs::remove_file(&partial_path);
                    return Err(DomainError::PortFailure(format!(
                        "Falha durante o download da atualização: {err}"
                    )));
                }
            };

            if let Err(err) = out_file.write_all(&buf[..n]) {
                drop(out_file);
                let _ = fs::remove_file(&partial_path);
                return Err(DomainError::PortFailure(format!(
                    "Falha ao gravar instalador em disco: {err}"
                )));
            }

            hasher.update(&buf[..n]);
            downloaded = downloaded.saturating_add(n as u64);
            on_progress(DownloadProgress {
                downloaded_bytes: downloaded,
                total_bytes: content_length,
            });
        }

        if let Err(err) = out_file.flush() {
            drop(out_file);
            let _ = fs::remove_file(&partial_path);
            return Err(DomainError::PortFailure(format!(
                "Falha ao finalizar gravação do instalador: {err}"
            )));
        }
        drop(out_file);

        let actual_sha256 = hex_encode_lower(&hasher.finalize());
        if !constant_time_eq(actual_sha256.as_bytes(), expected_sha256.as_bytes()) {
            tracing::error!(
                target: "nitiscut::updater",
                expected = %expected_sha256,
                actual = %actual_sha256,
                downloaded_bytes = downloaded,
                "installer SHA-256 mismatch; discarding downloaded file"
            );
            let _ = fs::remove_file(&partial_path);
            return Err(DomainError::PortFailure(
                "Verificação de segurança falhou (SHA-256 não confere). Arquivo descartado."
                    .to_owned(),
            ));
        }

        if final_path.exists() {
            let _ = fs::remove_file(&final_path);
        }
        fs::rename(&partial_path, &final_path).map_err(|err| {
            let _ = fs::remove_file(&partial_path);
            DomainError::PortFailure(format!("Falha ao finalizar arquivo de instalação: {err}"))
        })?;

        tracing::info!(
            target: "nitiscut::updater",
            downloaded_bytes = downloaded,
            elapsed_ms = started.elapsed().as_millis(),
            sha256 = %actual_sha256,
            installer = %final_path.display(),
            "installer downloaded and SHA-256 verified successfully"
        );

        Ok(final_path)
    }
}

/// Decodes a base64-encoded 32-byte Ed25519 verifying (public) key.
pub fn decode_verifying_key(public_key_b64: &str) -> Result<VerifyingKey, DomainError> {
    let raw = BASE64.decode(public_key_b64.trim()).map_err(|_| {
        DomainError::PortFailure("Chave pública Ed25519 inválida (base64).".to_owned())
    })?;
    let bytes: [u8; 32] = raw.try_into().map_err(|_| {
        DomainError::PortFailure("Chave pública Ed25519 deve ter 32 bytes.".to_owned())
    })?;
    VerifyingKey::from_bytes(&bytes)
        .map_err(|_| DomainError::PortFailure("Chave pública Ed25519 malformada.".to_owned()))
}

/// Verifies a base64-encoded Ed25519 signature over the exact raw bytes of `latest.json`.
pub fn verify_manifest_signature(
    verifying_key: &VerifyingKey,
    manifest_bytes: &[u8],
    signature_b64: &str,
) -> Result<(), DomainError> {
    let sig_raw = BASE64.decode(signature_b64.trim()).map_err(|_| {
        DomainError::PortFailure("Assinatura da atualização inválida (base64).".to_owned())
    })?;
    let sig_bytes: [u8; 64] = sig_raw.try_into().map_err(|_| {
        DomainError::PortFailure("Assinatura Ed25519 deve ter 64 bytes.".to_owned())
    })?;
    let signature = Signature::from_bytes(&sig_bytes);
    verifying_key
        .verify_strict(manifest_bytes, &signature)
        .map_err(|_| {
            DomainError::PortFailure(
                "Assinatura digital da atualização inválida! Atualização bloqueada por segurança."
                    .to_owned(),
            )
        })
}

/// Builds the Inno Setup CLI arguments as discrete OS tokens (safe for direct `CreateProcessW`
/// execution without any shell quote-parsing ambiguity).
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn build_installer_args(is_program_files: bool, log_path: &Path) -> Vec<String> {
    let scope_flag = if is_program_files {
        "/ALLUSERS"
    } else {
        "/CURRENTUSER"
    };
    vec![
        "/SP-".to_owned(),
        "/SILENT".to_owned(),
        "/NORESTART".to_owned(),
        "/CLOSEAPPLICATIONS".to_owned(),
        "/FORCECLOSEAPPLICATIONS".to_owned(),
        scope_flag.to_owned(),
        format!("/LOG={}", log_path.display()),
    ]
}

/// Builds a PowerShell `Start-Process` script (which invokes Win32 `ShellExecuteExW` cleanly)
/// used when UAC elevation (`Program Files` or Win32 error 740) is required.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
fn build_elevated_powershell_command(installer_path: &Path, args: &[String]) -> String {
    let ps_quote = |s: &str| format!("'{}'", s.replace('\'', "''"));
    let file_literal = ps_quote(&installer_path.to_string_lossy());
    let arg_literals: Vec<String> = args
        .iter()
        .map(|arg| {
            let escaped = if arg.contains(' ') {
                format!("\"{}\"", arg.replace('"', ""))
            } else {
                arg.clone()
            };
            ps_quote(&escaped)
        })
        .collect();
    format!(
        "Start-Process -FilePath {file_literal} -ArgumentList @({}) -Verb RunAs",
        arg_literals.join(", ")
    )
}

/// Launches the verified Windows Inno Setup installer in detached silent upgrade mode
/// directly via `CreateProcessW` (bypassing `cmd.exe` quote-stripping bugs), with automatic
/// PowerShell `Start-Process -Verb RunAs` fallback when UAC elevation is needed.
#[cfg(target_os = "windows")]
pub fn launch_installer(installer_path: &Path) -> Result<(), DomainError> {
    use std::os::windows::process::CommandExt;

    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    // CRITICAL: Must break away from NitisCut's `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` job
    // object; otherwise Windows terminates the installer the instant NitisCut quits!
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    const ERROR_ELEVATION_REQUIRED: i32 = 740;

    if !installer_path.is_file() {
        return Err(DomainError::PortFailure(format!(
            "Instalador baixado não encontrado em: {}",
            installer_path.display()
        )));
    }

    let current_exe = std::env::current_exe().ok();
    let is_program_files = current_exe
        .as_ref()
        .map(|p| {
            let s = p.to_string_lossy().to_ascii_lowercase();
            s.contains("\\program files\\") || s.contains("\\program files (x86)\\")
        })
        .unwrap_or(false);
    let log_path = crate::diagnostics::active_session_dir().join("inno_setup.log");
    let args = build_installer_args(is_program_files, &log_path);

    tracing::info!(
        target: "nitiscut::updater",
        installer = %installer_path.display(),
        current_exe = ?current_exe,
        is_program_files,
        inno_log = %log_path.display(),
        ?args,
        "launching Inno Setup updater with CREATE_BREAKAWAY_FROM_JOB"
    );

    let launch_elevated = || -> Result<(), DomainError> {
        let script = build_elevated_powershell_command(installer_path, &args);
        tracing::info!(
            target: "nitiscut::updater",
            "launching elevated installer via PowerShell Start-Process -Verb RunAs"
        );
        let status = std::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-Command",
                &script,
            ])
            .creation_flags(CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB)
            .status()
            .map_err(|err| {
                DomainError::PortFailure(format!(
                    "Não foi possível iniciar o instalador com elevação: {err}"
                ))
            })?;
        tracing::info!(
            target: "nitiscut::updater",
            exit_status = %status,
            "elevated launcher command completed"
        );
        if !status.success() {
            return Err(DomainError::PortFailure(
                "A instalação foi cancelada ou bloqueada pelo Controle de Conta de Usuário (UAC)."
                    .to_owned(),
            ));
        }
        Ok(())
    };

    if is_program_files {
        return launch_elevated();
    }

    match std::process::Command::new(installer_path)
        .args(&args)
        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB)
        .spawn()
    {
        Ok(child) => {
            tracing::info!(
                target: "nitiscut::updater",
                installer_pid = child.id(),
                "spawned detached Inno Setup installer successfully"
            );
            Ok(())
        }
        Err(err) if err.raw_os_error() == Some(ERROR_ELEVATION_REQUIRED) => {
            tracing::warn!(
                target: "nitiscut::updater",
                "direct spawn returned ERROR_ELEVATION_REQUIRED (740); falling back to UAC elevation"
            );
            launch_elevated()
        }
        Err(err) => {
            tracing::error!(
                target: "nitiscut::updater",
                error = %err,
                os_error = ?err.raw_os_error(),
                "CreateProcessW failed to launch installer"
            );
            Err(DomainError::PortFailure(format!(
                "Não foi possível iniciar o instalador: {err}"
            )))
        }
    }
}

/// Non-Windows fallback: reports that automated installer execution is Windows-only for now.
#[cfg(not(target_os = "windows"))]
pub fn launch_installer(_installer_path: &Path) -> Result<(), DomainError> {
    Err(DomainError::PortFailure(
        "Instalação automática disponível apenas no Windows.".to_owned(),
    ))
}

/// Best-effort cleanup of leftover installer files from previous updates on startup.
pub fn cleanup_stale_installers() {
    let dir = updates_temp_dir();
    let Ok(entries) = fs::read_dir(&dir) else {
        return;
    };
    let now = std::time::SystemTime::now();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        // Keep install.log for troubleshooting and avoid deleting an installer launched seconds ago.
        let is_log = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("log"));
        if is_log {
            continue;
        }
        let is_recent = path
            .metadata()
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| now.duration_since(t).ok())
            .is_some_and(|age| age < Duration::from_secs(120));
        if !is_recent {
            let _ = fs::remove_file(path);
        }
    }
}

fn updates_temp_dir() -> PathBuf {
    std::env::temp_dir().join(UPDATES_TEMP_SUBDIR)
}

fn fetch_small_bytes(
    agent: &ureq::Agent,
    url: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, DomainError> {
    let response = agent.get(url).call().map_err(map_ureq_error)?;
    let mut reader = response.into_reader().take((max_bytes as u64) + 1);
    let mut buf = Vec::new();
    reader
        .read_to_end(&mut buf)
        .map_err(|err| DomainError::PortFailure(format!("Falha ao ler resposta remota: {err}")))?;
    if buf.len() > max_bytes {
        return Err(DomainError::PortFailure(
            "Resposta de atualização excedeu o limite seguro de tamanho.".to_owned(),
        ));
    }
    Ok(buf)
}

fn map_ureq_error(err: ureq::Error) -> DomainError {
    match err {
        ureq::Error::Status(404, _) => DomainError::PortFailure(
            "Nenhuma versão publicada encontrada ainda no GitHub Releases.".to_owned(),
        ),
        ureq::Error::Status(code, _) => DomainError::PortFailure(format!(
            "Servidor de atualizações respondeu com HTTP {code}."
        )),
        ureq::Error::Transport(_) => DomainError::PortFailure(
            "Sem conexão com o GitHub. Verifique sua internet e tente novamente.".to_owned(),
        ),
    }
}

fn hex_encode_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    #[test]
    fn ed25519_signature_accepts_valid_manifest_and_rejects_tampering() {
        let secret_bytes = [42_u8; 32];
        let signing_key = SigningKey::from_bytes(&secret_bytes);
        let pub_b64 = BASE64.encode(signing_key.verifying_key().to_bytes());
        let verifying_key = decode_verifying_key(&pub_b64).expect("valid public key");

        let manifest_bytes = br#"{"version":"0.2.0","notes":"ok","windows_x64_url":"https://github.com/luishperna/nitiscut/releases/download/v0.2.0/setup.exe","windows_x64_sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#;
        let signature = signing_key.sign(manifest_bytes);
        let sig_b64 = BASE64.encode(signature.to_bytes());

        assert!(verify_manifest_signature(&verifying_key, manifest_bytes, &sig_b64).is_ok());

        // Flipping a single byte must immediately fail strict signature verification.
        let mut tampered = manifest_bytes.to_vec();
        tampered[15] = b'9';
        assert!(verify_manifest_signature(&verifying_key, &tampered, &sig_b64).is_err());

        // Different key must also fail.
        let other_key = SigningKey::from_bytes(&[7_u8; 32]).verifying_key();
        assert!(verify_manifest_signature(&other_key, manifest_bytes, &sig_b64).is_err());
    }

    #[test]
    fn hex_and_constant_time_eq_work_as_expected() {
        let digest = Sha256::digest(b"nitiscut");
        let hex = hex_encode_lower(&digest);
        assert_eq!(hex.len(), 64);
        assert!(constant_time_eq(hex.as_bytes(), hex.as_bytes()));
        assert!(!constant_time_eq(hex.as_bytes(), "0".repeat(64).as_bytes()));
    }

    #[test]
    fn builds_inno_setup_args_and_elevated_powershell_command() {
        let log_with_space = Path::new(r"C:\Users\Luis Henrique\AppData\Local\Temp\install.log");
        let user_args = build_installer_args(false, log_with_space);
        assert!(user_args.contains(&"/CURRENTUSER".to_owned()));
        assert!(user_args.contains(&"/FORCECLOSEAPPLICATIONS".to_owned()));
        assert!(user_args
            .iter()
            .any(|a| a == r"/LOG=C:\Users\Luis Henrique\AppData\Local\Temp\install.log"));

        let admin_args = build_installer_args(true, log_with_space);
        assert!(admin_args.contains(&"/ALLUSERS".to_owned()));

        let ps = build_elevated_powershell_command(
            Path::new(r"C:\Temp\NitisCut-0.2.3-windows-x64-setup.exe"),
            &admin_args,
        );
        assert!(
            ps.contains("Start-Process -FilePath 'C:\\Temp\\NitisCut-0.2.3-windows-x64-setup.exe'")
        );
        assert!(ps.contains("-Verb RunAs"));
    }
}
