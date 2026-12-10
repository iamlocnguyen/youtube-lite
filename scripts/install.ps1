<#
.SYNOPSIS
    One-click portable installer for YouTube Lite (ytb-lite) on Windows 10/11 (PowerShell 5.1+).

.DESCRIPTION
    Installs a dedicated, self-contained Rust GNU toolchain strictly inside <RepoRoot>\.env\
    (RUSTUP_HOME and CARGO_HOME) without modifying global PATH or requiring MSVC Build Tools,
    verifies Microsoft Edge WebView2 Runtime, builds the optimized release binary, deploys it to
    %LOCALAPPDATA%\ytb-lite\app, and creates a Desktop shortcut with the YouTube icon.
#>

[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'

# Ensure TLS 1.2 is enabled in Windows PowerShell 5.1 before downloading rustup-init.exe.
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

# Resolve paths safely so spaces in repository paths never break execution.
$RepoRoot     = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$EnvRoot      = Join-Path $RepoRoot '.env'
$RustupHome   = Join-Path $EnvRoot 'rustup'
$CargoHome    = Join-Path $EnvRoot 'cargo'
$CargoBinDir  = Join-Path $CargoHome 'bin'
$LocalCargo   = Join-Path $CargoBinDir 'cargo.exe'

$InstallDir   = Join-Path $env:LOCALAPPDATA 'ytb-lite\app'
$DesktopDir   = [Environment]::GetFolderPath('Desktop')
$ShortcutPath = Join-Path $DesktopDir 'YouTube Lite.lnk'
$ExeName      = 'ytb-lite.exe'
$IconName     = 'youtube.ico'

function Write-Step {
    param([string]$Message)
    Write-Host "`n==> $Message" -ForegroundColor Cyan
}

function Write-Ok {
    param([string]$Message)
    Write-Host "  [OK] $Message" -ForegroundColor Green
}

function Write-Warn {
    param([string]$Message)
    Write-Host "  [WARN] $Message" -ForegroundColor Yellow
}

<#
.SYNOPSIS
    Checks Registry (HKLM/HKCU, 32-bit and 64-bit) for Microsoft Edge WebView2 Evergreen Runtime.
#>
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

<#
.SYNOPSIS
    Installs WebView2 Evergreen Runtime via winget, failing with an official link if winget is absent.
#>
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

<#
.SYNOPSIS
    Installs a dedicated portable Rust GNU toolchain inside <RepoRoot>\.env\ without touching global PATH.
    Using x86_64-pc-windows-gnu includes its own linker and avoids requiring Visual Studio / MSVC Build Tools.
#>
function Ensure-LocalRustEnv {
    # Bind RUSTUP_HOME and CARGO_HOME strictly to <RepoRoot>\.env\ for this process.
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
        # Clean up temporary bootstrapper whether install succeeded or failed.
        if (Test-Path -LiteralPath $rustupInit) {
            Remove-Item -LiteralPath $rustupInit -Force -ErrorAction SilentlyContinue
        }
    }

    if (-not (Test-Path -LiteralPath $LocalCargo)) {
        throw "Khong tim thay cargo.exe trong moi truong cuc bo: $LocalCargo"
    }

    $ver = & $LocalCargo --version
    Write-Ok "Da cai xong moi truong cuc bo trong .env\: $ver"
}

<#
.SYNOPSIS
    Gracefully closes any running ytb-lite.exe instances so deploying the new binary never hits a file lock.
#>
function Stop-RunningApp {
    $running = Get-Process -Name 'ytb-lite' -ErrorAction SilentlyContinue
    if (-not $running) { return }

    Write-Warn "Phat hien YouTube Lite dang chay, dang dong de cap nhat..."
    foreach ($p in $running) {
        [void]$p.CloseMainWindow()
    }
    Start-Sleep -Seconds 2

    $stillRunning = Get-Process -Name 'ytb-lite' -ErrorAction SilentlyContinue
    if ($stillRunning) {
        $stillRunning | Stop-Process -Force -ErrorAction SilentlyContinue
        Start-Sleep -Milliseconds 500
    }
}

# --- Step 1: Ensure Microsoft Edge WebView2 Runtime ---
Write-Step "1/4 Kiem tra Microsoft Edge WebView2 Runtime"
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

# --- Step 2: Ensure dedicated local Rust environment inside <RepoRoot>\.env\ ---
Write-Step "2/4 Kiem tra & cai moi truong Rust cuc bo trong .env\"
Ensure-LocalRustEnv

# --- Step 3: Build optimized release binary using local .env\ toolchain ---
Write-Step "3/4 Bien dich YouTube Lite (release mode)"
Push-Location -LiteralPath $RepoRoot
try {
    & $LocalCargo build --release
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build --release that bai (exit code $LASTEXITCODE)."
    }
} finally {
    Pop-Location
}

$builtExe  = Join-Path $RepoRoot "target\release\$ExeName"
$sourceIco = Join-Path $RepoRoot "assets\$IconName"
if (-not (Test-Path -LiteralPath $builtExe)) {
    throw "Khong tim thay file sau khi build: $builtExe"
}
if (-not (Test-Path -LiteralPath $sourceIco)) {
    throw "Khong tim thay file icon: $sourceIco"
}

# --- Step 4: Deploy to %LOCALAPPDATA%\ytb-lite\app and create Desktop shortcut ---
Write-Step "4/4 Cai dat ung dung va tao shortcut ngoai Desktop"
Stop-RunningApp

if (-not (Test-Path -LiteralPath $InstallDir)) {
    New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
}

$installedExe = Join-Path $InstallDir $ExeName
$installedIco = Join-Path $InstallDir $IconName

Copy-Item -LiteralPath $builtExe  -Destination $installedExe -Force
Copy-Item -LiteralPath $sourceIco -Destination $installedIco -Force

$wsh = New-Object -ComObject WScript.Shell
$shortcut = $wsh.CreateShortcut($ShortcutPath)
$shortcut.TargetPath       = $installedExe
$shortcut.WorkingDirectory = $InstallDir
$shortcut.IconLocation     = "$installedIco,0"
$shortcut.Description      = 'YouTube Lite - Ad-free low-RAM YouTube client'
$shortcut.Save()

Write-Ok "Moi truong Rust cuc bo: $EnvRoot"
Write-Ok "Da cai dat ung dung vao: $installedExe"
Write-Ok "Da tao shortcut Desktop: $ShortcutPath"
Write-Host "`nPhim tat: Ctrl+Shift+M (Lite/Desktop) | Ctrl+Shift+A (Bat/Tat AdBlock) | Alt+Left/Right | F5" -ForegroundColor Gray
