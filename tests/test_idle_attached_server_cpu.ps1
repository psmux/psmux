# test_idle_attached_server_cpu.ps1: a server with an idle client attached must
# sleep, not poll.
#
# WHY THIS TEST EXISTS
#   r23-bench measured, in a 4 vCPU Hyper-V guest, a psmux server with one idle
#   client attached at 2.2 to 2.5 percent of a core, against 0.2 percent for
#   the same server detached and 0.4 percent for an idle WezTerm. Per thread,
#   three server threads shared it. Two were the attached client's connection
#   threads: the writer woke on a 5 ms recv_timeout and the reader on a 10 ms
#   socket read timeout, and an attached server holds the 1 ms timer period, so
#   that was 300 wakeups a second per client with nothing to do on any of them.
#   The writer now blocks until a frame, directive or reply is owed, and a
#   persistent reader waits 5 s unless a run-shell holds a deferred list.
#
# WHAT IT MEASURES
#   One attached client (its own console window), default shell at its prompt,
#   settled, then $Windows quiet windows of $WindowSec seconds. Per window:
#     wakes/s  context switches per second summed over the server's threads,
#              from per thread snapshots by pid (tests\thread_wakes.cs). An event count, so it does
#              not move with what else the machine is doing (CPU sampling of a
#              1 percent effect does; see test_idle_socket_traffic's header).
#     cpu %    server CPU time over the window, percent of ONE core.
#   Then, recorded only (r26): private and resident memory of the server, the
#   client and the whole tree under the server, and one more window per
#   THREAD (tests\thread_wakes.cs): wakes/s, CPU and the stack each thread
#   waits in, so a wake rate that moves names its loop in the JSON.
#   And afterwards that the client still works: a key typed into it shows up.
#
# GATES (medians over the windows)
#   wakes/s <= $MaxWakesPerSec, hard. The server loop itself still ticks at
#     16 ms while a client is attached (about 62 wakes/s); the two polls this
#     test exists for added about 300. 150 fails either poll coming back.
#   cpu % is recorded and only WARNED above $MaxCpuPct: at this size it moves
#     with the guest (the fix read 0.86 to 1.24 percent, master 1.24 to 3.49,
#     in one interleaved run), which is the jitter a gate must not fail on.
#
# Isolation: private PSMUX_DATA_DIR, its own -L namespace, kill-server -L only,
# the client closed by PID. Writes idle-attached-cpu-*.json to the metrics dir.
param(
    [string]$Binary = "",
    [int]$SettleSec = 8,
    [int]$WindowSec = 10,
    [int]$Windows = 3,
    [double]$MaxWakesPerSec = 150,
    [double]$MaxCpuPct = 1.2,
    [double]$QuietLoadPct = 25.0
)
$ErrorActionPreference = "Continue"
. "$PSScriptRoot\perf_metrics_common.ps1"
$script:TestsPassed = 0; $script:TestsFailed = 0
function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:TestsFailed++ }
function Write-Warn($m) { Write-Host "  [WARN] $m" -ForegroundColor Yellow }
function Write-Info($m) { Write-Host "  [INFO] $m" -ForegroundColor DarkCyan }

if (-not $Binary -and $env:PSMUX_TEST_BIN) { $Binary = $env:PSMUX_TEST_BIN }
if (-not $Binary) {
    $local = Join-Path $PSScriptRoot "..\target\release\psmux.exe"
    if (Test-Path $local) { $Binary = (Resolve-Path $local).Path }
}
if (-not $Binary) { $c = Get-Command psmux -EA SilentlyContinue; if ($c) { $Binary = $c.Source } }
if (-not $Binary -or -not (Test-Path $Binary)) { Write-Host "[SKIP] no psmux binary"; exit 0 }
$Binary = (Resolve-Path $Binary).Path
Write-Info "binary under test: $Binary"

foreach ($v in 'PSMUX_SESSION','PSMUX_SESSION_NAME','PSMUX_TARGET_SESSION','TMUX','TMUX_PANE','PSMUX_NO_TIMER_RES') {
    Remove-Item "Env:\$v" -EA SilentlyContinue
}
$run = Join-Path ([IO.Path]::GetTempPath()) "psmux_iac_$PID"
Remove-Item -Recurse -Force $run -EA SilentlyContinue
New-Item -ItemType Directory -Force $run | Out-Null
$savedDataDir = $env:PSMUX_DATA_DIR
$env:PSMUX_DATA_DIR = Join-Path $run "data"
New-Item -ItemType Directory -Force $env:PSMUX_DATA_DIR | Out-Null

$ns = "iac$PID"
$sess = "idle"

# thread_wakes.cs compiled once with the .NET Framework csc every Windows has.
# $null when it cannot be built: the wakes gate is then not judged.
function Get-ThreadWakesExe {
    if ($script:TwExe) { return $script:TwExe }
    $csc = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
    $src = Join-Path $PSScriptRoot 'thread_wakes.cs'
    if (-not (Test-Path $csc) -or -not (Test-Path $src)) { return $null }
    $exe = Join-Path $run 'thread_wakes.exe'
    & $csc /nologo /optimize /platform:x64 "/out:$exe" $src 2>&1 | Out-Null
    if (Test-Path $exe) { $script:TwExe = $exe }
    return $script:TwExe
}

# Context switches per second summed over every thread of ONE process, over
# $Sec seconds, from two NtQuerySystemInformation snapshots (thread_wakes.cs,
# no stacks, nothing suspended). r26: this used the Thread perf counters, whose
# instances ("psmux/0", "psmux/1", ...) are named by image and thread index,
# so the server's and the attached client's threads collide on one name and
# the pid pairing picks the wrong half: in one window the counters read 51.7
# wakes/s over 14 threads while the server's main thread alone woke 270 times
# a second. $null when the tool is not available.
function Measure-ServerWakes([int]$ProcId, [int]$Sec) {
    try {
        $exe = Get-ThreadWakesExe
        if (-not $exe) { return $null }
        $t = (& $exe $ProcId $Sec '-' 2>&1 | Where-Object { "$_" -match '^TOTAL wakes/s=([\d.]+)' } | Select-Object -First 1)
        if (-not $t -or "$t" -notmatch '^TOTAL wakes/s=([\d.]+)') { return $null }
        return [math]::Round([double]$Matches[1], 1)
    } catch { return $null }
}

# Per thread wakeups over $Sec seconds, busiest first, from thread_wakes.cs
# (compiled here with the .NET Framework csc every Windows has). Each row:
# tid, wakes/s, cpu ms, wait reason, and where it waits (the innermost frame,
# then the innermost psmux frame). Empty when csc or the tool fails: the
# summed wakes gate above does not depend on it.
function Measure-ThreadWakes([int]$ProcId, [int]$Sec, [int]$Top = 6) {
    $rows = @()
    try {
        $csc = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
        $src = Join-Path $PSScriptRoot 'thread_wakes.cs'
        if (-not (Test-Path $csc) -or -not (Test-Path $src)) { return $rows }
        $exe = Join-Path $run 'thread_wakes.exe'
        & $csc /nologo /optimize /platform:x64 "/out:$exe" $src 2>&1 | Out-Null
        if (-not (Test-Path $exe)) { return $rows }
        $lines = & $exe $ProcId $Sec (Split-Path $Binary) 2>&1
        $cur = $null
        foreach ($l in $lines) {
            $l = "$l"
            if ($l -match '^THREAD (\d+) wakes/s=([\d.]+) cpu_ms=([\d.]+) state=\S+ wait=(\S+)') {
                $cur = [ordered]@{ tid = [int]$Matches[1]; wakes_per_sec = [double]$Matches[2]; cpu_ms = [double]$Matches[3]; wait = $Matches[4]; frames = @() }
                $rows += $cur
            } elseif ($cur -and $l -match '^\s{4}(\S.*)$') { $cur.frames += $Matches[1] }
        }
    } catch { return @() }
    $out = @()
    foreach ($r in ($rows | Sort-Object { $_.wakes_per_sec } -Descending | Select-Object -First $Top)) {
        $inner = if ($r.frames.Count) { $r.frames[0] } else { '' }
        $own = @($r.frames | Where-Object { $_ -match '^(psmux|tmux|pmux)' }) | Select-Object -First 3
        $out += [ordered]@{ tid = $r.tid; wakes_per_sec = $r.wakes_per_sec; cpu_ms = $r.cpu_ms; wait = $r.wait
            where = ((@($inner) + $own) -join ' <- '); frames = @($r.frames | Select-Object -First 12) }
    }
    return $out
}

Write-Host "=== Idle server CPU with one client attached ===" -ForegroundColor Cyan
Add-PerfLoadSample "start" | Out-Null
$client = $null
$memory = $null; $threadTop = @()
$wakes = @(); $cpus = @(); $clientCpus = @()
try {
    $client = Start-PerfConsoleProcess -FilePath $Binary -ArgumentList @("-L", $ns, "new-session", "-s", $sess)
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $srv = 0
    while ($sw.ElapsedMilliseconds -lt 20000 -and $srv -le 0) { Start-Sleep -Milliseconds 200; $srv = Get-PerfServerPid -Ns $ns -Session $sess }
    if ($srv -le 0) { Write-Fail "the attached session's server never registered"; throw "no server" }
    $ready = $false
    while ($sw.ElapsedMilliseconds -lt 30000) {
        $cap = (& $Binary -L $ns capture-pane -p -t $sess 2>$null) -join "`n"
        if ($cap -match 'PS [A-Za-z]:\\|>\s*$') { $ready = $true; break }
        Start-Sleep -Milliseconds 200
    }
    if (-not $ready) { Write-Fail "the pane never reached a prompt"; throw "no prompt" }
    Start-Sleep -Seconds $SettleSec

    for ($i = 0; $i -lt $Windows; $i++) {
        $a = Get-PerfProcSample $srv "server"; $ca = Get-PerfProcSample $client.Id "client"
        $t = [Diagnostics.Stopwatch]::StartNew()
        $wk = Measure-ServerWakes $srv $WindowSec
        if ($null -eq $wk) { Start-Sleep -Seconds $WindowSec }
        $ms = $t.Elapsed.TotalMilliseconds
        $b = Get-PerfProcSample $srv "server"; $cb = Get-PerfProcSample $client.Id "client"
        if (-not $a -or -not $b) { Write-Fail "the server went away during window $($i + 1)"; break }
        $cpu = [math]::Round(($b.cpu_ms - $a.cpu_ms) * 100.0 / $ms, 2)
        $ccpu = if ($ca -and $cb) { [math]::Round(($cb.cpu_ms - $ca.cpu_ms) * 100.0 / $ms, 2) } else { $null }
        $cpus += $cpu; if ($null -ne $ccpu) { $clientCpus += $ccpu }
        if ($null -ne $wk) { $wakes += $wk }
        Write-Info ("window {0}: server {1}% of one core, {2} wakes/s; client {3}%" -f ($i + 1), $cpu, $(if ($null -ne $wk) { $wk } else { "n/a" }), $ccpu)
    }
    Add-PerfLoadSample "after windows" | Out-Null

    # Memory of the idle session: server and client private bytes, and the
    # whole tree under the server (panes' shells, conhost, warm spares).
    $memory = Get-PerfMemorySummary (Get-PerfResourceSnapshot ([ordered]@{ server = $srv; client = $client.Id }))
    $tree = Get-PerfTreeMemory $srv
    $memory["server_tree"] = [ordered]@{ processes = $tree.processes; private_mb = $tree.private_mb; ws_mb = $tree.ws_mb; by_name = $tree.by_name }
    Write-Info ("memory: server {0} MB private, client {1} MB private, server tree {2} MB private in {3} processes" -f `
        $memory.server.private_mb, $memory.client.private_mb, $tree.private_mb, $tree.processes)

    # Which thread wakes, and where it waits: one more window through
    # thread_wakes.cs (context switches per thread and the stack each one
    # waits in; symbol names when psmux.pdb sits next to the binary).
    $threadTop = Measure-ThreadWakes $srv $WindowSec
    foreach ($t in $threadTop) { Write-Info ("thread {0}: {1} wakes/s, {2} ms cpu, {3}, {4}" -f $t.tid, $t.wakes_per_sec, $t.cpu_ms, $t.wait, $t.where) }

    # The client still works after the quiet: the writer that now blocks must
    # still wake for a frame. A key typed into the pane shows up.
    $mark = "iac$(Get-Random -Maximum 99999)"
    & $Binary -L $ns send-keys -t $sess -l "echo $mark" 2>&1 | Out-Null
    $seen = $false; $sw2 = [Diagnostics.Stopwatch]::StartNew()
    while ($sw2.ElapsedMilliseconds -lt 5000) {
        if (((& $Binary -L $ns capture-pane -p -t $sess 2>$null) -join "`n") -match $mark) { $seen = $true; break }
        Start-Sleep -Milliseconds 50
    }
    if ($seen) { Write-Pass "after the idle windows the pane still takes input" } else { Write-Fail "after the idle windows typed text never showed in the pane" }
    if ($client.HasExited) { Write-Fail "the attached client exited during the run (exit $($client.ExitCode))" } else { Write-Pass "the attached client stayed attached through the idle windows" }
    Add-PerfPsmuxUsage -Binary $Binary -NsPattern ([regex]::Escape($ns))
} catch {
    if ("$_" -notin @("no server", "no prompt")) { Write-Fail "run failed: $_" }
} finally {
    & $Binary -L $ns kill-server 2>&1 | Out-Null
    if ($client -and -not $client.HasExited) { Stop-Process -Id $client.Id -Force -EA SilentlyContinue }
}

$quiet = Test-PerfMachineQuiet $QuietLoadPct
$wk = Get-PerfStats $wakes 1
$cp = Get-PerfStats $cpus 2
$ccp = Get-PerfStats $clientCpus 2
if ($cpus.Count -gt 0) {
    if ($wakes.Count -gt 0) {
        if ($wk.p50 -le $MaxWakesPerSec) { Write-Pass "idle server wakes p50 $($wk.p50)/s within $MaxWakesPerSec/s" }
        else { Write-Fail "idle server wakes p50 $($wk.p50)/s exceeds $MaxWakesPerSec/s: a connection thread is polling" }
    } else { Write-Info "thread_wakes.exe unavailable here (no csc?); wakes not judged" }
    if ($cp.p50 -le $MaxCpuPct) { Write-Info "idle server cpu p50 $($cp.p50)% of one core (warn above $MaxCpuPct%)" }
    else { Write-Warn "idle server cpu p50 $($cp.p50)% of one core is above $MaxCpuPct% (recorded, not judged)" }
} elseif ($script:TestsFailed -eq 0) {
    Write-Fail "no window was measured"
}

$json = Write-PerfMetrics -Suite "test_idle_attached_server_cpu" -Binary $Binary -FileStem "idle-attached-cpu" -Data ([ordered]@{
    settle_s = $SettleSec; window_s = $WindowSec; windows = $Windows
    max_wakes_per_sec = $MaxWakesPerSec; max_cpu_pct = $MaxCpuPct
    machine_was_quiet = $quiet
    server_wakes_per_sec = $wk
    server_cpu_pct_one_core = $cp
    client_cpu_pct_one_core = $ccp
    memory = $memory
    threads_by_wakes = $threadTop
    samples = [ordered]@{ wakes = $wakes; server_cpu = $cpus; client_cpu = $clientCpus }
    passed = $script:TestsPassed; failed = $script:TestsFailed
})
if ($json) { Write-Info "metrics: $json" }

$env:PSMUX_DATA_DIR = $savedDataDir
Remove-Item -Recurse -Force $run -EA SilentlyContinue
Write-Host ""
Write-Host "Tests passed: $($script:TestsPassed), failed: $($script:TestsFailed)"
exit $script:TestsFailed
