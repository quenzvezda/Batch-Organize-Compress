param(
    [string]$LogDir,
    [string]$BatchId,
    [string]$JobId,
    [string]$Event,
    [ValidateSet('', 'INFO', 'WARN', 'ERROR')][string]$Level = '',
    [string]$Since,
    [ValidateRange(1,10000)][int]$Limit = 50,
    [switch]$AllInstances,
    [switch]$Json,
    [switch]$Summary
)
$ErrorActionPreference = 'Stop'
if (-not $LogDir) {
    $root = Split-Path -Parent $PSScriptRoot
    if (Test-Path -LiteralPath (Join-Path $root 'sessions\rust-session.json')) {
        $LogDir = Join-Path $root 'sessions\logs'
    } else { $LogDir = Join-Path $env:LOCALAPPDATA 'BatchMover\logs' }
}
if (-not (Test-Path -LiteralPath $LogDir)) { Write-Host "No diagnostic logs yet: $LogDir"; exit 0 }
$files = @(Get-ChildItem -LiteralPath $LogDir -Filter '*.jsonl' -File)
if (-not $files.Count) { Write-Host 'No diagnostic logs yet.'; exit 0 }
if (-not $AllInstances -and -not $BatchId -and -not $JobId) {
    $latest = $files | Sort-Object LastWriteTimeUtc -Descending | Select-Object -First 1
    $instance = ($latest.BaseName -split '\.')[0]
    $files = @($files | Where-Object { $_.Name.StartsWith($instance + '.') })
}
$sinceTime = if ($Since) { [DateTimeOffset]::Parse($Since) } else { [DateTimeOffset]::MinValue }
$invalid = 0
$records = @(
    foreach ($file in ($files | Sort-Object Name)) {
        $sharing = [IO.FileShare]::ReadWrite -bor [IO.FileShare]::Delete
        $stream = [IO.File]::Open($file.FullName, [IO.FileMode]::Open, [IO.FileAccess]::Read, $sharing)
        $reader = New-Object IO.StreamReader($stream)
        try {
        while ($null -ne ($line = $reader.ReadLine())) {
            try {
                $record = $line | ConvertFrom-Json
                if (-not $record.timestamp -or -not $record.event) { $invalid++; continue }
                $recordTime = [DateTimeOffset]::Parse($record.timestamp)
            } catch { $invalid++; continue }
            if ($BatchId -and $record.batch_id -ne $BatchId) { continue }
            if ($JobId -and $record.job_id -ne $JobId) { continue }
            if ($Event -and $record.event -notlike $Event) { continue }
            if ($Level -and $record.level -ne $Level) { continue }
            if ($recordTime -lt $sinceTime) { continue }
            $record
        }
        } finally { $reader.Dispose() }
    }
)
$records = @($records | Sort-Object timestamp, instance_id, sequence)
if ($invalid) { [Console]::Error.WriteLine("Skipped $invalid incomplete or invalid JSONL records.") }
if ($Summary) {
    $records | Group-Object event, level | Sort-Object Name | Select-Object Count,Name | Format-Table -AutoSize
} elseif ($Json) {
    $records | Select-Object -Last $Limit | ForEach-Object { $_ | ConvertTo-Json -Depth 12 -Compress }
} else {
    $records | Select-Object -Last $Limit | ForEach-Object {
        [pscustomobject]@{ time=$_.timestamp; seq=$_.sequence; level=$_.level; event=$_.event;
            batch=$_.batch_id; job=$_.job_id; data=($_.data | ConvertTo-Json -Depth 8 -Compress) }
    } | Format-Table -Wrap
}
