# Cursor aside for suites that write mouse records into a psmux client.
#
# A suite that drives the mouse writes records into the console of the psmux
# client it launched (WriteConsoleInput, see mouse_injector.cs and the other
# injectors). The client's window is a real window on the desktop, and when
# it is a conhost window, the real pointer moving over it adds a mouse record
# of its own (no button pressed) between the suite's records. A test machine
# whose pointer moves during a run (a laptop carried with its lid shut) then
# fails suites for psmux bugs that are not there: the 2026-12-01 full run on
# Windows 11 saw test_issue1031_drag_double_click release a held button
# 178 ms into a 1.5 s hold, and test_issue598_wheel_mouse_gate receive a
# motion report after the wheel it wrote. Both failures come back every time
# with conhost as the default terminal and the pointer moving 3 px every
# 200 ms over the client, and go away with the pointer moving the same way on
# the taskbar. Windows Terminal passes no move without a button to the client,
# so there both suites pass either way.
#
# Move-CursorAside puts the pointer on the taskbar, which a normal window
# never covers, so wherever a suite opens its client the pointer is not over
# it, and a small move leaves it there. It aims at three quarters of the
# taskbar's length, away from the corners: on Windows 11 the left corner is
# the Widgets button, which opens on hover, and the right corner is Show
# desktop. With no taskbar to find, or one that hides itself, the pointer
# goes to the bottom right corner of the primary screen.
#
# Usage:
#   . "$PSScriptRoot\helpers\cursor_aside.ps1"
#   $aside = Move-CursorAside
#   # @{ Ok = $true; X; Y; Where } or @{ Ok = $false; Why }
#
# The pointer can stay where it is: without an interactive desktop (a locked
# session, a service), and on the Windows 10 guest of 2026-12-03 while an MMC
# window was in front. Move-CursorAside then reports Ok = $false, with where
# the pointer is and which process owns the foreground window, and changes
# nothing. A pointer already on the spot counts as moved.

if (-not ('PsmuxCursorAside' -as [type])) {
    Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class PsmuxCursorAside {
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
    [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
    [StructLayout(LayoutKind.Sequential)] public struct APPBARDATA {
        public uint cbSize; public IntPtr hWnd; public uint uCallbackMessage;
        public uint uEdge; public RECT rc; public IntPtr lParam;
    }
    [DllImport("shell32.dll")] static extern UIntPtr SHAppBarMessage(uint msg, ref APPBARDATA data);
    [DllImport("user32.dll")] static extern bool SetCursorPos(int x, int y);
    [DllImport("user32.dll")] static extern bool GetCursorPos(out POINT p);
    [DllImport("user32.dll")] static extern int GetSystemMetrics(int index);
    [DllImport("user32.dll")] static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
    [DllImport("user32.dll")] static extern IntPtr SetThreadDpiAwarenessContext(IntPtr ctx);
    // DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2. The taskbar's rectangle is
    // in physical pixels; a pwsh that is not DPI aware sees the pointer in
    // scaled ones, so on a screen at 150% the spot missed the taskbar.
    static readonly IntPtr PerMonitorV2 = new IntPtr(-4);
    const uint ABM_GETSTATE = 4, ABM_GETTASKBARPOS = 5;
    const uint ABS_AUTOHIDE = 1;
    const uint ABE_LEFT = 0, ABE_TOP = 1, ABE_RIGHT = 2, ABE_BOTTOM = 3;

    // Moves the pointer aside; returns "ok x y where", or
    // "fail x y at fgpid where" with where the pointer is ("x,y", or "unknown")
    // and the process id of the foreground window. Success is the pointer on
    // the spot, not what SetCursorPos returns: SetCursorPos fails, with no
    // error code, while some windows are in front even when the pointer is on
    // the spot already (the Windows 10 guest of 2026-12-03, behind an MMC
    // window, where the pointer had been put on the taskbar before).
    public static string Move() {
        IntPtr old = SetThreadDpiAwarenessContext(PerMonitorV2);
        try {
            string[] spot = Spot().Split(new[] { ' ' }, 3);
            int x = int.Parse(spot[0]), y = int.Parse(spot[1]);
            SetCursorPos(x, y);
            POINT p;
            bool got = GetCursorPos(out p);
            if (got && p.X == x && p.Y == y) return "ok " + string.Join(" ", spot);
            uint pid;
            GetWindowThreadProcessId(GetForegroundWindow(), out pid);
            return string.Format("fail {0} {1} {2} {3} {4}", x, y,
                got ? p.X + "," + p.Y : "unknown", pid, spot[2]);
        } finally {
            if (old != IntPtr.Zero) SetThreadDpiAwarenessContext(old);
        }
    }

    static string Spot() {
        var d = new APPBARDATA();
        d.cbSize = (uint)Marshal.SizeOf(typeof(APPBARDATA));
        bool found = SHAppBarMessage(ABM_GETTASKBARPOS, ref d) != UIntPtr.Zero;
        var s = new APPBARDATA();
        s.cbSize = (uint)Marshal.SizeOf(typeof(APPBARDATA));
        bool autohide = (SHAppBarMessage(ABM_GETSTATE, ref s).ToUInt64() & ABS_AUTOHIDE) != 0;
        RECT r = d.rc;
        if (found && !autohide && r.Right > r.Left && r.Bottom > r.Top) {
            int midX = (r.Left + r.Right) / 2, midY = (r.Top + r.Bottom) / 2;
            if (d.uEdge == ABE_TOP || d.uEdge == ABE_BOTTOM) {
                return string.Format("{0} {1} taskbar", r.Left + (r.Right - r.Left) * 3 / 4, midY);
            }
            return string.Format("{0} {1} taskbar", midX, r.Top + (r.Bottom - r.Top) * 3 / 4);
        }
        // SM_CXSCREEN, SM_CYSCREEN: the primary screen.
        return string.Format("{0} {1} screen corner", GetSystemMetrics(0) - 1, GetSystemMetrics(1) - 1);
    }
}
'@
}

function Move-CursorAside {
    try {
        $m = [PsmuxCursorAside]::Move()
        if ($m.StartsWith('ok ')) {
            $r = $m -split ' ', 4
            return @{ Ok = $true; X = [int]$r[1]; Y = [int]$r[2]; Where = $r[3] }
        }
        $r = $m -split ' ', 6
        $fg = Get-Process -Id ([int]$r[4]) -ErrorAction SilentlyContinue
        $front = if ($fg) { "$($fg.ProcessName) (pid $($r[4]))" } else { "pid $($r[4])" }
        $at = if ($r[3] -eq 'unknown') { 'a position GetCursorPos could not read' } else { $r[3] }
        return @{ Ok = $false; Why = "the pointer is at $at, not at $($r[1]),$($r[2]) ($($r[5])); foreground window: $front" }
    } catch {
        return @{ Ok = $false; Why = "the pointer could not be moved: $($_.Exception.Message)" }
    }
}
