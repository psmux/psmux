// osc_color_query.exe <logfile>: ask the terminal this runs in for its
// foreground and background (OSC 10 / OSC 11) and write the raw reply to
// <logfile>, ESC shown as <ESC>, or "none" after 2 s. No psmux involved: it
// tells a suite whether the terminal itself answers before psmux is judged.
using System;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

class OscColorQuery
{
    [DllImport("kernel32.dll")] static extern IntPtr GetStdHandle(int n);
    [DllImport("kernel32.dll")] static extern bool GetConsoleMode(IntPtr h, out uint m);
    [DllImport("kernel32.dll")] static extern bool SetConsoleMode(IntPtr h, uint m);
    [DllImport("kernel32.dll")] static extern bool ReadFile(IntPtr h, byte[] b, uint n, out uint r, IntPtr o);
    [DllImport("kernel32.dll")] static extern bool WriteFile(IntPtr h, byte[] b, uint n, out uint w, IntPtr o);

    static int Main(string[] args)
    {
        string log = args[0];
        IntPtr hin = GetStdHandle(-10), hout = GetStdHandle(-11);
        uint m; GetConsoleMode(hout, out m); SetConsoleMode(hout, m | 0x0004);
        GetConsoleMode(hin, out m); SetConsoleMode(hin, (m & ~0x0007u) | 0x0200u);
        var got = new MemoryStream();
        var t = new Thread(() => {
            var b = new byte[256];
            while (true) { uint r; if (!ReadFile(hin, b, (uint)b.Length, out r, IntPtr.Zero) || r == 0) break; lock (got) got.Write(b, 0, (int)r); }
        });
        t.IsBackground = true; t.Start();
        byte[] q = Encoding.ASCII.GetBytes("\x1b]10;?\x1b\\\x1b]11;?\x1b\\");
        uint w; WriteFile(hout, q, (uint)q.Length, out w, IntPtr.Zero);
        Thread.Sleep(2000);
        byte[] all; lock (got) all = got.ToArray();
        string s = all.Length == 0 ? "none" : Encoding.ASCII.GetString(all).Replace("\x1b", "<ESC>");
        File.WriteAllText(log, s);
        return 0;
    }
}
