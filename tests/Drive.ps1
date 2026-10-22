# Real-desktop test driver: types physical keys into the foreground app,
# presses langswap's hotkey (from langswap.ini), and screenshots the window. Dot-source it:  . .\tests\Drive.ps1
Add-Type -ReferencedAssemblies System.Drawing, System.Windows.Forms @'
using System; using System.Runtime.InteropServices; using System.Drawing; using System.Threading;
public static class D {
  [StructLayout(LayoutKind.Sequential)] struct KI { public ushort vk, sc; public uint flags, time; public IntPtr extra; }
  [StructLayout(LayoutKind.Sequential)] struct IN { public uint type; public KI ki; public long pad; }
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
  [DllImport("user32.dll")] static extern uint SendInput(uint n, IN[] i, int cb);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern IntPtr LoadKeyboardLayoutW(string id, uint f);
  [DllImport("user32.dll")] static extern short VkKeyScanExW(char c, IntPtr hkl);
  [DllImport("user32.dll")] static extern uint MapVirtualKeyExW(uint c, uint t, IntPtr h);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] static extern bool PostMessageW(IntPtr h, uint m, IntPtr w, IntPtr l);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")] static extern IntPtr GetKeyboardLayout(uint tid);
  [DllImport("user32.dll")] static extern short GetKeyState(int vk);
  [DllImport("user32.dll")] static extern bool AttachThreadInput(uint a, uint b, bool f);
  [DllImport("kernel32.dll")] static extern uint GetCurrentThreadId();
  public static uint FgPid() { uint p; GetWindowThreadProcessId(GetForegroundWindow(), out p); return p; }
  public static uint GetWindowThreadProcessId_(IntPtr h) { uint p; return GetWindowThreadProcessId(h, out p); }
  static IN K(ushort vk, ushort sc, bool up, bool ext) {
    var i = new IN(); i.type = 1; i.ki.vk = vk; i.ki.sc = sc; i.ki.flags = (up ? 2u : 0u) | (ext ? 1u : 0u); return i; }
  static void Send(params IN[] a) { SendInput((uint)a.Length, a, Marshal.SizeOf(typeof(IN))); Thread.Sleep(30); }
  static IntPtr En = LoadKeyboardLayoutW("00000409", 0x80);
  // Press the physical keys that produce `s` on the US layout, whatever layout is active.
  public static void Keys(string s) {
    foreach (char c in s) {
      if (c == '\n') { Tap(0x0D, 0x1C, false); continue; }
      short r = VkKeyScanExW(c, En); if (r == -1) throw new Exception("no US key for " + c);
      ushort vk = (ushort)(r & 0xFF); ushort sc = (ushort)MapVirtualKeyExW(vk, 0, En); bool sh = (r & 0x100) != 0;
      if (sh) Send(K(0x10, 0x2A, false, false));
      Send(K(vk, sc, false, false), K(vk, sc, true, false));
      if (sh) Send(K(0x10, 0x2A, true, false));
    }
  }
  public static void Tap(ushort vk, ushort sc, bool ext) { Send(K(vk, sc, false, ext), K(vk, sc, true, ext)); }
  public static void Chord(ushort[] mods, ushort vk, ushort sc, bool ext) {
    foreach (var m in mods) Send(K(m, MapSc(m), false, false));
    Send(K(vk, sc, false, ext), K(vk, sc, true, ext));
    for (int i = mods.Length - 1; i >= 0; i--) Send(K(mods[i], MapSc(mods[i]), true, false));
  }
  static ushort MapSc(ushort vk) { return vk == 0x11 ? (ushort)0x1D : vk == 0x10 ? (ushort)0x2A : vk == 0x12 ? (ushort)0x38 : (ushort)0; }
  // A RegisterHotKey-style shortcut: MOD_* flags (1 Alt, 2 Ctrl, 4 Shift, 8 Win) + virtual key.
  public static void Press(uint mods, uint vk) {
    var m = new System.Collections.Generic.List<ushort>();
    if ((mods & 2) != 0) m.Add(0x11); if ((mods & 4) != 0) m.Add(0x10); if ((mods & 1) != 0) m.Add(0x12); if ((mods & 8) != 0) m.Add(0x5B);
    Chord(m.ToArray(), (ushort)vk, (ushort)MapVirtualKeyExW(vk, 0, En), false);
  }
  public static void SetLayout(string id) {
    var h = LoadKeyboardLayoutW(id, 0x80); PostMessageW(GetForegroundWindow(), 0x50, IntPtr.Zero, h); Thread.Sleep(200); }
  public static string Layout() { uint p; return GetKeyboardLayout(GetWindowThreadProcessId(GetForegroundWindow(), out p)).ToInt64().ToString("X8"); }
  public static bool Caps() { uint p; uint t = GetWindowThreadProcessId(GetForegroundWindow(), out p); uint me = GetCurrentThreadId();
    AttachThreadInput(me, t, true); bool on = (GetKeyState(0x14) & 1) != 0; AttachThreadInput(me, t, false); return on; }
  public static void Shot(string path) {
    RECT r; GetWindowRect(GetForegroundWindow(), out r);
    using (var b = new Bitmap(r.R - r.L, r.B - r.T)) using (var g = Graphics.FromImage(b)) {
      g.CopyFromScreen(r.L, r.T, 0, 0, b.Size); b.Save(path); } }
}
'@
$script:LogPath = Join-Path $PSScriptRoot '..\target\release\langswap.log'
# The shortcut langswap is using: "<mods>,<vk>" from langswap.ini, else the default.
function Get-Hotkey($key, $default) {
  $ini = Join-Path $PSScriptRoot '..\target\release\langswap.ini'
  $line = if (Test-Path $ini) { Get-Content $ini | ? { $_ -match "^$key=" } | select -First 1 }
  $p = $(if ($line) { $line.Split('=')[1] } else { $default }).Split(',')
  return @([uint32]$p[0], [uint32]$p[1])
}
# Press the hotkey and wait until langswap logs that it finished (not a fixed sleep).
function Hk([switch]$Caps) {
  $n = @(Get-Content $script:LogPath -Encoding UTF8).Count
  $hk = if ($Caps) { Get-Hotkey 'caps_hotkey' '6,122' } else { Get-Hotkey 'lang_hotkey' '6,121' }
  [D]::Press($hk[0], $hk[1])
  $end = (Get-Date).AddSeconds(5)
  while ((Get-Date) -lt $end) {
    Start-Sleep -Milliseconds 50
    $new = @(Get-Content $script:LogPath -Encoding UTF8 | Select-Object -Skip $n)
    if ($new | Where-Object { $_ -match 'done in|nothing to convert|aborting|neither|no installed layout' }) { Start-Sleep -Milliseconds 150; return }
  }
  Write-Warning "langswap did not finish within 5s"
}
function Shot($name) { $p = Join-Path $PSScriptRoot "shots\$name.png"; New-Item -ItemType Directory -Force (Split-Path $p) | Out-Null; [D]::Shot($p); $p }
function Ctrl($ch) { [D]::Chord(@(0x11), [uint16][char]$ch, 0, $false); Start-Sleep -Milliseconds 150 }
function SelectAll { Ctrl 'A' }
function Press-Delete { [D]::Tap(0x2E, 0x53, $true) }
function Home { [D]::Tap(0x24, 0x47, $true) }
function End { [D]::Tap(0x23, 0x4F, $true) }
function Caps { [D]::Tap(0x14, 0x3A, $false); Start-Sleep -Milliseconds 100 }
function Clear-Doc { SelectAll; Press-Delete; Start-Sleep -Milliseconds 100 }
function LastLog($n = 8) { Get-Content (Join-Path $PSScriptRoot '..\target\release\langswap.log') -Encoding UTF8 -Tail $n }

# --- safety + readback ---------------------------------------------------
function FgProc { $p = 0; [void][D]::GetWindowThreadProcessId_([D]::GetForegroundWindow()); (Get-Process -Id ([D]::FgPid())).ProcessName }
function Assert-Fg($name) { $n = FgProc; if ($n -ne $name) { throw "Foreground is '$n', expected '$name' - refusing to send keys" } }
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
function Read-Text {
  $el = [Windows.Automation.AutomationElement]::FocusedElement
  $tp = $null
  if ($el.TryGetCurrentPattern([Windows.Automation.TextPattern]::Pattern, [ref]$tp)) { return $tp.DocumentRange.GetText(-1) }
  $vp = $null
  if ($el.TryGetCurrentPattern([Windows.Automation.ValuePattern]::Pattern, [ref]$vp)) { return $vp.Current.Value }
  return $null
}
function Show($s) { if ($null -eq $s) { return '<null>' }; ($s -replace "`r", '\r' -replace "`n", '\n') }
