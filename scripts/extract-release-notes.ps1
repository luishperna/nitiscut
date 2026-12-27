<#
.SYNOPSIS
    Extracts Markdown release notes for a NitisCut version from CHANGELOG.md,
    falling back automatically to grouped Conventional Commits from git history.

.EXAMPLE
    .\scripts\extract-release-notes.ps1 -Version 0.2.8 -OutBody dist\windows\RELEASE_NOTES.md -OutSummary dist\windows\RELEASE_SUMMARY.txt
#>

[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$Version,

    [Parameter(Mandatory = $true)]
    [string]$OutBody,

    [Parameter(Mandatory = $false)]
    [string]$OutSummary,

    [Parameter(Mandatory = $false)]
    [string]$RepoSlug = "luishperna/nitiscut"
)

$ErrorActionPreference = "Stop"

$cleanVersion = $Version.Trim().TrimStart('v', 'V')
$tagName = "v$cleanVersion"
$repoRoot = Resolve-Path (Join-Path $PSScriptRoot "..")
$changelogPath = Join-Path $repoRoot "CHANGELOG.md"

function Get-PreviousTag {
    param([string]$CurrentTag)

    $tags = @(git tag --sort=creatordate 2>$null | Where-Object { $_ -match '^v' })
    if ($tags.Count -eq 0) {
        return $null
    }

    $idx = [Array]::IndexOf($tags, $CurrentTag)
    if ($idx -gt 0) {
        return $tags[$idx - 1]
    }
    if ($idx -eq 0) {
        return $null
    }
    return $tags[$tags.Count - 1]
}

function Get-SectionFromChangelog {
    param(
        [string]$Path,
        [string]$TargetVersion
    )

    if (-not (Test-Path $Path)) {
        return $null
    }

    $lines = Get-Content -Path $Path -Encoding UTF8
    $escaped = [regex]::Escape($TargetVersion)
    $startIdx = -1

    for ($i = 0; $i -lt $lines.Count; $i++) {
        if ($lines[$i] -match "^##\s+\[$escaped\]") {
            $startIdx = $i + 1
            break
        }
    }

    if ($startIdx -lt 0) {
        return $null
    }

    $section = New-Object System.Collections.Generic.List[string]
    for ($i = $startIdx; $i -lt $lines.Count; $i++) {
        $line = $lines[$i]
        if ($line -match '^##\s+' -or $line -match '^\[[^\]]+\]:\s+https?://') {
            break
        }
        $section.Add($line)
    }

    $text = ($section -join "`n").Trim()
    if ([string]::IsNullOrWhiteSpace($text)) {
        return $null
    }
    return $text
}

function Build-NotesFromCommits {
    param(
        [string]$CurrentTag,
        [string]$PrevTag
    )

    $tagExists = $false
    $null = git rev-parse -q --verify "refs/tags/$CurrentTag" 2>$null
    if ($LASTEXITCODE -eq 0) {
        $tagExists = $true
    }
    $endRef = if ($tagExists) { $CurrentTag } else { "HEAD" }
    $range = if ($PrevTag) { "$PrevTag..$endRef" } else { $endRef }

    $subjects = @(git log $range --no-merges --pretty=format:"%s" 2>$null)

    $added = New-Object System.Collections.Generic.List[string]
    $perf = New-Object System.Collections.Generic.List[string]
    $fixed = New-Object System.Collections.Generic.List[string]
    $changed = New-Object System.Collections.Generic.List[string]

    foreach ($subj in $subjects) {
        if ([string]::IsNullOrWhiteSpace($subj)) { continue }
        if ($subj -match '^chore\(release\):') { continue }

        if ($subj -match '^(?<type>[a-z]+)(?:\((?<scope>[^)]+)\))?!?:\s*(?<desc>.+)$') {
            $type = $Matches['type'].ToLowerInvariant()
            $scope = $Matches['scope']
            $desc = $Matches['desc'].Trim()
            if ($desc.Length -gt 0) {
                $desc = $desc.Substring(0, 1).ToUpperInvariant() + $desc.Substring(1)
            }
            $bullet = if ($scope) { "- **$($scope):** $desc" } else { "- $desc" }

            switch ($type) {
                "feat" { $added.Add($bullet) }
                "perf" { $perf.Add($bullet) }
                "fix" { $fixed.Add($bullet) }
                "refactor" { $changed.Add($bullet) }
                "style" { $changed.Add($bullet) }
                default { }
            }
        }
    }

    $parts = New-Object System.Collections.Generic.List[string]
    if ($added.Count -gt 0) {
        $parts.Add("### Added`n" + ($added -join "`n"))
    }
    if ($perf.Count -gt 0) {
        $parts.Add("### Performance`n" + ($perf -join "`n"))
    }
    if ($fixed.Count -gt 0) {
        $parts.Add("### Fixed`n" + ($fixed -join "`n"))
    }
    if ($changed.Count -gt 0) {
        $parts.Add("### Changed`n" + ($changed -join "`n"))
    }

    if ($parts.Count -eq 0) {
        return "Maintenance release for NitisCut v$cleanVersion."
    }
    return ($parts -join "`n`n")
}

function Build-OneLineSummary {
    param(
        [string]$MarkdownBody,
        [string]$TargetVersion
    )

    $bullets = New-Object System.Collections.Generic.List[string]
    foreach ($line in ($MarkdownBody -split "`r?`n")) {
        if ($line -match '^\s*-\s+(.+)$') {
            $clean = $Matches[1] -replace '\*\*([^*]+)\*\*', '$1'
            $clean = $clean -replace '`([^`]+)`', '$1'
            $clean = $clean.Trim().TrimEnd('.')
            if (-not [string]::IsNullOrWhiteSpace($clean)) {
                $bullets.Add($clean)
            }
        }
    }

    if ($bullets.Count -eq 0) {
        return "NitisCut v$TargetVersion disponivel para download."
    }

    $summary = ($bullets | Select-Object -First 3) -join "; "
    if ($summary.Length -gt 220) {
        $cut = $summary.Substring(0, 217)
        $lastSpace = $cut.LastIndexOf(' ')
        if ($lastSpace -gt 120) {
            $cut = $cut.Substring(0, $lastSpace)
        }
        $summary = $cut.TrimEnd(' ', ',', ';', ':') + "..."
    }
    return $summary
}

Push-Location $repoRoot
try {
    $prevTag = Get-PreviousTag -CurrentTag $tagName
    $body = Get-SectionFromChangelog -Path $changelogPath -TargetVersion $cleanVersion
    if (-not $body) {
        Write-Host "==> Version [$cleanVersion] not found in CHANGELOG.md; generating from Conventional Commits." -ForegroundColor Yellow
        $body = Build-NotesFromCommits -CurrentTag $tagName -PrevTag $prevTag
    }

    $fullBody = $body.Trim()
    if ($prevTag) {
        $fullBody += "`n`n---`n**Full Changelog:** https://github.com/$RepoSlug/compare/$prevTag...$tagName"
    }

    $outBodyDir = Split-Path -Parent $OutBody
    if ($outBodyDir -and -not (Test-Path $outBodyDir)) {
        New-Item -ItemType Directory -Path $outBodyDir -Force | Out-Null
    }
    [System.IO.File]::WriteAllText($OutBody, $fullBody + "`n", [System.Text.UTF8Encoding]::new($false))

    if ($OutSummary) {
        $summaryText = Build-OneLineSummary -MarkdownBody $body -TargetVersion $cleanVersion
        $outSummaryDir = Split-Path -Parent $OutSummary
        if ($outSummaryDir -and -not (Test-Path $outSummaryDir)) {
            New-Item -ItemType Directory -Path $outSummaryDir -Force | Out-Null
        }
        [System.IO.File]::WriteAllText($OutSummary, $summaryText, [System.Text.UTF8Encoding]::new($false))
    }
}
finally {
    Pop-Location
}
