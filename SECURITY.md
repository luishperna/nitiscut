# Security Policy

## Supported Versions

Security updates are provided for the latest published release on [GitHub Releases](https://github.com/luishperna/nitiscut/releases/latest).

| Version | Supported |
| :--- | :---: |
| Latest release (`v0.1.x` / `Latest`) | ✅ |
| Older releases | ❌ |

## Release Integrity & Self-Updater Security

NitisCut is designed to be **local-first, offline-capable, and telemetry-free**. All media recording, motion detection, and video editing happen locally on your machine.

When you manually trigger an update check (**Settings → Sobre → Verificar atualizações**), NitisCut enforces the following protections before executing any installer:

1. **Strict HTTPS & Repository Pinning:** Manifests and installers are only accepted over HTTPS from `https://github.com/luishperna/nitiscut/releases/`.
2. **Ed25519 Cryptographic Signatures:** Every `latest.json` release manifest is signed in CI with an Ed25519 private key (`latest.json.sig`) and verified strictly against the public key embedded in the binary before any field is trusted.
3. **Downgrade Protection (SemVer):** Updates are only offered when the verified remote version is strictly greater than the running version.
4. **SHA-256 Integrity Verification:** Downloaded installers are hashed while streaming and deleted immediately if the digest does not match the signed manifest.
5. **Reproducible CI Builds:** Official installers are built and signed exclusively via [GitHub Actions](.github/workflows/release.yml).

## Reporting a Vulnerability

Please **do not** open a public GitHub Issue for security vulnerabilities.

Instead, report vulnerabilities privately through **GitHub Security Advisories**:

1. Go to the **Security** tab of `luishperna/nitiscut`.
2. Click **Advisories → Report a vulnerability**.
3. Provide a clear description, reproduction steps, affected version, and potential impact.

You can expect an initial acknowledgment within **72 hours** and coordinated disclosure once a fix is ready.
