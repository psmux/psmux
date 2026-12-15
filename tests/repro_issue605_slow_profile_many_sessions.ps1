# repro_issue605_slow_profile_many_sessions.ps1
#
# Issue #605 (laciferin2024, 2026-12-13): with a pwsh $PROFILE that takes 4 to 5
# seconds, splits are fluid for the first 4 sessions, then take 30 to 45 s, and
# later new windows and splits open blank.
#
# DISPOSABLE MACHINE ONLY (farm VM): uses the default namespace, writes $PROFILE.
#
# Gives pwsh a slow profile (CPU spin + sleep), then creates sessions one by one,
# each with new windows and splits, and times every op: the command returning,
# and the pane showing a prompt (capture-pane). A background thread samples every
# psmux process (CPU, threads, handles, private MB), the pwsh count and total CPU.
# Writes result JSON next to itself, and one METRIC line to
# %USERPROFILE%\.psmux-test-data\metrics\issue605_slow_profile_many_sessions.jsonl.
param(
    [int]$Sessions = 8,
    [int]$Windows = 2,          # new-window per session (on top of the first)
    [int]$Splits = 2,           # split-window per window
    [int]$ProfileSpinMs = 2500, # CPU busy part of the profile
    [int]$ProfileSleepMs = 1500,# idle part of the profile
    [int]$PromptTimeoutSec = 90,
    [switch]$NoWait,            # fire ops back to back, then wait for all prompts
    [string]$Label = 'run',
    [string]$EnvSet = '',       # "NAME=VAL;NAME2=VAL2" applied before the first psmux call
    [switch]$Trace,             # PSMUX_WARM_TRACE=1 into trace_<Label>.log beside this script
    [int]$MaxPromptMs = 20000,  # PASS: every pane after the first at a prompt within this
    [int]$MaxCmdMs = 3000       # PASS: every command after the first returns within this
)
$ErrorActionPreference = 'Continue'
$here = $PSScriptRoot
$out = Join-Path $here "result_$Label.json"
$log = Join-Path $here "log_$Label.txt"
function Log($m) { $l = "{0:HH:mm:ss.fff} {1}" -f (Get-Date), $m; Write-Host $l; Add-Content $log $l }

foreach ($kv in ($EnvSet -split ';' | Where-Object { $_ })) {
    $n, $v = $kv -split '=', 2; Set-Item "env:$n" $v; Log "env $n=$v"
}

if ($Trace) { $env:PSMUX_WARM_TRACE = '1'; $env:PSMUX_WARM_TRACE_FILE = Join-Path $here "trace_$Label.log"; Log "warm trace -> $env:PSMUX_WARM_TRACE_FILE" }
$psmux = (Get-Command psmux -ErrorAction Stop).Source
Log "psmux = $psmux  $(& $psmux -V)"
$pwshExe = (Get-Command pwsh -ErrorAction SilentlyContinue).Source
Log "pwsh = $pwshExe  cpus=$([Environment]::ProcessorCount)"

# ---- slow profile ----
$profPath = & $pwshExe -NoProfile -Command '$PROFILE.CurrentUserCurrentHost'
New-Item -ItemType Directory -Force (Split-Path $profPath) | Out-Null
@"
`$__t = [Diagnostics.Stopwatch]::StartNew()
Import-Module Microsoft.PowerShell.Utility, Microsoft.PowerShell.Management -ErrorAction SilentlyContinue
`$__x = 0; while (`$__t.ElapsedMilliseconds -lt $ProfileSpinMs) { `$__x++ }
Start-Sleep -Milliseconds $ProfileSleepMs
"@ | Set-Content -Encoding utf8 $profPath
Log "profile at $profPath (spin $ProfileSpinMs ms, sleep $ProfileSleepMs ms)"
$sw0 = [Diagnostics.Stopwatch]::StartNew()
& $pwshExe -Command 'exit 0'
Log ("bare pwsh with profile, cold: {0} ms" -f $sw0.ElapsedMilliseconds)

# ---- sampler ----
$samples = [Collections.Concurrent.ConcurrentQueue[object]]::new()
$stop = [ref]$false
$sampler = Start-ThreadJob -ArgumentList $samples, $stop, $PID -ScriptBlock {
    param($q, $stop, $me)
    $prev = @{}
    $cpuCount = [Environment]::ProcessorCount
    $last = [DateTime]::UtcNow
    while (-not $stop.Value) {
        $now = [DateTime]::UtcNow
        $dt = ($now - $last).TotalSeconds; $last = $now
        $ps = @(Get-Process psmux, pmux, tmux -ErrorAction SilentlyContinue)
        $pw = @(Get-Process pwsh -ErrorAction SilentlyContinue | Where-Object { $_.Id -ne $me })
        $ch = @(Get-Process conhost, OpenConsole -ErrorAction SilentlyContinue)
        $rows = foreach ($p in $ps) {
            $c = $p.TotalProcessorTime.TotalMilliseconds
            $d = if ($prev.ContainsKey($p.Id) -and $dt -gt 0) { ($c - $prev[$p.Id]) / ($dt * 10) } else { 0 }
            $prev[$p.Id] = $c
            [pscustomobject]@{ pid = $p.Id; cpu_pct = [math]::Round($d, 1); thr = $p.Threads.Count; h = $p.HandleCount; priv_mb = [math]::Round($p.PrivateMemorySize64 / 1MB, 1) }
        }
        $pwCpu = 0.0
        foreach ($p in $pw) {
            $c = $p.TotalProcessorTime.TotalMilliseconds
            if ($prev.ContainsKey($p.Id) -and $dt -gt 0) { $pwCpu += ($c - $prev[$p.Id]) / ($dt * 10) }
            $prev[$p.Id] = $c
        }
        $tot = $null
        try { $tot = [math]::Round((Get-CimInstance Win32_PerfFormattedData_PerfOS_Processor -Filter "Name='_Total'").PercentProcessorTime, 0) } catch {}
        $q.Enqueue([pscustomobject]@{
            t = $now.ToString('HH:mm:ss.f'); total_cpu = $tot
            psmux_n = $ps.Count; pwsh_n = $pw.Count; conhost_n = $ch.Count
            pwsh_cpu_pct_sum = [math]::Round($pwCpu, 0)
            psmux_cpu_sum = [math]::Round((($rows | Measure-Object cpu_pct -Sum).Sum), 1)
            psmux_thr_sum = ($rows | Measure-Object thr -Sum).Sum
            psmux_h_sum = ($rows | Measure-Object h -Sum).Sum
            psmux_priv_sum = [math]::Round((($rows | Measure-Object priv_mb -Sum).Sum), 1)
            procs = $rows
        })
        Start-Sleep -Milliseconds 1000
    }
}

# ---- ops ----
function Wait-Prompt([string]$target, [double]$t0ms, $clock) {
    $deadline = $clock.ElapsedMilliseconds + $PromptTimeoutSec * 1000
    $last = ''
    while ($clock.ElapsedMilliseconds -lt $deadline) {
        $cap = (& $psmux capture-pane -p -t $target 2>&1) -join "`n"
        $last = $cap
        if ($cap -match '(?m)^PS [^\r\n]*>') { return @{ ok = $true; ms = $clock.ElapsedMilliseconds - $t0ms; cap = '' } }
        Start-Sleep -Milliseconds 200
    }
    return @{ ok = $false; ms = $clock.ElapsedMilliseconds - $t0ms; cap = $last }
}

$clock = [Diagnostics.Stopwatch]::StartNew()
$ops = [Collections.Generic.List[object]]::new()
$pending = [Collections.Generic.List[object]]::new()
function Do-Op([int]$sess, [string]$kind, [string[]]$argv) {
    $t0 = $clock.ElapsedMilliseconds
    $r = & $psmux @argv 2>&1
    $rc = $LASTEXITCODE
    $cmdMs = $clock.ElapsedMilliseconds - $t0
    $target = (($r | Select-Object -Last 1) -as [string])
    if ($target) { $target = $target.Trim() }
    $op = [pscustomobject]@{ session = $sess; kind = $kind; target = $target; rc = $rc; cmd_ms = $cmdMs; prompt_ms = $null; ok = $null; blank_cap = $null; t0 = $t0; out = ($r -join ' | ') }
    $ops.Add($op)
    if ($rc -ne 0 -or -not $target -or $target -notmatch ':') { Log "  $kind s$sess FAILED rc=$rc out=$($op.out) cmd=${cmdMs}ms"; $op.ok = $false; return }
    if ($NoWait) { $pending.Add($op); Log ("  {0,-12} {1,-10} cmd {2,6} ms" -f $kind, $target, $cmdMs); return }
    $w = Wait-Prompt $target $t0 $clock
    $op.prompt_ms = $w.ms; $op.ok = $w.ok
    if (-not $w.ok) { $op.blank_cap = $w.cap }
    Log ("  {0,-12} {1,-10} cmd {2,6} ms  prompt {3,6} ms {4}" -f $kind, $target, $cmdMs, $w.ms, $(if ($w.ok) { '' } else { "NO PROMPT, capture: [" + ($w.cap -replace "`n", '\n') + "]" }))
}

$fmt = '#{session_name}:#{window_index}.#{pane_index}'
for ($s = 1; $s -le $Sessions; $s++) {
    $name = "s$s"
    Log "session $name"
    Do-Op $s 'new-session' @('new-session', '-d', '-s', $name, '-P', '-F', $fmt)
    for ($w = 0; $w -le $Windows; $w++) {
        if ($w -gt 0) { Do-Op $s 'new-window' @('new-window', '-t', $name, '-P', '-F', $fmt) }
        for ($k = 0; $k -lt $Splits; $k++) {
            Do-Op $s 'split-window' @('split-window', '-t', $name, '-P', '-F', $fmt)
        }
    }
    if ($NoWait) {
        foreach ($op in $pending) {
            $w = Wait-Prompt $op.target $op.t0 $clock
            $op.prompt_ms = $w.ms; $op.ok = $w.ok
            if (-not $w.ok) { $op.blank_cap = $w.cap }
            Log ("  wait {0,-10} prompt {1,6} ms {2}" -f $op.target, $w.ms, $(if ($w.ok) { '' } else { 'NO PROMPT' }))
        }
        $pending.Clear()
    }
    $snap = $null; $samples.TryPeek([ref]$snap) | Out-Null
    $lastS = @($samples.ToArray())[-1]
    Log ("  after $name : psmux procs {0}, pwsh {1}, conhost {2}, total cpu {3}%" -f $lastS.psmux_n, $lastS.pwsh_n, $lastS.conhost_n, $lastS.total_cpu)
}
Start-Sleep 5
$stop.Value = $true
Wait-Job $sampler -Timeout 10 | Out-Null

# ---- summary ----
$sum = foreach ($s in 1..$Sessions) {
    $o = @($ops | Where-Object { $_.session -eq $s -and $_.kind -ne 'new-session' })
    $okp = @($o | Where-Object ok | ForEach-Object prompt_ms | Sort-Object)
    [pscustomobject]@{
        session = $s; ops = $o.Count; no_prompt = @($o | Where-Object { -not $_.ok }).Count
        cmd_ms_max = ($o | Measure-Object cmd_ms -Maximum).Maximum
        prompt_ms_med = if ($okp.Count) { $okp[[int][math]::Floor($okp.Count / 2)] } else { $null }
        prompt_ms_max = if ($okp.Count) { $okp[-1] } else { $null }
    }
}
Log "SUMMARY ($Label)"
$sum | Format-Table | Out-String | ForEach-Object { Log $_ }
$all = @($samples.ToArray())
Log ("peak pwsh {0}, peak psmux procs {1}, peak conhost {2}, peak psmux thr {3}, peak psmux handles {4}, peak psmux priv MB {5}" -f `
    ($all | Measure-Object pwsh_n -Max).Maximum, ($all | Measure-Object psmux_n -Max).Maximum, ($all | Measure-Object conhost_n -Max).Maximum,
    ($all | Measure-Object psmux_thr_sum -Max).Maximum, ($all | Measure-Object psmux_h_sum -Max).Maximum, ($all | Measure-Object psmux_priv_sum -Max).Maximum)
$final = $all[-1]
Log "final per process: $(($final.procs | ForEach-Object { "pid$($_.pid) cpu$($_.cpu_pct)% thr$($_.thr) h$($_.h) $($_.priv_mb)MB" }) -join '; ')"
# who owns every pwsh: panes vs spares, per server
$srv = @{}; Get-CimInstance Win32_Process -Filter "Name='psmux.exe'" | ForEach-Object { $srv[[int]$_.ProcessId] = $_.CommandLine }
$byParent = Get-CimInstance Win32_Process -Filter "Name='pwsh.exe'" | Where-Object { $_.ProcessId -ne $PID } | Group-Object ParentProcessId
foreach ($g in $byParent) {
    $pp = [int]$g.Name; $cl = if ($srv.ContainsKey($pp)) { $srv[$pp] } else { '(not psmux)' }
    Log ("pwsh owner pid {0}: {1} pwsh  [{2}]" -f $pp, $g.Count, ($cl -replace '^.*?psmux\.exe"?\s*', ''))
}
$panesTotal = @(& $psmux list-panes -a -F '#{pane_id}' 2>$null).Count
Log "list-panes -a total: $panesTotal"
for ($s = 1; $s -le $Sessions; $s++) {
    $t = [Diagnostics.Stopwatch]::StartNew(); $r = & $psmux display-message -p -t "s$s" '#{session_name} #{session_windows}' 2>&1
    Log ("probe s{0}: {1} ms rc={2} [{3}]" -f $s, $t.ElapsedMilliseconds, $LASTEXITCODE, ($r -join ' '))
}
$ls = & $psmux ls 2>&1
Log "ls: $($ls -join ' | ')"
[pscustomobject]@{ label = $Label; params = $PSBoundParameters; ops = $ops; summary = $sum; samples = $all } |
    ConvertTo-Json -Depth 6 | Set-Content -Encoding utf8 $out
$bad = @($ops | Where-Object { -not $_.ok }).Count
Log "RESULT $Label : $($ops.Count) ops, $bad without prompt"

# ---- metrics (one JSON line per run) ----
# The first new-session is the first pwsh this fresh machine ever starts with
# the profile (10 to 56 s in the farm on every build): reported on its own,
# kept out of the steady state numbers the verdict uses.
$coldFirst = $ops[0].prompt_ms
$steady = @($ops | Select-Object -Skip 1)
$pm = @($steady | Where-Object ok | ForEach-Object prompt_ms | Sort-Object)
$cm = @($steady | ForEach-Object cmd_ms | Sort-Object)
function Pct($a, $p) { if (-not $a.Count) { return $null }; $a[[math]::Min($a.Count - 1, [int][math]::Floor($a.Count * $p))] }
$spawned = $null; $trimmed = $null; $slowSeen = $null
$tf = Join-Path $here "trace_$Label.log"
if (Test-Path $tf) {
    $spawned = @(Select-String -Path $tf -SimpleMatch 'pool: spawned spare').Count
    $trimmed = (@(Select-String -Path $tf -Pattern 'trimmed (\d+) surplus' | ForEach-Object { [int]$_.Matches[0].Groups[1].Value }) | Measure-Object -Sum).Sum
    $slowSeen = @(Select-String -Path $tf -SimpleMatch 'shell boot SLOW').Count
}
$cpuHigh = @($all | Where-Object { $_.total_cpu -ge 95 }).Count
$metric = [ordered]@{
    test = 'issue605_slow_profile_many_sessions'; label = $Label; when = (Get-Date).ToString('s')
    version = ((& $psmux -V) -join ' '); cpus = [Environment]::ProcessorCount
    profile_ms = $ProfileSpinMs + $ProfileSleepMs; sessions = $Sessions; ops = $ops.Count; no_prompt = $bad
    cold_first_ms = $coldFirst
    prompt_p50 = (Pct $pm 0.5); prompt_p90 = (Pct $pm 0.9); prompt_max = $(if ($pm.Count) { $pm[-1] })
    over_5s = @($pm | Where-Object { $_ -gt 5000 }).Count; over_10s = @($pm | Where-Object { $_ -gt 10000 }).Count
    cmd_p90 = (Pct $cm 0.9); cmd_max = $(if ($cm.Count) { $cm[-1] })
    peak_pwsh = ($all | Measure-Object pwsh_n -Max).Maximum; cpu_ge95_samples = $cpuHigh; samples = $all.Count
    spares_spawned = $spawned; spares_trimmed = $trimmed; slow_verdicts = $slowSeen
}
$mline = $metric | ConvertTo-Json -Compress
Log "METRIC $mline"
$mdir = Join-Path $env:USERPROFILE '.psmux-test-data\metrics'
New-Item -ItemType Directory -Force $mdir | Out-Null
Add-Content (Join-Path $mdir 'issue605_slow_profile_many_sessions.jsonl') $mline
Add-Content (Join-Path $here 'metrics.jsonl') $mline
$verdict = if ($bad -eq 0 -and $metric.prompt_max -le $MaxPromptMs -and $metric.cmd_max -le $MaxCmdMs) { 'PASS' } else { 'FAIL' }
Log ("$verdict $Label : no_prompt=$bad prompt_max=$($metric.prompt_max) ms (limit $MaxPromptMs) cmd_max=$($metric.cmd_max) ms (limit $MaxCmdMs) " +
    "p50=$($metric.prompt_p50) p90=$($metric.prompt_p90) over_5s=$($metric.over_5s) over_10s=$($metric.over_10s) cold_first=$coldFirst spawned=$spawned trimmed=$trimmed")
try { & $psmux kill-server -a 2>&1 | Out-Null } catch {}
exit 0
