using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

// Per thread wakeups of one process, and where each thread waits.
//
//   thread_wakes.exe <pid> <seconds> [symbol path, or - for no stacks]
//
// With - no thread is suspended: the counts only, for a gate.
//
// Two NtQuerySystemInformation(SystemProcessInformation) snapshots <seconds>
// apart give every thread's context switch count and CPU time delta (an
// event count: a thread that sleeps in a wait has one context switch per
// wakeup). Then each thread is suspended for a moment and its stack walked with
// dbghelp (StackWalk64 + the pdb found on the symbol path, by default the
// folder of the process image), which names the call the thread is waiting in,
// and so which loop it is. psmux threads are unnamed, so the stack is the only
// way to tell the reader, the writer and the main loop apart.
//
// Output, one block per thread, busiest first:
//   THREAD <tid> wakes/s=<x> cpu_ms=<y> state=<s> wait=<reason>
//     <frame>
//     ...
//   TOTAL wakes/s=<x> cpu_ms=<y> threads=<n>
class ThreadWakes {
    [DllImport("ntdll.dll")] static extern int NtQuerySystemInformation(int cls, IntPtr buf, int len, out int ret);
    [DllImport("kernel32.dll")] static extern IntPtr OpenProcess(uint access, bool inherit, uint pid);
    [DllImport("kernel32.dll")] static extern IntPtr OpenThread(uint access, bool inherit, uint tid);
    [DllImport("kernel32.dll")] static extern uint SuspendThread(IntPtr h);
    [DllImport("kernel32.dll")] static extern uint ResumeThread(IntPtr h);
    [DllImport("kernel32.dll")] static extern bool GetThreadContext(IntPtr h, IntPtr ctx);
    [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
    [DllImport("kernel32.dll", CharSet = CharSet.Ansi)] static extern IntPtr LoadLibraryA(string n);
    [DllImport("kernel32.dll", CharSet = CharSet.Ansi)] static extern IntPtr GetProcAddress(IntPtr m, string n);
    [DllImport("dbghelp.dll", CharSet = CharSet.Ansi)] static extern bool SymInitialize(IntPtr p, string path, bool invade);
    [DllImport("dbghelp.dll")] static extern uint SymSetOptions(uint o);
    [DllImport("dbghelp.dll")] static extern bool SymCleanup(IntPtr p);
    [DllImport("dbghelp.dll")] static extern bool SymFromAddr(IntPtr p, ulong addr, out ulong disp, IntPtr sym);
    [DllImport("dbghelp.dll")] static extern ulong SymGetModuleBase64(IntPtr p, ulong addr);
    [DllImport("dbghelp.dll")] static extern bool StackWalk64(uint machine, IntPtr proc, IntPtr thread, IntPtr frame, IntPtr ctx,
        IntPtr readMem, IntPtr funcTable, IntPtr modBase, IntPtr translate);
    [DllImport("psapi.dll", CharSet = CharSet.Unicode)] static extern uint GetModuleBaseNameW(IntPtr p, IntPtr mod, StringBuilder sb, uint n);

    class T { public uint Tid; public long Cpu; public uint Cs; public uint State; public uint Wait; }

    static Dictionary<uint, T> Snap(uint pid) {
        int len = 1 << 20;
        while (true) {
            IntPtr buf = Marshal.AllocHGlobal(len);
            int ret;
            int st = NtQuerySystemInformation(5, buf, len, out ret);
            if (st == unchecked((int)0xC0000004)) { Marshal.FreeHGlobal(buf); len *= 2; continue; }
            var d = new Dictionary<uint, T>();
            long off = 0;
            while (true) {
                IntPtr p = new IntPtr(buf.ToInt64() + off);
                uint next = (uint)Marshal.ReadInt32(p, 0);
                int nt = Marshal.ReadInt32(p, 4);
                long id = Marshal.ReadIntPtr(p, 80).ToInt64();
                if (id == pid) {
                    for (int i = 0; i < nt; i++) {
                        IntPtr t = new IntPtr(p.ToInt64() + 256 + i * 80);
                        var x = new T();
                        x.Cpu = Marshal.ReadInt64(t, 0) + Marshal.ReadInt64(t, 8);
                        x.Tid = (uint)Marshal.ReadIntPtr(t, 48).ToInt64();
                        x.Cs = (uint)Marshal.ReadInt32(t, 64);
                        x.State = (uint)Marshal.ReadInt32(t, 68);
                        x.Wait = (uint)Marshal.ReadInt32(t, 72);
                        d[x.Tid] = x;
                    }
                }
                if (next == 0) break;
                off += next;
            }
            Marshal.FreeHGlobal(buf);
            return d;
        }
    }

    static string[] WaitNames = { "Executive", "FreePage", "PageIn", "PoolAllocation", "DelayExecution", "Suspended",
        "UserRequest", "WrExecutive", "WrFreePage", "WrPageIn", "WrPoolAllocation", "WrDelayExecution", "WrSuspended",
        "WrUserRequest", "WrEventPair", "WrQueue", "WrLpcReceive", "WrLpcReply", "WrVirtualMemory", "WrPageOut",
        "WrRendezvous", "WrKeyedEvent", "WrTerminated", "WrProcessInSwap", "WrCpuRateControl", "WrCalloutStack",
        "WrKernel", "WrResource", "WrPushLock", "WrMutex", "WrQuantumEnd", "WrDispatchInt", "WrPreempted",
        "WrYieldExecution", "WrFastMutex", "WrGuardedMutex", "WrRundown", "WrAlertByThreadId", "WrDeferredPreempt" };

    static List<string> Stack(IntPtr proc, uint tid) {
        var frames = new List<string>();
        IntPtr th = OpenThread(0x0002 | 0x0008 | 0x0040, false, tid); // SUSPEND_RESUME | GET_CONTEXT | QUERY_INFORMATION
        if (th == IntPtr.Zero) { frames.Add("(OpenThread failed " + Marshal.GetLastWin32Error() + ")"); return frames; }
        IntPtr raw = Marshal.AllocHGlobal(1232 + 16);
        IntPtr ctx = new IntPtr((raw.ToInt64() + 15) & ~15L);
        for (int i = 0; i < 1232; i += 8) Marshal.WriteInt64(ctx, i, 0);
        Marshal.WriteInt32(ctx, 0x30, 0x10000B); // CONTEXT_FULL (AMD64)
        IntPtr frame = Marshal.AllocHGlobal(1024);
        for (int i = 0; i < 1024; i += 8) Marshal.WriteInt64(frame, i, 0);
        IntPtr sym = Marshal.AllocHGlobal(88 + 512);
        IntPtr dbg = LoadLibraryA("dbghelp.dll");
        IntPtr fta = GetProcAddress(dbg, "SymFunctionTableAccess64");
        IntPtr gmb = GetProcAddress(dbg, "SymGetModuleBase64");
        SuspendThread(th);
        try {
            if (!GetThreadContext(th, ctx)) { frames.Add("(GetThreadContext failed)"); return frames; }
            ulong rip = (ulong)Marshal.ReadInt64(ctx, 0xF8), rsp = (ulong)Marshal.ReadInt64(ctx, 0x98), rbp = (ulong)Marshal.ReadInt64(ctx, 0xA0);
            Marshal.WriteInt64(frame, 0, (long)rip); Marshal.WriteInt32(frame, 12, 3);
            Marshal.WriteInt64(frame, 32, (long)rbp); Marshal.WriteInt32(frame, 44, 3);
            Marshal.WriteInt64(frame, 48, (long)rsp); Marshal.WriteInt32(frame, 60, 3);
            for (int n = 0; n < 40; n++) {
                if (!StackWalk64(0x8664, proc, th, frame, ctx, IntPtr.Zero, fta, gmb, IntPtr.Zero)) break;
                ulong pc = (ulong)Marshal.ReadInt64(frame, 0);
                if (pc == 0) break;
                for (int i = 0; i < 88; i += 4) Marshal.WriteInt32(sym, i, 0);
                Marshal.WriteInt32(sym, 0, 88);
                Marshal.WriteInt32(sym, 80, 500);
                ulong disp;
                string name;
                ulong mb = SymGetModuleBase64(proc, pc);
                var mn = new StringBuilder(260);
                if (mb != 0) GetModuleBaseNameW(proc, new IntPtr((long)mb), mn, 260);
                if (SymFromAddr(proc, pc, out disp, sym)) name = mn + "!" + Marshal.PtrToStringAnsi(new IntPtr(sym.ToInt64() + 84)) + "+0x" + disp.ToString("x");
                else name = mn + "+0x" + (pc - mb).ToString("x");
                frames.Add(name);
            }
        } finally {
            ResumeThread(th);
            CloseHandle(th);
            Marshal.FreeHGlobal(raw); Marshal.FreeHGlobal(frame); Marshal.FreeHGlobal(sym);
        }
        return frames;
    }

    static int Main(string[] a) {
        uint pid = uint.Parse(a[0]);
        double secs = a.Length > 1 ? double.Parse(a[1], System.Globalization.CultureInfo.InvariantCulture) : 10;
        string symPath = a.Length > 2 ? a[2] : null;
        IntPtr proc = OpenProcess(0x0400 | 0x0010, false, pid); // QUERY_INFORMATION | VM_READ
        if (proc == IntPtr.Zero) { Console.WriteLine("ERROR OpenProcess " + Marshal.GetLastWin32Error()); return 2; }
        if (symPath == null) {
            try { symPath = System.IO.Path.GetDirectoryName(Process.GetProcessById((int)pid).MainModule.FileName); } catch { }
        }
        var s1 = Snap(pid);
        var sw = Stopwatch.StartNew();
        Thread.Sleep((int)(secs * 1000));
        var s2 = Snap(pid);
        double el = sw.Elapsed.TotalSeconds;
        SymSetOptions(0x2 | 0x4 | 0x10); // UNDNAME | DEFERRED_LOADS | LOAD_LINES
        if (symPath != "-") SymInitialize(proc, symPath, true);
        var rows = new List<KeyValuePair<double, string>>();
        double tw = 0, tc = 0;
        foreach (var kv in s2) {
            T b = kv.Value, x;
            s1.TryGetValue(kv.Key, out x);
            double w = (b.Cs - (x != null ? x.Cs : 0)) / el;
            double c = (b.Cpu - (x != null ? x.Cpu : 0)) / 10000.0;
            tw += w; tc += c;
            var sb = new StringBuilder();
            sb.AppendFormat(System.Globalization.CultureInfo.InvariantCulture, "THREAD {0} wakes/s={1:F2} cpu_ms={2:F1} state={3} wait={4}{5}\n",
                b.Tid, w, c, b.State, b.Wait < WaitNames.Length ? WaitNames[b.Wait] : b.Wait.ToString(), x == null ? " (new)" : "");
            if (symPath != "-") foreach (var f in Stack(proc, b.Tid)) sb.Append("    ").Append(f).Append('\n');
            rows.Add(new KeyValuePair<double, string>(w, sb.ToString()));
        }
        rows.Sort((p, q) => q.Key.CompareTo(p.Key));
        foreach (var r in rows) Console.Write(r.Value);
        Console.WriteLine(string.Format(System.Globalization.CultureInfo.InvariantCulture, "TOTAL wakes/s={0:F2} cpu_ms={1:F1} threads={2} seconds={3:F2}", tw, tc, s2.Count, el));
        SymCleanup(proc);
        CloseHandle(proc);
        return 0;
    }
}
