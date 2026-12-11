<#
.SYNOPSIS
    One-click portable installer for YouTube Lite (Native Rust) on Windows 10/11 (PowerShell 5.1+).

.DESCRIPTION
    1. Verifies Microsoft Edge WebView2 Runtime (used exclusively by the one-shot ytb-login.exe helper).
    2. Installs a self-contained Rust GNU toolchain inside <RepoRoot>\.env\ (no global PATH or MSVC needed).
    3. Builds the optimized release workspace (ytb-lite.exe + ytb-login.exe).
    4. Migrates portable mpv/yt-dlp and DPAPI auth from legacy %LOCALAPPDATA%\ytb-native if present,
       or downloads portable yt-dlp.exe & mpv.exe into %LOCALAPPDATA%\ytb-lite\bin\.
    5. Deploys to %LOCALAPPDATA%\ytb-lite\app\, creates Desktop shortcut "YouTube Lite.lnk",
       and cleans up legacy ytb-native / WebView2 cache artifacts once migration succeeds.
#>

[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'

# Ensure TLS 1.2 is enabled in Windows PowerShell 5.1 before any HTTPS downloads.
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

$RepoRoot       = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$EnvRoot        = Join-Path $RepoRoot '.env'
$RustupHome     = Join-Path $EnvRoot 'rustup'
$CargoHome      = Join-Path $EnvRoot 'cargo'
$CargoBinDir    = Join-Path $CargoHome 'bin'
$LocalCargo     = Join-Path $CargoBinDir 'cargo.exe'

$AppDataRoot    = Join-Path $env:LOCALAPPDATA 'ytb-lite'
$InstallDir     = Join-Path $AppDataRoot 'app'
$BinDir         = Join-Path $AppDataRoot 'bin'
$LegacyNative   = Join-Path $env:LOCALAPPDATA 'ytb-native'
$LegacyWebView  = Join-Path $AppDataRoot 'webview2'

$DesktopDir     = [Environment]::GetFolderPath('Desktop')
$ShortcutPath   = Join-Path $DesktopDir 'YouTube Lite.lnk'
$LegacyShortcut = Join-Path $DesktopDir 'YouTube Native.lnk'
$MainExeName    = 'ytb-lite.exe'
$LoginExeName   = 'ytb-login.exe'
$IconName       = 'youtube.ico'

function Write-Step { param([string]$Message) Write-Host "`n==> $Message" -ForegroundColor Cyan }
function Write-Ok   { param([string]$Message) Write-Host "  [OK] $Message" -ForegroundColor Green }
function Write-Warn { param([string]$Message) Write-Host "  [WARN] $Message" -ForegroundColor Yellow }

function Test-WebView2Installed {
    $guid = '{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}'
    $regPaths = @(
        "HKLM:\SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\Clients\$guid",
        "HKLM:\SOFTWARE\Microsoft\EdgeUpdate\Clients\$guid",
        "HKCU:\Software\Microsoft\EdgeUpdate\Clients\$guid"
    )
    foreach ($path in $regPaths) {
        if (Test-Path -LiteralPath $path) {
            $pv = (Get-ItemProperty -LiteralPath $path -Name 'pv' -ErrorAction SilentlyContinue).pv
            if (-not [string]::IsNullOrWhiteSpace($pv) -and $pv -ne '0.0.0.0') {
                return $pv
            }
        }
    }
    return $null
}

function Install-WebView2 {
    $winget = Get-Command winget.exe -ErrorAction SilentlyContinue
    $fallbackUrl = 'https://developer.microsoft.com/en-us/microsoft-edge/webview2/'
    if (-not $winget) {
        throw "Khong tim thay 'winget' de tu dong cai WebView2 Runtime. Vui long tai thu cong tai: $fallbackUrl"
    }
    Write-Host "  Dang cai dat Microsoft Edge WebView2 Runtime qua winget..." -ForegroundColor Yellow
    & $winget.Source install --exact --id Microsoft.EdgeWebView2Runtime --source winget --silent --accept-package-agreements --accept-source-agreements
    if ($LASTEXITCODE -ne 0) {
        throw "Cai dat WebView2 Runtime that bai (exit code $LASTEXITCODE). Tai thu cong tai: $fallbackUrl"
    }
}

function Ensure-LocalRustEnv {
    $env:RUSTUP_HOME = $RustupHome
    $env:CARGO_HOME  = $CargoHome
    $env:Path        = "$CargoBinDir;$env:Path"

    if (Test-Path -LiteralPath $LocalCargo) {
        $ver = & $LocalCargo --version
        Write-Ok "Moi truong cuc bo .env da san sang: $ver"
        return
    }

    Write-Host "  Dang tao moi truong Rust cuc bo trong: $EnvRoot" -ForegroundColor Yellow
    New-Item -ItemType Directory -Path $EnvRoot -Force | Out-Null

    $rustupInit = Join-Path $EnvRoot 'rustup-init.exe'
    try {
        Write-Host "  Dang tai rustup-init.exe..." -ForegroundColor Yellow
        Invoke-WebRequest -Uri 'https://win.rustup.rs/x86_64' -OutFile $rustupInit -UseBasicParsing
        Write-Host "  Dang cai toolchain stable-x86_64-pc-windows-gnu vao .env\ (khong can MSVC)..." -ForegroundColor Yellow
        & $rustupInit -y --no-modify-path --default-host x86_64-pc-windows-gnu --default-toolchain stable --profile minimal
        if ($LASTEXITCODE -ne 0) {
            throw "rustup-init that bai (exit code $LASTEXITCODE)."
        }
    } finally {
        if (Test-Path -LiteralPath $rustupInit) {
            Remove-Item -LiteralPath $rustupInit -Force -ErrorAction SilentlyContinue
        }
    }

    if (-not (Test-Path -LiteralPath $LocalCargo)) {
        throw "Khong tim thay cargo.exe trong moi truong cuc bo: $LocalCargo"
    }
    Write-Ok "Da cai xong moi truong cuc bo trong .env\: $(& $LocalCargo --version)"
}

function Stop-RunningApps {
    foreach ($name in @('ytb-lite', 'ytb-native', 'ytb-login')) {
        $running = Get-Process -Name $name -ErrorAction SilentlyContinue
        if (-not $running) { continue }
        Write-Warn "Phat hien $name dang chay, dang dong de cap nhat..."
        foreach ($p in $running) { [void]$p.CloseMainWindow() }
        Start-Sleep -Seconds 2
        $still = Get-Process -Name $name -ErrorAction SilentlyContinue
        if ($still) {
            $still | Stop-Process -Force -ErrorAction SilentlyContinue
            Start-Sleep -Milliseconds 500
        }
    }
}

function Migrate-LegacyNativeData {
    if (-not (Test-Path -LiteralPath $LegacyNative)) { return }

    # Copy portable mpv/yt-dlp binaries if destination bin is empty.
    $legacyBin = Join-Path $LegacyNative 'bin'
    if (Test-Path -LiteralPath $legacyBin) {
        if (-not (Test-Path -LiteralPath (Join-Path $BinDir 'mpv.exe')) -or -not (Test-Path -LiteralPath (Join-Path $BinDir 'yt-dlp.exe'))) {
            Write-Host "  Dang chuyen mpv & yt-dlp tu ytb-native\bin sang ytb-lite\bin..." -ForegroundColor Yellow
            Copy-Item -Path (Join-Path $legacyBin '*') -Destination $BinDir -Recurse -Force
        }
    }

    # Copy DPAPI auth session safely (copy -> .tmp -> rename) if destination auth.dpapi does not exist.
    $legacyAuth = Join-Path $LegacyNative 'auth.dpapi'
    $targetAuth = Join-Path $AppDataRoot 'auth.dpapi'
    if ((Test-Path -LiteralPath $legacyAuth) -and -not (Test-Path -LiteralPath $targetAuth)) {
        $tmpAuth = "$targetAuth.tmp"
        Copy-Item -LiteralPath $legacyAuth -Destination $tmpAuth -Force
        if ((Get-Item -LiteralPath $tmpAuth).Length -gt 0) {
            Move-Item -LiteralPath $tmpAuth -Destination $targetAuth -Force
            Write-Ok "Da chuyen phien dang nhap Google (auth.dpapi) sang ytb-lite"
        } else {
            Remove-Item -LiteralPath $tmpAuth -Force -ErrorAction SilentlyContinue
        }
    }
}

function Ensure-PortablePlayerTools {
    $ytdlpPath = Join-Path $BinDir 'yt-dlp.exe'
    if (-not (Test-Path -LiteralPath $ytdlpPath)) {
        Write-Host "  Dang tai yt-dlp.exe..." -ForegroundColor Yellow
        $tmp = "$ytdlpPath.download"
        Invoke-WebRequest -Uri 'https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe' -OutFile $tmp -UseBasicParsing
        Move-Item -LiteralPath $tmp -Destination $ytdlpPath -Force
    }
    Write-Ok "yt-dlp.exe san sang: $ytdlpPath"

    $mpvPath = Join-Path $BinDir 'mpv.exe'
    if (-not (Test-Path -LiteralPath $mpvPath)) {
        Write-Host "  Dang tai mpv portable (Windows x64)..." -ForegroundColor Yellow
        $headers = @{ 'User-Agent' = 'ytb-lite-installer' }
        $release = Invoke-RestMethod -Uri 'https://api.github.com/repos/shinchiro/mpv-winbuild-cmake/releases/latest' -Headers $headers
        $asset = $release.assets | Where-Object { $_.name -match '^mpv-x86_64-\d{8}-git-.*\.7z$' -and $_.name -notmatch 'v3' } | Select-Object -First 1
        if ($null -eq $asset) {
            $asset = $release.assets | Where-Object { $_.name -match '^mpv-x86_64-.*\.7z$' } | Select-Object -First 1
        }
        if ($null -eq $asset) {
            throw "Khong tim thay goi mpv x64 trong GitHub releases."
        }
        $archivePath = Join-Path $env:TEMP $asset.name
        $extractDir  = Join-Path $env:TEMP ("mpv-extract-" + [guid]::NewGuid().ToString('N'))
        New-Item -ItemType Directory -Path $extractDir -Force | Out-Null
        try {
            Invoke-WebRequest -Uri $asset.browser_download_url -OutFile $archivePath -UseBasicParsing
            $sevenZip = Get-Command 7z -ErrorAction SilentlyContinue
            if ($sevenZip) {
                & $sevenZip.Source x $archivePath "-o$extractDir" -y | Out-Null
            } else {
                & tar -xf $archivePath -C $extractDir
            }
            $foundMpv = Get-ChildItem -LiteralPath $extractDir -Recurse -Filter 'mpv.exe' | Select-Object -First 1
            if (-not $foundMpv) {
                throw "Khong tim thay mpv.exe sau khi giai nen."
            }
            Copy-Item -Path (Join-Path $foundMpv.DirectoryName '*') -Destination $BinDir -Recurse -Force
        } finally {
            Remove-Item -LiteralPath $archivePath -Force -ErrorAction SilentlyContinue
            Remove-Item -LiteralPath $extractDir -Recurse -Force -ErrorAction SilentlyContinue
        }
    }
    Write-Ok "mpv.exe san sang: $mpvPath"
}

# --- Step 1: Ensure WebView2 Runtime (only used by one-shot ytb-login.exe) ---
Write-Step "1/5 Kiem tra Microsoft Edge WebView2 Runtime (cho trinh dang nhap Google)"
$wv2Version = Test-WebView2Installed
if ($wv2Version) {
    Write-Ok "WebView2 Runtime da co san (v$wv2Version)"
} else {
    Install-WebView2
    if (-not (Test-WebView2Installed)) {
        throw "Khong the xac nhan WebView2 Runtime sau khi cai dat."
    }
    Write-Ok "Da cai dat WebView2 Runtime"
}

# --- Step 2: Ensure local Rust GNU toolchain inside <RepoRoot>\.env\ ---
Write-Step "2/5 Kiem tra & cai moi truong Rust cuc bo trong .env\"
Ensure-LocalRustEnv

# --- Step 3: Build optimized release workspace ---
Write-Step "3/5 Bien dich YouTube Lite Native (ytb-lite.exe + ytb-login.exe)"
Stop-RunningApps
Push-Location -LiteralPath $RepoRoot
try {
    & $LocalCargo build --release --workspace
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build --release --workspace that bai (exit code $LASTEXITCODE)."
    }
} finally {
    Pop-Location
}

$builtMain  = Join-Path $RepoRoot "target\release\$MainExeName"
$builtLogin = Join-Path $RepoRoot "target\release\$LoginExeName"
$sourceIco  = Join-Path $RepoRoot "assets\$IconName"
if (-not (Test-Path -LiteralPath $builtMain))  { throw "Khong tim thay: $builtMain" }
if (-not (Test-Path -LiteralPath $builtLogin)) { throw "Khong tim thay: $builtLogin" }

# --- Step 4: Deploy binaries, migrate data, ensure portable mpv & yt-dlp ---
Write-Step "4/5 Cai dat ung dung va cong cu phat video (mpv + yt-dlp)"
New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
New-Item -ItemType Directory -Path $BinDir -Force | Out-Null

$installedMain  = Join-Path $InstallDir $MainExeName
$installedLogin = Join-Path $InstallDir $LoginExeName
$installedIco   = Join-Path $InstallDir $IconName

Copy-Item -LiteralPath $builtMain  -Destination $installedMain  -Force
Copy-Item -LiteralPath $builtLogin -Destination $installedLogin -Force
if (Test-Path -LiteralPath $sourceIco) {
    Copy-Item -LiteralPath $sourceIco -Destination $installedIco -Force
}

Migrate-LegacyNativeData
Ensure-PortablePlayerTools

# --- Step 5: Create single Desktop shortcut & clean up legacy artifacts ---
Write-Step "5/5 Tao shortcut Desktop duy nhat va don ban cu"
$wsh = New-Object -ComObject WScript.Shell
$shortcut = $wsh.CreateShortcut($ShortcutPath)
$shortcut.TargetPath       = $installedMain
$shortcut.WorkingDirectory = $InstallDir
if (Test-Path -LiteralPath $installedIco) {
    $shortcut.IconLocation = "$installedIco,0"
}
$shortcut.Description = 'YouTube Lite - Native Rust YouTube Desktop Client'
$shortcut.Save()

if (Test-Path -LiteralPath $LegacyShortcut) {
    Remove-Item -LiteralPath $LegacyShortcut -Force -ErrorAction SilentlyContinue
    Write-Ok "Da xoa shortcut cu: YouTube Native.lnk"
}
if (Test-Path -LiteralPath $LegacyWebView) {
    Remove-Item -LiteralPath $LegacyWebView -Recurse -Force -ErrorAction SilentlyContinue
    Write-Ok "Da don cache WebView2 cu: $LegacyWebView"
}
if (Test-Path -LiteralPath $LegacyNative) {
    Remove-Item -LiteralPath $LegacyNative -Recurse -Force -ErrorAction SilentlyContinue
    Write-Ok "Da don thu muc cu: $LegacyNative"
}

Write-Ok "Da cai dat YouTube Lite (Native) tai: $installedMain"
Write-Ok "Shortcut Desktop: $ShortcutPath"
