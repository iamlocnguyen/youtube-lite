@echo off
setlocal
title YouTube Lite - One-Click Installer

echo ================================================
echo   YouTube Lite - 1-Click Environment & App Setup
echo ================================================
echo.

powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\install.ps1"
set "EXIT_CODE=%ERRORLEVEL%"

echo.
if "%EXIT_CODE%"=="0" (
    echo [OK] Cai dat hoan tat! Ban co the mo "YouTube Lite" ngoai Desktop.
) else (
    echo [ERROR] Cai dat that bai (ma loi: %EXIT_CODE%). Vui long xem thong bao phia tren.
)

echo.
pause
exit /b %EXIT_CODE%
