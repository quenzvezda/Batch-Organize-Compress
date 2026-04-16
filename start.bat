@echo off
setlocal enabledelayedexpansion

:: Reload PATH from registry so Python inherits the latest tool locations.
powershell -NoProfile -Command ^
    "$userPath = [Environment]::GetEnvironmentVariable('PATH', 'User'); " ^
    "$machinePath = [Environment]::GetEnvironmentVariable('PATH', 'Machine'); " ^
    "$env:PATH = ($userPath.TrimEnd(';') + ';' + $machinePath.TrimEnd(';')).Trim(';'); " ^
    "$env:PYTHONUNBUFFERED = '1'; " ^
    "Set-Location -LiteralPath '%~dp0'; " ^
    "& pythonw src\main.py"
