// Stand in for a shell that starts a quick program (window name suite).
// Built twice, so the window name tells which one is in front.
// rootx.exe        the parent. The line "<ms> <id>" makes it print "tick",
//                  wait <ms>, start childx.exe <id> from its own folder and
//                  wait for it.
// childx.exe <id>  prints "child <id> up", waits for a line and exits.
using System;
using System.Diagnostics;
using System.IO;
class Quick {
    static void Main(string[] args) {
        string self = Process.GetCurrentProcess().MainModule.FileName;
        if (Path.GetFileName(self) == "childx.exe") {
            Console.WriteLine("child " + args[0] + " up");
            Console.ReadLine();
            return;
        }
        string child = Path.Combine(Path.GetDirectoryName(self), "childx.exe");
        Console.WriteLine("root ready");
        string line;
        while ((line = Console.ReadLine()) != null) {
            string[] words = line.Trim().Split(' ');
            int ms;
            if (words.Length != 2 || !int.TryParse(words[0], out ms)) continue;
            var info = new ProcessStartInfo(child, words[1]) { UseShellExecute = false };
            var sw = Stopwatch.StartNew();
            Console.WriteLine("tick");
            while (sw.ElapsedMilliseconds < ms) { }
            using (var p = Process.Start(info)) p.WaitForExit();
        }
    }
}
