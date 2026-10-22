# Blender text-editor E2E: starts its own Blender (factory settings), seeds text
# through a file, puts the mouse over Blender (keyboard focus follows the mouse
# there), presses the langswap hotkey and reads the result back. Hard cap: 110 s.
param([string[]]$Only)
$ErrorActionPreference = 'Stop'
$deadline = (Get-Date).AddSeconds(110)
. "$PSScriptRoot\Drive.ps1"
Add-Type -AssemblyName System.Windows.Forms
Add-Type @'
using System; using System.Runtime.InteropServices;
public static class BW {
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int c);
  [DllImport("user32.dll")] public static extern bool MoveWindow(IntPtr h, int x, int y, int w, int hh, bool r);
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern bool GetCursorPos(out POINT p);
  [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, IntPtr pid);
  [DllImport("user32.dll")] static extern bool AttachThreadInput(uint a, uint b, bool f);
  [DllImport("user32.dll")] static extern bool BringWindowToTop(IntPtr h);
  [DllImport("kernel32.dll")] static extern uint GetCurrentThreadId();
  // Attach to the foreground thread's input queue so SetForegroundWindow is allowed.
  public static void Front(IntPtr h) {
    uint fg = GetWindowThreadProcessId(GetForegroundWindow(), IntPtr.Zero), me = GetCurrentThreadId();
    AttachThreadInput(me, fg, true); BringWindowToTop(h); SetForegroundWindow(h); AttachThreadInput(me, fg, false);
  }
  public struct POINT { public int X, Y; }
}
'@

# Store (MSIX) Blender can only be started through its app execution alias
$blender = "$env:LOCALAPPDATA\Microsoft\WindowsApps\blender-launcher.exe"
$dir = Join-Path $env:TEMP "langswap-blender"; New-Item -ItemType Directory -Force $dir | Out-Null
Remove-Item "$dir\*" -ErrorAction SilentlyContinue
$seed = Join-Path $dir 'seed.txt'; $state = Join-Path $dir 'state.txt'

$before = @(Get-Process blender -ErrorAction SilentlyContinue | % Id)
Start-Process $blender -ArgumentList '--factory-startup', '--python', "`"$PSScriptRoot\blender_setup.py`"", '--', "`"$dir`""
$h = [IntPtr]::Zero
for ($i = 0; $i -lt 100 -and ($h -eq [IntPtr]::Zero -or -not (Test-Path $state)); $i++) {
  Start-Sleep -Milliseconds 200
  $bp = Get-Process blender -ErrorAction SilentlyContinue | ? { $_.Id -notin $before -and $_.MainWindowHandle -ne 0 } | Select-Object -First 1
  if ($bp) { $h = $bp.MainWindowHandle }
}
if ($h -eq [IntPtr]::Zero) { throw "Blender window did not appear" }
$bp = Get-Process -Id $bp.Id
[BW]::ShowWindow($h, 1) | Out-Null; [BW]::MoveWindow($h, 100, 100, 1200, 800, $true) | Out-Null
$script:bpid = $bp.Id
$saved = New-Object BW+POINT; [BW]::GetCursorPos([ref]$saved) | Out-Null
Start-Sleep -Milliseconds 800
for ($i = 0; $i -lt 10 -and (FgProc) -ne 'blender'; $i++) { [BW]::Front($h); Start-Sleep -Milliseconds 200 }
Assert-Fg blender
# keyboard focus in Blender follows the mouse: park it over the text editor
[BW]::SetCursorPos(700, 500) | Out-Null
Start-Sleep -Milliseconds 300

function Set-Caps($on) { if ([D]::Caps() -ne $on) { Caps } }
function Read-State { try { [IO.File]::ReadAllText($state, [Text.Encoding]::UTF8) } catch { $null } }
function Seed($text) {
  [IO.File]::WriteAllText($seed, $text, (New-Object Text.UTF8Encoding $false))
  for ($i = 0; $i -lt 30; $i++) { Start-Sleep -Milliseconds 100; if ((Read-State) -ceq $text) { return } }
  throw "seeding failed: got $(Show (Read-State))"
}
function Settle { $prev = $null; for ($i = 0; $i -lt 20; $i++) { Start-Sleep -Milliseconds 150; $cur = Read-State; if ($i -gt 0 -and $cur -ceq $prev) { return $cur }; $prev = $cur }; $cur }

$EN = '00000409'; $HE = '0002040D'
$EN_PLAIN = '`1234567890-=qwertyuiop[]\asdfghjkl;''zxcvbnm,./'
$HE_PLAIN = ';1234567890-=/''קראטוןםפ][\שדגכעיחלךף,זסבהנמצתץ.'
$cases = @(
  @{ n='en-basic';      lay=$EN; caps=$false; text='akuo';          sel='none';     want='שלום';        wantLay='040D' }
  @{ n='he-basic';      lay=$HE; caps=$false; text='שלום';          sel='none';     want='akuo';        wantLay='0409' }
  @{ n='en-line2-only'; lay=$EN; caps=$false; text="hello`nakuo";   sel='none';     want="hello`nשלום"; wantLay='040D' }
  @{ n='en-multiline';  lay=$EN; caps=$false; text="akuo`nt,s";     sel='all';      want="שלום`nאתד";   wantLay='040D' }
  @{ n='en-lastword';   lay=$EN; caps=$false; text='hello akuo';    sel='lastword'; want='hello שלום';  wantLay='040D' }
  @{ n='en-row-plain';  lay=$EN; caps=$false; text=$EN_PLAIN;       sel='none';     want=$HE_PLAIN;     wantLay='040D' }
  @{ n='he-row-plain';  lay=$HE; caps=$false; text=$HE_PLAIN;       sel='none';     want=$EN_PLAIN;     wantLay='0409' }
  @{ n='he-caps';       lay=$HE; caps=$true;  text='AKUO; ,';       sel='none';     want='שלוםף ת';     wantLay='040D' }
  @{ n='empty-line';    lay=$EN; caps=$false; text='';              sel='none';     want='';            wantLay='0409' }
)

$fail = 0; $ran = 0; $t0 = Get-Date
try {
  foreach ($c in $cases) {
    if ($Only -and $c.n -notin $Only) { continue }
    if ((Get-Date) -gt $deadline) { "ABORT: 110s budget used up"; $fail++; break }
    $ran++
    Assert-Fg blender
    Set-Caps $false
    Seed $c.text
    [D]::SetLayout($c.lay); Set-Caps $c.caps
    switch ($c.sel) { 'all' { SelectAll } 'lastword' { [D]::Chord(@(0x11, 0x10), 0x25, 0x4B, $true); Start-Sleep -Milliseconds 100 } }
    $sentinel = "SENTINEL-" + (Get-Random)
    [System.Windows.Forms.Clipboard]::SetText($sentinel)
    Assert-Fg blender
    Hk
    $got = Settle
    $lay = [D]::Layout(); $caps = [D]::Caps()
    $clip = $null
    for ($i = 0; $i -lt 5 -and $clip -cne $sentinel; $i++) { try { $clip = [System.Windows.Forms.Clipboard]::GetText() } catch { }; if ($clip -cne $sentinel) { Start-Sleep -Milliseconds 50 } }
    $checks = [ordered]@{ text = ($got -ceq $c.want); layout = $lay.EndsWith($c.wantLay); caps = (-not $caps); clipboard = ($clip -ceq $sentinel) }
    $bad = @($checks.Keys | ? { -not $checks[$_] })
    if ($bad) { $fail++ }
    "{0} {1,-14} {2}" -f ($(if ($bad) { 'FAIL' } else { 'PASS' })), $c.n, (Show $c.text)
    if ($bad) { "       got={0}  want={1}  layout={2} caps={3} clip={4} failed: {5}" -f (Show $got), (Show $c.want), $lay, $caps, (Show $clip), ($bad -join ',') }
  }
} finally {
  Set-Caps $false
  Stop-Process -Id $bp.Id -ErrorAction SilentlyContinue
  [BW]::SetCursorPos($saved.X, $saved.Y) | Out-Null
}
"--- $($ran - $fail)/$ran passed in {0:N0}s" -f ((Get-Date) - $t0).TotalSeconds
exit $fail
