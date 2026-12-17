# Builds the release exe and publishes it to dist\live\drawer.exe. The
# installed drawer follows that file (update-from.txt next to it names it):
# within a few seconds it swaps the new build in and restarts itself, not
# elevated. Nothing here touches the installed copy or needs admin, so it
# runs from any shell, sandboxed or not.
#
#   powershell -ExecutionPolicy Bypass -File packaging\deploy.ps1 [-NoBuild] [-NoWait]
#
# First time only (or to set it up on another machine), from a normal shell:
#   powershell -ExecutionPolicy Bypass -File packaging\deploy.ps1 -Setup
param([switch]$NoBuild, [switch]$NoWait, [switch]$Setup)
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$built = Join-Path $root 'target\release\drawer.exe'
$liveDir = Join-Path $root 'dist\live'
$live = Join-Path $liveDir 'drawer.exe'
$installDir = Join-Path $env:LOCALAPPDATA 'Programs\drawer'
$installed = Join-Path $installDir 'drawer.exe'

if ($Setup) {
    if (-not (Test-Path $installDir)) { throw "drawer isn't installed at $installDir" }
    Set-Content -Path (Join-Path $installDir 'update-from.txt') -Value $live -Encoding ascii
    Write-Host "installed drawer now follows $live (takes effect once it runs a build that has the updater)"
    if ($NoBuild) { return }
}

if (-not $NoBuild) {
    Push-Location $root
    try { cargo build --release; if ($LASTEXITCODE) { throw 'cargo build failed' } } finally { Pop-Location }
}
if (-not (Test-Path $built)) { throw "Missing $built" }

# Copy then rename, so drawer never sees half a file.
New-Item -ItemType Directory -Force $liveDir | Out-Null
$tmp = "$live.tmp"
Copy-Item $built $tmp -Force
for ($i = 0; ; $i++) {
    try { Move-Item $tmp $live -Force; break }
    catch { if ($i -ge 20) { throw }; Start-Sleep -Milliseconds 250 } # drawer may be copying it
}
$want = (Get-FileHash $live).Hash
Write-Host "published $live"
if ($NoWait) { return }

# Wait for the installed copy to take it (checks every 2 s, waits for two
# identical readings, then restarts).
$deadline = (Get-Date).AddSeconds(30)
while ((Get-Date) -lt $deadline) {
    Start-Sleep -Milliseconds 500
    $have = try { (Get-FileHash $installed -ErrorAction Stop).Hash } catch { $null }
    if ($have -eq $want -and (Get-Process drawer -ErrorAction SilentlyContinue)) {
        Start-Sleep -Seconds 2 # let it finish starting
        if (Get-Process drawer -ErrorAction SilentlyContinue) {
            Write-Host "drawer is running the new build"
            return
        }
    }
}
$log = Join-Path $installDir 'drawer.log'
if (Test-Path $log) { Get-Content $log -Tail 8 }
throw "drawer didn't pick up the new build within 30 s (is it running a build with the updater, and does $installDir\update-from.txt point at ${live}?)"
