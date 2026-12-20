# test_perf_server_modes.ps1
#
# The same creation, typing and memory numbers in BOTH server modes, every perf
# run: the default (one server per session) and PSMUX_SERVER_MODE=shared (one
# server per namespace, #798). Before r28 the shared mode was only ever timed
# by hand (perf_issue798_*.ps1, CLI return times, not in any group) and the
# shared sweep runs with -SkipPerf, so a shared mode slowdown could land
# without any number moving.
#
# Per round, the two modes run back to back in alternating order (default
# first on odd rounds), each in a fresh -L namespace with a private
# PSMUX_DATA_DIR and config:
#   first session    new-session -d from the CLI until its pane shows a prompt
#                    (the server start included)
#   later session    new-session -d into the running namespace, to its prompt,
#                    then kill-session (SessionCount per round)
#   new-window, split-window -h, split-window -v, new-pane (floating):
#                    Count each, sent over the session's own TCP listener,
#                    timed until the NEW pane shows a prompt; the pane or
#                    window is killed again after each sample
#   echo             EchoCount keystrokes: send-keys -l of a unique marker,
#                    timed until capture-pane shows it (input to screen, with
#                    one capture round trip of granularity); "echo (auth wait)"
#                    is the same with a client that waits for OK after AUTH
#   memory           with two sessions alive (A with 2 windows and 3 panes, B):
#                    psmux processes and the whole process tree under them,
#                    private bytes and working set
#   idle cpu         every psmux process of the namespace over IdleSeconds
#
# Gates (each mode on its own): creation p50 within CreationP50LimitMs (cold
# budgets for new-pane and for shared mode, which the warm pool does not serve
# yet, see the param block), later session p50 within SessionP50LimitMs, echo
# p50 within EchoP50LimitMs (the pipelined echo; "echo (auth wait)" is only
# recorded). The modes are not gated against each other; the JSON and the
# table carry both.
#
# Isolation: unique namespace per mode and round, private PSMUX_DATA_DIR (no
# private config: it would disable the warm claim, see below), cleanup only by `-L <ns> kill-server`. Nothing is stopped by name.
# Metrics: %USERPROFILE%\.psmux-test-data\metrics\server-modes-*.json.

param(
    [string]$Binary = "",
    [int]$Rounds = 3,
    [int]$Count = 6,
    [int]$SessionCount = 3,
    [int]$EchoCount = 20,
    [int]$SettleMs = 3000,
    [int]$IdleSeconds = 5,
    [int]$PollMs = 5,
    [int]$CreationP50LimitMs = 200,
    # Budgets for what the warm pool does not serve yet (r28 VM, 4 vCPU, p50):
    # a floating pane (new-pane) in either mode is a cold shell start, 765 to
    # 792 ms; shared mode has no spare pool at all, so every creation is one,
    # 766 to 804 ms, and a later session there is 812 ms. Lower these to
    # CreationP50LimitMs / SessionP50LimitMs when the pool serves them.
    [int]$ColdCreationP50LimitMs = 2000,
    [int]$SharedSessionP50LimitMs = 2000,
    [int]$SessionP50LimitMs = 400,
    [int]$EchoP50LimitMs = 60,
    [string]$MetricsDir = ""
)

$ErrorActionPreference = "Continue"
. "$PSScriptRoot\perf_metrics_common.ps1"
$script:TestsPassed = 0
$script:TestsFailed = 0
function Write-Pass { param($m) Write-Host "[PASS] $m" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail { param($m) Write-Host "[FAIL] $m" -ForegroundColor Red; $script:TestsFailed++ }
function Write-Info { param($m) Write-Host "[INFO] $m" -ForegroundColor Cyan }
function Write-Perf { param($m) Write-Host "[PERF] $m" -ForegroundColor Magenta }

if (-not $Binary -and $env:PSMUX_EXE) { $Binary = $env:PSMUX_EXE }
if (-not $Binary -and $env:PSMUX_TEST_BIN) { $Binary = $env:PSMUX_TEST_BIN }
if (-not $Binary -and $env:PSMUX_TEST_BINARY) { $Binary = $env:PSMUX_TEST_BINARY }
if (-not $Binary) {
    $c = Join-Path $PSScriptRoot "..\target\release\psmux.exe"
    if (Test-Path $c) { $Binary = $c }
}
if (-not $Binary) { $cmd = Get-Command psmux -ErrorAction SilentlyContinue; if ($cmd) { $Binary = $cmd.Source } }
if (-not $Binary -or -not (Test-Path $Binary)) { Write-Fail "no psmux binary found"; Write-Host "`nTests passed: 0, failed: 1"; exit 1 }
$Binary = (Resolve-Path $Binary).Path
Write-Info "Using: $Binary"

# Routing variables would send every command to the session hosting this shell.
foreach ($v in 'PSMUX_SESSION_NAME', 'PSMUX_SESSION', 'PSMUX_TARGET_SESSION', 'TMUX', 'TMUX_PANE') { Remove-Item "Env:$v" -ErrorAction SilentlyContinue }
$modeBefore = $env:PSMUX_SERVER_MODE
$dataBefore = $env:PSMUX_DATA_DIR
# No isolated_config.ps1 here on purpose: a client run with -f or
# PSMUX_CONFIG_FILE never claims a warm standby (tests\README.md), so it would
# time the cold path in default mode. run_all_tests.ps1 removes ~/.psmux.conf
# and ~/.psmuxrc before every suite, as for the creation gate.
$MetricsDir = Get-PerfMetricsDir $MetricsDir
$PromptRe = 'PS [A-Z]:\\'
$Root = Join-Path ([IO.Path]::GetTempPath()) ("psmux_srvmodes_" + $PID + "_" + [guid]::NewGuid().ToString('N').Substring(0, 6))
New-Item -ItemType Directory -Force $Root | Out-Null
$script:Namespaces = New-Object System.Collections.Generic.List[object]
$script:StandbyMissing = 0

# ── one authenticated round trip to a session's listener ─────────────────
# AUTH, TARGET and the command go out in ONE write, as the psmux CLI sends
# them. With -WaitOk the client waits for "OK" before sending the rest, as many
# older suites and scripts do. Until #798 step 2b the shared server held a
# connection that showed AUTH alone for 30 ms before it answered, taking it for
# an attach; it now answers OK at once and routes by the next line. The echo
# cell is still timed both ways to keep any such cost visible.
function Invoke-Psmux {
    param($Inf, [string]$Cmd, [string]$Target, [switch]$WaitOk)
    $tcp = New-Object System.Net.Sockets.TcpClient
    $tcp.NoDelay = $true
    try {
        $tcp.Connect("127.0.0.1", $Inf.Port)
        $st = $tcp.GetStream(); $st.ReadTimeout = 20000
        $wr = New-Object System.IO.StreamWriter($st); $wr.AutoFlush = $false
        $rd = New-Object System.IO.StreamReader($st)
        $wr.WriteLine("AUTH $($Inf.Key)")
        if ($WaitOk) {
            $wr.Flush()
            if ($rd.ReadLine() -ne "OK") { return @{ ok = $false; lines = @() } }
        }
        $wr.WriteLine("TARGET $Target")
        $wr.WriteLine($Cmd)
        $wr.Flush()
        if (-not $WaitOk -and $rd.ReadLine() -ne "OK") { return @{ ok = $false; lines = @() } }
        $acc = New-Object System.Collections.Generic.List[string]
        while ($true) { $l = $rd.ReadLine(); if ($null -eq $l -or $l -eq "") { break }; $acc.Add($l) }
        return @{ ok = $true; lines = $acc.ToArray() }
    } catch { return @{ ok = $false; lines = @() } } finally { $tcp.Close() }
}
function Get-Text { param($r) if ($null -eq $r -or -not $r.ok) { return "" } return ($r.lines -join "`n") }

function Wait-Registered {
    param([string]$Ns, [string]$Dir, [string]$Session, [int]$TimeoutMs = 20000)
    $pf = Join-Path $Dir "$($Ns)__$Session.port"; $kf = Join-Path $Dir "$($Ns)__$Session.key"
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt $TimeoutMs) {
        if ((Test-Path $pf) -and (Test-Path $kf)) {
            try {
                $p = [int](Get-Content $pf -Raw).Trim(); $k = (Get-Content $kf -Raw).Trim()
                if ($p -gt 0 -and $k.Length -gt 0) { return @{ Port = $p; Key = $k; Session = $Session } }
            } catch { }
        }
        Start-Sleep -Milliseconds 5
    }
    return $null
}

function Wait-Prompt {
    param($Inf, [string]$Target, [System.Diagnostics.Stopwatch]$Sw, [int]$TimeoutMs = 25000)
    while ($Sw.ElapsedMilliseconds -lt $TimeoutMs) {
        if ((Get-Text (Invoke-Psmux $Inf "capture-pane -p -t $Target" $Inf.Session)) -match $PromptRe) { return $Sw.Elapsed.TotalMilliseconds }
        Start-Sleep -Milliseconds $PollMs
    }
    return -1
}

function Get-ActivePane { param($Inf) (Get-Text (Invoke-Psmux $Inf "display-message -p '#{pane_id}'" $Inf.Session)).Trim().Trim("'") }

# One creation over TCP, timed until the NEW active pane shows a prompt.
function Measure-Creation {
    param($Inf, [string]$Cmd)
    $old = Get-ActivePane $Inf
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $r = Invoke-Psmux $Inf $Cmd $Inf.Session
    if (-not $r.ok -or (($r.lines -join ' ') -match 'too small|no space|error|unknown command')) { Write-Info "  $Cmd refused: $($r.lines -join ' ')"; return -1 }
    while ($sw.ElapsedMilliseconds -lt 25000) {
        $id = Get-ActivePane $Inf
        if ($id -and $id -ne $old) {
            if ((Get-Text (Invoke-Psmux $Inf "capture-pane -p -t $id" $Inf.Session)) -match $PromptRe) { return $sw.Elapsed.TotalMilliseconds }
        }
        Start-Sleep -Milliseconds $PollMs
    }
    return -1
}

# The process tree under every psmux process of the namespace: psmux servers,
# standbys and their shells and conhosts.
function Get-TreeUsage {
    param([string]$Ns)
    $all = @(Get-CimInstance Win32_Process -ErrorAction SilentlyContinue)
    $roots = @(Get-PerfNamespacePids -Binary $Binary -Ns $Ns)
    $byParent = @{}
    foreach ($p in $all) { $k = [int]$p.ParentProcessId; if (-not $byParent.ContainsKey($k)) { $byParent[$k] = New-Object System.Collections.Generic.List[int] }; $byParent[$k].Add([int]$p.ProcessId) }
    $seen = @{}; $queue = New-Object System.Collections.Generic.Queue[int]
    foreach ($r in $roots) { $queue.Enqueue($r) }
    while ($queue.Count -gt 0) {
        $x = $queue.Dequeue(); if ($seen.ContainsKey($x)) { continue }; $seen[$x] = $true
        if ($byParent.ContainsKey($x)) { foreach ($c in $byParent[$x]) { $queue.Enqueue($c) } }
    }
    $psPriv = 0.0; $psWs = 0.0; $trPriv = 0.0; $trWs = 0.0; $n = 0
    foreach ($procId in @($seen.Keys)) {
        $gp = Get-Process -Id $procId -ErrorAction SilentlyContinue
        if (-not $gp) { continue }
        $n++
        $trPriv += $gp.PrivateMemorySize64; $trWs += $gp.WorkingSet64
        if ($roots -contains $procId) { $psPriv += $gp.PrivateMemorySize64; $psWs += $gp.WorkingSet64 }
    }
    return [ordered]@{
        psmux_processes = $roots.Count
        psmux_private_mb = [math]::Round($psPriv / 1MB, 1)
        psmux_ws_mb = [math]::Round($psWs / 1MB, 1)
        tree_processes = $n
        tree_private_mb = [math]::Round($trPriv / 1MB, 1)
        tree_ws_mb = [math]::Round($trWs / 1MB, 1)
    }
}

function Measure-IdleCpu {
    param([string]$Ns, [int]$Seconds)
    $pids = @(Get-PerfNamespacePids -Binary $Binary -Ns $Ns)
    $a = 0.0; foreach ($p in $pids) { $g = Get-Process -Id $p -EA SilentlyContinue; if ($g) { $a += $g.TotalProcessorTime.TotalMilliseconds } }
    $sw = [Diagnostics.Stopwatch]::StartNew(); Start-Sleep -Seconds $Seconds; $sw.Stop()
    $b = 0.0; foreach ($p in $pids) { $g = Get-Process -Id $p -EA SilentlyContinue; if ($g) { $b += $g.TotalProcessorTime.TotalMilliseconds } }
    return [math]::Round([math]::Max(0, $b - $a) / $sw.Elapsed.TotalMilliseconds * 100.0, 2)
}

$kinds = [ordered]@{
    "new-window"      = @{ cmd = "new-window";      kill = "kill-window" }
    "split-window -h" = @{ cmd = "split-window -h"; kill = "kill-pane" }
    "split-window -v" = @{ cmd = "split-window -v"; kill = "kill-pane" }
    "new-pane"        = @{ cmd = "new-pane";        kill = "kill-pane" }
}
$samples = [ordered]@{}
$memory = [ordered]@{}
$idle = [ordered]@{}
foreach ($m in 'default', 'shared') {
    $samples[$m] = [ordered]@{ "first session" = @(); "later session" = @(); "echo" = @(); "echo (auth wait)" = @() }
    foreach ($k in $kinds.Keys) { $samples[$m][$k] = @() }
    $memory[$m] = @(); $idle[$m] = @()
}

function Invoke-ModeRound {
    param([string]$Mode, [int]$Round)
    $ns = "srvm" + $PID + $Mode.Substring(0, 1) + $Round
    $dir = Join-Path $Root $ns
    New-Item -ItemType Directory -Force $dir | Out-Null
    $script:Namespaces.Add(@($ns, $dir))
    $env:PSMUX_DATA_DIR = $dir
    if ($Mode -eq 'shared') { $env:PSMUX_SERVER_MODE = 'shared' } else { Remove-Item Env:PSMUX_SERVER_MODE -ErrorAction SilentlyContinue }
    $S = $samples[$Mode]
    try {
        # first session: CLI to prompt, the server start included
        $sw = [Diagnostics.Stopwatch]::StartNew()
        & $Binary -L $ns new-session -d -s A 2>&1 | Out-Null
        $inf = Wait-Registered $ns $dir 'A'
        if (-not $inf) { Write-Fail "$Mode round ${Round}: session A never registered"; return }
        $t = Wait-Prompt $inf 'A:' $sw
        if ($t -lt 0) { Write-Fail "$Mode round ${Round}: session A never showed a prompt"; return }
        $S["first session"] += [math]::Round($t, 1)
        Start-Sleep -Milliseconds $SettleMs

        # later sessions, each killed again; the pause lets a standby refill
        # A default mode session spawns its namespace's warm standby about
        # 1.7 s after it starts; a later new-session claims it. Wait for it, as
        # the creation gate's warm row does, so the sample is the claim a
        # user's second session meets. Shared mode has no standby.
        $standbyPort = Join-Path $dir "$($ns)____warm__.port"
        for ($i = 1; $i -le $SessionCount; $i++) {
            $name = "L$i"
            if ($Mode -eq 'default') {
                $ws = [Diagnostics.Stopwatch]::StartNew()
                while (-not (Test-Path $standbyPort) -and $ws.ElapsedMilliseconds -lt 10000) { Start-Sleep -Milliseconds 50 }
                if (Test-Path $standbyPort) { Start-Sleep -Milliseconds 1500 } else { $script:StandbyMissing++ }
            }
            $sw = [Diagnostics.Stopwatch]::StartNew()
            & $Binary -L $ns new-session -d -s $name 2>&1 | Out-Null
            $li = Wait-Registered $ns $dir $name
            $t = if ($li) { Wait-Prompt $li "${name}:" $sw } else { -1 }
            if ($t -ge 0) { $S["later session"] += [math]::Round($t, 1) } else { Write-Info "  $Mode later session $i produced no prompt" }
            & $Binary -L $ns kill-session -t $name 2>&1 | Out-Null
            Start-Sleep -Milliseconds 1500
        }

        foreach ($k in $kinds.Keys) {
            for ($i = 0; $i -lt $Count; $i++) {
                $t = Measure-Creation $inf $kinds[$k].cmd
                if ($t -ge 0) { $S[$k] += [math]::Round($t, 1) } else { Write-Info "  $Mode $k sample $($i + 1) produced no pane" }
                Invoke-Psmux $inf $kinds[$k].kill $inf.Session | Out-Null
                Start-Sleep -Milliseconds 400
            }
        }

        # echo: a unique marker typed into A's first pane, to the screen
        $pane = (Get-Text (Invoke-Psmux $inf "display-message -p -t A:0.0 '#{pane_id}'" 'A')).Trim().Trim("'")
        # The two variants alternate sample by sample (order flipping each
        # time), so background work such as the pool refilling after the
        # creations above lands on both alike.
        Start-Sleep -Milliseconds $SettleMs
        for ($i = 0; $i -lt $EchoCount; $i++) {
            if ($i % 4 -eq 0) { Invoke-Psmux $inf "send-keys -t $pane Escape" 'A' | Out-Null; Start-Sleep -Milliseconds 300 }
            $cells = if ($i % 2) { @('echo (auth wait)', 'echo') } else { @('echo', 'echo (auth wait)') }
            foreach ($cell in $cells) {
                $wait = ($cell -ne 'echo')
                $mark = "q{0}{1}{2}x{3}" -f $Round, $(if ($wait) { 'w' } else { 'p' }), ([char](97 + ($i % 26))), $i
                $sw = [Diagnostics.Stopwatch]::StartNew()
                Invoke-Psmux $inf "send-keys -t $pane -l $mark" 'A' -WaitOk:$wait | Out-Null
                $t = -1
                while ($sw.ElapsedMilliseconds -lt 5000) {
                    if ((Get-Text (Invoke-Psmux $inf "capture-pane -p -t $pane" 'A' -WaitOk:$wait)).Contains($mark)) { $t = $sw.Elapsed.TotalMilliseconds; break }
                }
                if ($t -ge 0) { $S[$cell] += [math]::Round($t, 2) } else { Write-Info "  $Mode $cell $i never reached the screen" }
                Start-Sleep -Milliseconds 60
            }
        }
        Invoke-Psmux $inf "send-keys -t $pane Escape" 'A' | Out-Null

        # memory with a fixed shape: A = 2 windows, 3 panes; B = 1 pane
        Invoke-Psmux $inf "new-window" 'A' | Out-Null
        Invoke-Psmux $inf "split-window -h" 'A' | Out-Null
        & $Binary -L $ns new-session -d -s B 2>&1 | Out-Null
        Start-Sleep -Milliseconds $SettleMs
        Add-PerfPsmuxUsage -Binary $Binary -NsPattern ([regex]::Escape($ns))
        $mem = Get-TreeUsage $ns
        $memory[$Mode] += $mem
        $cpu = Measure-IdleCpu $ns $IdleSeconds
        $idle[$Mode] += $cpu
        Write-Perf ("{0,-8} round {1}: psmux {2} procs {3} MB private; tree {4} procs {5} MB private {6} MB ws; idle cpu {7}% of a core" -f `
            $Mode, $Round, $mem.psmux_processes, $mem.psmux_private_mb, $mem.tree_processes, $mem.tree_private_mb, $mem.tree_ws_mb, $cpu)
    } finally {
        & $Binary -L $ns kill-server 2>&1 | Out-Null
        Start-Sleep -Milliseconds 500
        Remove-Item Env:PSMUX_SERVER_MODE -ErrorAction SilentlyContinue
    }
}

Write-Host ""
Write-Host ("=" * 76)
Write-Host " Server modes: default vs PSMUX_SERVER_MODE=shared, $Rounds rounds, order alternating"
Write-Host ("=" * 76)
Add-PerfLoadSample "start" | Out-Null
try {
    for ($r = 1; $r -le $Rounds; $r++) {
        $order = if ($r % 2) { @('default', 'shared') } else { @('shared', 'default') }
        foreach ($m in $order) { Write-Info "round $r, $m"; Invoke-ModeRound $m $r }
        Add-PerfLoadSample "after round $r" | Out-Null
    }
} finally {
    foreach ($pair in $script:Namespaces) { $env:PSMUX_DATA_DIR = $pair[1]; & $Binary -L $pair[0] kill-server 2>&1 | Out-Null }
    if ($null -ne $modeBefore) { $env:PSMUX_SERVER_MODE = $modeBefore } else { Remove-Item Env:PSMUX_SERVER_MODE -ErrorAction SilentlyContinue }
    if ($null -ne $dataBefore) { $env:PSMUX_DATA_DIR = $dataBefore } else { Remove-Item Env:PSMUX_DATA_DIR -ErrorAction SilentlyContinue }
    Start-Sleep -Milliseconds 500
    Remove-Item -Recurse -Force $Root -ErrorAction SilentlyContinue
}

# ── table and gates ──────────────────────────────────────────────────────
$stats = [ordered]@{}
foreach ($m in 'default', 'shared') {
    $stats[$m] = [ordered]@{}
    foreach ($k in @($samples[$m].Keys)) { $stats[$m][$k] = Get-PerfStats $samples[$m][$k] 1 }
    $stats[$m]["idle_cpu_pct_one_core"] = Get-PerfStats $idle[$m] 2
    foreach ($f in 'psmux_processes', 'psmux_private_mb', 'tree_processes', 'tree_private_mb', 'tree_ws_mb') {
        $stats[$m]["memory_$f"] = Get-PerfStats @($memory[$m] | ForEach-Object { $_[$f] }) 1
    }
}
Write-Host ""
Write-Host ("{0,-28} {1,22} {2,22}" -f "metric (p50 / p90, n)", "default", "shared")
foreach ($k in @($stats['default'].Keys)) {
    $a = $stats['default'][$k]; $b = $stats['shared'][$k]
    Write-Host ("{0,-28} {1,22} {2,22}" -f $k, ("{0} / {1} n{2}" -f $a.p50, $a.p90, $a.n), ("{0} / {1} n{2}" -f $b.p50, $b.p90, $b.n))
}
Write-Host ""

foreach ($m in 'default', 'shared') {
    foreach ($k in $kinds.Keys) {
        $st = $stats[$m][$k]
        if ($st.n -lt [math]::Ceiling($Rounds * $Count / 2)) { Write-Fail "$m $k only $($st.n) of $($Rounds * $Count) creations produced a pane"; continue }
        $lim = if ($m -eq 'shared' -or $k -eq 'new-pane') { $ColdCreationP50LimitMs } else { $CreationP50LimitMs }
        if ($st.p50 -le $lim) { Write-Pass "$m $k p50 $($st.p50) ms within $lim ms" }
        else { Write-Fail "$m $k p50 $($st.p50) ms exceeds $lim ms  [$($samples[$m][$k] -join ', ')]" }
    }
    $st = $stats[$m]["later session"]
    if ($st.n -eq 0) { Write-Fail "$m later session: no sample" }
    else {
        $lim = if ($m -eq 'shared') { $SharedSessionP50LimitMs } else { $SessionP50LimitMs }
        if ($st.p50 -le $lim) { Write-Pass "$m later session p50 $($st.p50) ms within $lim ms" }
        else { Write-Fail "$m later session p50 $($st.p50) ms exceeds $lim ms  [$($samples[$m]['later session'] -join ', ')]" }
    }
    $st = $stats[$m]["echo"]
    if ($st.n -lt [math]::Ceiling($Rounds * $EchoCount / 2)) { Write-Fail "$m echo: only $($st.n) samples" }
    elseif ($st.p50 -le $EchoP50LimitMs) { Write-Pass "$m echo p50 $($st.p50) ms within $EchoP50LimitMs ms" }
    else { Write-Fail "$m echo p50 $($st.p50) ms exceeds $EchoP50LimitMs ms" }
}

$outFile = Write-PerfMetrics -Suite "test_perf_server_modes" -Binary $Binary -FileStem "server-modes" -MetricsDir $MetricsDir -Data ([ordered]@{
    warm_standby_missing = $script:StandbyMissing
    rounds = $Rounds; count = $Count; session_count = $SessionCount; echo_count = $EchoCount; settle_ms = $SettleMs
    limits_ms = [ordered]@{ creation_p50 = $CreationP50LimitMs; cold_creation_p50 = $ColdCreationP50LimitMs; later_session_p50 = $SessionP50LimitMs; shared_later_session_p50 = $SharedSessionP50LimitMs; echo_p50 = $EchoP50LimitMs }
    stats = $stats
    samples_ms = $samples
    memory = $memory
    idle_cpu_pct_one_core = $idle
    passed = $script:TestsPassed
    failed = $script:TestsFailed
})
if ($outFile) { Write-Info "metrics written to $outFile" }
Write-Host ""
Write-Host ("Tests passed: {0}, failed: {1}" -f $script:TestsPassed, $script:TestsFailed) -ForegroundColor $(if ($script:TestsFailed -eq 0) { "Green" } else { "Red" })
if ($script:TestsFailed -gt 0) { exit 1 }
exit 0
