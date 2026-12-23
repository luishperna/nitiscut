//! Helper CLI for generating Ed25519 signing keys and signed `latest.json` manifests (TASK-21).
//!
//! Usage:
//! - Generate a new keypair once:
//!   `cargo run --example release_signer -- keygen`
//!
//! - Generate and sign `latest.json` + `latest.json.sig` (reads `NITISCUT_UPDATE_PRIVATE_KEY`):
//!   `cargo run --example release_signer -- generate-manifest \
//!     --version 0.2.0 \
//!     --installer dist/windows/NitisCut-0.2.0-windows-x64-setup.exe \
//!     --url https://github.com/luishperna/nitiscut/releases/download/v0.2.0/NitisCut-0.2.0-windows-x64-setup.exe \
//!     --notes "Novidades da versão" \
//!     --out-manifest dist/windows/latest.json \
//!     --out-sig dist/windows/latest.json.sig`

use anyhow::{bail, Context, Result};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use ed25519_dalek::{Signer, SigningKey};
use nitiscut_domain::{
    parse_semver, validate_release_download_url, ReleaseManifest, OFFICIAL_GITHUB_REPO,
};
use rand_core::{OsRng, RngCore};
use sha2::{Digest, Sha256};
use std::env;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

fn main() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("keygen") => cmd_keygen(),
        Some("generate-manifest") => cmd_generate_manifest(&args[1..]),
        _ => {
            eprintln!("Usage:");
            eprintln!("  release_signer keygen");
            eprintln!(
                "  release_signer generate-manifest --version <VER> --installer <PATH> --url <URL> [--notes <TEXT>] --out-manifest <PATH> --out-sig <PATH>"
            );
            bail!("invalid subcommand");
        }
    }
}

fn cmd_keygen() -> Result<()> {
    let mut secret = [0_u8; 32];
    OsRng.fill_bytes(&mut secret);
    let signing_key = SigningKey::from_bytes(&secret);
    let verifying_key = signing_key.verifying_key();

    let private_b64 = BASE64.encode(signing_key.to_bytes());
    let public_b64 = BASE64.encode(verifying_key.to_bytes());

    println!("=== NitisCut Ed25519 Release Signing Keypair ===");
    println!();
    println!("1. PUBLIC KEY (safe to commit in src/updater.rs -> EMBEDDED_UPDATE_PUBLIC_KEY_B64):");
    println!("   {public_b64}");
    println!();
    println!("2. PRIVATE KEY (KEEP SECRET! Add to GitHub -> Settings -> Secrets -> Actions as NITISCUT_UPDATE_PRIVATE_KEY):");
    println!("   {private_b64}");
    println!();
    Ok(())
}

fn cmd_generate_manifest(args: &[String]) -> Result<()> {
    let version = require_flag(args, "--version")?;
    let installer_path = require_flag(args, "--installer")?;
    let url = require_flag(args, "--url")?;
    let out_manifest = require_flag(args, "--out-manifest")?;
    let out_sig = require_flag(args, "--out-sig")?;
    let notes = optional_flag(args, "--notes").unwrap_or_default();

    let clean_version = parse_semver(&version)
        .map_err(|e| anyhow::anyhow!("{e}"))?
        .to_string();
    validate_release_download_url(&url, OFFICIAL_GITHUB_REPO)
        .map_err(|e| anyhow::anyhow!("{e}"))?;

    let private_b64 = env::var("NITISCUT_UPDATE_PRIVATE_KEY")
        .context("NITISCUT_UPDATE_PRIVATE_KEY environment variable is not set")?;
    let private_raw = BASE64
        .decode(private_b64.trim())
        .context("NITISCUT_UPDATE_PRIVATE_KEY is not valid base64")?;
    let private_bytes: [u8; 32] = private_raw
        .try_into()
        .map_err(|_| anyhow::anyhow!("NITISCUT_UPDATE_PRIVATE_KEY must decode to 32 bytes"))?;
    let signing_key = SigningKey::from_bytes(&private_bytes);

    let (sha256_hex, size_bytes) = hash_file(Path::new(&installer_path))?;

    let manifest = ReleaseManifest {
        version: clean_version,
        published_at: Some(chrono::Utc::now().to_rfc3339()),
        notes,
        windows_x64_url: url,
        windows_x64_sha256: sha256_hex,
        windows_x64_size_bytes: Some(size_bytes),
    };

    let manifest_bytes =
        serde_json::to_vec_pretty(&manifest).context("failed to serialize ReleaseManifest")?;
    let signature = signing_key.sign(&manifest_bytes);

    // Self-verify before writing files to disk.
    signing_key
        .verifying_key()
        .verify_strict(&manifest_bytes, &signature)
        .context("internal signature self-check failed")?;

    let sig_b64 = BASE64.encode(signature.to_bytes());

    fs::write(&out_manifest, &manifest_bytes)
        .with_context(|| format!("failed to write manifest to {out_manifest}"))?;
    fs::write(&out_sig, sig_b64.as_bytes())
        .with_context(|| format!("failed to write signature to {out_sig}"))?;

    println!("Generated signed manifest: {out_manifest}");
    println!("Generated Ed25519 signature: {out_sig}");
    println!("Installer SHA-256: {}", manifest.windows_x64_sha256);
    println!("Installer size:    {size_bytes} bytes");
    Ok(())
}

fn require_flag(args: &[String], name: &str) -> Result<String> {
    optional_flag(args, name).with_context(|| format!("missing required flag {name}"))
}

fn optional_flag(args: &[String], name: &str) -> Option<String> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == name {
            return iter.next().cloned();
        }
    }
    None
}

fn hash_file(path: &Path) -> Result<(String, u64)> {
    let mut file = File::open(path)
        .with_context(|| format!("failed to open installer at {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0_u8; 64 * 1024];
    let mut total = 0_u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total = total.saturating_add(n as u64);
    }
    let digest = hasher.finalize();
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut hex = String::with_capacity(64);
    for &b in &digest {
        hex.push(HEX[(b >> 4) as usize] as char);
        hex.push(HEX[(b & 0x0f) as usize] as char);
    }
    Ok((hex, total))
}
