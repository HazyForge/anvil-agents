#Requires -Version 5.1
<#
.SYNOPSIS
  Build and install Anvil Agents Desktop natively on Windows 11.

.DESCRIPTION
  Builds the React/Vite UI and the Tauri 2 Rust release executable using the native
  Windows MSVC Rust toolchain, installs anvil-desktop.exe into
  %LOCALAPPDATA%\Programs\AnvilAgentsDesktop, and creates a Start Menu shortcut.

  Works both from a native Windows checkout and directly over a WSL path such as:
    powershell -ExecutionPolicy Bypass -File "\\wsl.localhost\Ubuntu\home\palehazy\CodingFiles\HAZYFORGE\anvil-agents\scripts\build-desktop.ps1"

.PARAMETER NoInstall
  Build the release executable without installing to %LOCALAPPDATA%\Programs or creating shortcuts.

.PARAMETER Launch
  Launch Anvil Agents Desktop after installation completes.
#>
param(
    [switch]$NoInstall,
    [switch]$Launch
)

$ErrorActionPreference = "Stop"

$RepoRoot = Resolve-Path (Join-Path $PSScriptRoot "..")
$AppDir = Join-Path $RepoRoot "apps\anvil-desktop"
$ManifestPath = Join-Path $AppDir "src-tauri\Cargo.toml"
$InstallDir = Join-Path $env:LOCALAPPDATA "Programs\AnvilAgentsDesktop"
$TargetDir = Join-Path $env:LOCALAPPDATA "AnvilAgentsDesktop\build-target"

Write-Host "[1/3] Building Anvil Desktop frontend..." -ForegroundColor Cyan
$DistIndex = Join-Path $AppDir "dist\index.html"
$pnpmCmd = Get-Command pnpm -ErrorAction SilentlyContinue
$npmCmd = Get-Command npm -ErrorAction SilentlyContinue

Push-Location $AppDir
try {
    if ($pnpmCmd) {
        pnpm install
        pnpm build
    } elseif ($npmCmd) {
        npm install
        npm run build
    } elseif (Test-Path $DistIndex) {
        Write-Host "  Using prebuilt frontend bundle in $AppDir\dist" -ForegroundColor Yellow
    } else {
        throw "Neither pnpm nor npm was found on Windows PATH, and dist/index.html is missing. Run 'pnpm build' in apps/anvil-desktop first."
    }
} finally {
    Pop-Location
}

Write-Host "[2/3] Building Anvil Desktop native Windows release binary (Tauri 2)..." -ForegroundColor Cyan
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    throw "Windows Rust toolchain (cargo.exe) was not found on PATH."
}

New-Item -ItemType Directory -Force -Path $TargetDir | Out-Null
$env:CARGO_TARGET_DIR = $TargetDir

# Avoid UNC path issues when building from \\wsl.localhost by running cargo from $env:TEMP
Push-Location $env:TEMP
try {
    cargo build --release --manifest-path $ManifestPath
} finally {
    Pop-Location
}

$ExeSrc = Join-Path $TargetDir "release\anvil-desktop.exe"
if (-not (Test-Path $ExeSrc)) {
    throw "Expected compiled executable not found at $ExeSrc"
}

if (-not $NoInstall) {
    Write-Host "[3/3] Installing to $InstallDir and creating Start Menu shortcut..." -ForegroundColor Cyan
    New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null

    # Stop any running instance cleanly before swapping executable
    Get-Process -Name "anvil-desktop" -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 300

    $ExeDst = Join-Path $InstallDir "anvil-desktop.exe"
    $IconDst = Join-Path $InstallDir "anvil-desktop.ico"
    Copy-Item -Force $ExeSrc $ExeDst
    Copy-Item -Force (Join-Path $AppDir "src-tauri\icons\icon.ico") $IconDst

    $StartMenuPrograms = [Environment]::GetFolderPath("Programs")
    $ShortcutPath = Join-Path $StartMenuPrograms "Anvil Agents.lnk"
    $WshShell = New-Object -ComObject WScript.Shell
    $Shortcut = $WshShell.CreateShortcut($ShortcutPath)
    $Shortcut.TargetPath = $ExeDst
    $Shortcut.WorkingDirectory = $InstallDir
    $Shortcut.IconLocation = "$IconDst,0"
    $Shortcut.Description = "Anvil Agents Desktop"
    $Shortcut.Save()

    Write-Host ""
    Write-Host "=== ANVIL DESKTOP INSTALLED (Windows 11) ===" -ForegroundColor Green
    Write-Host "  Executable: $ExeDst"
    Write-Host "  Start Menu: $ShortcutPath"
    Write-Host "  Default daemon: http://127.0.0.1:4180 (WSL2 localhost forwarding)"

    if ($Launch) {
        Start-Process $ExeDst
    }
} else {
    Write-Host ""
    Write-Host "=== ANVIL DESKTOP BUILT (Windows 11) ===" -ForegroundColor Green
    Write-Host "  Executable: $ExeSrc"
}
