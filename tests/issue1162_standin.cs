// Stand in for the full screen programs in #1162 (nvim, fzf, Far Manager).
// Usage: standin.exe [--title TEXT]
// Draws one line, optionally sets the console title the way Far does
// (SetConsoleTitle, which ConPTY forwards as OSC 0), then waits for keys and
// exits on 'q'. Built under several names (nvimx.exe, fzfx.exe, farx.exe) so
// #{pane_current_command} tells them apart.
using System;
class Standin {
    static int Main(string[] args) {
        string title = null;
        for (int i = 0; i + 1 < args.Length; i++) if (args[i] == "--title") title = args[i + 1];
        if (title != null) Console.Title = title;
        Console.WriteLine("standin " + System.Diagnostics.Process.GetCurrentProcess().ProcessName + " running, q quits");
        while (true) {
            var k = Console.ReadKey(true);
            if (k.KeyChar == 'q') return 0;
        }
    }
}
