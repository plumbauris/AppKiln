[CmdletBinding()]
param(
    [switch]$KeepStaged
)

$ErrorActionPreference = 'Stop'

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$StudioDir = Join-Path $RepoRoot 'apps\fictil-studio'
$StageDir = Join-Path $StudioDir 'bin'
$ReleaseDir = Join-Path $RepoRoot 'target\release'
$NsisDir = Join-Path $ReleaseDir 'bundle\nsis'
$TargetTriple = 'x86_64-pc-windows-msvc'
$Sidecars = @('fictild', 'fictil-runner', 'fictil-launcher', 'fictil-guard')
$TauriCli = Join-Path $RepoRoot 'apps\web-ui\node_modules\.bin\tauri.cmd'

$RootPushed = $false
$StudioPushed = $false

try {
    Push-Location $RepoRoot
    $RootPushed = $true

    Write-Host '[1/4] Building apps/web-ui...'
    & pnpm --dir apps/web-ui build
    if ($LASTEXITCODE -ne 0) {
        throw "apps/web-ui build failed with exit code $LASTEXITCODE"
    }

    Write-Host '[2/4] Building release sidecar binaries...'
    & cargo build --release -p fictild -p fictil-runner -p fictil-launcher -p fictil-guard
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build --release for sidecars failed with exit code $LASTEXITCODE"
    }

    Write-Host '[3/4] Staging fresh sidecar binaries...'
    if (-not (Test-Path -Path $StageDir)) {
        New-Item -ItemType Directory -Force -Path $StageDir | Out-Null
    }
    $NowUtc = (Get-Date).ToUniversalTime()
    foreach ($Name in $Sidecars) {
        $SourceExe = Join-Path $ReleaseDir "$Name.exe"
        if (-not (Test-Path -Path $SourceExe -PathType Leaf)) {
            throw "Expected release binary not found: $SourceExe"
        }
        $DestExe = Join-Path $StageDir "$Name-$TargetTriple.exe"
        Copy-Item -Path $SourceExe -Destination $DestExe -Force
        (Get-Item -Path $DestExe).LastWriteTimeUtc = $NowUtc
        Write-Host "  Staged $DestExe"
    }

    if (-not (Test-Path -Path $TauriCli -PathType Leaf)) {
        throw "Tauri CLI not found: $TauriCli (run pnpm install in apps/web-ui first)"
    }

    Write-Host '[4/4] Building Tauri v2 NSIS installer...'
    Push-Location $StudioDir
    $StudioPushed = $true
    & '..\web-ui\node_modules\.bin\tauri.cmd' build --bundles nsis --config tauri.bundle.conf.json --ci
    if ($LASTEXITCODE -ne 0) {
        throw "Tauri NSIS build failed with exit code $LASTEXITCODE"
    }

    if (-not (Test-Path -Path $NsisDir -PathType Container)) {
        throw "NSIS output directory not found: $NsisDir"
    }
    $Installers = @(Get-ChildItem -Path $NsisDir -Filter '*-setup.exe' -File | Sort-Object LastWriteTimeUtc -Descending)
    if ($Installers.Count -eq 0) {
        throw "No *-setup.exe installer found under $NsisDir"
    }
    $Installer = $Installers[0]
    $Sha256Algo = [System.Security.Cryptography.SHA256]::Create()
    try {
        $Stream = [System.IO.File]::OpenRead($Installer.FullName)
        try {
            $HashBytes = $Sha256Algo.ComputeHash($Stream)
        } finally {
            $Stream.Dispose()
        }
        $Sha256 = ([System.BitConverter]::ToString($HashBytes) -replace '-', '').ToLowerInvariant()
    } finally {
        $Sha256Algo.Dispose()
    }
    $ChecksumsPath = Join-Path $NsisDir 'SHA256SUMS.txt'
    $Utf8NoBom = New-Object System.Text.UTF8Encoding($false)
    [System.IO.File]::WriteAllText($ChecksumsPath, "$Sha256  $($Installer.Name)`n", $Utf8NoBom)

    $SizeMb = [math]::Round($Installer.Length / 1MB, 2)
    Write-Host ''
    Write-Host 'NSIS installer built successfully:'
    Write-Host "  Path:    $($Installer.FullName)"
    Write-Host "  Size:    $SizeMb MB ($($Installer.Length) bytes)"
    Write-Host "  SHA-256: $Sha256"
    Write-Host "  Sums:    $ChecksumsPath"
}
finally {
    if ($StudioPushed) {
        Pop-Location
        $StudioPushed = $false
    }
    if ($RootPushed) {
        Pop-Location
        $RootPushed = $false
    }
    if (-not $KeepStaged -and (Test-Path -Path $StageDir)) {
        Remove-Item -Path $StageDir -Recurse -Force
        Write-Host "Cleaned up staged sidecar directory: $StageDir"
    }
}
