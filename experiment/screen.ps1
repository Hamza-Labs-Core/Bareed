# The largest screen the runner's display driver offers.
Add-Type @'
using System; using System.Runtime.InteropServices;
public static class Screen {
  [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)] public struct DEVMODE {
    [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string dmDeviceName;
    public ushort dmSpecVersion, dmDriverVersion, dmSize, dmDriverExtra; public uint dmFields;
    public int dmPositionX, dmPositionY; public uint dmDisplayOrientation, dmDisplayFixedOutput;
    public short dmColor, dmDuplex, dmYResolution, dmTTOption, dmCollate;
    [MarshalAs(UnmanagedType.ByValTStr, SizeConst = 32)] public string dmFormName;
    public ushort dmLogPixels; public uint dmBitsPerPel, dmPelsWidth, dmPelsHeight, dmDisplayFlags, dmDisplayFrequency;
    public uint a, b, c, d, e, f, g, h;
  }
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern bool EnumDisplaySettingsW(string n, int i, ref DEVMODE m);
  [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int ChangeDisplaySettingsW(ref DEVMODE m, uint f);
  public static string Largest() {
    DEVMODE best = new DEVMODE(), m = new DEVMODE(); m.dmSize = (ushort)Marshal.SizeOf(typeof(DEVMODE)); string all = "";
    for (int i = 0; EnumDisplaySettingsW(null, i, ref m); i++) {
      all += m.dmPelsWidth + "x" + m.dmPelsHeight + " ";
      if (m.dmPelsWidth * m.dmPelsHeight > best.dmPelsWidth * best.dmPelsHeight) best = m;
    }
    if (best.dmPelsWidth == 0) return "no modes";
    return "modes: " + all + "\nchose " + best.dmPelsWidth + "x" + best.dmPelsHeight + ", answer " + ChangeDisplaySettingsW(ref best, 0);
  }
}
'@
[Screen]::Largest()
