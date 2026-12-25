# Sets the real scale of the main screen, in percent. Fails when Windows does not take it.
param([int]$Percent)
Add-Type @'
using System; using System.Runtime.InteropServices;
public static class Scale {
  [DllImport("user32.dll")] static extern int GetDisplayConfigBufferSizes(uint f, out uint p, out uint m);
  [DllImport("user32.dll")] static extern int QueryDisplayConfig(uint f, ref uint p, byte[] paths, ref uint m, byte[] modes, IntPtr t);
  [DllImport("user32.dll")] static extern int DisplayConfigGetDeviceInfo(byte[] packet);
  [DllImport("user32.dll")] static extern int DisplayConfigSetDeviceInfo(byte[] packet);
  static readonly int[] steps = { 100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500 };
  static byte[] Packet(int type, int size, byte[] paths) {
    byte[] b = new byte[size];
    BitConverter.GetBytes(type).CopyTo(b, 0); BitConverter.GetBytes(size).CopyTo(b, 4);
    Array.Copy(paths, 0, b, 8, 12);
    return b;
  }
  public static string Set(int percent) {
    uint p, m;
    int a = GetDisplayConfigBufferSizes(2, out p, out m);
    if (a != 0) return "no: sizes " + a;
    byte[] paths = new byte[72 * p], modes = new byte[64 * m];
    a = QueryDisplayConfig(2, ref p, paths, ref m, modes, IntPtr.Zero);
    if (a != 0 || p == 0) return "no: query " + a + ", paths " + p;
    byte[] get = Packet(-3, 32, paths);
    a = DisplayConfigGetDeviceInfo(get);
    if (a != 0) return "no: get " + a;
    int min = BitConverter.ToInt32(get, 20), cur = BitConverter.ToInt32(get, 24), max = BitConverter.ToInt32(get, 28);
    int want = Array.IndexOf(steps, percent) + min;
    string range = "steps " + min + ".." + max + ", was " + cur + ", want " + want;
    if (want > max) return "no: " + range;
    byte[] set = Packet(-4, 24, paths);
    BitConverter.GetBytes(want).CopyTo(set, 20);
    a = DisplayConfigSetDeviceInfo(set);
    return (a == 0 ? "yes: " : "no: set " + a + ", ") + range;
  }
}
'@
$answer = [Scale]::Set($Percent)
Write-Output "scale $Percent percent: $answer"
if (-not $answer.StartsWith('yes')) { exit 1 }
