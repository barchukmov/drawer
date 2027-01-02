<#
.SYNOPSIS
  Builds the Drawer installer and portable zip into dist\.
.PARAMETER Build
  Run `cargo build --release` first.
#>
param([switch]$Build)
$ErrorActionPreference = 'Stop'

$root = Split-Path -Parent $PSScriptRoot
$cargo = Join-Path $root 'Cargo.toml'

# Version from [package] in Cargo.toml
$inPackage = $false; $version = $null
foreach ($line in Get-Content $cargo) {
    if ($line -match '^\s*\[(.+)\]\s*$') { $inPackage = ($Matches[1] -eq 'package'); continue }
    if ($inPackage -and $line -match '^\s*version\s*=\s*"([^"]+)"') { $version = $Matches[1]; break }
}
if (-not $version) { throw "Could not read version from $cargo" }
Write-Host "Drawer version $version"

if ($Build) {
    Push-Location $root
    try { cargo build --release; if ($LASTEXITCODE -ne 0) { throw 'cargo build failed' } }
    finally { Pop-Location }
}

$exe = Join-Path $root 'target\release\drawer.exe'
if (-not (Test-Path $exe)) { throw "Missing $exe (run with -Build or build it first)" }

$dist = Join-Path $root 'dist'
New-Item -ItemType Directory -Force $dist | Out-Null

# Installer
$iscc = @(
    "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe",
    "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
    "$env:ProgramFiles\Inno Setup 6\ISCC.exe"
) | Where-Object { $_ -and (Test-Path $_) } | Select-Object -First 1
if (-not $iscc) { throw 'Inno Setup 6 (ISCC.exe) not found' }
& $iscc "/DAppVersion=$version" (Join-Path $PSScriptRoot 'drawer.iss')
if ($LASTEXITCODE -ne 0) { throw "ISCC failed ($LASTEXITCODE)" }
$setup = Join-Path $dist "Drawer-$version-setup.exe"

# Portable zip
$stage = Join-Path $dist 'portable-stage'
if (Test-Path $stage) { Remove-Item -Recurse -Force $stage }
New-Item -ItemType Directory -Force $stage | Out-Null
Copy-Item $exe $stage
Copy-Item (Join-Path $root 'README.md') $stage
Copy-Item (Join-Path $root 'LICENSE') $stage
@"
Drawer $version - portable

Run drawer.exe. It opens Settings and stays in the tray.
"drawer.exe --background" starts it in the tray only.

Settings and data are saved next to drawer.exe. Keep it in a writable folder.
To uninstall, quit Drawer from the tray and delete the folder.

Optional helpers:
  winget install --id voidtools.Everything --exact        # file search
  winget install --id 7zip.7zip --exact                   # zip and unzip
  winget install --id Microsoft.WindowsTerminal --exact   # Open in Terminal
  winget install --id Gyan.FFmpeg --exact                 # converting and downloads
  winget install --id yt-dlp.yt-dlp --exact               # downloads
  winget install --id ggml.llamacpp --exact               # local text cleanup

For local text cleanup, put a GGUF model in a "models" folder next to drawer.exe.
"@ | Set-Content -Encoding UTF8 (Join-Path $stage 'PORTABLE.txt')

$zip = Join-Path $dist "Drawer-$version-portable.zip"
if (Test-Path $zip) { Remove-Item -Force $zip }
# A virus scanner may hold the new exe for a moment.
for ($i = 0; ; $i++) {
    try { Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $zip -Force -ErrorAction Stop; break }
    catch { if ($i -ge 20) { throw }; Start-Sleep -Milliseconds 500 }
}
Remove-Item -Recurse -Force $stage

foreach ($f in @($setup, $zip)) {
    $h = (Get-FileHash -Algorithm SHA256 $f).Hash
    "{0}  {1}  ({2:N1} MB)" -f $h, (Split-Path $f -Leaf), ((Get-Item $f).Length / 1MB)
}
