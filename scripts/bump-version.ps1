<#
.SYNOPSIS
    Bumps the NitisCut Semantic Version (MAJOR.MINOR.PATCH) across all project files.

.EXAMPLE
    .\scripts\bump-version.ps1 patch
    .\scripts\bump-version.ps1 minor
    .\scripts\bump-version.ps1 major
    .\scripts\bump-version.ps1 0.2.0
#>

[CmdletBinding()]
param(
    [Parameter(Mandatory = $true, Position = 0)]
    [string]$Target
)

$ErrorActionPreference = "Stop"

$RepoRoot = Resolve-Path (Join-Path $PSScriptRoot "..")
$CargoTomlPath = Join-Path $RepoRoot "Cargo.toml"
$AppSlintPath = Join-Path $RepoRoot "ui\app.slint"
$IssPath = Join-Path $RepoRoot "packaging\windows\nitis-cut.iss"

# 1. Read current workspace version from Cargo.toml (UTF-8 explicit for Windows PowerShell 5.1 safety)
$utf8NoBom = [System.Text.UTF8Encoding]::new($false)
$cargoContent = [System.IO.File]::ReadAllText($CargoTomlPath, $utf8NoBom)
if ($cargoContent -notmatch '(?m)^version\s*=\s*"([^"]+)"') {
    throw "Could not find workspace version in Cargo.toml"
}
$currentVersion = $Matches[1]

# Parse current MAJOR.MINOR.PATCH (ignoring optional pre-release suffix)
if ($currentVersion -notmatch '^(\d+)\.(\d+)\.(\d+)(?:-[0-9A-Za-z.-]+)?$') {
    throw "Current version '$currentVersion' is not valid SemVer."
}
$major = [int]$Matches[1]
$minor = [int]$Matches[2]
$patch = [int]$Matches[3]

# 2. Compute new version
switch ($Target.ToLowerInvariant()) {
    "major" { $newVersion = "$($major + 1).0.0" }
    "minor" { $newVersion = "$major.$($minor + 1).0" }
    "patch" { $newVersion = "$major.$minor.$($patch + 1)" }
    default {
        $cleaned = $Target.Trim().TrimStart('v', 'V')
        if ($cleaned -notmatch '^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?$') {
            throw "Invalid target '$Target'. Use 'major', 'minor', 'patch', or a SemVer like '0.2.0'."
        }
        $newVersion = $cleaned
    }
}

if ($newVersion -eq $currentVersion) {
    Write-Host "Version is already $currentVersion. Nothing to update." -ForegroundColor Yellow
    exit 0
}

Write-Host "==> Bumping NitisCut version: $currentVersion -> $newVersion" -ForegroundColor Cyan

function Update-FilePattern {
    param(
        [string]$Path,
        [string]$Pattern,
        [string]$Replacement
    )
    $raw = [System.IO.File]::ReadAllText($Path, $utf8NoBom)
    $updated = [regex]::Replace($raw, $Pattern, $Replacement, 1)
    if ($updated -eq $raw) {
        throw "Failed to update version in $Path (pattern not matched)."
    }
    [System.IO.File]::WriteAllText($Path, $updated, $utf8NoBom)
    Write-Host "    Updated $(Resolve-Path -Relative $Path)" -ForegroundColor Green
}

Push-Location $RepoRoot
try {
    # 3. Update Cargo.toml, ui/app.slint, and packaging/windows/nitis-cut.iss
    Update-FilePattern `
        -Path $CargoTomlPath `
        -Pattern '(?m)^(version\s*=\s*")[^"]+(")' `
        -Replacement "`${1}$newVersion`${2}"

    Update-FilePattern `
        -Path $AppSlintPath `
        -Pattern '(?m)^(    in-out property <string> app-version:\s*")[^"]+(";)' `
        -Replacement "`${1}$newVersion`${2}"

    Update-FilePattern `
        -Path $IssPath `
        -Pattern '(?m)^(  #define MyAppVersion ")[^"]+(")' `
        -Replacement "`${1}$newVersion`${2}"

    # 4. Sync Cargo.lock (omit --no-deps so Cargo actually refreshes workspace member versions in Cargo.lock)
    Write-Host "==> Syncing Cargo.lock..." -ForegroundColor Cyan
    cargo metadata --format-version 1 --offline | Out-Null
    if ($LASTEXITCODE -ne 0) {
        cargo metadata --format-version 1 | Out-Null
    }
    if ($LASTEXITCODE -ne 0) {
        throw "cargo metadata failed while syncing Cargo.lock"
    }
}
finally {
    Pop-Location
}

Write-Host ""
Write-Host "Version bumped to $newVersion successfully!" -ForegroundColor Green
Write-Host ""
Write-Host "Next steps to publish the GitHub Release:" -ForegroundColor Cyan
Write-Host "  git add Cargo.toml Cargo.lock ui/app.slint packaging/windows/nitis-cut.iss"
Write-Host "  git commit -m `"chore(release): bump version to v$newVersion`""
Write-Host "  git tag -a v$newVersion -m `"Release v$newVersion`""
Write-Host "  git push origin main --follow-tags"
