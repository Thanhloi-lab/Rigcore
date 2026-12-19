param(
    [switch]$SkipCargo
)

$ErrorActionPreference = 'Stop'

$InstallerDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$RepoRoot = Resolve-Path (Join-Path $InstallerDir '..') | Select-Object -ExpandProperty Path
$IssPath = Join-Path $InstallerDir 'RigCore.iss'
$StageDir = Join-Path $RepoRoot 'dist\RigCore'
$StageDllDir = Join-Path $StageDir 'dll'
$ReleaseExe = Join-Path $RepoRoot 'target\release\RigCore.exe'
$SourceDllDir = Join-Path $RepoRoot 'dist\dll'
$OutputExe = Join-Path $RepoRoot 'dist\RigCore-Setup-1.0.0-x64.exe'

$RequiredDlls = @(
    'LpcIO.bin',
    'SmbusPIIX4.bin',
    'cpuidsdk.dll',
    'turbojpeg.dll',
    'MSDISPLAYSDKWRRAPER.dll'
)

if (-not $SkipCargo) {
    Write-Host '[1/4] Building release workspace...' -ForegroundColor Cyan
    Push-Location $RepoRoot
    try {
        & cargo build --release --workspace
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build failed with exit code $LASTEXITCODE"
        }
    }
    finally {
        Pop-Location
    }
}
else {
    Write-Host '[1/4] Skipping cargo build (-SkipCargo specified).' -ForegroundColor Yellow
}

if (-not (Test-Path -LiteralPath $ReleaseExe)) {
    throw "Release binary not found: $ReleaseExe"
}

Write-Host '[2/4] Staging payload in dist\RigCore\...' -ForegroundColor Cyan
New-Item -ItemType Directory -Force -Path $StageDllDir | Out-Null

$LegacyTemp = Join-Path $RepoRoot 'dist\jonsbo-unified.exe.new'
if (Test-Path -LiteralPath $LegacyTemp) {
    Remove-Item -LiteralPath $LegacyTemp -Force
    Write-Host "  Removed temporary file: $LegacyTemp"
}

Copy-Item -LiteralPath $ReleaseExe -Destination (Join-Path $StageDir 'RigCore.exe') -Force
foreach ($dll in $RequiredDlls) {
    $src = Join-Path $SourceDllDir $dll
    if (-not (Test-Path -LiteralPath $src)) {
        throw "Required runtime module not found: $src"
    }
    Copy-Item -LiteralPath $src -Destination (Join-Path $StageDllDir $dll) -Force
}

Write-Host '[3/4] Locating Inno Setup 6 compiler (ISCC.exe)...' -ForegroundColor Cyan
$IsccCandidates = @(
    (Join-Path $env:LOCALAPPDATA 'Programs\Inno Setup 6\ISCC.exe'),
    'C:\Program Files (x86)\Inno Setup 6\ISCC.exe',
    'C:\Program Files\Inno Setup 6\ISCC.exe'
)
$IsccPath = $null
foreach ($candidate in $IsccCandidates) {
    if ($candidate -and (Test-Path -LiteralPath $candidate)) {
        $IsccPath = $candidate
        break
    }
}
if (-not $IsccPath) {
    $cmd = Get-Command iscc -ErrorAction SilentlyContinue
    if ($cmd) {
        $IsccPath = $cmd.Source
    }
}
if (-not $IsccPath) {
    throw 'Inno Setup 6 (ISCC.exe) not found. Install via: winget install --id JRSoftware.InnoSetup -e --scope user'
}
Write-Host "  Found ISCC: $IsccPath"

Write-Host '[4/4] Compiling RigCore.iss...' -ForegroundColor Cyan
& $IsccPath $IssPath
if ($LASTEXITCODE -ne 0) {
    throw "ISCC.exe failed with exit code $LASTEXITCODE"
}

if (-not (Test-Path -LiteralPath $OutputExe)) {
    throw "Expected installer output not found: $OutputExe"
}

$Item = Get-Item -LiteralPath $OutputExe
$SizeMB = [Math]::Round($Item.Length / 1MB, 2)
Write-Host ''
Write-Host 'Installer build succeeded!' -ForegroundColor Green
Write-Host ("  Path : {0}" -f $Item.FullName)
Write-Host ("  Size : {0:N0} bytes ({1} MB)" -f $Item.Length, $SizeMB)
