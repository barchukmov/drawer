# One-time switch to the self-updating build: waits until no drawer is
# running (quit it from the tray), then installs target\release\drawer.exe,
# points it at dist\live\drawer.exe, and starts it (not elevated, from a
# normal shell). After that, packaging\deploy.ps1 is all an update needs.
$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$dir = Join-Path $env:LOCALAPPDATA 'Programs\drawer'
$installed = Join-Path $dir 'drawer.exe'

& (Join-Path $PSScriptRoot 'deploy.ps1') -Setup -NoWait
if (Get-Process drawer -ErrorAction SilentlyContinue) {
    Write-Host 'waiting for drawer to quit (Quit from its tray icon)...'
    while (Get-Process drawer -ErrorAction SilentlyContinue) { Start-Sleep -Milliseconds 500 }
}
for ($i = 0; ; $i++) {
    try { Copy-Item (Join-Path $root 'dist\live\drawer.exe') $installed -Force; break }
    catch { if ($i -ge 20) { throw }; Start-Sleep -Milliseconds 250 }
}
Start-Process $installed -ArgumentList '--background' -WorkingDirectory $dir
Start-Sleep -Seconds 2
if (-not (Get-Process drawer -ErrorAction SilentlyContinue)) { throw 'drawer did not start' }
Write-Host 'drawer is running the self-updating build'
