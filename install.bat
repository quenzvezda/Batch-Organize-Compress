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

set "UNRAR_INSTALL_DIR=%LOCALAPPDATA%\UnRAR"
set "UNRAR_SOURCE=bin\UnRAR.exe"
set "UNRAR_EXE=%UNRAR_INSTALL_DIR%\UnRAR.exe"

set "HB_MISSING=0"
set "FFMPEG_MISSING=0"
set "FFPROBE_MISSING=0"
set "UNRAR_MISSING=0"

echo ============================================================
echo   Setup: Batch Rename and Converter - All Dependencies
echo ============================================================
echo.
echo This script will install all required dependencies:
echo   1. Python packages (requirements.txt)
echo   2. UnRAR binary (for .rar extraction)
echo   3. HandBrakeCLI and FFmpeg (for video conversion)
echo.
echo If a dependency is already installed, it will be skipped.
echo.

:: ── Python Dependencies ──────────────────────────────────────────
echo ════════════════════════════════════════════════════════════════
echo   Step 1/3: Installing Python Packages
echo ════════════════════════════════════════════════════════════════
echo.

if not exist "requirements.txt" (
    echo [ERROR] requirements.txt not found.
    pause
    exit /b 1
)

echo [INFO] Running: pip install -r requirements.txt
pip install -r requirements.txt

if %ERRORLEVEL% neq 0 (
    echo [ERROR] Python package installation failed.
    pause
    exit /b 1
)

echo [OK] Python packages installed.
echo.

:: ── UnRAR ────────────────────────────────────────────────────────
echo ════════════════════════════════════════════════════════════════
echo   Step 2/3: Installing UnRAR Binary
echo ════════════════════════════════════════════════════════════════
echo.

:: Check if unrar is already in PATH
where unrar >nul 2>nul
if %ERRORLEVEL% equ 0 (
    echo [OK] UnRAR found in PATH. Skipping installation.
    goto HANDBRAKE
)

:: Check if our local copy exists and is valid
if exist "%UNRAR_EXE%" (
    for /f %%A in ('powershell -NoProfile -Command "(Get-Item ''%UNRAR_EXE%'').Length"') do set "SIZE=%%A"
    if not "!SIZE!"=="0" (
        echo [OK] UnRAR found at %UNRAR_INSTALL_DIR%. Skipping installation.
        goto ADD_UNRAR_PATH
    )
)

echo [INFO] Copying UnRAR...

if not exist "%UNRAR_INSTALL_DIR%" mkdir "%UNRAR_INSTALL_DIR%"

if not exist "%UNRAR_SOURCE%" (
    echo [ERROR] UnRAR source file not found: %UNRAR_SOURCE%
    pause
    exit /b 1
)

copy /Y "%UNRAR_SOURCE%" "%UNRAR_EXE%" >nul
if %ERRORLEVEL% neq 0 (
    echo [ERROR] Failed to copy UnRAR.exe
    pause
    exit /b 1
)

echo [OK] UnRAR copied.
echo.

:ADD_UNRAR_PATH
:: Add to User PATH if not already there
powershell -NoProfile -Command ^
    "$userPath = [Environment]::GetEnvironmentVariable('PATH', 'User'); " ^
    "if ($userPath -split ';' | Where-Object { $_ -eq '%UNRAR_INSTALL_DIR%' }) { " ^
    "    exit 0 " ^
    "} else { " ^
    "    $newPath = $userPath.TrimEnd(';') + ';%UNRAR_INSTALL_DIR%'; " ^
    "    [Environment]::SetEnvironmentVariable('PATH', $newPath, 'User'); " ^
    "}"

set "PATH=%PATH%;%UNRAR_INSTALL_DIR%"
echo [OK] UnRAR added to PATH.
echo.

:: ── HandBrakeCLI ────────────────────────────────────────────────
:HANDBRAKE
echo ════════════════════════════════════════════════════════════════
echo   Step 3/3: Installing HandBrakeCLI and FFmpeg
echo ════════════════════════════════════════════════════════════════
echo.

:: ── Check HandBrakeCLI ──────────────────────────────────────────
where HandBrakeCLI >nul 2>nul
if %ERRORLEVEL% equ 0 (
    echo [OK] HandBrakeCLI found. Skipping installation.
    goto CHECK_FFMPEG
) else (
    echo [MISSING] HandBrakeCLI not found.
    set "HB_MISSING=1"
)

:: ── Check ffmpeg ────────────────────────────────────────────────
:CHECK_FFMPEG
where ffmpeg >nul 2>nul
if %ERRORLEVEL% equ 0 (
    echo [OK] ffmpeg found. Skipping installation.
    goto CHECK_FFPROBE
) else (
    echo [MISSING] ffmpeg not found.
    set "FFMPEG_MISSING=1"
)

:: ── Check ffprobe ───────────────────────────────────────────────
:CHECK_FFPROBE
where ffprobe >nul 2>nul
if %ERRORLEVEL% equ 0 (
    echo [OK] ffprobe found. Skipping installation.
    goto FINAL_VERIFICATION
) else (
    echo [MISSING] ffprobe not found.
    set "FFPROBE_MISSING=1"
)

echo.

:: ── Early exit if everything is already installed ───────────────
if "%HB_MISSING%%FFMPEG_MISSING%%FFPROBE_MISSING%"=="000" (
    echo [OK] All HandBrake dependencies already installed.
    goto FINAL_VERIFICATION
)

:: ════════════════════════════════════════════════════════════════
:: Install HandBrakeCLI if missing
:: ════════════════════════════════════════════════════════════════
if "%HB_MISSING%"=="1" (
    echo [INFO] Downloading and installing HandBrakeCLI v%HB_VERSION%...
    echo        URL: %HB_DOWNLOAD_URL%
    echo.

    powershell -NoProfile -Command ^
        "[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12; " ^
        "$ProgressPreference = 'SilentlyContinue'; " ^
        "try { Invoke-WebRequest -Uri '%HB_DOWNLOAD_URL%' -OutFile '%HB_ZIP_FILE%' -UseBasicParsing } " ^
        "catch { Write-Host '[ERROR] Download failed:' $_.Exception.Message; exit 1 }"

    if %ERRORLEVEL% neq 0 (
        echo [ERROR] HandBrakeCLI download failed.
        pause
        exit /b 1
    )

    if exist "%HB_INSTALL_DIR%" rmdir /s /q "%HB_INSTALL_DIR%"
    mkdir "%HB_INSTALL_DIR%"

    powershell -NoProfile -Command ^
        "Expand-Archive -Path '%HB_ZIP_FILE%' -DestinationPath '%HB_INSTALL_DIR%' -Force"

    if %ERRORLEVEL% neq 0 (
        echo [ERROR] HandBrakeCLI extraction failed.
        pause
        exit /b 1
    )

    del "%HB_ZIP_FILE%" >nul 2>nul

    :: Add to User PATH if not already there
    powershell -NoProfile -Command ^
        "$userPath = [Environment]::GetEnvironmentVariable('PATH', 'User'); " ^
        "if ($userPath -split ';' | Where-Object { $_ -eq '%HB_INSTALL_DIR%' }) { " ^
        "    exit 0 " ^
        "} else { " ^
        "    $newPath = $userPath.TrimEnd(';') + ';%HB_INSTALL_DIR%'; " ^
        "    [Environment]::SetEnvironmentVariable('PATH', $newPath, 'User'); " ^
        "}"

    set "PATH=%PATH%;%HB_INSTALL_DIR%"
    echo [OK] HandBrakeCLI installed.
    echo.
)

:: ════════════════════════════════════════════════════════════════
:: Install ffmpeg + ffprobe if either is missing
:: ════════════════════════════════════════════════════════════════
if "%FFMPEG_MISSING%%FFPROBE_MISSING%" neq "00" (
    echo [INFO] Downloading and installing ffmpeg + ffprobe...
    echo        URL: %FFMPEG_DOWNLOAD_URL%
    echo.

    powershell -NoProfile -Command ^
        "[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12; " ^
        "$ProgressPreference = 'SilentlyContinue'; " ^
        "try { Invoke-WebRequest -Uri '%FFMPEG_DOWNLOAD_URL%' -OutFile '%FFMPEG_ZIP_FILE%' -UseBasicParsing } " ^
        "catch { Write-Host '[ERROR] Download failed:' $_.Exception.Message; exit 1 }"

    if %ERRORLEVEL% neq 0 (
        echo [ERROR] ffmpeg download failed.
        pause
        exit /b 1
    )

    if not exist "%FFMPEG_INSTALL_DIR%" mkdir "%FFMPEG_INSTALL_DIR%"

    powershell -NoProfile -Command ^
        "$zip = [System.IO.Compression.ZipFile]::OpenRead('%FFMPEG_ZIP_FILE%'); " ^
        "foreach ($entry in $zip.Entries) { " ^
        "    if ($entry.Name -eq 'ffmpeg.exe' -or $entry.Name -eq 'ffprobe.exe') { " ^
        "        $dest = Join-Path '%FFMPEG_INSTALL_DIR%' $entry.Name; " ^
        "        [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $dest, $true); " ^
        "    } " ^
        "}; " ^
        "$zip.Dispose()"

    if %ERRORLEVEL% neq 0 (
        echo [ERROR] ffmpeg extraction failed.
        pause
        exit /b 1
    )

    del "%FFMPEG_ZIP_FILE%" >nul 2>nul

    :: Add to User PATH if not already there
    powershell -NoProfile -Command ^
        "$userPath = [Environment]::GetEnvironmentVariable('PATH', 'User'); " ^
        "if ($userPath -split ';' | Where-Object { $_ -eq '%FFMPEG_INSTALL_DIR%' }) { " ^
        "    exit 0 " ^
        "} else { " ^
        "    $newPath = $userPath.TrimEnd(';') + ';%FFMPEG_INSTALL_DIR%'; " ^
        "    [Environment]::SetEnvironmentVariable('PATH', $newPath, 'User'); " ^
        "}"

    set "PATH=%PATH%;%FFMPEG_INSTALL_DIR%"
    echo [OK] ffmpeg/ffprobe installed.
    echo.
)

:: ── Final Verification ──────────────────────────────────────────
:FINAL_VERIFICATION
echo ============================================================
echo   Verification Results
echo ============================================================
echo.

set "ALL_OK=1"

where HandBrakeCLI >nul 2>nul
if %ERRORLEVEL% equ 0 (
    echo [OK] HandBrakeCLI
) else (
    echo [ERROR] HandBrakeCLI still not found.
    set "ALL_OK=0"
)

where ffmpeg >nul 2>nul
if %ERRORLEVEL% equ 0 (
    echo [OK] ffmpeg
) else (
    echo [ERROR] ffmpeg still not found.
    set "ALL_OK=0"
)

where ffprobe >nul 2>nul
if %ERRORLEVEL% equ 0 (
    echo [OK] ffprobe
) else (
    echo [ERROR] ffprobe still not found.
    set "ALL_OK=0"
)

where unrar >nul 2>nul
if %ERRORLEVEL% equ 0 (
    echo [OK] UnRAR
) else (
    echo [ERROR] UnRAR still not found.
    set "ALL_OK=0"
)

echo.
if "%ALL_OK%"=="1" (
    echo ============================================================
    echo   SUCCESS! All dependencies installed.
    echo ============================================================
    echo.
    echo You may need to restart your terminal or the application
    echo for PATH changes to take effect.
) else (
    echo ============================================================
    echo   WARNING: Some dependencies could not be verified.
    echo ============================================================
    echo.
    echo Please restart your terminal and run this script again.
)
echo.
pause


:: ── Python Dependencies ──────────────────────────────────────────
echo ════════════════════════════════════════════════════════════════
echo   Step 1/3: Installing Python Packages
echo ════════════════════════════════════════════════════════════════
echo.

if not exist "requirements.txt" (
    echo [ERROR] requirements.txt not found.
    pause
    exit /b 1
)

echo [INFO] Running: pip install -r requirements.txt
pip install -r requirements.txt

if %ERRORLEVEL% neq 0 (
    echo [ERROR] Python package installation failed.
    pause
    exit /b 1
)

echo [OK] Python packages installed.
echo.

:: ── UnRAR ────────────────────────────────────────────────────────
echo ════════════════════════════════════════════════════════════════
echo   Step 2/3: Installing UnRAR Binary
echo ════════════════════════════════════════════════════════════════
echo.

:: Check if unrar is already in PATH
where unrar >nul 2>nul
if %ERRORLEVEL% equ 0 (
    echo [OK] UnRAR found in PATH. Skipping installation.
    goto HANDBRAKE
)

:: Check if our local copy exists
if exist "%UNRAR_INSTALL_DIR%\UnRAR.exe" (
    echo [OK] UnRAR found at %UNRAR_INSTALL_DIR%. Skipping installation.
    goto ADD_UNRAR_PATH
)

:: Copy UnRAR from source
if not exist "%UNRAR_SOURCE%" (
    echo [ERROR] %UNRAR_SOURCE% not found. Cannot copy UnRAR.
    pause
    exit /b 1
)

echo [INFO] Copying UnRAR from %UNRAR_SOURCE%...

if not exist "%UNRAR_INSTALL_DIR%" mkdir "%UNRAR_INSTALL_DIR%"

copy /Y "%UNRAR_SOURCE%" "%UNRAR_INSTALL_DIR%\UnRAR.exe" >nul 2>nul
if %ERRORLEVEL% neq 0 (
    echo [ERROR] Failed to copy UnRAR.
    pause
    exit /b 1
)

echo [OK] UnRAR copied to %UNRAR_INSTALL_DIR%

:ADD_UNRAR_PATH
:: Add to User PATH if not already there
powershell -NoProfile -Command ^
    "$userPath = [Environment]::GetEnvironmentVariable('PATH', 'User'); " ^
    "if ($userPath -split ';' | Where-Object { $_ -eq '%UNRAR_INSTALL_DIR%' }) { " ^
    "    exit 0 " ^
    "} else { " ^
    "    $newPath = $userPath.TrimEnd(';') + ';%UNRAR_INSTALL_DIR%'; " ^
    "    [Environment]::SetEnvironmentVariable('PATH', $newPath, 'User'); " ^
    "}"

set "PATH=%PATH%;%UNRAR_INSTALL_DIR%"
echo [OK] UnRAR added to PATH.
echo.

:: ── HandBrakeCLI ────────────────────────────────────────────────
:HANDBRAKE
echo ════════════════════════════════════════════════════════════════
echo   Step 3/3: Installing HandBrakeCLI and FFmpeg
echo ════════════════════════════════════════════════════════════════
echo.

:: ── Check HandBrakeCLI ──────────────────────────────────────────
where HandBrakeCLI >nul 2>nul
if %ERRORLEVEL% equ 0 (
    echo [OK] HandBrakeCLI found. Skipping installation.
    goto CHECK_FFMPEG
) else (
    echo [MISSING] HandBrakeCLI not found.
    set "HB_MISSING=1"
)

:: ── Check ffmpeg ────────────────────────────────────────────────
:CHECK_FFMPEG
where ffmpeg >nul 2>nul
if %ERRORLEVEL% equ 0 (
    echo [OK] ffmpeg found. Skipping installation.
    goto CHECK_FFPROBE
) else (
    echo [MISSING] ffmpeg not found.
    set "FFMPEG_MISSING=1"
)

:: ── Check ffprobe ───────────────────────────────────────────────
:CHECK_FFPROBE
where ffprobe >nul 2>nul
if %ERRORLEVEL% equ 0 (
    echo [OK] ffprobe found. Skipping installation.
    goto FINAL_VERIFICATION
) else (
    echo [MISSING] ffprobe not found.
    set "FFPROBE_MISSING=1"
)

echo.

:: ── Early exit if everything is already installed ───────────────
if "%HB_MISSING%%FFMPEG_MISSING%%FFPROBE_MISSING%"=="000" (
    echo [OK] All HandBrake dependencies already installed.
    goto FINAL_VERIFICATION
)

:: ════════════════════════════════════════════════════════════════
:: Install HandBrakeCLI if missing
:: ════════════════════════════════════════════════════════════════
if "%HB_MISSING%"=="1" (
    echo [INFO] Downloading and installing HandBrakeCLI v%HB_VERSION%...
    echo        URL: %HB_DOWNLOAD_URL%
    echo.

    powershell -NoProfile -Command ^
        "[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12; " ^
        "$ProgressPreference = 'SilentlyContinue'; " ^
        "try { Invoke-WebRequest -Uri '%HB_DOWNLOAD_URL%' -OutFile '%HB_ZIP_FILE%' -UseBasicParsing } " ^
        "catch { Write-Host '[ERROR] Download failed:' $_.Exception.Message; exit 1 }"

    if %ERRORLEVEL% neq 0 (
        echo [ERROR] HandBrakeCLI download failed.
        pause
        exit /b 1
    )

    if exist "%HB_INSTALL_DIR%" rmdir /s /q "%HB_INSTALL_DIR%"
    mkdir "%HB_INSTALL_DIR%"

    powershell -NoProfile -Command ^
        "Expand-Archive -Path '%HB_ZIP_FILE%' -DestinationPath '%HB_INSTALL_DIR%' -Force"

    if %ERRORLEVEL% neq 0 (
        echo [ERROR] HandBrakeCLI extraction failed.
        pause
        exit /b 1
    )

    del "%HB_ZIP_FILE%" >nul 2>nul

    :: Add to User PATH if not already there
    powershell -NoProfile -Command ^
        "$userPath = [Environment]::GetEnvironmentVariable('PATH', 'User'); " ^
        "if ($userPath -split ';' | Where-Object { $_ -eq '%HB_INSTALL_DIR%' }) { " ^
        "    exit 0 " ^
        "} else { " ^
        "    $newPath = $userPath.TrimEnd(';') + ';%HB_INSTALL_DIR%'; " ^
        "    [Environment]::SetEnvironmentVariable('PATH', $newPath, 'User'); " ^
        "}"

    set "PATH=%PATH%;%HB_INSTALL_DIR%"
    echo [OK] HandBrakeCLI installed.
    echo.
)

:: ════════════════════════════════════════════════════════════════
:: Install ffmpeg + ffprobe if either is missing
:: ════════════════════════════════════════════════════════════════
if "%FFMPEG_MISSING%%FFPROBE_MISSING%" neq "00" (
    echo [INFO] Downloading and installing ffmpeg + ffprobe...
    echo        URL: %FFMPEG_DOWNLOAD_URL%
    echo.

    powershell -NoProfile -Command ^
        "[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12; " ^
        "$ProgressPreference = 'SilentlyContinue'; " ^
        "try { Invoke-WebRequest -Uri '%FFMPEG_DOWNLOAD_URL%' -OutFile '%FFMPEG_ZIP_FILE%' -UseBasicParsing } " ^
        "catch { Write-Host '[ERROR] Download failed:' $_.Exception.Message; exit 1 }"

    if %ERRORLEVEL% neq 0 (
        echo [ERROR] ffmpeg download failed.
        pause
        exit /b 1
    )

    if not exist "%FFMPEG_INSTALL_DIR%" mkdir "%FFMPEG_INSTALL_DIR%"

    powershell -NoProfile -Command ^
        "$zip = [System.IO.Compression.ZipFile]::OpenRead('%FFMPEG_ZIP_FILE%'); " ^
        "foreach ($entry in $zip.Entries) { " ^
        "    if ($entry.Name -eq 'ffmpeg.exe' -or $entry.Name -eq 'ffprobe.exe') { " ^
        "        $dest = Join-Path '%FFMPEG_INSTALL_DIR%' $entry.Name; " ^
        "        [System.IO.Compression.ZipFileExtensions]::ExtractToFile($entry, $dest, $true); " ^
        "    } " ^
        "}; " ^
        "$zip.Dispose()"

    if %ERRORLEVEL% neq 0 (
        echo [ERROR] ffmpeg extraction failed.
        pause
        exit /b 1
    )

    del "%FFMPEG_ZIP_FILE%" >nul 2>nul

    :: Add to User PATH if not already there
    powershell -NoProfile -Command ^
        "$userPath = [Environment]::GetEnvironmentVariable('PATH', 'User'); " ^
        "if ($userPath -split ';' | Where-Object { $_ -eq '%FFMPEG_INSTALL_DIR%' }) { " ^
        "    exit 0 " ^
        "} else { " ^
        "    $newPath = $userPath.TrimEnd(';') + ';%FFMPEG_INSTALL_DIR%'; " ^
        "    [Environment]::SetEnvironmentVariable('PATH', $newPath, 'User'); " ^
        "}"

    set "PATH=%PATH%;%FFMPEG_INSTALL_DIR%"
    echo [OK] ffmpeg/ffprobe installed.
    echo.
)

:: ── Final Verification ──────────────────────────────────────────
:FINAL_VERIFICATION
echo ============================================================
echo   Verification Results
echo ============================================================
echo.

set "ALL_OK=1"

where HandBrakeCLI >nul 2>nul
if %ERRORLEVEL% equ 0 (
    echo [OK] HandBrakeCLI
) else (
    echo [ERROR] HandBrakeCLI still not found.
    set "ALL_OK=0"
)

where ffmpeg >nul 2>nul
if %ERRORLEVEL% equ 0 (
    echo [OK] ffmpeg
) else (
    echo [ERROR] ffmpeg still not found.
    set "ALL_OK=0"
)

where ffprobe >nul 2>nul
if %ERRORLEVEL% equ 0 (
    echo [OK] ffprobe
) else (
    echo [ERROR] ffprobe still not found.
    set "ALL_OK=0"
)

where unrar >nul 2>nul
if %ERRORLEVEL% equ 0 (
    echo [OK] UnRAR
) else (
    echo [ERROR] UnRAR still not found.
    set "ALL_OK=0"
)

echo.
if "%ALL_OK%"=="1" (
    echo ============================================================
    echo   SUCCESS! All dependencies installed.
    echo ============================================================
    echo.
    echo You may need to restart your terminal or the application
    echo for PATH changes to take effect.
) else (
    echo ============================================================
    echo   WARNING: Some dependencies could not be verified.
    echo ============================================================
    echo.
    echo Please restart your terminal and run this script again.
)
echo.
pause
