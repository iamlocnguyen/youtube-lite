@echo off
setlocal
title YouTube Lite - Uninstaller

echo ================================================
echo   YouTube Lite - Go cai dat
echo ================================================
echo.

powershell.exe -NoProfile -ExecutionPolicy Bypass -Command ^
    "$ErrorActionPreference = 'SilentlyContinue';" ^
    "Get-Process -Name 'ytb-lite' | ForEach-Object { [void]$_.CloseMainWindow() };" ^
    "Start-Sleep -Seconds 1;" ^
    "Get-Process -Name 'ytb-lite' | Stop-Process -Force;" ^
    "$lnk = Join-Path ([Environment]::GetFolderPath('Desktop')) 'YouTube Lite.lnk';" ^
    "if (Test-Path -LiteralPath $lnk) { Remove-Item -LiteralPath $lnk -Force; Write-Host '[OK] Da xoa shortcut Desktop' };" ^
    "$appDir = Join-Path $env:LOCALAPPDATA 'ytb-lite\app';" ^
    "if (Test-Path -LiteralPath $appDir) { Remove-Item -LiteralPath $appDir -Recurse -Force; Write-Host '[OK] Da xoa thu muc ung dung' }"

echo.
set /p "REMOVE_DATA=Ban co muon xoa luon du lieu dang nhap Google trong %%LOCALAPPDATA%%\ytb-lite\webview2 khong? (y/N): "
if /i "%REMOVE_DATA%"=="y" (
    powershell.exe -NoProfile -ExecutionPolicy Bypass -Command ^
        "$p = Join-Path $env:LOCALAPPDATA 'ytb-lite\webview2';" ^
        "if (Test-Path -LiteralPath $p) { Remove-Item -LiteralPath $p -Recurse -Force; Write-Host '[OK] Da xoa du lieu dang nhap' }"
) else (
    echo [INFO] Giu lai phien dang nhap Google.
)

echo.
echo [OK] Hoan tat go cai dat YouTube Lite.
pause
