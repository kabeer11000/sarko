# Screenshot of one of OUR windows (by process id) as the compositor shows it, plus its DPI
# facts. No input is sent; the window may be covered (PrintWindow PW_RENDERFULLCONTENT).
#   powershell -File scripts/win-shot.ps1 -Pid 1234 -Out shot.png
# Prints: dpi, awareness (0 unaware, 1 system, 2 per-monitor), client size, client offset.
param([int]$ProcId, [string]$Out)
Add-Type -ReferencedAssemblies System.Drawing @"
using System; using System.Drawing; using System.Runtime.InteropServices;
public static class Shot {
  [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
  [DllImport("user32.dll")] static extern IntPtr GetWindowDpiAwarenessContext(IntPtr h);
  [DllImport("user32.dll")] static extern int GetAwarenessFromDpiAwarenessContext(IntPtr c);
  [DllImport("user32.dll")] static extern IntPtr SetProcessDpiAwarenessContext(IntPtr c);
  [DllImport("user32.dll")] static extern bool GetClientRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] static extern bool ClientToScreen(IntPtr h, ref POINT p);
  [DllImport("user32.dll")] static extern bool PrintWindow(IntPtr h, IntPtr dc, uint f);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int l, t, r, b; }
  [StructLayout(LayoutKind.Sequential)] public struct POINT { public int x, y; }
  public static string Take(IntPtr h, string path) {
    SetProcessDpiAwarenessContext(new IntPtr(-4)); // per-monitor v2: real device pixels
    if (h == IntPtr.Zero) return "no window";
    RECT wr, cr; GetWindowRect(h, out wr); GetClientRect(h, out cr);
    POINT o = new POINT(); ClientToScreen(h, ref o);
    int w = wr.r - wr.l, ht = wr.b - wr.t;
    using (var bmp = new Bitmap(w, ht)) {
      using (var g = Graphics.FromImage(bmp)) { IntPtr dc = g.GetHdc(); PrintWindow(h, dc, 2); g.ReleaseHdc(dc); }
      int cx = o.x - wr.l, cy = o.y - wr.t;
      using (var c = bmp.Clone(new Rectangle(cx, cy, Math.Min(cr.r, w - cx), Math.Min(cr.b, ht - cy)), bmp.PixelFormat)) c.Save(path);
    }
    int aw = GetAwarenessFromDpiAwarenessContext(GetWindowDpiAwarenessContext(h));
    return String.Format("dpi={0} awareness={1} client={2}x{3}", GetDpiForWindow(h), aw, cr.r, cr.b);
  }
}
"@
# The process's main window (the browser's only top-level window with a title).
$h = (Get-Process -Id $ProcId).MainWindowHandle
[Shot]::Take($h, $Out)
