# A client's screen ends on the newest frame after a click closes a clock.
#
# In shared mode (PSMUX_SERVER_MODE=shared) the #1058 suite failed about 2
# runs in 5: a click on a pane in clock mode closed the clock on the server,
# but the client kept drawing it until something else changed. On the wire,
# the client's click is three lines sent together:
#     select-pane -t %N      (the clock is still up: a frame is pushed)
#     pane-mouse N 0 x y M   (closes the clock)
#     dump-state             (answered with the new screen)
# and the server wrote the answer first and the older pushed frame after it.
# Every later dump-state was answered NC (nothing changed), so the older
# screen stayed. tmux draws a client from one queue, in order.
#
# This sends those three lines as the client does, many times, and checks
# that the last frame of each round shows the clock closed. It runs in the
# default mode too, which never had the fault.
#
# A PSMUX_DATA_DIR and an -L namespace of its own; cleanup is `-L <ns>
# kill-server`. PSMUX_TEST_BIN or PSMUX_EXE picks the binary, ROUNDS the
# number of clicks (default 60).

$ErrorActionPreference = "Continue"
$PSMUX = $env:PSMUX_TEST_BIN
if (-not $PSMUX) { $PSMUX = $env:PSMUX_EXE }
if (-not $PSMUX) { $PSMUX = (Resolve-Path "$PSScriptRoot\..\target\release\psmux.exe" -EA SilentlyContinue).Path }
if (-not $PSMUX) { Write-Error "psmux binary not found"; exit 1 }
$rounds = if ($env:ROUNDS) { [int]$env:ROUNDS } else { 60 }
foreach ($name in @(Get-ChildItem Env: | Where-Object { ($_.Name -like 'PSMUX_*' -and $_.Name -notin 'PSMUX_SERVER_MODE', 'PSMUX_EXE', 'PSMUX_TEST_BIN') -or $_.Name -like 'TMUX*' } | ForEach-Object Name)) { Remove-Item "Env:$name" }
Remove-Item Env:SHELL -EA SilentlyContinue

$script:TestsPassed = 0; $script:TestsFailed = 0
function Write-Pass($msg) { Write-Host "  [PASS] $msg" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($msg) { Write-Host "  [FAIL] $msg" -ForegroundColor Red; $script:TestsFailed++ }

$POWERSHELL = Join-Path $env:SystemRoot "System32\WindowsPowerShell\v1.0\powershell.exe"
. "$PSScriptRoot\isolated_config.ps1" -Lines @("set -g default-shell '$POWERSHELL -NoLogo -NoProfile'", "set -g status off", "set -g mouse on")
$TMP = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_stale_" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force $TMP | Out-Null
$env:PSMUX_DATA_DIR = $TMP
$env:PSMUX_NO_WARM = "1"
$ns = "stale" + [guid]::NewGuid().ToString('N').Substring(0, 6)
function P { & $PSMUX -L $ns @args 2>&1 }

# The server's lines are read on a thread of their own, so a burst is sent
# without waiting for what comes back.
Add-Type -TypeDefinition @'
using System; using System.Collections.Generic; using System.IO; using System.Net.Sockets; using System.Text; using System.Threading;
public class StaleWire {
    TcpClient c; NetworkStream s; List<string> frames = new List<string>(); DateTime last = DateTime.UtcNow; public bool Closed;
    public StaleWire(int port, string key) {
        c = new TcpClient("127.0.0.1", port); c.NoDelay = true; s = c.GetStream();
        var r = new StreamReader(s, new UTF8Encoding(false));
        Send("AUTH " + key + "\n"); r.ReadLine();
        Send("PERSISTENT\nclient-attach\nclient-size 100 30\ndump-state\n");
        var t = new Thread(() => { try { string l; while ((l = r.ReadLine()) != null) { lock (frames) { last = DateTime.UtcNow; if (l.StartsWith("{\"layout\"")) frames.Add(l); } } } catch { } Closed = true; });
        t.IsBackground = true; t.Start();
    }
    public void Send(string text) { var b = Encoding.UTF8.GetBytes(text); s.Write(b, 0, b.Length); s.Flush(); }
    public void Clear() { lock (frames) frames.Clear(); }
    // The frames so far, once none came for quietMs (at most maxMs).
    public string[] Settle(int quietMs, int maxMs) {
        var end = DateTime.UtcNow.AddMilliseconds(maxMs); var from = DateTime.UtcNow;
        while (DateTime.UtcNow < end) { lock (frames) { var since = last > from ? last : from; if ((DateTime.UtcNow - since).TotalMilliseconds >= quietMs) break; } Thread.Sleep(5); }
        lock (frames) return frames.ToArray();
    }
    public void Close() { c.Close(); }
}
'@

$mode = if ($env:PSMUX_SERVER_MODE -eq 'shared') { 'shared' } else { 'default' }
Write-Host "`n=== The newest frame is the last one after a click ($mode mode) ===" -ForegroundColor Cyan
Write-Host "  Binary: $PSMUX"
$wire = $null
try {
    P new-session -d -s A -x 100 -y 30 | Out-Null
    P split-window -h -t A | Out-Null
    Start-Sleep -Seconds 3
    $left = (P display-message -p -t 'A:0.0' '#{pane_id}').Trim()
    $right = (P display-message -p -t 'A:0.1' '#{pane_id}').Trim()
    $n = $left.TrimStart('%')
    $port = [int](Get-Content (Join-Path $TMP "${ns}__A.port") -Raw).Trim()
    $key = (Get-Content (Join-Path $TMP "${ns}__A.key") -Raw).Trim()
    $wire = [StaleWire]::new($port, $key)
    $first = $wire.Settle(500, 5000)
    if ($first.Count) { Write-Pass "the client is attached and has a frame" } else { Write-Fail "no frame after attach" }

    $stale = 0; $noClock = 0; $noFrame = 0
    for ($i = 1; $i -le $rounds; $i++) {
        # The clock on the left pane, the focus on the right one.
        $wire.Clear()
        $wire.Send("select-pane -t $left`nclock-mode`nselect-pane -t $right`ndump-state`n")
        $up = $wire.Settle(120, 3000)
        if (-not $up.Count -or $up[-1] -notmatch '"clock":true') { $noClock++; $wire.Send("dump-state`n"); continue }
        $wire.Clear()
        # A press on the clock pane, as the client sends it.
        $wire.Send("select-pane -t $left`npane-mouse $n 0 10 10 M`ndump-state`n")
        $after = $wire.Settle(120, 3000)
        if (-not $after.Count) { $noFrame++ }
        elseif ($after[-1] -match '"clock":true') { $stale++ }
        $wire.Send("pane-mouse $n 0 10 10 m`n")
        $null = $wire.Settle(60, 2000)
    }
    $done = $rounds - $noClock
    Write-Host "    rounds=$rounds clock shown=$done stale=$stale no frame=$noFrame"
    if ($done -ge $rounds * 0.9) { Write-Pass "the clock came up before the click in $done of $rounds rounds" } else { Write-Fail "the clock came up in only $done of $rounds rounds" }
    if ($noFrame -eq 0) { Write-Pass "every click brought a frame" } else { Write-Fail "$noFrame clicks brought no frame" }
    if ($stale -eq 0) { Write-Pass "the last frame after each click shows the clock closed" } else { Write-Fail "$stale of $done clicks left the client with the older frame, the clock still up" }
    if ((P display-message -p -t $left '#{pane_in_mode}').Trim() -eq '0') { Write-Pass "the server has the clock closed" } else { Write-Fail "the clock is still open on the server" }
}
catch { Write-Fail "exception: $_" }
finally {
    if ($wire) { $wire.Close() }
    P kill-server | Out-Null
    Start-Sleep -Milliseconds 500
    Remove-PsmuxIsolatedConfig -EA SilentlyContinue
    Remove-Item $TMP -Recurse -Force -EA SilentlyContinue
}
Write-Host "`n=== Results: $($script:TestsPassed) passed, $($script:TestsFailed) failed ===" -ForegroundColor Cyan
exit $script:TestsFailed
