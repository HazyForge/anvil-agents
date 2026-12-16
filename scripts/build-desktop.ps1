#Requires -Version 5.1
<#
.SYNOPSIS
  Build and install Anvil Agents Desktop natively on Windows 11.

.DESCRIPTION
  Stages the desktop app + anvil-protocol crate onto local NTFS when invoked from a
  WSL UNC path (\\wsl.localhost\...), builds the React/Vite UI and Tauri 2 Rust release
  executable with the native Windows MSVC toolchain, installs anvil-desktop.exe into
  %LOCALAPPDATA%\Programs\AnvilAgentsDesktop, and creates a Start Menu shortcut.

  Works from both a native Windows checkout and directly over WSL UNC:
    powershell -ExecutionPolicy Bypass -File "\\wsl.localhost\Ubuntu\home\<user>\path\to\anvil-agents\scripts\build-desktop.ps1" -Launch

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

function Invoke-Checked {
    param(
        [Parameter(Mandatory = $true)][string]$Label,
        [Parameter(Mandatory = $true)][scriptblock]$Command
    )
    $global:LASTEXITCODE = 0
    & $Command
    if ($LASTEXITCODE -ne 0) {
        throw "$Label failed with exit code $LASTEXITCODE"
    }
}

function Sync-Dir {
    param(
        [Parameter(Mandatory = $true)][string]$Source,
        [Parameter(Mandatory = $true)][string]$Destination,
        [string[]]$ExcludeDirs = @()
    )
    New-Item -ItemType Directory -Force -Path $Destination | Out-Null
    $args = @($Source, $Destination, "/MIR", "/FFT", "/XJ", "/R:2", "/W:1", "/NFL", "/NDL", "/NJH", "/NJS", "/NP")
    if ($ExcludeDirs.Count -gt 0) {
        $args += "/XD"
        $args += $ExcludeDirs
    }
    $global:LASTEXITCODE = 0
    & robocopy @args | Out-Null
    # Robocopy exit codes 0..7 indicate success (copied/extra/mismatched); >= 8 is failure.
    if ($LASTEXITCODE -ge 8) {
        throw "robocopy failed ($Source -> $Destination) with exit code $LASTEXITCODE"
    }
}

function Get-TreeHash {
    param(
        [Parameter(Mandatory = $true)][string[]]$Roots
    )
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $lines = New-Object System.Collections.Generic.List[string]
        foreach ($root in $Roots) {
            if (-not (Test-Path $root)) { continue }
            $base = (Resolve-Path $root).ProviderPath
            $files = Get-ChildItem -Path $base -Recurse -File -ErrorAction SilentlyContinue | Sort-Object FullName
            foreach ($f in $files) {
                $rel = $f.FullName.Substring($base.Length)
                if ([string]::IsNullOrEmpty($rel)) { $rel = "\" + $f.Name }
                $fh = (Get-FileHash -Path $f.FullName -Algorithm SHA256).Hash
                $lines.Add("$rel|$fh")
            }
        }
        $bytes = [System.Text.Encoding]::UTF8.GetBytes(($lines -join "`n"))
        return ([System.BitConverter]::ToString($sha.ComputeHash($bytes))).Replace("-", "").ToLowerInvariant()
    } finally {
        $sha.Dispose()
    }
}

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).ProviderPath
$InstallDir = Join-Path $env:LOCALAPPDATA "Programs\AnvilAgentsDesktop"
$TargetDir = Join-Path $env:LOCALAPPDATA "AnvilAgentsDesktop\build-target"
$IsUnc = $RepoRoot.StartsWith("\\")

# Serialize concurrent build-desktop.ps1 invocations (e.g. a background agent + manual rebuild)
# so they never race on build-src staging, cargo clean, or Copy-Item of anvil-desktop.exe.
$BuildMutex = New-Object System.Threading.Mutex($false, "Local\AnvilAgentsDesktopBuildLock")
$MutexAcquired = $false
try {
    try {
        $MutexAcquired = $BuildMutex.WaitOne(0)
        if (-not $MutexAcquired) {
            Write-Host "Another Anvil Desktop build is already running; waiting for it to finish..." -ForegroundColor Yellow
            $MutexAcquired = $BuildMutex.WaitOne()
        }
    } catch [System.Threading.AbandonedMutexException] {
        $MutexAcquired = $true
    }

if ($IsUnc) {
    Write-Host "[0/3] Staging sources from WSL UNC onto local NTFS for fast native Windows build..." -ForegroundColor Cyan
    $WorkRoot = Join-Path $env:LOCALAPPDATA "AnvilAgentsDesktop\build-src"
    New-Item -ItemType Directory -Force -Path $WorkRoot | Out-Null

    # Copy root Cargo.toml with workspace members scoped strictly to crates/anvil-protocol & crates/anvil-client
    $RootCargo = Get-Content -Raw -Path (Join-Path $RepoRoot "Cargo.toml")
    $ScopedCargo = [regex]::Replace(
        $RootCargo,
        'members\s*=\s*\[[\s\S]*?\]',
        'members = ["crates/anvil-protocol", "crates/anvil-client"]'
    )
    Set-Content -Path (Join-Path $WorkRoot "Cargo.toml") -Value $ScopedCargo -Encoding UTF8

    Sync-Dir `
        -Source (Join-Path $RepoRoot "crates\anvil-protocol") `
        -Destination (Join-Path $WorkRoot "crates\anvil-protocol") `
        -ExcludeDirs @("target")

    Sync-Dir `
        -Source (Join-Path $RepoRoot "crates\anvil-client") `
        -Destination (Join-Path $WorkRoot "crates\anvil-client") `
        -ExcludeDirs @("target")

    Sync-Dir `
        -Source (Join-Path $RepoRoot "packages\anvil-ui") `
        -Destination (Join-Path $WorkRoot "packages\anvil-ui") `
        -ExcludeDirs @("node_modules", "dist")

    Sync-Dir `
        -Source (Join-Path $RepoRoot "apps\anvil-desktop") `
        -Destination (Join-Path $WorkRoot "apps\anvil-desktop") `
        -ExcludeDirs @("node_modules", "target", "dist", "schemas")
} else {
    $WorkRoot = $RepoRoot
}

$AppDir = Join-Path $WorkRoot "apps\anvil-desktop"
$ManifestPath = Join-Path $AppDir "src-tauri\Cargo.toml"

Write-Host "[1/3] Building Anvil Desktop frontend..." -ForegroundColor Cyan
$pnpmCmd = Get-Command pnpm -ErrorAction SilentlyContinue
$npmCmd = Get-Command npm -ErrorAction SilentlyContinue

Push-Location $AppDir
try {
    if ($pnpmCmd) {
        Invoke-Checked "pnpm install" { & pnpm install --frozen-lockfile --ignore-scripts }
        Invoke-Checked "pnpm build" { & pnpm build }
    } elseif ($npmCmd) {
        Invoke-Checked "npm install" { & npm install }
        Invoke-Checked "npm run build" { & npm run build }
    } else {
        throw "Neither pnpm nor npm was found on Windows PATH."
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

# Robocopy /MIR preserves source mtimes, so git checkouts/merges with older timestamps than
# Cargo's previous invoked.timestamp can otherwise be skipped by Cargo's mtime-only freshness
# check. Compare content hashes of our two local crates against the last successful build and
# clean only the stale crate(s) while keeping all third-party dependency caches warm.
$ProtocolRoot = Join-Path $WorkRoot "crates\anvil-protocol"
$ClientRoot = Join-Path $WorkRoot "crates\anvil-client"
$SharedUiRoot = Join-Path $WorkRoot "packages\anvil-ui"
$ProtocolHash = Get-TreeHash -Roots @(
    (Join-Path $ProtocolRoot "Cargo.toml"),
    (Join-Path $ProtocolRoot "src")
)
$ClientHash = Get-TreeHash -Roots @(
    (Join-Path $ClientRoot "Cargo.toml"),
    (Join-Path $ClientRoot "src")
)
$DesktopHash = Get-TreeHash -Roots @(
    (Join-Path $AppDir "src-tauri\Cargo.toml"),
    (Join-Path $AppDir "src-tauri\tauri.conf.json"),
    (Join-Path $AppDir "src-tauri\build.rs"),
    (Join-Path $AppDir "src-tauri\src"),
    (Join-Path $AppDir "dist"),
    (Join-Path $SharedUiRoot "src")
)
$ProtocolStampFile = Join-Path $TargetDir ".anvil-protocol.sha256"
$ClientStampFile = Join-Path $TargetDir ".anvil-client.sha256"
$DesktopStampFile = Join-Path $TargetDir ".anvil-desktop.sha256"
$PrevProtocolHash = if (Test-Path $ProtocolStampFile) { (Get-Content -Raw $ProtocolStampFile).Trim() } else { "" }
$PrevClientHash = if (Test-Path $ClientStampFile) { (Get-Content -Raw $ClientStampFile).Trim() } else { "" }
$PrevDesktopHash = if (Test-Path $DesktopStampFile) { (Get-Content -Raw $DesktopStampFile).Trim() } else { "" }

Push-Location (Join-Path $AppDir "src-tauri")
try {
    if ($ProtocolHash -ne $PrevProtocolHash) {
        & cargo clean --release -p anvil-protocol --manifest-path $ManifestPath | Out-Null
    }
    if ($ClientHash -ne $PrevClientHash -or $ProtocolHash -ne $PrevProtocolHash) {
        & cargo clean --release -p anvil-client --manifest-path $ManifestPath | Out-Null
    }
    if ($DesktopHash -ne $PrevDesktopHash -or $ClientHash -ne $PrevClientHash -or $ProtocolHash -ne $PrevProtocolHash) {
        & cargo clean --release -p anvil-desktop --manifest-path $ManifestPath | Out-Null
    }
    Invoke-Checked "cargo build --release" { & cargo build --release --manifest-path $ManifestPath }
    Set-Content -Path $ProtocolStampFile -Value $ProtocolHash -NoNewline
    Set-Content -Path $ClientStampFile -Value $ClientHash -NoNewline
    Set-Content -Path $DesktopStampFile -Value $DesktopHash -NoNewline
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
} finally {
    if ($MutexAcquired) {
        $BuildMutex.ReleaseMutex()
    }
    $BuildMutex.Dispose()
}
