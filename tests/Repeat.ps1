# Timing probe: run one Notepad case N times per pre-paste delay.
param([int[]]$PreMs = @(100, 500), [int]$N = 8)
$exe = "$PSScriptRoot\..\target\release\drawer.exe"
foreach ($pre in $PreMs) {
  & $exe --quit; Start-Sleep -Milliseconds 300
  $env:DRAWER_PRE_MS = "$pre"; Start-Process $exe -ArgumentList '--background'; Start-Sleep -Milliseconds 300
  $out = powershell -NoProfile -ExecutionPolicy Bypass -File "$PSScriptRoot\Suite.ps1" -Only (@('en-basic','en-row-shift','he-caps','en-caps','en-lastword','en-indent','en-punct','he-row-plain')[0..($N-1)])
  "pre=$pre ms: " + ($out | Select-String 'passed')
}
Remove-Item Env:DRAWER_PRE_MS
& $exe --quit; Start-Sleep -Milliseconds 300; Start-Process $exe -ArgumentList '--background'
