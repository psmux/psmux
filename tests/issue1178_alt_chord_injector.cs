// Issue #1178 / #1179: writes real Alt and Alt+Shift chords into the console
// input buffer of another process with WriteConsoleInputW, the way a real
// keyboard delivers them: Alt down, (Shift down), the key with its layout
// virtual key and the shifted character, then the releases. The control key
// state carries LEFT_ALT_PRESSED and, for a shifted character, SHIFT_PRESSED.
//
// Usage: issue1178_alt_chord_injector.exe <pid> <chord> [<chord> ...]
//   chord = A:<char>   Alt + the key that types <char> (Shift added when the
//                      layout needs Shift for it, so A:C is Alt+Shift+C and
//                      A:! is Alt+Shift+1 on US)
//           P:<char>   a plain key (Shift added when the layout needs it)
//           ^<char>    Ctrl + letter
//           ^S<char>   Ctrl + Shift + letter (the record a real keyboard
//                      gives: the letter's virtual key, the same C0 control
//                      character as Ctrl + letter, SHIFT_PRESSED set)
//           ^L<char>   Ctrl + letter with Caps Lock on (CAPSLOCK_ON set)
//           ENTER      Enter
//           S:<ms>     sleep
// Exit code 0 when every record was written; the log goes to stdout.
using System;
using System.Runtime.InteropServices;
using System.Threading;

class AltChordInjector
{
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool FreeConsole();
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool AttachConsole(uint pid);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern IntPtr CreateFileW(string name, uint access, uint share, IntPtr sec, uint disp, uint flags, IntPtr tmpl);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool WriteConsoleInputW(IntPtr h, INPUT_RECORD[] buf, uint len, out uint written);
    [DllImport("user32.dll")] static extern uint MapVirtualKeyW(uint code, uint mapType);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern short VkKeyScanW(char ch);

    const uint LEFT_CTRL_PRESSED = 0x0008, SHIFT_PRESSED = 0x0010, LEFT_ALT_PRESSED = 0x0002, CAPSLOCK_ON = 0x0080;

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct KEY_EVENT_RECORD
    {
        public int bKeyDown; public ushort wRepeatCount; public ushort wVirtualKeyCode;
        public ushort wVirtualScanCode; public char UnicodeChar; public uint dwControlKeyState;
    }
    [StructLayout(LayoutKind.Explicit, CharSet = CharSet.Unicode)]
    struct INPUT_RECORD
    {
        [FieldOffset(0)] public ushort EventType;
        [FieldOffset(4)] public KEY_EVENT_RECORD KeyEvent;
    }

    static INPUT_RECORD K(bool down, ushort vk, char ch, uint st)
    {
        var r = new INPUT_RECORD();
        r.EventType = 1;
        r.KeyEvent.bKeyDown = down ? 1 : 0;
        r.KeyEvent.wRepeatCount = 1;
        r.KeyEvent.wVirtualKeyCode = vk;
        r.KeyEvent.wVirtualScanCode = (ushort)MapVirtualKeyW(vk, 0);
        r.KeyEvent.UnicodeChar = ch;
        r.KeyEvent.dwControlKeyState = st;
        return r;
    }

    static int Main(string[] args)
    {
        if (args.Length < 2) { Console.WriteLine("usage: <pid> <chord>..."); return 99; }
        uint pid = uint.Parse(args[0]);
        FreeConsole();
        if (!AttachConsole(pid)) { Console.Error.WriteLine("AttachConsole failed " + Marshal.GetLastWin32Error()); return 2; }
        IntPtr h = CreateFileW("CONIN$", 0xC0000000u, 3, IntPtr.Zero, 3, 0, IntPtr.Zero);
        if (h == new IntPtr(-1)) { FreeConsole(); return 3; }
        var log = new System.Text.StringBuilder();
        int bad = 0;
        for (int i = 1; i < args.Length; i++)
        {
            string a = args[i];
            INPUT_RECORD[] recs;
            if (a.StartsWith("S:")) { Thread.Sleep(int.Parse(a.Substring(2))); continue; }
            if (a == "ENTER")
            {
                recs = new[] { K(true, 0x0D, '\r', 0), K(false, 0x0D, '\r', 0) };
            }
            else if (a.StartsWith("^") && a.Length == 2)
            {
                char u = char.ToUpper(a[1]);
                char cc = (char)(u - 'A' + 1);
                recs = new[] {
                    K(true, 0x11, '\0', LEFT_CTRL_PRESSED),
                    K(true, (ushort)u, cc, LEFT_CTRL_PRESSED), K(false, (ushort)u, cc, LEFT_CTRL_PRESSED),
                    K(false, 0x11, '\0', 0) };
            }
            else if ((a.StartsWith("^S") || a.StartsWith("^L")) && a.Length == 3)
            {
                char u = char.ToUpper(a[2]);
                char cc = (char)(u - 'A' + 1);
                if (a[1] == 'L')
                {
                    uint cl = LEFT_CTRL_PRESSED | CAPSLOCK_ON;
                    recs = new[] {
                        K(true, 0x11, '\0', cl),
                        K(true, (ushort)u, cc, cl), K(false, (ushort)u, cc, cl),
                        K(false, 0x11, '\0', CAPSLOCK_ON) };
                    goto write;
                }
                uint cs = LEFT_CTRL_PRESSED | SHIFT_PRESSED;
                recs = new[] {
                    K(true, 0x11, '\0', LEFT_CTRL_PRESSED),
                    K(true, 0x10, '\0', cs),
                    K(true, (ushort)u, cc, cs), K(false, (ushort)u, cc, cs),
                    K(false, 0x10, '\0', LEFT_CTRL_PRESSED),
                    K(false, 0x11, '\0', 0) };
            }
            else if ((a.StartsWith("A:") || a.StartsWith("P:")) && a.Length == 3)
            {
                bool alt = a[0] == 'A';
                char ch = a[2];
                short scan = VkKeyScanW(ch);
                if (scan == -1) { log.AppendLine("no key for " + ch); bad++; continue; }
                ushort vk = (ushort)(scan & 0xFF);
                bool shift = ((scan >> 8) & 1) != 0;
                uint st = (alt ? LEFT_ALT_PRESSED : 0) | (shift ? SHIFT_PRESSED : 0);
                var l = new System.Collections.Generic.List<INPUT_RECORD>();
                if (alt) l.Add(K(true, 0x12, '\0', LEFT_ALT_PRESSED));
                if (shift) l.Add(K(true, 0x10, '\0', st));
                l.Add(K(true, vk, ch, st));
                l.Add(K(false, vk, ch, st));
                if (shift) l.Add(K(false, 0x10, '\0', alt ? LEFT_ALT_PRESSED : 0));
                if (alt) l.Add(K(false, 0x12, '\0', 0));
                recs = l.ToArray();
            }
            else { log.AppendLine("bad chord " + a); bad++; continue; }
        write:
            uint w;
            bool ok = WriteConsoleInputW(h, recs, (uint)recs.Length, out w);
            log.AppendLine(string.Format("{0} records={1} written={2} ok={3}", a, recs.Length, w, ok));
            if (!ok || w != recs.Length) bad++;
            Thread.Sleep(60);
        }
        FreeConsole();
        Console.Write(log.ToString());
        return bad;
    }
}
