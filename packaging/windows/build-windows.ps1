<#
.SYNOPSIS
    Builds NitisCut in release mode and packages a Windows x64 installer (Inno Setup)
    with bundled ffmpeg.exe and ffprobe.exe.

.EXAMPLE
    .\packaging\windows\build-windows.ps1

.EXAMPLE
    .\packaging\windows\build-windows.ps1 -FfmpegDir "C:\path\to\ffmpeg\bin"
#>
[CmdletBinding()]
param(
    [string]$FfmpegDir = "",
    [switch]$SkipCargoBuild
)

$ErrorActionPreference = "Stop"

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
Push-Location $RepoRoot

try {
    # 1. Read workspace version from Cargo.toml
    $cargoToml = Get-Content (Join-Path $RepoRoot "Cargo.toml") -Raw
    if ($cargoToml -match '(?m)^version\s*=\s*"([^"]+)"') {
        $Version = $Matches[1]
    } else {
        throw "Could not parse workspace version from Cargo.toml"
    }

    Write-Host "==> Packaging NitisCut v$Version (Windows x64)" -ForegroundColor Cyan

    # 2. Build release binary
    if (-not $SkipCargoBuild) {
        Write-Host "==> Running cargo build --release..." -ForegroundColor Cyan
        & cargo build --release
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build --release failed with exit code $LASTEXITCODE"
        }
    }

    $AppExe = Join-Path $RepoRoot "target\release\nitis-cut.exe"
    if (-not (Test-Path $AppExe)) {
        throw "Release binary not found at $AppExe"
    }

    # 3. Locate ffmpeg.exe and ffprobe.exe
    function Resolve-ToolPath {
        param([string]$ToolName, [string]$PreferredDir)
        if ($PreferredDir) {
            $candidate = Join-Path $PreferredDir "$ToolName.exe"
            if (Test-Path $candidate) { return $candidate }
        }
        $prevPref = $ErrorActionPreference
        $ErrorActionPreference = "Continue"
        $found = & where.exe $ToolName 2>$null | Select-Object -First 1
        $ErrorActionPreference = $prevPref
        if ($found -and (Test-Path $found)) {
            return $found
        }
        throw "Could not find $ToolName.exe. Add it to PATH or pass -FfmpegDir <folder>."
    }

    $FfmpegExe = Resolve-ToolPath -ToolName "ffmpeg" -PreferredDir $FfmpegDir
    $FfprobeExe = Resolve-ToolPath -ToolName "ffprobe" -PreferredDir $FfmpegDir

    Write-Host "    Using ffmpeg:  $FfmpegExe"
    Write-Host "    Using ffprobe: $FfprobeExe"

    # 4. Stage release files
    $DistRoot = Join-Path $RepoRoot "dist\windows"
    $StageDir = Join-Path $DistRoot "NitisCut-$Version-windows-x64"
    if (Test-Path $StageDir) {
        Remove-Item $StageDir -Recurse -Force
    }
    New-Item -ItemType Directory -Path $StageDir -Force | Out-Null

    Copy-Item $AppExe (Join-Path $StageDir "nitis-cut.exe")
    Copy-Item $FfmpegExe (Join-Path $StageDir "ffmpeg.exe")
    Copy-Item $FfprobeExe (Join-Path $StageDir "ffprobe.exe")
    Copy-Item (Join-Path $RepoRoot "LICENSE") (Join-Path $StageDir "LICENSE")

    Write-Host "==> Staged files in: $StageDir" -ForegroundColor Green

    # 5. Build single-file installer with Inno Setup 6 (if installed)
    $prevPref = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    $isccFromPath = & where.exe iscc 2>$null | Select-Object -First 1
    $ErrorActionPreference = $prevPref

    $IsccCandidates = @(
        $isccFromPath,
        "C:\Program Files (x86)\Inno Setup 6\ISCC.exe",
        "C:\Program Files\Inno Setup 6\ISCC.exe",
        (Join-Path $env:LOCALAPPDATA "Programs\Inno Setup 6\ISCC.exe")
    ) | Where-Object { $_ -and (Test-Path $_) }

    $IsccExe = $IsccCandidates | Select-Object -First 1

    if ($IsccExe) {
        Write-Host "==> Building Windows installer via Inno Setup ($IsccExe)..." -ForegroundColor Cyan
        $IssPath = Join-Path $PSScriptRoot "nitis-cut.iss"
        & $IsccExe "/DMyAppVersion=$Version" "/DStagingDir=$StageDir" "/DOutputDirPath=$DistRoot" $IssPath
        if ($LASTEXITCODE -ne 0) {
            throw "Inno Setup compilation failed with exit code $LASTEXITCODE"
        }

        $InstallerPath = Join-Path $DistRoot "NitisCut-$Version-windows-x64-setup.exe"
        Write-Host ""
        Write-Host "Installer ready: $InstallerPath" -ForegroundColor Green
    } else {
        $ZipPath = Join-Path $DistRoot "NitisCut-$Version-windows-x64-portable.zip"
        if (Test-Path $ZipPath) {
            Remove-Item $ZipPath -Force
        }
        Compress-Archive -Path "$StageDir\*" -DestinationPath $ZipPath

        Write-Host ""
        Write-Host "Inno Setup 6 (ISCC.exe) was not found on this machine." -ForegroundColor Yellow
        Write-Host "Install it once with:" -ForegroundColor Yellow
        Write-Host "  winget install JRSoftware.InnoSetup" -ForegroundColor White
        Write-Host "Then re-run this script with -SkipCargoBuild to generate the single .exe installer:" -ForegroundColor Yellow
        Write-Host "  .\packaging\windows\build-windows.ps1 -SkipCargoBuild" -ForegroundColor White
        Write-Host ""
        Write-Host "Meanwhile, a portable ZIP was created at: $ZipPath" -ForegroundColor Green
    }
}
finally {
    Pop-Location
}
