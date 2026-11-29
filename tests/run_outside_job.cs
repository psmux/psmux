// run_outside_job.cs: runs a command line outside the caller's job.
//
// The command is created with CREATE_BREAKAWAY_FROM_JOB on the caller's
// console, its pid is written to a file, and this program waits for it. A
// pane's job allows breakaway, so from any pane shell this gives a program
// that is attached to the pane's console and is not in the pane's job, which
// is what every program a Store pwsh starts is.
//
// usage: run_outside_job.exe <pid file> <command line...>
//
// Built by the suites that use it with the .NET Framework csc (C# 5).
using System;
using System.IO;
using System.Runtime.InteropServices;
using System.Text;

static class RunOutsideJob
{
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct STARTUPINFO
    {
        public int cb; public string lpReserved; public string lpDesktop; public string lpTitle;
        public int dwX, dwY, dwXSize, dwYSize, dwXCountChars, dwYCountChars, dwFillAttribute, dwFlags;
        public short wShowWindow, cbReserved2; public IntPtr lpReserved2, hStdInput, hStdOutput, hStdError;
    }
    [StructLayout(LayoutKind.Sequential)]
    struct PROCESS_INFORMATION { public IntPtr hProcess, hThread; public int dwProcessId, dwThreadId; }

    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    static extern bool CreateProcessW(string app, StringBuilder cmd, IntPtr pa, IntPtr ta, bool inherit, uint flags, IntPtr env, string cwd, ref STARTUPINFO si, out PROCESS_INFORMATION pi);
    [DllImport("kernel32.dll")] static extern uint WaitForSingleObject(IntPtr h, uint ms);
    [DllImport("kernel32.dll")] static extern bool GetExitCodeProcess(IntPtr h, out uint code);

    const uint CREATE_BREAKAWAY_FROM_JOB = 0x01000000;

    static int Main(string[] args)
    {
        if (args.Length < 2)
        {
            Console.Error.WriteLine("usage: run_outside_job.exe <pid file> <command line...>");
            return 2;
        }
        string commandLine = string.Join(" ", args, 1, args.Length - 1);
        STARTUPINFO si = new STARTUPINFO();
        si.cb = Marshal.SizeOf(typeof(STARTUPINFO));
        PROCESS_INFORMATION pi;
        if (!CreateProcessW(null, new StringBuilder(commandLine), IntPtr.Zero, IntPtr.Zero, false, CREATE_BREAKAWAY_FROM_JOB, IntPtr.Zero, null, ref si, out pi))
        {
            Console.Error.WriteLine("run_outside_job: CreateProcess failed, error " + Marshal.GetLastWin32Error());
            return 3;
        }
        File.WriteAllText(args[0], pi.dwProcessId.ToString());
        WaitForSingleObject(pi.hProcess, 0xFFFFFFFF);
        uint code;
        GetExitCodeProcess(pi.hProcess, out code);
        return (int)code;
    }
}
