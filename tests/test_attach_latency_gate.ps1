# test_attach_latency_gate.ps1: attach to a session that is already running,
# timed to the moment its screen is VISIBLE in the console the user launched
# from, and detach timed until the client process is gone.
#
# WHY IT EXISTS
#   Every other perf gate starts something new: a server, a session, a window,
#   a pane. The most common thing a tmux user does after the first launch is
#   `attach`, to a session whose shell is already at its prompt, and no suite
#   in the run timed it. tests/probe_attach_latency.ps1 measured it once, by
#   asking the server when a client had REGISTERED, which is before the client
#   has drawn anything, and it was never part of the run and wrote no data.
#
# WHAT IT MEASURES
#   tests/launchprobe.cs starts the command in a NEW console and polls that
#   console's screen until a pwsh prompt ("PS X:\") is visible, both instants on
#   one QPC clock. The console is brand new, so the only way a prompt can appear
#   in it is the attached client drawing the pane. Cells, rounds interleaved so
#   machine drift lands on all of them:
#     bare    pwsh -NoLogo -NoProfile in a new console (a shell starting from
#             nothing, the baseline every other launch gate uses)
#     attach  psmux -L <ns> attach -t <session>, the session created detached
#             before the run with that same pwsh at its prompt
#   After each attach sample the client and the server are sampled (working
#   set, private bytes, CPU, handles), the client is asked to go with
#   `detach-client -s <session>`, and the time until the client process has
#   exited is the detach latency.
#
# GATES
#   attach p50 / bare p50 <= $AttachRatioMax, hard. Both arms open a new
#     console, and both stretch together when the machine is slow, so the
#     ratio holds where an absolute number does not: measured 0.21 to 0.24 in a
#     4 vCPU Hyper-V guest whether the bare arm read 480 or 643 ms. A regression
#     that puts a shell start or a timed wait on the attach path breaks it.
#   psmux's own share p50 <= $OwnMaxMs, hard. Every attach runs with
#     PSMUX_STARTUP_TRACE, so the client stamps `cli.entry` (first line of main)
#     on the same QPC clock the probe uses; visible minus cli.entry is the part
#     psmux owns (argv, session probe, console setup, connect, first frame,
#     draw). Measured 14 to 17 ms. The part before it is Windows creating the
#     process and its console, ~60 to 75 ms in that guest for a 128 KB Rust exe
#     with an empty main as much as for psmux, so it is reported, not judged.
#   attach p50 <= $AttachMaxMs, hard when the machine was quiet, a warning when
#     it was not.
#   attach p50 < bare p50, hard: attaching to a shell that is already running
#     must beat starting one.
#   detach p50 <= $DetachMaxMs, hard.
#   detach p50 minus a plain one shot command's p50 <= $DetachOverOneShotMaxMs,
#     hard. Both are the same CLI started the same way against the same
#     server, timed back to back each round (`has-session` is the one shot), so
#     the difference is what the detach itself costs the server. The server
#     used to sleep 50 ms on its event loop between queueing DETACH and closing
#     the client's stream: detach-client read 77 ms against 28 for has-session
#     in a 4 vCPU guest, and nothing else in the session moved for those 50 ms.
#   every attach sample leaves exactly one client on the session and it is gone
#     after the detach (a client left behind would make every later sample lie).
#
# Isolation: a private PSMUX_DATA_DIR and a per run -L namespace, cleaned with
# `kill-server -L` only. Every process it starts is closed by PID. Numbers go to
# %USERPROFILE%\.psmux-test-data\metrics\attach-latency-*.json.
param(
    [string]$Binary = "",
    [int]$Rounds = 10,
    [double]$AttachMaxMs = 150,
    [double]$AttachRatioMax = 0.40,
    [double]$OwnMaxMs = 40,
    [double]$DetachMaxMs = 300,
    [double]$DetachOverOneShotMaxMs = 20,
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
if (-not (Get-Command pwsh -EA SilentlyContinue)) { Write-Host "[SKIP] pwsh not installed"; exit 0 }
Write-Info "binary under test: $Binary"

foreach ($v in 'PSMUX_SESSION','PSMUX_SESSION_NAME','PSMUX_TARGET_SESSION','TMUX','TMUX_PANE','PSMUX_STARTUP_TRACE') {
    Remove-Item "Env:\$v" -EA SilentlyContinue
}
$run = Join-Path ([IO.Path]::GetTempPath()) "psmux_att_$PID"
Remove-Item -Recurse -Force $run -EA SilentlyContinue
New-Item -ItemType Directory -Force $run | Out-Null
$savedDataDir = $env:PSMUX_DATA_DIR
$env:PSMUX_DATA_DIR = Join-Path $run "data"
New-Item -ItemType Directory -Force $env:PSMUX_DATA_DIR | Out-Null

$csc = "C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe"
$probe = Join-Path $run "launchprobe.exe"
& $csc /nologo /optimize "/out:$probe" (Join-Path $PSScriptRoot "launchprobe.cs") 2>&1 | Out-Null
if (-not (Test-Path $probe)) { Write-Fail "could not compile tests/launchprobe.cs"; exit 1 }

$freq = [double][Diagnostics.Stopwatch]::Frequency
$ns = "att$PID"
$sess = "a"
$shell = "pwsh -NoLogo -NoProfile"

function Get-Clients {
    $o = & $Binary -L $ns list-clients -t $sess -F '#{client_pid}' 2>$null
    return @($o | Where-Object { $_ -and $_.Trim() })
}

# Runs one probe and returns @{ ms; pid }.
function Invoke-Probe([string]$cmd, [string]$tag, [switch]$Trace) {
    $out = Join-Path $run "p_$tag.txt"
    $tb = Join-Path $run "t_$tag"
    if ($Trace) { $env:PSMUX_STARTUP_TRACE = $tb }
    & $probe --out $out --cmd $cmd --timeout 20000 | Out-Null
    if ($Trace) { Remove-Item Env:\PSMUX_STARTUP_TRACE -EA SilentlyContinue }
    $kv = @{}
    foreach ($l in (Get-Content $out -EA SilentlyContinue)) { $x = $l.Split(' '); if ($x.Count -ge 2) { $kv[$x[0]] = $x[1] } }
    $ms = -1
    if ($kv["visible"] -and [int64]$kv["visible"] -gt 0) { $ms = ([int64]$kv["visible"] - [int64]$kv["t0"]) * 1000.0 / $freq }
    # The client's own trace file: cli.entry is its first line of main.
    $own = -1; $os = -1
    $pidv = $(if ($kv["pid"]) { [int]$kv["pid"] } else { 0 })
    if ($Trace -and $pidv -gt 0 -and $ms -ge 0) {
        $tf = "$tb.$pidv"
        $l = Get-Content $tf -EA SilentlyContinue | Where-Object { $_ -match '^\d+ cli\.entry' } | Select-Object -First 1
        if ($l) {
            $entry = [int64](($l -split ' ')[0])
            $own = ([int64]$kv["visible"] - $entry) * 1000.0 / $freq
            $os = ($entry - [int64]$kv["t0"]) * 1000.0 / $freq
        }
    }
    return @{ ms = $ms; pid = $pidv; own = $own; os = $os }
}

function Close-Pid([int]$p) {
    if ($p -le 0) { return }
    $pr = Get-Process -Id $p -EA SilentlyContinue
    if ($pr) { try { $null = $pr.WaitForExit(2000) } catch {}; if (-not $pr.HasExited) { Stop-Process -Id $p -Force -EA SilentlyContinue } }
}

Write-Host "=== Attach to a running session, and detach: psmux vs a bare pwsh start ===" -ForegroundColor Cyan
& $Binary -L $ns new-session -d -s $sess -x 120 -y 30 $shell 2>&1 | Out-Null
$sw = [Diagnostics.Stopwatch]::StartNew()
$ready = $false
while ($sw.ElapsedMilliseconds -lt 20000) {
    $cap = (& $Binary -L $ns capture-pane -p -t $sess 2>$null) -join "`n"
    if ($cap -match 'PS [A-Za-z]:\\') { $ready = $true; break }
    Start-Sleep -Milliseconds 100
}
if (-not $ready) {
    Write-Fail "the detached session's shell never reached its prompt; nothing to attach to"
    Add-PerfPsmuxUsage -Binary $Binary -NsPattern ([regex]::Escape($ns))
    & $Binary -L $ns kill-server 2>&1 | Out-Null
    $env:PSMUX_DATA_DIR = $savedDataDir
    exit 1
}
# Let the server finish its own start (pool fill) before the first sample.
Start-Sleep -Milliseconds 3000
$serverPid = Get-PerfServerPid -Ns $ns -Session $sess

Add-PerfLoadSample "start" | Out-Null
$samples = [ordered]@{ bare = @(); attach = @(); detach = @(); oneshot = @(); attach_psmux_own = @(); attach_process_start = @() }
$clientCounts = @(); $leftAfterDetach = 0; $detachMissed = 0
$resources = @()
for ($r = 0; $r -lt $Rounds; $r++) {
    # bare pwsh
    $b = Invoke-Probe $shell "bare_$r"
    if ($b.ms -ge 0) { $samples.bare += [math]::Round($b.ms, 1) } else { Write-Info "bare round $r never showed a prompt" }
    if ($b.pid -gt 0) { Stop-Process -Id $b.pid -Force -EA SilentlyContinue }
    Start-Sleep -Milliseconds 500

    # attach
    $a = Invoke-Probe "`"$Binary`" -L $ns attach -t $sess" "attach_$r" -Trace
    if ($a.ms -ge 0) { $samples.attach += [math]::Round($a.ms, 1) } else { Write-Info "attach round $r never showed the pane's prompt" }
    if ($a.own -ge 0) { $samples.attach_psmux_own += [math]::Round($a.own, 1); $samples.attach_process_start += [math]::Round($a.os, 1) }
    $clients = Get-Clients
    $clientCounts += $clients.Count
    if ($r -eq 0 -or $r -eq ($Rounds - 1)) {
        # Let the attach settle so the sample is the steady attached state.
        Start-Sleep -Milliseconds 1500
        $snap = Get-PerfResourceSnapshot ([ordered]@{ server = $serverPid; client = $a.pid })
        $idle = Measure-PerfIdleCpu ([ordered]@{ server = $serverPid; client = $a.pid }) 3
        $resources += [ordered]@{ round = $r; memory = (Get-PerfMemorySummary $snap); idle_cpu_pct_of_one_core = $idle.pct_of_one_core; idle_window_ms = $idle.window_ms }
        Write-Info (Format-PerfResourceLine $snap "attached, round $r")
    }

    # A plain one shot command against the same server with the client
    # attached, started the same way as the detach below: the baseline the
    # detach is judged against.
    $osw = [Diagnostics.Stopwatch]::StartNew()
    & $Binary -L $ns has-session -t $sess 2>&1 | Out-Null
    $osw.Stop()
    $samples.oneshot += [math]::Round($osw.Elapsed.TotalMilliseconds, 1)

    # detach: until the client process has exited
    $cp = if ($a.pid -gt 0) { Get-Process -Id $a.pid -EA SilentlyContinue } else { $null }
    $dsw = [Diagnostics.Stopwatch]::StartNew()
    & $Binary -L $ns detach-client -s $sess 2>&1 | Out-Null
    $gone = $false
    if ($cp) { try { $gone = $cp.WaitForExit(5000) } catch { $gone = $true } }
    $dsw.Stop()
    if ($gone) { $samples.detach += [math]::Round($dsw.Elapsed.TotalMilliseconds, 1) } else { $detachMissed++ }
    Close-Pid $a.pid
    Start-Sleep -Milliseconds 300
    if ((Get-Clients).Count -ne 0) { $leftAfterDetach++ }
    if ($r -eq [int]($Rounds / 2)) { Add-PerfLoadSample "middle" | Out-Null }
    Start-Sleep -Milliseconds 300
}
Add-PerfLoadSample "end" | Out-Null
$tree = Get-PerfTreeMemory $serverPid
Add-PerfPsmuxUsage -Binary $Binary -NsPattern ([regex]::Escape($ns))
& $Binary -L $ns kill-server 2>&1 | Out-Null

$stats = [ordered]@{}
foreach ($c in @($samples.Keys)) {
    $st = Get-PerfStats $samples[$c] 1
    $stats[$c] = $st
    Write-Info ("{0,-20} n={1,2} p50={2,7} p90={3,7} max={4,7} ms  [{5}]" -f $c, $st.n, $st.p50, $st.p90, $st.max, (($samples[$c] | ForEach-Object { [int]$_ }) -join ', '))
}
$load = Get-PerfLoadSummary
$quiet = Test-PerfMachineQuiet $QuietLoadPct
Write-Info ("machine load: p50={0}% max={1}% -> {2}" -f $load.p50_pct, $load.max_pct, $(if ($quiet) { "quiet" } else { "loaded" }))

$bare = $stats.bare.p50; $att = $stats.attach.p50; $det = $stats.detach.p50
if ($null -eq $att -or $samples.attach.Count -lt [math]::Ceiling($Rounds / 2)) {
    Write-Fail "attach showed the pane in only $($samples.attach.Count) of $Rounds rounds"
} else {
    if ($att -le $AttachMaxMs) { Write-Pass "attach to a visible prompt p50 $att ms is within $AttachMaxMs ms" }
    elseif ($quiet) { Write-Fail "attach to a visible prompt p50 $att ms exceeds $AttachMaxMs ms" }
    else { Write-Warn "attach to a visible prompt p50 $att ms exceeds $AttachMaxMs ms on a loaded machine" }
    if ($null -ne $bare) {
        if ($att -lt $bare) { Write-Pass "attaching to a running shell beats starting one ($att < $bare ms)" }
        else { Write-Fail "attach p50 $att ms is not ahead of a bare pwsh start $bare ms" }
        $ratio = [math]::Round($att / $bare, 3)
        if ($ratio -le $AttachRatioMax) { Write-Pass "attach / bare pwsh start = $ratio (budget $AttachRatioMax)" }
        else { Write-Fail "attach / bare pwsh start = $ratio exceeds $AttachRatioMax" }
    }
    $own = $stats.attach_psmux_own.p50
    if ($null -eq $own) { Write-Fail "no attach sample carried a cli.entry trace stamp, so psmux's own share was not measured" }
    elseif ($own -le $OwnMaxMs) { Write-Pass "psmux's own share of the attach (main entry to visible) p50 $own ms is within $OwnMaxMs ms" }
    else { Write-Fail "psmux's own share of the attach (main entry to visible) p50 $own ms exceeds $OwnMaxMs ms" }
}
$oneClient = @($clientCounts | Where-Object { $_ -eq 1 }).Count
if ($oneClient -eq $Rounds) { Write-Pass "every attach registered exactly one client" }
else { Write-Fail "client counts while attached: $($clientCounts -join ',') (expected 1 each round)" }
if ($null -ne $det -and $detachMissed -eq 0) {
    if ($det -le $DetachMaxMs) { Write-Pass "detach until the client exits p50 $det ms is within $DetachMaxMs ms" }
    else { Write-Fail "detach until the client exits p50 $det ms exceeds $DetachMaxMs ms" }
} else { Write-Fail "the client outlived detach-client by 5 s in $detachMissed of $Rounds rounds" }
$one = $stats.oneshot.p50
if ($null -ne $det -and $null -ne $one) {
    $over = [math]::Round($det - $one, 1)
    if ($over -le $DetachOverOneShotMaxMs) { Write-Pass "detach costs $over ms over a plain one shot command ($det vs $one ms, budget $DetachOverOneShotMaxMs)" }
    else { Write-Fail "detach costs $over ms over a plain one shot command ($det vs $one ms), over $DetachOverOneShotMaxMs ms: the server is waiting on something while it detaches" }
}
if ($leftAfterDetach -eq 0) { Write-Pass "no client left registered after any detach" }
else { Write-Fail "$leftAfterDetach rounds left a client registered after the detach" }

$json = Write-PerfMetrics -Suite "test_attach_latency_gate" -Binary $Binary -FileStem "attach-latency" -Data ([ordered]@{
    rounds = $Rounds
    attach_max_ms = $AttachMaxMs
    attach_ratio_max = $AttachRatioMax
    own_max_ms = $OwnMaxMs
    attach_over_bare = $(if ($bare -and $att) { [math]::Round($att / $bare, 3) } else { $null })
    detach_max_ms = $DetachMaxMs
    detach_over_oneshot_max_ms = $DetachOverOneShotMaxMs
    detach_minus_oneshot_ms = $(if ($null -ne $stats.detach.p50 -and $null -ne $stats.oneshot.p50) { [math]::Round($stats.detach.p50 - $stats.oneshot.p50, 1) } else { $null })
    machine_was_quiet = $quiet
    stats_ms = $stats
    samples_ms = $samples
    attach_minus_bare_ms = $(if ($null -ne $bare -and $null -ne $att) { [math]::Round($att - $bare, 1) } else { $null })
    resources = $resources
    session_tree = $tree
})
if ($json) { Write-Info "metrics: $json" }

$env:PSMUX_DATA_DIR = $savedDataDir
Remove-Item -Recurse -Force $run -EA SilentlyContinue
Write-Host ""
Write-Host "Tests passed: $($script:TestsPassed), failed: $($script:TestsFailed)"
exit $script:TestsFailed
