param([switch]$Check, [switch]$Build)

$ErrorActionPreference = 'Stop'
try {
    $projectRoot = Split-Path -Parent $PSScriptRoot
    $releaseExe = Join-Path $projectRoot 'Batch Mover.exe'
    if (-not $Check -and -not $Build -and (Test-Path -LiteralPath $releaseExe)) {
        Start-Process -FilePath $releaseExe -Wait
        exit 0
    }
    # Explorer may still have the PATH from before Rust/media tools were installed.
    # Refresh this process only; do not change the user's persistent environment.
    $pathParts = @(
        $env:PATH
        [Environment]::GetEnvironmentVariable('PATH', 'User')
        [Environment]::GetEnvironmentVariable('PATH', 'Machine')
    ) | Where-Object { -not [string]::IsNullOrWhiteSpace($_) }
    $env:PATH = $pathParts -join ';'

    $cargoHome = $env:CARGO_HOME
    if ([string]::IsNullOrWhiteSpace($cargoHome)) {
        $cargoHome = [Environment]::GetEnvironmentVariable('CARGO_HOME', 'User')
    }
    $cargoCandidates = @()
    if (-not [string]::IsNullOrWhiteSpace($cargoHome)) {
        $cargoCandidates += Join-Path $cargoHome 'bin\cargo.exe'
    }
    $resolvedCargo = Get-Command cargo.exe -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($resolvedCargo) { $cargoCandidates += $resolvedCargo.Source }
    $cargoCandidates += Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe'
    $cargoExe = $cargoCandidates | Where-Object { Test-Path -LiteralPath $_ -PathType Leaf } | Select-Object -First 1
    if (-not $cargoExe) {
        throw 'Cargo could not be found. Install Rust or set CARGO_HOME to its installation directory.'
    }
    $env:PATH = (Split-Path -Parent $cargoExe) + ';' + $env:PATH
    Set-Location -LiteralPath (Split-Path -Parent $PSScriptRoot)
    if ($Check) {
        Write-Host "Using Cargo: $cargoExe"
        & $cargoExe --version
    } elseif ($Build) {
        & $cargoExe build --release --locked --bin batch-mover
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
        Copy-Item -LiteralPath (Join-Path $projectRoot 'target\release\batch-mover.exe') -Destination $releaseExe
        Write-Host "Built: $releaseExe"
    } else {
        & $cargoExe run --release --locked --bin batch-mover
    }
    exit $LASTEXITCODE
} catch {
    Write-Host "Startup failed: $($_.Exception.Message)" -ForegroundColor Red
    exit 1
}
