@echo off
setlocal EnableDelayedExpansion

:: ── Configuration ───────────────────────────────────────────────
set "HB_VERSION=1.10.2"
set "HB_DOWNLOAD_URL=https://github.com/HandBrake/HandBrake/releases/download/%HB_VERSION%/HandBrakeCLI-%HB_VERSION%-win-x86_64.zip"
set "HB_INSTALL_DIR=%LOCALAPPDATA%\HandBrakeCLI"
set "HB_ZIP_FILE=%TEMP%\HandBrakeCLI-%HB_VERSION%.zip"

set "FFMPEG_INSTALL_DIR=%LOCALAPPDATA%\ffmpeg"
set "FFMPEG_ZIP_FILE=%TEMP%\ffmpeg-latest.zip"
set "FFMPEG_DOWNLOAD_URL=https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-gpl.zip"

set "HB_MISSING=0"
set "FFMPEG_MISSING=0"
set "FFPROBE_MISSING=0"

echo ============================================================
echo   Setup: Batch Rename and Converter Dependencies
echo ============================================================
echo.

:: ── Check HandBrakeCLI ──────────────────────────────────────────
where HandBrakeCLI >nul 2>nul
if %ERRORLEVEL% equ 0 (
    echo [OK] HandBrakeCLI found.
) else (
    echo [MISSING] HandBrakeCLI not found.
    set "HB_MISSING=1"
)

:: ── Check ffmpeg ────────────────────────────────────────────────
where ffmpeg >nul 2>nul
if %ERRORLEVEL% equ 0 (
    echo [OK] ffmpeg found.
) else (
    echo [MISSING] ffmpeg not found.
    set "FFMPEG_MISSING=1"
)

:: ── Check ffprobe ───────────────────────────────────────────────
where ffprobe >nul 2>nul
if %ERRORLEVEL% equ 0 (
    echo [OK] ffprobe found.
) else (
    echo [MISSING] ffprobe not found.
    set "FFPROBE_MISSING=1"
)

echo.

:: ── Early exit if everything is already installed ───────────────
if "%HB_MISSING%%FFMPEG_MISSING%%FFPROBE_MISSING%"=="000" (
    echo [OK] All dependencies already installed. Nothing to do.
    echo.
    pause
    exit /b 0
)

:: ════════════════════════════════════════════════════════════════
:: Install HandBrakeCLI if missing
:: ════════════════════════════════════════════════════════════════
if "%HB_MISSING%"=="1" (
    echo [1/2] Installing HandBrakeCLI v%HB_VERSION%...
    echo       URL: %HB_DOWNLOAD_URL%
    echo.

    powershell -NoProfile -Command ^
        "[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12; " ^
        "$ProgressPreference = 'SilentlyContinue'; " ^
        "try { Invoke-WebRequest -Uri '%HB_DOWNLOAD_URL%' -OutFile '%HB_ZIP_FILE%' -UseBasicParsing } " ^
        "catch { Write-Host '[ERROR] Download failed:' $_.Exception.Message; exit 1 }"

    if %ERRORLEVEL% neq 0 (
        echo [ERROR] HandBrakeCLI download failed. Check your internet connection.
        pause
        exit /b 1
    )

    if exist "%HB_INSTALL_DIR%" rmdir /s /q "%HB_INSTALL_DIR%"
    mkdir "%HB_INSTALL_DIR%"

    powershell -NoProfile -Command ^
        "Expand-Archive -Path '%HB_ZIP_FILE%' -DestinationPath '%HB_INSTALL_DIR%' -Force"

    if %ERRORLEVEL% neq 0 (
        echo [ERROR] Extraction failed.
        pause
        exit /b 1
    )

    del "%HB_ZIP_FILE%" >nul 2>nul

    :: Add to User PATH if not already there
    powershell -NoProfile -Command ^
        "$userPath = [Environment]::GetEnvironmentVariable('PATH', 'User'); " ^
        "if ($userPath -split ';' | Where-Object { $_ -eq '%HB_INSTALL_DIR%' }) { " ^
        "    Write-Host '[OK] Already in PATH.'; exit 0 " ^
        "} else { " ^
        "    $newPath = $userPath.TrimEnd(';') + ';%HB_INSTALL_DIR%'; " ^
        "    [Environment]::SetEnvironmentVariable('PATH', $newPath, 'User'); " ^
        "    Write-Host '[OK] Added to User PATH.' " ^
        "}"

    set "PATH=%PATH%;%HB_INSTALL_DIR%"
    echo [OK] HandBrakeCLI installed to %HB_INSTALL_DIR%
    echo.
)

:: ════════════════════════════════════════════════════════════════
:: Install ffmpeg + ffprobe if either is missing
:: ════════════════════════════════════════════════════════════════
if "%FFMPEG_MISSING%%FFPROBE_MISSING%" neq "00" (
    echo [2/2] Installing ffmpeg + ffprobe...
    echo       URL: %FFMPEG_DOWNLOAD_URL%
    echo.

    powershell -NoProfile -Command ^
        "[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12; " ^
        "$ProgressPreference = 'SilentlyContinue'; " ^
        "try { Invoke-WebRequest -Uri '%FFMPEG_DOWNLOAD_URL%' -OutFile '%FFMPEG_ZIP_FILE%' -UseBasicParsing } " ^
        "catch { Write-Host '[ERROR] Download failed:' $_.Exception.Message; exit 1 }"

    if %ERRORLEVEL% neq 0 (
        echo [ERROR] ffmpeg download failed. Check your internet connection.
        pause
        exit /b 1
    )

    :: Extract only bin/ffmpeg.exe and bin/ffprobe.exe
    if not exist "%FFMPEG_INSTALL_DIR%" mkdir "%FFMPEG_INSTALL_DIR%"

    powershell -NoProfile -Command ^
        "$zip = [System.IO.Compression.ZipFile]::OpenRead('%FFMPEG_ZIP_FILE%'); " ^
        "foreach ($entry in $zip.Entries) { " ^
        "    if ($entry.Name -eq 'ffmpeg.exe' -or $entry.Name -eq 'ffprobe.exe') { " ^
        "        $dest = Join-Path '%FFMPEG_INSTALL_DIR%' $entry.Name; " ^
        "        [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $dest, $true); " ^
        "        Write-Host '[OK] Extracted:' $entry.Name " ^
        "    } " ^
        "}; " ^
        "$zip.Dispose()"

    if %ERRORLEVEL% neq 0 (
        echo [ERROR] Extraction failed.
        pause
        exit /b 1
    )

    del "%FFMPEG_ZIP_FILE%" >nul 2>nul

    :: Add to User PATH if not already there
    powershell -NoProfile -Command ^
        "$userPath = [Environment]::GetEnvironmentVariable('PATH', 'User'); " ^
        "if ($userPath -split ';' | Where-Object { $_ -eq '%FFMPEG_INSTALL_DIR%' }) { " ^
        "    Write-Host '[OK] ffmpeg dir already in PATH.'; exit 0 " ^
        "} else { " ^
        "    $newPath = $userPath.TrimEnd(';') + ';%FFMPEG_INSTALL_DIR%'; " ^
        "    [Environment]::SetEnvironmentVariable('PATH', $newPath, 'User'); " ^
        "    Write-Host '[OK] Added ffmpeg to User PATH.' " ^
        "}"

    set "PATH=%PATH%;%FFMPEG_INSTALL_DIR%"
    echo [OK] ffmpeg/ffprobe installed to %FFMPEG_INSTALL_DIR%
    echo.
)

:: ── Final Verification ──────────────────────────────────────────
echo ============================================================
echo   Verification
echo ============================================================

set "ALL_OK=1"

where HandBrakeCLI >nul 2>nul
if %ERRORLEVEL% equ 0 (
    echo [OK] HandBrakeCLI
) else (
    echo [ERROR] HandBrakeCLI still not found. Restart terminal and retry.
    set "ALL_OK=0"
)

where ffmpeg >nul 2>nul
if %ERRORLEVEL% equ 0 (
    echo [OK] ffmpeg
) else (
    echo [ERROR] ffmpeg still not found. Restart terminal and retry.
    set "ALL_OK=0"
)

where ffprobe >nul 2>nul
if %ERRORLEVEL% equ 0 (
    echo [OK] ffprobe
) else (
    echo [ERROR] ffprobe still not found. Restart terminal and retry.
    set "ALL_OK=0"
)

echo.
if "%ALL_OK%"=="1" (
    echo   Setup complete! You may need to restart your terminal for PATH changes to take effect.
) else (
    echo   Some dependencies could not be verified. Please restart your terminal and run this script again.
)
echo ============================================================
echo.
pause
