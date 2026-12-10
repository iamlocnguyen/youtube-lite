<#
.SYNOPSIS
    One-click installer for YouTube Lite (ytb-lite) on Windows 10/11 (PowerShell 5.1+).

.DESCRIPTION
    Automatically verifies and installs missing prerequisites (Microsoft Edge WebView2 Runtime,
    MSVC C++ Build Tools + Windows SDK, and Rust/Cargo via rustup), builds the optimized release
    binary, deploys it to %LOCALAPPDATA%\ytb-lite\app, and creates a Desktop shortcut with the
    YouTube icon.
#>

[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'

# Resolve paths using -LiteralPath-safe joins so spaces in repository paths never break execution.
$RepoRoot   = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$InstallDir = Join-Path $env:LOCALAPPDATA 'ytb-lite\app'
$DesktopDir = [Environment]::GetFolderPath('Desktop')
$ShortcutPath = Join-Path $DesktopDir 'YouTube Lite.lnk'
$ExeName    = 'ytb-lite.exe'
$IconName   = 'youtube.ico'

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
    Refreshes the current PowerShell process PATH from Machine and User registry environments
    so newly installed tools (like rustup/cargo) work immediately without restarting the shell.
#>
function Update-SessionPath {
    $machinePath = [Environment]::GetEnvironmentVariable('Path', 'Machine')
    $userPath    = [Environment]::GetEnvironmentVariable('Path', 'User')
    $cargoBin    = Join-Path $env:USERPROFILE '.cargo\bin'

    $parts = @($machinePath, $userPath, $cargoBin) | Where-Object { -not [string]::IsNullOrWhiteSpace($_) }
    $env:Path = ($parts -join ';')
}

<#
.SYNOPSIS
    Installs a package by exact Winget ID, failing with a clear manual download URL if winget is absent.
#>
function Install-WithWinget {
    param(
        [Parameter(Mandatory)][string]$PackageId,
        [Parameter(Mandatory)][string]$DisplayName,
        [Parameter(Mandatory)][string]$FallbackUrl,
        [string]$OverrideArgs = ''
    )

    $winget = Get-Command winget.exe -ErrorAction SilentlyContinue
    if (-not $winget) {
        throw "Khong tim thay 'winget' de tu dong cai $DisplayName. Vui long cai thu cong tai: $FallbackUrl"
    }

    Write-Host "  Dang cai dat $DisplayName qua winget ($PackageId)..." -ForegroundColor Yellow
    $args = @(
        'install', '--exact', '--id', $PackageId,
        '--source', 'winget',
        '--accept-package-agreements',
        '--accept-source-agreements'
    )
    if (-not [string]::IsNullOrWhiteSpace($OverrideArgs)) {
        $args += @('--override', $OverrideArgs)
    } else {
        $args += '--silent'
    }

    & $winget.Source @args
    if ($LASTEXITCODE -ne 0) {
        throw "Cai dat $DisplayName that bai (exit code $LASTEXITCODE). Ban co the cai thu cong tai: $FallbackUrl"
    }
    Update-SessionPath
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
    Detects whether MSVC C++ Build Tools (x64) and Windows 10/11 SDK are present via vswhere and Kits folder.
#>
function Test-MsvcAndSdkInstalled {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    $hasMsvc = $false

    if (Test-Path -LiteralPath $vswhere) {
        $installPath = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath 2>$null
        if (-not [string]::IsNullOrWhiteSpace($installPath)) {
            $hasMsvc = $true
        }
    }

    # Also accept link.exe already available on PATH (e.g., portable/custom MSVC toolchain).
    if (-not $hasMsvc -and (Get-Command link.exe -ErrorAction SilentlyContinue)) {
        $hasMsvc = $true
    }
    if (-not $hasMsvc) {
        return $false
    }

    $sdkLibRoot = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\Lib'
    if (-not (Test-Path -LiteralPath $sdkLibRoot)) {
        return $false
    }
    $sdkVersions = Get-ChildItem -LiteralPath $sdkLibRoot -Directory -ErrorAction SilentlyContinue
    foreach ($ver in $sdkVersions) {
        $umLib   = Join-Path $ver.FullName 'um\x64'
        $ucrtLib = Join-Path $ver.FullName 'ucrt\x64'
        if ((Test-Path -LiteralPath $umLib) -and (Test-Path -LiteralPath $ucrtLib)) {
            return $true
        }
    }
    return $false
}

<#
.SYNOPSIS
    Locates cargo.exe from PATH, CARGO_HOME, or default %USERPROFILE%\.cargo\bin.
#>
function Find-CargoExe {
    $cmd = Get-Command cargo.exe -ErrorAction SilentlyContinue
    if ($cmd) { return $cmd.Source }

    $candidates = @()
    if (-not [string]::IsNullOrWhiteSpace($env:CARGO_HOME)) {
        $candidates += (Join-Path $env:CARGO_HOME 'bin\cargo.exe')
    }
    $candidates += (Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe')

    foreach ($c in $candidates) {
        if (Test-Path -LiteralPath $c) { return $c }
    }
    return $null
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
Write-Step "1/5 Kiem tra Microsoft Edge WebView2 Runtime"
$wv2Version = Test-WebView2Installed
if ($wv2Version) {
    Write-Ok "WebView2 Runtime da co san (v$wv2Version)"
} else {
    Install-WithWinget `
        -PackageId 'Microsoft.EdgeWebView2Runtime' `
        -DisplayName 'Microsoft Edge WebView2 Runtime' `
        -FallbackUrl 'https://developer.microsoft.com/en-us/microsoft-edge/webview2/'
    if (-not (Test-WebView2Installed)) {
        throw "Khong the xac nhan WebView2 Runtime sau khi cai dat."
    }
    Write-Ok "Da cai dat WebView2 Runtime"
}

# --- Step 2: Ensure Rust / Cargo ---
Write-Step "2/5 Kiem tra Rust / Cargo"
$cargoExe = Find-CargoExe
if (-not $cargoExe) {
    Install-WithWinget `
        -PackageId 'Rustlang.Rustup' `
        -DisplayName 'Rust (rustup)' `
        -FallbackUrl 'https://rustup.rs/'
    $cargoExe = Find-CargoExe
    if (-not $cargoExe) {
        throw "Khong tim thay cargo.exe sau khi cai rustup. Hay mo lai terminal va chay lai install.bat."
    }
}
$cargoVersion = & $cargoExe --version
Write-Ok "San sang: $cargoVersion"

# --- Step 3: Ensure C++ Build Tools only when using MSVC Rust toolchain ---
Write-Step "3/5 Kiem tra trinh lien ket (MSVC / GNU toolchain)"
$rustcExe = Join-Path (Split-Path -Parent $cargoExe) 'rustc.exe'
$hostTarget = ''
if (Test-Path -LiteralPath $rustcExe) {
    $hostLine = (& $rustcExe -vV 2>$null | Select-String '^host:\s*(.+)$')
    if ($hostLine) { $hostTarget = $hostLine.Matches[0].Groups[1].Value.Trim() }
}

if ($hostTarget -like '*-windows-gnu') {
    Write-Ok "Dang dung Rust GNU toolchain ($hostTarget) - khong can MSVC Build Tools"
} elseif (Test-MsvcAndSdkInstalled) {
    Write-Ok "MSVC Build Tools & Windows SDK da san sang ($hostTarget)"
} else {
    Install-WithWinget `
        -PackageId 'Microsoft.VisualStudio.2022.BuildTools' `
        -DisplayName 'Visual Studio 2022 C++ Build Tools' `
        -FallbackUrl 'https://visualstudio.microsoft.com/visual-cpp-build-tools/' `
        -OverrideArgs '--wait --quiet --norestart --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended'
    Write-Ok "Da cai dat MSVC C++ Build Tools"
}

# --- Step 4: Build optimized release binary ---
Write-Step "4/5 Bien dich YouTube Lite (release mode)"
Push-Location -LiteralPath $RepoRoot
try {
    & $cargoExe build --release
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

# --- Step 5: Deploy to %LOCALAPPDATA%\ytb-lite\app and create Desktop shortcut ---
Write-Step "5/5 Cai dat ung dung va tao shortcut ngoai Desktop"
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

Write-Ok "Da cai dat vao: $installedExe"
Write-Ok "Da tao shortcut Desktop: $ShortcutPath"
Write-Host "`nPhim tat: Ctrl+Shift+M (Lite/Desktop) | Ctrl+Shift+A (Bat/Tat AdBlock) | Alt+Left/Right | F5" -ForegroundColor Gray
