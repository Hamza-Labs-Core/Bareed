param(
  [Parameter(Mandatory)][string]$Exe, [Parameter(Mandatory)][string]$Prof,
  [Parameter(Mandatory)][string]$Out, [ValidateSet("en","ar")][string]$Lang = "en",
  [ValidateSet("Light","Dark","Native")][string]$HostTheme = "Native", [int]$Frames = 40, [Parameter(Mandatory)][string]$Iso, [string]$Extra = ""
)
# Launches Bareed on an isolated profile, captures the window region from the
# first visible frame on, every ~15 ms, and reports per-frame luminance stats.
Add-Type -ReferencedAssemblies System.Drawing @"
using System; using System.Runtime.InteropServices; using System.Drawing; using System.Drawing.Imaging;
using System.Collections.Generic;
public static class Cap {
  [DllImport("user32.dll")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
  [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc cb, IntPtr l);
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr dc, uint f);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
  public static IntPtr Find(int pid, bool visibleOnly) {
    IntPtr found = IntPtr.Zero;
    EnumWindows((h, l) => { uint p; GetWindowThreadProcessId(h, out p);
      if (p == pid && (!visibleOnly || IsWindowVisible(h))) { RECT r; GetWindowRect(h, out r);
        if (r.R - r.L > 300) { found = h; return false; } } return true; }, IntPtr.Zero);
    return found;
  }
  public static Bitmap Grab(IntPtr h) {
    RECT r; GetWindowRect(h, out r); int w = r.R - r.L, ht = r.B - r.T;
    if (w <= 0 || ht <= 0) return null;
    var b = new Bitmap(w, ht, PixelFormat.Format32bppArgb);
    using (var g = Graphics.FromImage(b)) { IntPtr dc = g.GetHdc(); bool captured = PrintWindow(h, dc, 2); g.ReleaseHdc(dc);
      if (!captured) throw new InvalidOperationException("PrintWindow failed"); }
    return b;
  }
  // fraction of near-white and near-black pixels, mean luminance, title-bar mean
  public static string Stats(Bitmap b) {
    long white = 0, black = 0, n = 0; double sum = 0, tsum = 0; long tn = 0;
    for (int y = 0; y < b.Height; y += 4) for (int x = 0; x < b.Width; x += 4) {
      var c = b.GetPixel(x, y); double l = 0.2126*c.R + 0.7152*c.G + 0.0722*c.B;
      sum += l; n++; if (l > 235) white++; if (l < 8) black++;
      if (y < 40) { tsum += l; tn++; }
    }
    return String.Format("mean={0:F0} white={1:P0} black={2:P0} titlebar={3:F0}", sum/n, (double)white/n, (double)black/n, tn>0?tsum/tn:0);
  }
}
"@
[void][Cap]::SetThreadDpiAwarenessContext([IntPtr](-4))
New-Item -ItemType Directory -Force $Out | Out-Null
$psi = New-Object System.Diagnostics.ProcessStartInfo
$psi.FileName = $Exe
$psi.UseShellExecute = $false
$args2 = "--data-dir `"$Prof`""
if ($Lang) { $args2 += " --lang $Lang" }
if ($Extra) { $args2 += " $Extra" }
if ($HostTheme -ne "Native") {
  $args2 = "--exact tests::native_legacy_profile_frames --nocapture"
  $psi.EnvironmentVariables["BAREED_FRAME_HOST"] = $HostTheme
  $psi.EnvironmentVariables["BAREED_FRAME_PROFILE"] = $Prof
  $psi.EnvironmentVariables["BAREED_FRAME_LANG"] = $Lang
}
$psi.Arguments = $args2
if ($Iso) {
  $psi.EnvironmentVariables["LOCALAPPDATA"] = "$Iso\Local"
  $psi.EnvironmentVariables["APPDATA"] = "$Iso\Roaming"
}
$warm = [Cap]::Find($PID, $false); [Cap]::Stats((New-Object System.Drawing.Bitmap 8,8)) | Out-Null
$sw = [Diagnostics.Stopwatch]::StartNew()
$p = [Diagnostics.Process]::Start($psi)
$h = [IntPtr]::Zero
while ($sw.ElapsedMilliseconds -lt 20000) {
  $h = [Cap]::Find($p.Id, $true)
  if ($h -ne [IntPtr]::Zero) { break }
  Start-Sleep -Milliseconds 2
}
if ($h -eq [IntPtr]::Zero) { "no visible window";  exit 1 }
$visibleAt = $sw.ElapsedMilliseconds
"visible at ${visibleAt}ms"
$bmps = @()
for ($i = 0; $i -lt $Frames; $i++) {
  $b = [Cap]::Grab($h)
  if ($b) { $bmps += ,@($sw.ElapsedMilliseconds, $b) }
}
$i = 0
$blank = $false
foreach ($f in $bmps) {
  $stats = [Cap]::Stats($f[1])
  if ($stats -match 'black=100|white=100') { $blank = $true }
  "{0,3} t={1,5}ms {2}" -f $i, $f[0], $stats
  if ($i -lt 4 -or $i -eq $bmps.Count - 1) { $f[1].Save((Join-Path $Out ("frame-{0:D2}.png" -f $i))) }
  $i++
}
[void]$p.CloseMainWindow()
if (!$p.WaitForExit(7000)) { throw "Fixture did not close" }
if ($bmps.Count -ne $Frames) { throw "Missing captured frames" }
if ($blank) { throw "Captured an unpainted frame" }
