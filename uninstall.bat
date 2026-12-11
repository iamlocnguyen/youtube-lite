@echo off
setlocal
title YouTube Lite - Uninstaller

echo ================================================
echo   YouTube Lite - Go cai dat
echo ================================================
echo.

powershell.exe -NoProfile -ExecutionPolicy Bypass -Command ^
    "$ErrorActionPreference = 'SilentlyContinue';" ^
    "foreach ($n in @('ytb-lite','ytb-login')) { Get-Process -Name $n | ForEach-Object { [void]$_.CloseMainWindow() } };" ^
    "Start-Sleep -Seconds 1;" ^
    "foreach ($n in @('ytb-lite','ytb-login')) { Get-Process -Name $n | Stop-Process -Force };" ^
    "$lnk = Join-Path ([Environment]::GetFolderPath('Desktop')) 'YouTube Lite.lnk';" ^
    "if (Test-Path -LiteralPath $lnk) { Remove-Item -LiteralPath $lnk -Force; Write-Host '[OK] Da xoa shortcut Desktop' };" ^
    "$appDir = Join-Path $env:LOCALAPPDATA 'ytb-lite\app';" ^
    "if (Test-Path -LiteralPath $appDir) { Remove-Item -LiteralPath $appDir -Recurse -Force; Write-Host '[OK] Da xoa thu muc ung dung' };" ^
    "$binDir = Join-Path $env:LOCALAPPDATA 'ytb-lite\bin';" ^
    "if (Test-Path -LiteralPath $binDir) { Remove-Item -LiteralPath $binDir -Recurse -Force; Write-Host '[OK] Da xoa mpv & yt-dlp portable' }"

echo.
set /p "REMOVE_DATA=Ban co muon xoa luon du lieu dang nhap Google trong %%LOCALAPPDATA%%\ytb-lite khong? (y/N): "
if /i "%REMOVE_DATA%"=="y" (
    powershell.exe -NoProfile -ExecutionPolicy Bypass -Command ^
        "$p = Join-Path $env:LOCALAPPDATA 'ytb-lite';" ^
        "if (Test-Path -LiteralPath $p) { Remove-Item -LiteralPath $p -Recurse -Force; Write-Host '[OK] Da xoa du lieu dang nhap' }"
) else (
    echo [INFO] Giu lai phien dang nhap Google.
)

echo.
echo [OK] Hoan tat go cai dat YouTube Lite.
pause
