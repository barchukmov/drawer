# End-to-end suite for Notepad. Each case pastes its starting text in one shot,
# sets layout + caps, presses the drawer hotkey, and checks text, resulting layout,
# caps state and that the user's clipboard came back. Hard cap: 110 seconds.
#   powershell -File tests\Suite.ps1 [-Only en-basic,he-caps]
param([string[]]$Only)
$ErrorActionPreference = 'Stop'
$deadline = (Get-Date).AddSeconds(110)
. "$PSScriptRoot\Drive.ps1"
Add-Type -AssemblyName System.Windows.Forms
Add-Type @'
using System; using System.Runtime.InteropServices;
public static class F {
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int c);
}
'@

if (-not (Get-Process drawer -ErrorAction SilentlyContinue)) {
  Start-Process "$PSScriptRoot\..\target\release\drawer.exe" -ArgumentList '--background'; Start-Sleep -Milliseconds 300
}

$file = Join-Path $env:TEMP "drawer-e2e.txt"; Set-Content $file '' -NoNewline
Start-Process notepad.exe $file
$np = $null
for ($i = 0; $i -lt 50 -and -not $np; $i++) {
  Start-Sleep -Milliseconds 100
  $np = Get-Process notepad -ErrorAction SilentlyContinue | ? { $_.MainWindowTitle -like 'drawer-e2e*' } | select -First 1
}
if (-not $np) { throw "Notepad window did not appear" }
[F]::ShowWindow($np.MainWindowHandle, 9) | Out-Null; [F]::SetForegroundWindow($np.MainWindowHandle) | Out-Null
Start-Sleep -Milliseconds 800

$EN = '00000409'; $HE = '0002040D'
$EN_PLAIN = '`1234567890-=qwertyuiop[]\asdfghjkl;''zxcvbnm,./'
$EN_SHIFT = '~!@#$%^&*()_+QWERTYUIOP{}|ASDFGHJKL:"ZXCVBNM<>?'
$HE_PLAIN = ';1234567890-=/''קראטוןםפ][\שדגכעיחלךף,זסבהנמצתץ.'
$HE_SHIFT = '~!@#$%^&*)(_+QWERTYUIOP}{|ASDFGHJKL:"ZXCVBNM><?'

function Set-Caps($on) { if ([D]::Caps() -ne $on) { Caps } }
function Seed($text) {
  # replace the whole document with $text in one paste; caret ends at the end
  for ($k = 0; $k -lt 5; $k++) {
    SelectAll; Press-Delete
    for ($i = 0; $i -lt 6 -and (Read-Text); $i++) { Start-Sleep -Milliseconds 50 }
    if (-not (Read-Text)) { break }
  }
  if ($text) { [System.Windows.Forms.Clipboard]::SetText($text); Ctrl 'V' }
  $want = $text -replace "`n", ''
  for ($i = 0; $i -lt 20; $i++) { Start-Sleep -Milliseconds 50; if (((Read-Text) -replace "`r$", '') -ceq $want) { return } }
  throw "seeding failed: got $(Show (Read-Text))"
}
function Sel($how) {
  switch ($how) {
    'none' {}
    'all' { SelectAll }
    'lastword' { [D]::Chord(@(0x11, 0x10), 0x25, 0x4B, $true); Start-Sleep -Milliseconds 80 }
  }
}

# text = document content before the hotkey (as if typed in layout `lay`)
$cases = @(
  @{ n='en-basic';      lay=$EN; caps=$false; text='akuo';          sel='none';     want='שלום';        wantLay='040D'; wantCaps=$false }
  @{ n='en-punct';      lay=$EN; caps=$false; text='(akuo) t,s.';   sel='none';     want=')שלום( אתדץ'; wantLay='040D'; wantCaps=$false }
  @{ n='en-multiline';  lay=$EN; caps=$false; text="akuo`r`nt,s";   sel='all';      want="שלום`rאתד";   wantLay='040D'; wantCaps=$false }
  @{ n='en-lastword';   lay=$EN; caps=$false; text='hello akuo';    sel='lastword'; want='hello שלום';  wantLay='040D'; wantCaps=$false }
  @{ n='en-line2-only'; lay=$EN; caps=$false; text="hello`r`nakuo"; sel='none';     want="hello`rשלום"; wantLay='040D'; wantCaps=$false }
  @{ n='en-indent';     lay=$EN; caps=$false; text='    akuo';      sel='none';     want='    שלום';    wantLay='040D'; wantCaps=$false }
  @{ n='en-row-plain';  lay=$EN; caps=$false; text=$EN_PLAIN;       sel='none';     want=$HE_PLAIN;     wantLay='040D'; wantCaps=$false }
  @{ n='en-row-shift';  lay=$EN; caps=$false; text=$EN_SHIFT;       sel='none';     want=$HE_SHIFT;     wantLay='040D'; wantCaps=$false }
  @{ n='he-row-plain';  lay=$HE; caps=$false; text=$HE_PLAIN;       sel='none';     want=$EN_PLAIN;     wantLay='0409'; wantCaps=$false }
  @{ n='he-row-shift';  lay=$HE; caps=$false; text=$HE_SHIFT;       sel='none';     want=$EN_SHIFT;     wantLay='0409'; wantCaps=$false }
  @{ n='he-caps';       lay=$HE; caps=$true;  text='AKUO; ,';       sel='none';     want='שלוםף ת';     wantLay='040D'; wantCaps=$false }
  @{ n='en-caps';       lay=$EN; caps=$true;  text='AKUO';          sel='none';     want='שלום';        wantLay='040D'; wantCaps=$false }
  @{ n='emoji-niqqud';  lay=$HE; caps=$false; text='שָׁלוֹם 👋';       sel='none';     want='aָׁkuֹo 👋';   wantLay='0409'; wantCaps=$false }
  @{ n='caps-swap-on';  lay=$EN; caps=$true;  text='hELLO wORLD';   sel='none';     want='Hello World'; wantLay='0409'; wantCaps=$false; mode='caps' }
  @{ n='caps-swap-off'; lay=$EN; caps=$false; text='Hello';         sel='none';     want='hELLO';       wantLay='0409'; wantCaps=$true;  mode='caps' }
  @{ n='empty-line';    lay=$EN; caps=$false; text='';              sel='none';     want='';            wantLay='0409'; wantCaps=$false }
)

$fail = 0; $ran = 0; $t0 = Get-Date
try {
  foreach ($c in $cases) {
    if ($Only -and $c.n -notin $Only) { continue }
    if ((Get-Date) -gt $deadline) { "ABORT: 110s budget used up"; $fail++; break }
    $ran++
    Assert-Fg Notepad
    Set-Caps $false
    Seed $c.text
    [D]::SetLayout($c.lay); Set-Caps $c.caps
    Sel $c.sel
    $sentinel = "SENTINEL-" + (Get-Random)
    [System.Windows.Forms.Clipboard]::SetText($sentinel)
    Assert-Fg Notepad
    if ($c.mode -eq 'caps') { Hk -Caps } else { Hk }
    $got = (Read-Text) -replace "`r$", ''
    $lay = [D]::Layout(); $caps = [D]::Caps()
    $clip = $null
    for ($i = 0; $i -lt 5 -and $clip -cne $sentinel; $i++) { try { $clip = [System.Windows.Forms.Clipboard]::GetText() } catch { }; if ($clip -cne $sentinel) { Start-Sleep -Milliseconds 50 } }
    if ($clip -cne $sentinel) { "       clipboard holds: $(Show $clip)" }
    $checks = [ordered]@{ text = ($got -ceq $c.want); layout = $lay.EndsWith($c.wantLay); caps = ($caps -eq $c.wantCaps); clipboard = ($clip -ceq $sentinel) }
    $bad = @($checks.Keys | ? { -not $checks[$_] })
    if ($bad) { $fail++ }
    "{0} {1,-14} {2}" -f ($(if ($bad) { 'FAIL' } else { 'PASS' })), $c.n, (Show $c.text)
    if ($bad) { "       got={0}  want={1}  layout={2} caps={3} failed: {4}" -f (Show $got), (Show $c.want), $lay, $caps, ($bad -join ',') }
  }
} finally {
  Set-Caps $false
  Stop-Process -Id $np.Id -ErrorAction SilentlyContinue
}
"--- $($ran - $fail)/$ran passed in {0:N0}s" -f ((Get-Date) - $t0).TotalSeconds
exit $fail
