# test_perf_memory_scaling.ps1: what one more session, window and pane costs
# in memory, and what an idle detached server with many panes costs in CPU.
#
# WHY THIS TEST EXISTS
#   r27-bench audit: the perf group recorded the memory of ONE session (server
#   and client at a prompt, whole tree after a burst of splits), but nothing
#   said what each extra window or pane adds, so a per pane leak or a fat
#   per window structure only showed as "the tree got bigger". The owner asked
#   for memory, CPU and timings per session, window and pane as data.
#
# WHAT IT MEASURES (default shell, warm pool on, every step settled first)
#   base      one detached session at its prompt
#   windows   +$Windows new-window -d: server private/ws delta per window,
#             whole tree delta per window (the pane's shell is in the tree)
#   panes     +$Panes split-window -d in one window: the same per pane
#   sessions  +$Sessions new-session -d: each is a server process of its own,
#             so the cost per session is that server's private/ws and its tree
#   idle      the first server, now holding 1 + $Windows windows and
#             $Panes more panes, detached: CPU % of one core and wakes/s
#             (tests\thread_wakes.cs) over $IdleSec seconds
#
# GATES
#   server private MB per window   <= $MaxServerMbPerWindow
#   server private MB per pane     <= $MaxServerMbPerPane
#   server private MB per session  <= $MaxServerMbPerSession (a whole server)
#   idle detached server wakes/s   <= $MaxIdleWakes
#   Shell memory (pwsh is 60 to 90 MB a pane) is recorded, not judged: it is
#   the shell's, not psmux's.
#
# Isolation: private PSMUX_DATA_DIR, its own -L namespace, kill-server -L
# only. Writes memory-scaling-*.json to the metrics dir.
param(
    [string]$Binary = "",
    [int]$Windows = 4,
    [int]$Panes = 4,
    [int]$Sessions = 3,
    [int]$SettleSec = 4,
    [int]$IdleSec = 10,
    [double]$MaxServerMbPerWindow = 8,
    [double]$MaxServerMbPerPane = 8,
    [double]$MaxServerMbPerSession = 30,
    # Master 608fb622 in a psmux-s VM: 128 wakes/s with 5 windows and 9 panes,
    # 1.1 MB server private per window, 0.3 per pane, 3.4 per session (r27).
    [double]$MaxIdleWakes = 200
)
$ErrorActionPreference = "Continue"
. "$PSScriptRoot\perf_metrics_common.ps1"
$script:TestsPassed = 0; $script:TestsFailed = 0
function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:TestsFailed++ }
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

foreach ($v in 'PSMUX_SESSION','PSMUX_SESSION_NAME','PSMUX_TARGET_SESSION','TMUX','TMUX_PANE') {
    Remove-Item "Env:\$v" -EA SilentlyContinue
}
$run = Join-Path ([IO.Path]::GetTempPath()) "psmux_mscale_$PID"
Remove-Item -Recurse -Force $run -EA SilentlyContinue
New-Item -ItemType Directory -Force $run | Out-Null
$savedDataDir = $env:PSMUX_DATA_DIR
$env:PSMUX_DATA_DIR = Join-Path $run "data"
New-Item -ItemType Directory -Force $env:PSMUX_DATA_DIR | Out-Null
$ns = "msc$PID"

function Wait-Prompt([string]$Target, [int]$Ms = 30000) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt $Ms) {
        $cap = (& $Binary -L $ns capture-pane -p -t $Target 2>$null) -join "`n"
        if ($cap -match 'PS [A-Za-z]:\\|>\s*$') { return $true }
        Start-Sleep -Milliseconds 200
    }
    return $false
}

# Server private/ws and the tree under it, after a settle.
function Get-Sample([int]$Srv) {
    Start-Sleep -Seconds $SettleSec
    $p = Get-PerfProcSample $Srv "server"
    $t = Get-PerfTreeMemory $Srv
    return [ordered]@{
        server_private_mb = $p.private_mb; server_ws_mb = $p.ws_mb; server_handles = $p.handles; server_threads = $p.threads
        tree_private_mb = [math]::Round($t.private_mb, 1); tree_ws_mb = [math]::Round($t.ws_mb, 1); tree_processes = $t.processes
    }
}

function Get-Delta($A, $B, [int]$N) {
    $o = [ordered]@{ n = $N }
    foreach ($k in 'server_private_mb', 'server_ws_mb', 'server_handles', 'tree_private_mb', 'tree_ws_mb', 'tree_processes') {
        if ($null -ne $A[$k] -and $null -ne $B[$k]) { $o["${k}_each"] = [math]::Round(([double]$B[$k] - [double]$A[$k]) / $N, 2) }
    }
    return $o
}

$csc = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
$twExe = $null
if (Test-Path $csc) {
    $twExe = Join-Path $run 'thread_wakes.exe'
    & $csc /nologo /optimize /platform:x64 "/out:$twExe" (Join-Path $PSScriptRoot 'thread_wakes.cs') 2>&1 | Out-Null
    if (-not (Test-Path $twExe)) { $twExe = $null }
}

Write-Host "=== Memory per session, window and pane; idle detached server ===" -ForegroundColor Cyan
Add-PerfLoadSample "start" | Out-Null
$steps = [ordered]@{}; $per = [ordered]@{}; $idle = $null; $sessionServers = @()
try {
    & $Binary -L $ns new-session -d -s base 2>&1 | Out-Null
    $srv = 0; $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt 20000 -and $srv -le 0) { Start-Sleep -Milliseconds 200; $srv = Get-PerfServerPid -Ns $ns -Session base }
    if ($srv -le 0) { Write-Fail "the base session's server never registered"; throw "no server" }
    if (-not (Wait-Prompt "base")) { Write-Fail "the base pane never reached a prompt"; throw "no prompt" }
    $steps.base = Get-Sample $srv
    Write-Info ("base: server {0} MB private, tree {1} MB private in {2} processes" -f $steps.base.server_private_mb, $steps.base.tree_private_mb, $steps.base.tree_processes)

    for ($i = 1; $i -le $Windows; $i++) {
        & $Binary -L $ns new-window -d -t base 2>&1 | Out-Null
        Wait-Prompt "base:$i" | Out-Null
    }
    $steps.windows = Get-Sample $srv
    $per.window = Get-Delta $steps.base $steps.windows $Windows

    for ($i = 1; $i -le $Panes; $i++) {
        & $Binary -L $ns split-window -d -t "base:0" 2>&1 | Out-Null
        & $Binary -L $ns select-layout -t "base:0" tiled 2>&1 | Out-Null
    }
    Wait-Prompt "base:0.$Panes" | Out-Null
    $steps.panes = Get-Sample $srv
    $per.pane = Get-Delta $steps.windows $steps.panes $Panes

    $sessTotal = [ordered]@{ server_private_mb = 0.0; server_ws_mb = 0.0; tree_private_mb = 0.0; tree_ws_mb = 0.0; tree_processes = 0 }
    $sessOk = 0
    for ($i = 1; $i -le $Sessions; $i++) {
        $name = "s$i"
        & $Binary -L $ns new-session -d -s $name 2>&1 | Out-Null
        $sp = 0; $sw = [Diagnostics.Stopwatch]::StartNew()
        while ($sw.ElapsedMilliseconds -lt 20000 -and $sp -le 0) { Start-Sleep -Milliseconds 200; $sp = Get-PerfServerPid -Ns $ns -Session $name }
        if ($sp -le 0) { Write-Fail "session $name never registered a server"; continue }
        Wait-Prompt $name | Out-Null
        $sessionServers += $sp
    }
    Start-Sleep -Seconds $SettleSec
    foreach ($sp in $sessionServers) {
        $p = Get-PerfProcSample $sp "server"; $t = Get-PerfTreeMemory $sp
        if (-not $p) { continue }
        $sessOk++
        $sessTotal.server_private_mb += $p.private_mb; $sessTotal.server_ws_mb += $p.ws_mb
        $sessTotal.tree_private_mb += $t.private_mb; $sessTotal.tree_ws_mb += $t.ws_mb; $sessTotal.tree_processes += $t.processes
    }
    if ($sessOk -gt 0) {
        $per.session = [ordered]@{ n = $sessOk }
        foreach ($k in @($sessTotal.Keys)) { $per.session["${k}_each"] = [math]::Round([double]$sessTotal[$k] / $sessOk, 2) }
    }

    # The first server, detached and idle, holding everything made above.
    Start-Sleep -Seconds $SettleSec
    $a = Get-PerfProcSample $srv "server"
    $t0 = [Diagnostics.Stopwatch]::StartNew()
    $wk = $null
    if ($twExe) {
        $line = & $twExe $srv $IdleSec '-' 2>&1 | Where-Object { "$_" -match '^TOTAL wakes/s=([\d.]+)' } | Select-Object -First 1
        if ("$line" -match '^TOTAL wakes/s=([\d.]+)') { $wk = [math]::Round([double]$Matches[1], 1) }
    } else { Start-Sleep -Seconds $IdleSec }
    $ms = $t0.Elapsed.TotalMilliseconds
    $b = Get-PerfProcSample $srv "server"
    $idle = [ordered]@{
        windows = 1 + $Windows; panes = 1 + $Windows + $Panes; window_ms = [math]::Round($ms)
        server_cpu_pct_one_core = if ($a -and $b) { [math]::Round(($b.cpu_ms - $a.cpu_ms) * 100.0 / $ms, 2) } else { $null }
        server_wakes_per_sec = $wk
    }
    Write-Info ("idle detached server with {0} panes: {1}% of one core, {2} wakes/s" -f $idle.panes, $idle.server_cpu_pct_one_core, $(if ($null -ne $wk) { $wk } else { 'n/a' }))
    Add-PerfPsmuxUsage -Binary $Binary -NsPattern ([regex]::Escape($ns))
} catch {
    if ("$_" -notin @("no server", "no prompt")) { Write-Fail "run failed: $_" }
} finally {
    & $Binary -L $ns kill-server 2>&1 | Out-Null
}
Add-PerfLoadSample "end" | Out-Null

foreach ($kind in 'window', 'pane', 'session') {
    $d = $per[$kind]
    if (-not $d) { Write-Fail "no $kind measurement"; continue }
    Write-Info ("per {0}: server private {1} MB, server ws {2} MB, tree private {3} MB, tree processes {4}" -f $kind, $d.server_private_mb_each, $d.server_ws_mb_each, $d.tree_private_mb_each, $d.tree_processes_each)
    $lim = switch ($kind) { 'window' { $MaxServerMbPerWindow } 'pane' { $MaxServerMbPerPane } 'session' { $MaxServerMbPerSession } }
    if ([double]$d.server_private_mb_each -le $lim) { Write-Pass "server private per $kind $($d.server_private_mb_each) MB within $lim MB" }
    else { Write-Fail "server private per $kind $($d.server_private_mb_each) MB exceeds $lim MB" }
}
if ($idle -and $null -ne $idle.server_wakes_per_sec) {
    if ($idle.server_wakes_per_sec -le $MaxIdleWakes) { Write-Pass "idle detached server wakes $($idle.server_wakes_per_sec)/s within $MaxIdleWakes/s" }
    else { Write-Fail "idle detached server wakes $($idle.server_wakes_per_sec)/s exceeds $MaxIdleWakes/s" }
} elseif ($idle) { Write-Info "thread_wakes.exe unavailable; idle wakes not judged" }

$json = Write-PerfMetrics -Suite "test_perf_memory_scaling" -Binary $Binary -FileStem "memory-scaling" -Data ([ordered]@{
    windows = $Windows; panes = $Panes; sessions = $Sessions; settle_s = $SettleSec; idle_s = $IdleSec
    limits = [ordered]@{ server_mb_per_window = $MaxServerMbPerWindow; server_mb_per_pane = $MaxServerMbPerPane; server_mb_per_session = $MaxServerMbPerSession; idle_wakes = $MaxIdleWakes }
    steps = $steps; per = $per; idle_detached = $idle
    passed = $script:TestsPassed; failed = $script:TestsFailed
})
if ($json) { Write-Info "metrics: $json" }

$env:PSMUX_DATA_DIR = $savedDataDir
Remove-Item -Recurse -Force $run -EA SilentlyContinue
Write-Host ""
Write-Host "Tests passed: $($script:TestsPassed), failed: $($script:TestsFailed)"
exit $script:TestsFailed
