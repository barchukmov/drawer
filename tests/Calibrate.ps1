# Runs `drawer --calibrate` against an empty Notepad and prints the result
# from the log. Keeps drawer.ini as it was unless -Keep. Hard cap: 100 seconds.
#   powershell -File tests\Calibrate.ps1 [-Keep]
param([switch]$Keep)
$ErrorActionPreference = 'Stop'
Add-Type @'
using System; using System.Runtime.InteropServices;
public static class F {
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int c);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
}
'@
$exe = "$PSScriptRoot\..\target\release\drawer.exe"
$ini = "$PSScriptRoot\..\target\release\drawer.ini"
$log = "$PSScriptRoot\..\target\release\drawer.log"
$iniBefore = if (Test-Path $ini) { Get-Content $ini -Raw } else { $null }

if (-not (Get-Process drawer -ErrorAction SilentlyContinue)) { Start-Process $exe -ArgumentList '--background'; Start-Sleep -Milliseconds 300 }
$file = Join-Path $env:TEMP "drawer-calibrate.txt"; Set-Content $file '' -NoNewline
Start-Process notepad.exe $file
$np = $null
for ($i = 0; $i -lt 50 -and -not $np; $i++) {
  Start-Sleep -Milliseconds 100
  $np = Get-Process notepad -ErrorAction SilentlyContinue | ? { $_.MainWindowTitle -like 'drawer-calibrate*' } | select -First 1
}
if (-not $np) { throw "Notepad window did not appear" }
try {
  [F]::ShowWindow($np.MainWindowHandle, 9) | Out-Null; [F]::SetForegroundWindow($np.MainWindowHandle) | Out-Null
  Start-Sleep -Milliseconds 800
  # calibration types into whatever has focus: refuse unless it is our Notepad
  if ([F]::GetForegroundWindow() -ne $np.MainWindowHandle) { throw "Notepad is not in the foreground - refusing to calibrate" }
  $from = (Get-Content $log).Count
  & $exe --calibrate
  $deadline = (Get-Date).AddSeconds(100); $done = $null
  while (-not $done -and (Get-Date) -lt $deadline) {
    Start-Sleep -Milliseconds 500
    $done = Get-Content $log | select -Skip $from | ? { $_ -match 'calibrate: \S+: (\d+ trials|failed)' }
  }
  Get-Content $log | select -Skip $from | ? { $_ -match 'calibrate' }
  if (-not $done) { "TIMEOUT"; exit 1 }
} finally {
  Stop-Process -Id $np.Id -ErrorAction SilentlyContinue
  if (-not $Keep) { if ($null -eq $iniBefore) { Remove-Item $ini -ErrorAction SilentlyContinue } else { Set-Content $ini $iniBefore -NoNewline } }
}
