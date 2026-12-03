<#
.SYNOPSIS
Release helpers for the GitHub release workflow: check the tag against Cargo.toml, write
SHA256SUMS.txt for the installer and portable zip, and extract the release notes from
CHANGELOG.md.

.DESCRIPTION
-Action check  Fails unless the tag is v<version> with <version> from Cargo.toml (cargo metadata).
-Action sums   Writes <OutDir>\SHA256SUMS.txt in sha256sum format ("<hash>  <file>", LF) for
               BatchMover-Setup-<version>.exe and BatchMover-<version>-portable.zip.
-Action notes  Writes <OutDir>\notes.md: the body of the CHANGELOG.md section whose heading starts
               with "## [<version>]", up to the next "## " heading. Fails if the section is
               missing or empty.
See docs\installer.md#release-on-github.

.PARAMETER Tag
The release tag, v<version>, for example v0.2.4.

.PARAMETER Action
check, sums or notes.

.PARAMETER Root
The checkout to release. Default: the repository that holds this script.

.PARAMETER OutDir
Where the outputs are and where SHA256SUMS.txt and notes.md go. Default: <Root>\target\installer.
#>
param(
    [Parameter(Mandatory)][string]$Tag,
    [Parameter(Mandatory)][ValidateSet('check', 'sums', 'notes')][string]$Action,
    [string]$Root,
    [string]$OutDir
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$utf8 = New-Object System.Text.UTF8Encoding $false

function Get-TagVersion([string]$Tag) {
    if ($Tag -notmatch '^v(\d+\.\d+\.\d+(?:[-+][0-9A-Za-z.+-]+)?)$') {
        throw "Tag '$Tag' is not a release tag: expected v<major>.<minor>.<patch>, for example v0.2.4."
    }
    $Matches[1]
}

function Get-CargoVersion([string]$Root) {
    $manifest = Join-Path $Root 'Cargo.toml'
    if (-not (Test-Path -LiteralPath $manifest -PathType Leaf)) { throw "Cargo.toml not found: $manifest" }
    $json = & cargo metadata --no-deps --format-version 1 --manifest-path $manifest
    if ($LASTEXITCODE -ne 0) { throw "cargo metadata failed with exit code $LASTEXITCODE." }
    $version = (($json -join "`n") | ConvertFrom-Json).packages |
        Where-Object { $_.name -eq 'batch-mover' } | Select-Object -ExpandProperty version -First 1
    if (-not $version) { throw "Could not read the batch-mover version from $manifest." }
    $version
}

function Write-Sums([string]$Version, [string]$OutDir) {
    $names = @("BatchMover-Setup-$Version.exe", "BatchMover-$Version-portable.zip")
    $lines = foreach ($name in $names) {
        $path = Join-Path $OutDir $name
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
            throw "Release file missing: $path. Run scripts\build-installer.ps1 first."
        }
        $hash = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash.ToLowerInvariant()
        "$hash  $name"
    }
    $sums = Join-Path $OutDir 'SHA256SUMS.txt'
    [IO.File]::WriteAllText($sums, (($lines -join "`n") + "`n"), $utf8)
    $sums
}

function Write-Notes([string]$Version, [string]$Changelog, [string]$OutDir) {
    if (-not (Test-Path -LiteralPath $Changelog -PathType Leaf)) { throw "CHANGELOG.md not found: $Changelog" }
    $lines = [IO.File]::ReadAllLines($Changelog, $utf8)
    $heading = "## [$Version]"
    $start = -1
    for ($i = 0; $i -lt $lines.Count; $i++) {
        if ($lines[$i].StartsWith($heading, [StringComparison]::Ordinal)) { $start = $i; break }
    }
    if ($start -lt 0) {
        throw "CHANGELOG.md has no section for $Version. Add a heading that starts with '$heading' before releasing."
    }
    $end = $lines.Count
    for ($i = $start + 1; $i -lt $lines.Count; $i++) {
        if ($lines[$i].StartsWith('## ', [StringComparison]::Ordinal)) { $end = $i; break }
    }
    # The body without the blank lines around it.
    $first = $start + 1
    $last = $end - 1
    while ($first -le $last -and [string]::IsNullOrWhiteSpace($lines[$first])) { $first++ }
    while ($last -ge $first -and [string]::IsNullOrWhiteSpace($lines[$last])) { $last-- }
    if ($first -gt $last) { throw "The CHANGELOG.md section for $Version is empty." }
    $body = $lines[$first..$last]
    New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
    $notes = Join-Path $OutDir 'notes.md'
    [IO.File]::WriteAllText($notes, (($body -join "`n") + "`n"), $utf8)
    $notes
}

try {
    if (-not $Root) { $Root = Split-Path -Parent $PSScriptRoot }
    $Root = (Resolve-Path -LiteralPath $Root).Path
    if (-not $OutDir) { $OutDir = Join-Path $Root 'target\installer' }
    $version = Get-TagVersion $Tag

    switch ($Action) {
        'check' {
            $cargoVersion = Get-CargoVersion $Root
            if ($cargoVersion -ne $version) {
                throw "Tag $Tag does not match Cargo.toml version $cargoVersion. Tag the commit that bumps Cargo.toml to $version, or release tag v$cargoVersion."
            }
            Write-Host "Tag $Tag matches Cargo.toml version $cargoVersion."
        }
        'sums' {
            $sums = Write-Sums $version $OutDir
            Write-Host "Wrote $sums"
            Get-Content -LiteralPath $sums | Write-Host
        }
        'notes' {
            $notes = Write-Notes $version (Join-Path $Root 'CHANGELOG.md') $OutDir
            Write-Host "Wrote $notes"
            Get-Content -LiteralPath $notes -Encoding utf8 | Write-Host
        }
    }
    exit 0
} catch {
    $message = $_.Exception.Message
    # An annotation on the workflow run's summary page.
    if ($env:GITHUB_ACTIONS -eq 'true') { Write-Host "::error::$message" }
    Write-Host "Release step '$Action' failed: $message" -ForegroundColor Red
    exit 1
}
