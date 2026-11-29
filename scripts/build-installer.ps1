<#
.SYNOPSIS
Builds the Batch Mover installer: target\installer\BatchMover-Setup-<version>.exe and
target\installer\BatchMover-<version>-portable.zip from the same stage folder.

.DESCRIPTION
Builds the release exe (cargo build --release --locked), stages the shipped files into a
clean target\installer\stage, and compiles installer\BatchMover.iss with Inno Setup 6.
The version comes from Cargo.toml. Never touches the root "Batch Mover.exe".
See docs\installer.md.

.PARAMETER SevenZipDir
Folder that holds the 7-Zip x64 files to bundle: 7z.exe, 7z.dll and License.txt.

.PARAMETER Iscc
Path to ISCC.exe. Default: Inno Setup 6 under %LOCALAPPDATA%\Programs, Program Files or PATH.

.PARAMETER SkipBuild
Reuse target\release\batch-mover.exe instead of running Cargo.

.PARAMETER NoPortable
Do not write the portable zip.
#>
param(
    [string]$SevenZipDir = (Join-Path $env:ProgramFiles '7-Zip'),
    [string]$Iscc,
    [switch]$SkipBuild,
    [switch]$NoPortable
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

function Find-Cargo {
    # Same discovery as start-rust.ps1: CARGO_HOME, PATH, then the standard user install.
    $candidates = @()
    foreach ($cargoHome in @($env:CARGO_HOME, [Environment]::GetEnvironmentVariable('CARGO_HOME', 'User'))) {
        if (-not [string]::IsNullOrWhiteSpace($cargoHome)) { $candidates += Join-Path $cargoHome 'bin\cargo.exe' }
    }
    $onPath = Get-Command cargo.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($onPath) { $candidates += $onPath.Source }
    $candidates += Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe'
    $found = $candidates | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
    if (-not $found) { throw 'Cargo could not be found. Install Rust or set CARGO_HOME.' }
    $found
}

function Find-Iscc([string]$Explicit) {
    if ($Explicit) {
        if (-not (Test-Path -LiteralPath $Explicit -PathType Leaf)) { throw "ISCC.exe not found at: $Explicit" }
        return (Resolve-Path -LiteralPath $Explicit).Path
    }
    $candidates = @()
    if ($env:LOCALAPPDATA) { $candidates += Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe' }
    foreach ($pf in @(${env:ProgramFiles(x86)}, $env:ProgramFiles)) {
        if ($pf) { $candidates += Join-Path $pf 'Inno Setup 6\ISCC.exe' }
    }
    $onPath = Get-Command ISCC.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($onPath) { $candidates += $onPath.Source }
    $found = $candidates | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
    if (-not $found) {
        throw "Inno Setup 6 (ISCC.exe) was not found. Install it from https://jrsoftware.org/isdl.php or pass -Iscc <path>. Looked in: $($candidates -join '; ')"
    }
    $found
}

# The PE machine field: 0x8664 is x64. The installer is x64-only, so is the bundled 7-Zip.
function Get-PeMachine([string]$Path) {
    $bytes = [IO.File]::ReadAllBytes($Path)
    $pe = [BitConverter]::ToInt32($bytes, 0x3C)
    if ($bytes[$pe] -ne 0x50 -or $bytes[$pe + 1] -ne 0x45) { throw "Not a PE file: $Path" }
    [BitConverter]::ToUInt16($bytes, $pe + 4)
}

try {
    $root = Split-Path -Parent $PSScriptRoot
    $iss = Join-Path $root 'installer\BatchMover.iss'
    $notices = Join-Path $root 'installer\THIRD-PARTY-NOTICES.txt'
    $icon = Join-Path $root 'assets\logo\icon\batch-mover.ico'
    $logoPng = Join-Path $root 'assets\logo\icon\png\batch-mover-256.png'
    $outDir = Join-Path $root 'target\installer'
    $stage = Join-Path $outDir 'stage'

    # Check every input before the (slow) build, so a missing tool fails at once.
    $isccExe = Find-Iscc $Iscc
    $sevenZip = @{}
    foreach ($name in '7z.exe', '7z.dll', 'License.txt') {
        $path = Join-Path $SevenZipDir $name
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) {
            throw "7-Zip file missing: $path. Install 7-Zip x64 or pass -SevenZipDir <folder with 7z.exe, 7z.dll, License.txt>."
        }
        $sevenZip[$name] = $path
    }
    foreach ($name in '7z.exe', '7z.dll') {
        $machine = Get-PeMachine $sevenZip[$name]
        if ($machine -ne 0x8664) { throw ("{0} is not x64 (PE machine 0x{1:X4}); bundle the x64 7-Zip." -f $sevenZip[$name], $machine) }
    }
    foreach ($path in $iss, $notices, $icon, $logoPng) {
        if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { throw "Missing: $path" }
    }

    $cargo = Find-Cargo
    $env:PATH = (Split-Path -Parent $cargo) + ';' + $env:PATH
    Set-Location -LiteralPath $root

    # Cargo.toml is the single source of the version.
    $metadata = & $cargo metadata --no-deps --locked --format-version 1 --manifest-path (Join-Path $root 'Cargo.toml') | ConvertFrom-Json
    if ($LASTEXITCODE -ne 0) { throw 'cargo metadata failed.' }
    $version = ($metadata.packages | Where-Object name -EQ 'batch-mover').version
    if (-not $version) { throw 'Could not read the batch-mover version from Cargo.toml.' }
    # Windows version resources take numbers only: 0.2.0-beta.1 becomes 0.2.0.
    $numeric = ($version -split '[-+]')[0]
    Write-Host "Batch Mover $version"

    if (-not $SkipBuild) {
        & $cargo build --release --locked --bin batch-mover
        if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit code $LASTEXITCODE." }
    }
    $exe = Join-Path $root 'target\release\batch-mover.exe'
    if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) { throw "Release exe not found: $exe" }

    # A clean stage folder: exactly what ships.
    if (Test-Path -LiteralPath $stage) { Remove-Item -LiteralPath $stage -Recurse -Force }
    New-Item -ItemType Directory -Force -Path (Join-Path $stage 'config'), (Join-Path $stage 'bin') | Out-Null
    Copy-Item -LiteralPath $exe -Destination (Join-Path $stage 'Batch Mover.exe')

    # Presets only. The vault template is embedded in the exe, and a filled
    # archive_passwords.json must never ship.
    $presets = @(Get-ChildItem -LiteralPath (Join-Path $root 'config') -Filter '*.json' -File |
            Where-Object { $_.Name -notlike 'archive_passwords*' })
    if ($presets.Count -eq 0) { throw 'No presets found in config\*.json.' }
    foreach ($preset in $presets) {
        try { Get-Content -LiteralPath $preset.FullName -Raw | ConvertFrom-Json | Out-Null }
        catch { throw "Preset is not valid JSON: $($preset.FullName)" }
        Copy-Item -LiteralPath $preset.FullName -Destination (Join-Path $stage 'config')
    }
    if (-not (Test-Path -LiteralPath (Join-Path $stage 'config\NVENC 1080p30 35Q.json'))) {
        throw 'The default preset config\NVENC 1080p30 35Q.json is missing.'
    }

    Copy-Item -LiteralPath $sevenZip['7z.exe'] -Destination (Join-Path $stage 'bin\7z.exe')
    Copy-Item -LiteralPath $sevenZip['7z.dll'] -Destination (Join-Path $stage 'bin\7z.dll')
    Copy-Item -LiteralPath $sevenZip['License.txt'] -Destination (Join-Path $stage 'bin\7-Zip-License.txt')
    Copy-Item -LiteralPath $notices -Destination (Join-Path $stage 'THIRD-PARTY-NOTICES.txt')

    # The app's own license, once the repository has one: shipped and shown by the wizard.
    $license = Get-ChildItem -LiteralPath $root -File |
        Where-Object { $_.Name -match '^(LICENSE|LICENCE|COPYING)(\.(txt|md))?$' } | Select-Object -First 1
    if ($license) { Copy-Item -LiteralPath $license.FullName -Destination (Join-Path $stage 'LICENSE.txt') }

    $leaked = @(Get-ChildItem -LiteralPath $stage -Recurse -File | Where-Object { $_.Name -like 'archive_passwords*' })
    if ($leaked.Count -gt 0) { throw "A password vault file reached the stage folder: $($leaked.FullName -join ', ')" }

    Write-Host 'Staged:'
    Get-ChildItem -LiteralPath $stage -Recurse -File | ForEach-Object {
        '  {0,-40} {1,12:N0} bytes' -f $_.FullName.Substring($stage.Length + 1), $_.Length
    } | Write-Host

    # The wizard's welcome/finished panel (164 x 314 at 100 %, drawn at 200 %): the icon on
    # its own tile colour #2E3135, so the tile's edge disappears into the panel.
    $wizardImage = Join-Path $outDir 'wizard-image.png'
    Add-Type -AssemblyName System.Drawing
    $logo = [System.Drawing.Image]::FromFile($logoPng)
    $panel = [System.Drawing.Bitmap]::new(328, 628)
    try {
        $g = [System.Drawing.Graphics]::FromImage($panel)
        $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
        $g.Clear([System.Drawing.Color]::FromArgb(0x2E, 0x31, 0x35))
        $size = 216
        $g.DrawImage($logo, [int]((328 - $size) / 2), [int]((628 - $size) / 2), $size, $size)
        $g.Dispose()
        $panel.Save($wizardImage, [System.Drawing.Imaging.ImageFormat]::Png)
    } finally {
        $panel.Dispose()
        $logo.Dispose()
    }

    $setup = Join-Path $outDir "BatchMover-Setup-$version.exe"
    if (Test-Path -LiteralPath $setup) { Remove-Item -LiteralPath $setup -Force }
    $isccArgs = @(
        '/Q'
        "/DAppVersion=$version"
        "/DAppVersionNumeric=$numeric"
        "/DStageDir=$stage"
        "/DOutputDir=$outDir"
        "/DIconFile=$icon"
        "/DLogoPng=$logoPng"
        "/DWizardImage=$wizardImage"
    )
    if ($license) { $isccArgs += "/DAppLicenseFile=$(Join-Path $stage 'LICENSE.txt')" }
    & $isccExe @isccArgs $iss
    if ($LASTEXITCODE -ne 0) { throw "ISCC failed with exit code $LASTEXITCODE." }
    if (-not (Test-Path -LiteralPath $setup -PathType Leaf)) { throw "ISCC did not write $setup" }

    $outputs = @($setup)
    if (-not $NoPortable) {
        # The same files without an installer. Data still goes to %LOCALAPPDATA%\BatchMover.
        $zip = Join-Path $outDir "BatchMover-$version-portable.zip"
        if (Test-Path -LiteralPath $zip) { Remove-Item -LiteralPath $zip -Force }
        Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $zip -CompressionLevel Optimal
        $outputs += $zip
    }

    foreach ($file in $outputs) {
        $item = Get-Item -LiteralPath $file
        $hash = (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLowerInvariant()
        Write-Host ''
        Write-Host "Output: $($item.FullName)"
        Write-Host ('Size:   {0:N0} bytes' -f $item.Length)
        Write-Host "SHA256: $hash"
    }
    exit 0
} catch {
    Write-Host "Installer build failed: $($_.Exception.Message)" -ForegroundColor Red
    exit 1
}
