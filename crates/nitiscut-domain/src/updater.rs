//! Pure domain model and security invariants for application self-updates (TASK-21).
//!
//! This module contains zero network, filesystem, or cryptographic I/O; it defines
//! the release manifest schema, strict SemVer downgrade protection, HTTPS GitHub
//! repository URL validation, SHA-256 format validation, and the [`AppUpdater`] port.

use crate::error::DomainError;
use semver::Version;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Official GitHub repository (`owner/repo`) permitted as the update source.
pub const OFFICIAL_GITHUB_REPO: &str = "luishperna/nitiscut";

/// JSON manifest published alongside every GitHub Release (`latest.json`).
///
/// The exact raw UTF-8 bytes of this file are signed with Ed25519 and stored in
/// `latest.json.sig`. The desktop app verifies the signature before trusting any field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseManifest {
    /// Semantic version of the release (e.g. `"0.2.0"` or `"0.2.0-beta.1"`).
    pub version: String,
    /// Optional ISO-8601 publication timestamp.
    #[serde(default)]
    pub published_at: Option<String>,
    /// Short human-readable release notes shown in Settings -> Sobre.
    #[serde(default)]
    pub notes: String,
    /// Direct HTTPS URL to the Windows x64 Inno Setup installer on GitHub Releases.
    pub windows_x64_url: String,
    /// Expected lowercase hex SHA-256 digest (64 hex chars) of the Windows installer.
    pub windows_x64_sha256: String,
    /// Optional installer size in bytes for UI display and progress estimation.
    #[serde(default)]
    pub windows_x64_size_bytes: Option<u64>,
}

/// Validated metadata for an available update newer than the running application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    /// Target version to install (guaranteed strictly greater than current version).
    pub version: String,
    /// Short release notes.
    pub notes: String,
    /// Validated HTTPS GitHub Releases download URL.
    pub download_url: String,
    /// Normalized lowercase 64-char SHA-256 hex digest.
    pub sha256: String,
    /// Optional expected file size in bytes.
    pub size_bytes: Option<u64>,
}

/// Outcome of checking for a newer NitisCut release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateCheckResult {
    /// The running application is already at or ahead of the latest published release.
    UpToDate {
        /// Currently running version.
        current_version: String,
    },
    /// A newer, verified release is available to download and install.
    Available(UpdateInfo),
}

/// Progress snapshot emitted while downloading a verified update installer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DownloadProgress {
    /// Bytes downloaded so far.
    pub downloaded_bytes: u64,
    /// Total expected bytes, if known from manifest or `Content-Length`.
    pub total_bytes: Option<u64>,
}

impl DownloadProgress {
    /// Returns progress as a clamped `0.0..=1.0` fraction.
    #[must_use]
    pub fn fraction(&self) -> f32 {
        match self.total_bytes {
            Some(total) if total > 0 => {
                (self.downloaded_bytes as f64 / total as f64).clamp(0.0, 1.0) as f32
            }
            _ => 0.0,
        }
    }
}

/// Port for checking, downloading, verifying, and launching application updates.
pub trait AppUpdater: Send + Sync {
    /// Fetches and cryptographically verifies the latest release manifest.
    fn check_for_updates(&self, current_version: &str) -> Result<UpdateCheckResult, DomainError>;

    /// Downloads the installer to a temporary directory and verifies its SHA-256 digest.
    fn download_and_verify(
        &self,
        info: &UpdateInfo,
        on_progress: &mut dyn FnMut(DownloadProgress),
    ) -> Result<PathBuf, DomainError>;
}

/// Strips a leading `'v'` or `'V'` prefix and parses a strict SemVer version.
pub fn parse_semver(raw: &str) -> Result<Version, DomainError> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    Version::parse(trimmed)
        .map_err(|err| DomainError::PortFailure(format!("versão inválida '{raw}': {err}")))
}

/// Returns `true` strictly when `remote` is a newer SemVer release than `current`.
///
/// Prevents downgrade attacks by rejecting equal or older versions.
pub fn is_newer_version(current: &str, remote: &str) -> Result<bool, DomainError> {
    let cur = parse_semver(current)?;
    let rem = parse_semver(remote)?;
    Ok(rem > cur)
}

/// Validates that a download URL points strictly via HTTPS to GitHub Releases of `allowed_repo`.
pub fn validate_release_download_url(url: &str, allowed_repo: &str) -> Result<(), DomainError> {
    let expected_prefix = format!("https://github.com/{allowed_repo}/releases/download/");
    if !url.starts_with(&expected_prefix) {
        return Err(DomainError::PortFailure(format!(
            "URL de download rejeitada por segurança (esperado prefixo '{expected_prefix}')"
        )));
    }
    if url.contains("..") || url.contains('\\') || url.chars().any(char::is_whitespace) {
        return Err(DomainError::PortFailure(
            "URL de download contém caracteres inválidos".to_owned(),
        ));
    }
    let tail = &url[expected_prefix.len()..];
    if !tail.contains('/') || tail.ends_with('/') {
        return Err(DomainError::PortFailure(
            "URL de download incompleta (tag ou nome do arquivo ausente)".to_owned(),
        ));
    }
    Ok(())
}

/// Validates and normalizes a 64-character hex SHA-256 digest to lowercase.
pub fn normalize_sha256_hex(raw: &str) -> Result<String, DomainError> {
    let trimmed = raw.trim();
    if trimmed.len() != 64 || !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(DomainError::PortFailure(
            "SHA-256 inválido no manifesto (esperados 64 caracteres hexadecimais)".to_owned(),
        ));
    }
    Ok(trimmed.to_ascii_lowercase())
}

/// Validates a parsed [`ReleaseManifest`] against `current_version` and `allowed_repo`.
pub fn evaluate_manifest(
    manifest: &ReleaseManifest,
    current_version: &str,
    allowed_repo: &str,
) -> Result<UpdateCheckResult, DomainError> {
    let is_newer = is_newer_version(current_version, &manifest.version)?;
    if !is_newer {
        return Ok(UpdateCheckResult::UpToDate {
            current_version: current_version
                .trim()
                .trim_start_matches(['v', 'V'])
                .to_owned(),
        });
    }

    validate_release_download_url(&manifest.windows_x64_url, allowed_repo)?;
    let sha256 = normalize_sha256_hex(&manifest.windows_x64_sha256)?;

    Ok(UpdateCheckResult::Available(UpdateInfo {
        version: parse_semver(&manifest.version)?.to_string(),
        notes: manifest.notes.trim().to_owned(),
        download_url: manifest.windows_x64_url.clone(),
        sha256,
        size_bytes: manifest.windows_x64_size_bytes,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_manifest(version: &str) -> ReleaseManifest {
        ReleaseManifest {
            version: version.to_owned(),
            published_at: Some("2026-12-23T19:00:00Z".to_owned()),
            notes: "Melhorias na timeline e exportação.".to_owned(),
            windows_x64_url: format!(
                "https://github.com/{OFFICIAL_GITHUB_REPO}/releases/download/v{version}/NitisCut-{version}-windows-x64-setup.exe"
            ),
            windows_x64_sha256: "A".repeat(64),
            windows_x64_size_bytes: Some(42_000_000),
        }
    }

    #[test]
    fn semver_comparison_blocks_downgrade_and_same_version() {
        assert_eq!(is_newer_version("0.1.0-alpha", "0.1.0").ok(), Some(true));
        assert_eq!(is_newer_version("0.1.0", "0.2.0").ok(), Some(true));
        assert_eq!(is_newer_version("0.2.0", "0.2.0").ok(), Some(false));
        assert_eq!(is_newer_version("0.2.0", "0.1.9").ok(), Some(false));
        assert_eq!(is_newer_version("0.2.0", "0.2.0-beta.1").ok(), Some(false));
        assert_eq!(is_newer_version("v0.1.0", "v0.1.1").ok(), Some(true));
    }

    #[test]
    fn download_url_rejects_http_and_foreign_hosts() {
        let valid = "https://github.com/luishperna/nitiscut/releases/download/v0.2.0/NitisCut-0.2.0-windows-x64-setup.exe";
        assert!(validate_release_download_url(valid, OFFICIAL_GITHUB_REPO).is_ok());

        let http_url = "http://github.com/luishperna/nitiscut/releases/download/v0.2.0/setup.exe";
        assert!(validate_release_download_url(http_url, OFFICIAL_GITHUB_REPO).is_err());

        let foreign =
            "https://evil.example.com/luishperna/nitiscut/releases/download/v0.2.0/setup.exe";
        assert!(validate_release_download_url(foreign, OFFICIAL_GITHUB_REPO).is_err());

        let traversal =
            "https://github.com/luishperna/nitiscut/releases/download/v0.2.0/../evil.exe";
        assert!(validate_release_download_url(traversal, OFFICIAL_GITHUB_REPO).is_err());
    }

    #[test]
    fn evaluate_manifest_returns_available_with_normalized_sha256() {
        let manifest = sample_manifest("0.2.0");
        let res = evaluate_manifest(&manifest, "0.1.0-alpha", OFFICIAL_GITHUB_REPO);
        match res {
            Ok(UpdateCheckResult::Available(info)) => {
                assert_eq!(info.version, "0.2.0");
                assert_eq!(info.sha256, "a".repeat(64));
                assert_eq!(info.size_bytes, Some(42_000_000));
            }
            other => panic!("expected Available update, got {other:?}"),
        }
    }

    #[test]
    fn evaluate_manifest_rejects_invalid_sha256() {
        let mut manifest = sample_manifest("0.2.0");
        manifest.windows_x64_sha256 = "not-a-sha256".to_owned();
        assert!(evaluate_manifest(&manifest, "0.1.0-alpha", OFFICIAL_GITHUB_REPO).is_err());
    }

    #[test]
    fn evaluate_manifest_returns_up_to_date_for_older_release() {
        let manifest = sample_manifest("0.1.0-alpha");
        let res = evaluate_manifest(&manifest, "0.2.0", OFFICIAL_GITHUB_REPO);
        assert_eq!(
            res.ok(),
            Some(UpdateCheckResult::UpToDate {
                current_version: "0.2.0".to_owned(),
            })
        );
    }
}
