// records766.exe <logfile>
//
// A console-record reader for the #766 host check: it reads its console input
// the way the psmux client does on the console input route (ReadConsoleInputW,
// key records), with no psmux at all, and logs "<unix ms> key <hex char>" for
// every key-down record that carries a character. Run under conpty_paste766.exe
// it shows how the host hands a written paste and the CR after it to a record
// reader: all at once (Windows 11 desktop hosts) or dripped over 100 ms or more
// (the Windows 10 inbox host, and some VMs), in which case nothing reading
// records can tell the CR from a newline at the end of the paste.
// The first line, "ready", tells conpty_paste766 the reader is up.
using System;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;

class Records766
{
    [DllImport("kernel32.dll", SetLastError = true)] static extern IntPtr GetStdHandle(int n);
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool GetConsoleMode(IntPtr h, out uint mode);
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool SetConsoleMode(IntPtr h, uint mode);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool ReadConsoleInputW(IntPtr h, [Out] INPUT_RECORD[] buf, uint len, out uint read);

    [StructLayout(LayoutKind.Explicit, CharSet = CharSet.Unicode)]
    struct INPUT_RECORD
    {
        [FieldOffset(0)] public ushort EventType;
        [FieldOffset(4)] public int bKeyDown;
        [FieldOffset(8)] public ushort wRepeatCount;
        [FieldOffset(10)] public ushort wVirtualKeyCode;
        [FieldOffset(12)] public ushort wVirtualScanCode;
        [FieldOffset(14)] public char UnicodeChar;
        [FieldOffset(16)] public uint dwControlKeyState;
    }

    static long Now() { return DateTimeOffset.UtcNow.ToUnixTimeMilliseconds(); }

    static int Main(string[] args)
    {
        string log = args[0];
        IntPtr hin = GetStdHandle(-10);
        uint mode; GetConsoleMode(hin, out mode);
        // Records, not VT: line, echo, processed input and VT input off.
        SetConsoleMode(hin, mode & ~0x0207u);
        File.AppendAllText(log, Now() + " ready\n");
        var recs = new INPUT_RECORD[512];
        while (true)
        {
            uint n;
            if (!ReadConsoleInputW(hin, recs, (uint)recs.Length, out n) || n == 0) break;
            var sb = new StringBuilder();
            long t = Now();
            for (int i = 0; i < n; i++)
            {
                if (recs[i].EventType != 1 || recs[i].bKeyDown == 0 || recs[i].UnicodeChar == '\0') continue;
                sb.Append(t).Append(" key ").Append(((int)recs[i].UnicodeChar).ToString("x2")).Append('\n');
            }
            if (sb.Length > 0) File.AppendAllText(log, sb.ToString());
        }
        return 0;
    }
}
