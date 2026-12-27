<#
.SYNOPSIS
Full screen terminal UI that follows sharded VM sweeps and the round's milestones.

.DESCRIPTION
Runs on the alternate screen and redraws every second (data reload every
-RefreshSeconds). Reads only files the sweep already writes under
%USERPROFILE%\.psmux-test-data\vmfarm\<run id>\ (orchestrator.log and each
shard's mirrored progress.log), so it never touches a VM or a psmux server.

Panels:
  SWEEP       overall gauge, suites done and left, pass/fail/skip, elapsed,
              ETA and finish time, how many shards run in parallel, on which VMs
  SHARDS      one row per shard: VM, gauge, done/total, failures, the suite
              running now and for how long, the shard's ETA (selectable)
  LIVE LOG    the selected shard's START/PASS/FAIL lines as they arrive
  FAILURES    every failed suite with its shard, plus orchestrator warnings
  MILESTONES  tail of -MilestoneLog (agent steps, merges, replies)

NOW (from <StatusDir>\now.txt, written by whoever runs the work): the
phase on its first line ("phase: ..."), then one line per active job:
"name | vm | yyyy-MM-dd HH:mm | what it is doing". Each job shows how long
it has run; a job whose VM is not Running is flagged. VMS: every
-VMPattern VM's state, CPU and memory, polled by a background thread.
-MilestoneLog defaults to the path written in <StatusDir>\milestone-log.txt.

JOBS: every VM job (Invoke-InVM, an agent's or mine) with a live gauge,
done/total, failures, the test running now and for how long, elapsed and
ETA, from the heartbeat Wait-FarmDesktopJob writes every 5 s. With no sweep
running the selected job gets the full panel and its own live log.

Mouse: click a shard or a job row to follow it in the live log, the wheel
scrolls the live log, click the buttons on the bottom row (quit asks for a
second click). Keys: Up/Down select a shard, j next job, Tab next sweep
(when several run, e.g. the shards and a perf run), PgUp/PgDn/End scroll the
live log, r reload now, q quit.

ETA: each shard's planned seconds come from its "Shard i/n: N suites,
estimated S s" line; finished work is counted in planned seconds from
suite_durations.json, so the time left is (planned left) x (actual pace so
far / planned pace). The sweep ETA is the slowest shard's.
#>
[CmdletBinding()]
param(
    [string]$FarmDir = (Join-Path $env:USERPROFILE '.psmux-test-data\vmfarm'),
    [string]$MilestoneLog,
    [string]$Title = 'psmux MASTER PROGRESS',
    [int]$RefreshSeconds = 2,
    [int]$KeepFinishedMinutes = 120,
    [int]$MilestoneLines = 12,
    [string]$DurationsFile = (Join-Path $PSScriptRoot 'suite_durations.json'),
    [switch]$Once,                      # print one frame to stdout and exit (for tests)
    [string[]]$RunId,                   # follow these run ids instead of the active ones
    [string]$StatusDir = (Join-Path $env:USERPROFILE '.psmux-test-data\status'),
    [string]$VMPattern = 'psmux-*'
)
$ErrorActionPreference = 'Continue'
try { $Host.UI.RawUI.WindowTitle = $Title } catch { }
$esc = [char]27
$roundStart = Get-Date

$durations = @{}
if (Test-Path $DurationsFile) {
    try {
        $j = Get-Content $DurationsFile -Raw | ConvertFrom-Json
        if ($j.PSObject.Properties['seconds']) { $j = $j.seconds }
        foreach ($p in $j.PSObject.Properties) { try { $durations[$p.Name] = [double]$p.Value } catch { } }
    } catch { }
}
$defaultSuiteSec = if ($durations.Count) { ($durations.Values | Measure-Object -Average).Average } else { 40 }

function Format-Span([double]$sec) {
    if ($sec -lt 0 -or [double]::IsNaN($sec) -or [double]::IsInfinity($sec)) { return '--:--' }
    $t = [TimeSpan]::FromSeconds([math]::Round($sec))
    if ($t.TotalHours -ge 1) { return ('{0}h{1:00}m' -f [int][math]::Floor($t.TotalHours), $t.Minutes) }
    return ('{0}m{1:00}s' -f $t.Minutes, $t.Seconds)
}
function Read-Shared([string]$path) {
    try {
        $fs = [IO.File]::Open($path, 'Open', 'Read', 'ReadWrite')
        try { $sr = [IO.StreamReader]::new($fs); return $sr.ReadToEnd() } finally { $fs.Close() }
    } catch { return '' }
}
function Get-LineTime([string]$line) {
    if ($line -match '^\[(\d{4}-\d\d-\d\d \d\d:\d\d:\d\d)') { return [datetime]::ParseExact($Matches[1], 'yyyy-MM-dd HH:mm:ss', $null) }
    return $null
}

# ---------------------------------------------------------------- data
function Get-RunState($dir) {
    $lines = (Read-Shared (Join-Path $dir 'orchestrator.log')) -split "`r?`n"
    $fin = Join-Path $dir 'merged_summary.txt'
    $run = [ordered]@{ Id = Split-Path $dir -Leaf; Dir = $dir; Started = $null; Shards = @(); Finished = (Test-Path $fin); Ended = $null; Notes = @(); Eta = 0.0; Mode = 'default' }
    if ($lines.Count) { $run.Started = Get-LineTime $lines[0] }
    if ($run.Finished) { $run.Ended = (Get-Item $fin).LastWriteTime }
    $vmOf = @{}; $estOf = @{}; $outcome = @{}
    foreach ($l in $lines) {
        if ($l -match 'shard (\d+) started on (\S+) \((\d+) suites, est ([\d,]+) min') { $vmOf[[int]$Matches[1]] = $Matches[2]; $estOf[[int]$Matches[1]] = [double]($Matches[4] -replace ',', '') * 60 }
        elseif ($l -match 'shard (\d+) (finished|deadline-stopped) \(runner exit (-?\d+)\)') { $outcome[[int]$Matches[1]] = "$($Matches[2]) exit $($Matches[3])" }
        elseif ($l -match 'shard (\d+).*(FAILED TO START|runner died)') { $outcome[[int]$Matches[1]] = $Matches[2] }
        if ($l -match 'server mode: (\S+)') { $run.Mode = $Matches[1] }
        if ($l -cmatch 'STALL|DEADLINE|FAILED|died|did not stop') { $run.Notes += ($l -replace '^\[\d{4}-\d\d-\d\d ', '[') }
    }
    $shardDirs = Get-ChildItem $dir -Directory -Filter 'shard*' -ErrorAction SilentlyContinue
    $idx = @($vmOf.Keys) + @($shardDirs | ForEach-Object { [int]($_.Name -replace '\D', '') }) | Sort-Object -Unique
    foreach ($i in $idx) {
        $sh = [ordered]@{ Index = $i; VM = $vmOf[$i]; Total = 0; Done = 0; Pass = 0; Fail = 0; Skip = 0; FailNames = @(); Current = $null; CurrentSince = $null
            EstTotal = $estOf[$i]; EstDone = 0.0; First = $null; Outcome = $outcome[$i]; Eta = $null; Tail = [System.Collections.Generic.List[string]]::new() }
        foreach ($l in ((Read-Shared (Join-Path $dir "shard$i\progress.log")) -split "`r?`n")) {
            if (-not $l) { continue }
            $t = Get-LineTime $l
            if ($t -and -not $sh.First) { $sh.First = $t }
            if ($l -match '\] (START|PASS|FAIL|TIMEOUT|ERROR|SKIP|HEARTBEAT)\s') {
                $tl = $l -replace '^\[\d{4}-\d\d-\d\d (\d\d:\d\d:\d\d)[^\]]*\]', '$1'
                if ($tl -match ' HEARTBEAT ' -and $sh.Tail.Count -and $sh.Tail[$sh.Tail.Count - 1] -match ' HEARTBEAT ') { $sh.Tail[$sh.Tail.Count - 1] = $tl }
                else { $sh.Tail.Add($tl) }
                if ($sh.Tail.Count -gt 80) { $sh.Tail.RemoveAt(0) }
            }
            if ($l -match '\] Shard \d+/\d+: (\d+) suites, estimated ([\d,]+)s') { $sh.Total = [int]$Matches[1]; $sh.EstTotal = [double]($Matches[2] -replace ',', '') }
            elseif ($l -match '\] --- \[\d+/(\d+)\] Queuing') { if (-not $sh.Total) { $sh.Total = [int]$Matches[1] } }
            elseif ($l -match '\] START (\S+)') { $sh.Current = $Matches[1]; $sh.CurrentSince = $t }
            # A timed out suite has two TIMEOUT lines ("after 240s, killing
            # process tree", then its result): count the result only.
            elseif ($l -match '\] (PASS|FAIL|TIMEOUT|ERROR|SKIP)\s+(test_\S+)' -and $l -notmatch 'killing process tree') {
                $st = $Matches[1]; $name = $Matches[2]
                $sh.Done++
                switch ($st) { 'PASS' { $sh.Pass++ } 'SKIP' { $sh.Skip++ } default { $sh.Fail++; $sh.FailNames += "$name ($st)" } }
                $sh.EstDone += $(if ($durations.ContainsKey($name)) { $durations[$name] } else { $defaultSuiteSec })
                if ($sh.Current -eq $name) { $sh.Current = $null }
            }
        }
        $run.Shards += [pscustomobject]$sh
    }
    $run = [pscustomobject]$run
    $now = Get-Date
    foreach ($s in $run.Shards) {
        if ($s.Outcome) { $s.Eta = 0; continue }
        if (-not $s.EstTotal) { continue }
        $pace = if ($s.EstDone -gt 60 -and $s.First) { (($now - $s.First).TotalSeconds) / $s.EstDone } else { 1.0 }
        if ($pace -lt 0.3) { $pace = 0.3 } elseif ($pace -gt 4) { $pace = 4 }
        $s.Eta = [math]::Max(0, $s.EstTotal - $s.EstDone) * $pace
        if ($s.Eta -gt $run.Eta) { $run.Eta = $s.Eta }
    }
    return $run
}

function Get-ActiveRuns {
    if ($RunId) { return @($RunId | ForEach-Object { Join-Path $FarmDir $_ }) }
    $now = Get-Date; $runs = @()
    if (Test-Path $FarmDir) {
        foreach ($d in (Get-ChildItem $FarmDir -Directory | Sort-Object LastWriteTime -Descending | Select-Object -First 8)) {
            $orch = Join-Path $d.FullName 'orchestrator.log'
            if (-not (Test-Path $orch)) { continue }
            $fin = Join-Path $d.FullName 'merged_summary.txt'
            if (-not (Test-Path $fin)) { if ((Get-Item $orch).LastWriteTime -gt $now.AddHours(-12)) { $runs += $d.FullName } }
            elseif ((Get-Item $fin).LastWriteTime -gt $now.AddMinutes(-$KeepFinishedMinutes)) { $runs += $d.FullName }
        }
    }
    return $runs
}

function Get-NowStatus {
    $f = Join-Path $StatusDir 'now.txt'
    $st = [pscustomobject]@{ Phase = ''; Jobs = @(); Age = $null; Notes = @() }
    if (-not (Test-Path $f)) { return $st }
    $st.Age = ((Get-Date) - (Get-Item $f).LastWriteTime).TotalSeconds
    foreach ($l in ((Read-Shared $f) -split "`r?`n")) {
        if (-not $l.Trim() -or $l.TrimStart().StartsWith('#')) { continue }
        if ($l -match '^\s*phase:\s*(.*)$') { $st.Phase = $Matches[1]; continue }
        if ($l -notmatch '\|') { $st.Notes += $l.Trim(); continue }
        $p = $l -split '\|' | ForEach-Object { $_.Trim() }
        $since = $null
        if ($p.Count -ge 3) { try { $since = [datetime]::ParseExact($p[2], 'yyyy-MM-dd HH:mm', $null) } catch { } }
        $st.Jobs += [pscustomobject]@{ Name = $p[0]; VM = $(if ($p.Count -ge 2) { $p[1] } else { '' }); Since = $since; What = $(if ($p.Count -ge 4) { ($p[3..($p.Count - 1)] -join ' | ') } else { '' }); Live = $false; Alive = $null }
    }
    return $st
}

# Jobs the farm scripts report themselves (status\jobs\*.json, written by
# Set-FarmJobStatus in Get-FarmBuild and Invoke-InVM). Alive is checked from
# the writer's PID, so a job whose process died shows as gone, not running.
function Get-LiveJobs {
    $d = Join-Path $StatusDir 'jobs'
    $out = @()
    if (-not (Test-Path $d)) { return $out }
    foreach ($f in Get-ChildItem $d -Filter '*.json' -ErrorAction SilentlyContinue) {
        try { $j = (Read-Shared $f.FullName) | ConvertFrom-Json } catch { continue }
        $alive = [bool]($j.pid -and (Get-Process -Id $j.pid -ErrorAction SilentlyContinue))
        # A dead job's file stays 15 minutes so its end is visible, then goes.
        if (-not $alive -and $f.LastWriteTime -lt (Get-Date).AddMinutes(-15)) { Remove-Item $f.FullName -ErrorAction SilentlyContinue; continue }
        $out += [pscustomobject]@{ Name = $j.job; VM = $j.vm; Since = $(try { [datetime]$j.since } catch { $null }); What = $j.what; Updated = $(try { [datetime]$j.updated } catch { $null }); Progress = $j.progress; Live = $true; Alive = $alive }
    }
    return $out
}

# VM states come from a background thread: Get-VM takes about 3 s here.
$vmState = [hashtable]::Synchronized(@{ List = @(); At = $null; Err = $null })
$vmJob = $null
if (-not $Once -and (Get-Command Get-VM -ErrorAction SilentlyContinue) -and (Get-Command Start-ThreadJob -ErrorAction SilentlyContinue)) {
    $vmJob = Start-ThreadJob -ArgumentList $vmState, $VMPattern -ScriptBlock {
        param($state, $pattern)
        while ($true) {
            try {
                $state.List = @(Get-VM -Name $pattern -ErrorAction Stop | Sort-Object Name | ForEach-Object {
                    [pscustomobject]@{ Name = $_.Name; State = [string]$_.State; Cpu = $_.CPUUsage; MemGB = [math]::Round($_.MemoryAssigned / 1GB, 1); Up = $_.Uptime } })
                $state.At = Get-Date; $state.Err = $null
            } catch { $state.Err = $_.Exception.Message }
            Start-Sleep -Seconds 10
        }
    }
} elseif ($Once -and (Get-Command Get-VM -ErrorAction SilentlyContinue)) {
    try { $vmState.List = @(Get-VM -Name $VMPattern -ErrorAction Stop | Sort-Object Name | ForEach-Object {
        [pscustomobject]@{ Name = $_.Name; State = [string]$_.State; Cpu = $_.CPUUsage; MemGB = [math]::Round($_.MemoryAssigned / 1GB, 1); Up = $_.Uptime } }); $vmState.At = Get-Date } catch { }
}
if (-not $MilestoneLog) {
    $ptr = Join-Path $StatusDir 'milestone-log.txt'
    if (Test-Path $ptr) { $MilestoneLog = (Get-Content $ptr -Raw).Trim() }
}

# ---------------------------------------------------------------- drawing
$R = "$esc[0m"; $B = "$esc[1m"
$C = @{ frame = "$esc[38;5;67m"; title = "$esc[1;38;5;117m"; ok = "$esc[38;5;114m"; bad = "$esc[1;38;5;203m"; warn = "$esc[38;5;221m"
        dim = "$esc[38;5;245m"; acc = "$esc[38;5;81m"; gfull = "$esc[38;5;78m"; gempty = "$esc[38;5;237m"; sel = "$esc[48;5;237m"; hdr = "$esc[1;38;5;16;48;5;117m" }
$ansiRx = [regex]"$esc\[[0-9;?]*[A-Za-z]"
function Strip([string]$s) { return $ansiRx.Replace($s, '') }
function Fit([string]$s, [int]$w) {
    $plain = Strip $s
    if ($plain.Length -le $w) { return $s + (' ' * ($w - $plain.Length)) }
    if ($w -le 1) { return $plain.Substring(0, [math]::Max(0, $w)) }
    return $plain.Substring(0, $w - 1) + '~'
}
function Gauge([double]$frac, [int]$w, [string]$color = $C.gfull) {
    # Full blocks only (Consolas and the conhost raster fonts have no eighth blocks).
    if ($frac -lt 0) { $frac = 0 } elseif ($frac -gt 1) { $frac = 1 }
    $full = [int][math]::Round($frac * $w)
    $blk = [string][char]0x2588
    return $color + ($blk * $full) + $C.gempty + ($blk * ($w - $full)) + $R
}
function Box([string]$title, [string[]]$body, [int]$w, [int]$h) {
    # A minimized or tiny window leaves a panel no columns at all.
    $w = [math]::Max(4, $w)
    $hz = [string][char]0x2500; $vt = $C.frame + [char]0x2502 + $R
    $t = if ($title) { "$hz $($C.title)$title$R$($C.frame) " } else { '' }
    $out = [System.Collections.Generic.List[string]]::new()
    $out.Add($C.frame + [char]0x250C + $t + ($hz * [math]::Max(0, $w - 2 - (Strip $t).Length)) + [char]0x2510 + $R)
    for ($i = 0; $i -lt [math]::Max(0, $h - 2); $i++) {
        $l = if ($i -lt $body.Count) { $body[$i] } else { '' }
        $out.Add($vt + ' ' + (Fit $l ($w - 4)) + ' ' + $vt)
    }
    $out.Add($C.frame + [char]0x2514 + ($hz * ($w - 2)) + [char]0x2518 + $R)
    return , $out.ToArray()
}
function Join-Columns([string[]]$a, [string[]]$b) {
    $n = [math]::Max($a.Count, $b.Count)
    return , @(for ($i = 0; $i -lt $n; $i++) { "$(if ($i -lt $a.Count) { $a[$i] })$(if ($i -lt $b.Count) { $b[$i] })" })
}
function Color-Line([string]$l) {
    if ($l -match '\s(FAIL|TIMEOUT|ERROR)\s') { return $C.bad + $l + $R }
    if ($l -match '\sPASS\s') { return $C.ok + $l + $R }
    if ($l -match '\sSTART\s') { return $C.acc + $l + $R }
    return $C.dim + $l + $R
}

# A VM job's progress numbers from its heartbeat: fraction, elapsed, ETA.
function Get-JobNumbers($j, $now) {
    $p = $j.Progress
    $o = [pscustomobject]@{ Has = $false; Frac = 0.0; Total = 0; Done = 0; Fail = 0; Pass = 0; Skip = 0; Current = ''; For = ''; Elapsed = $null; Eta = $null; Finish = '' }
    if (-not $p) { return $o }
    $o.Has = $true; $o.Total = [int]$p.total; $o.Done = [int]$p.done; $o.Fail = [int]$p.fail; $o.Pass = [int]$p.pass; $o.Skip = [int]$p.skip; $o.Current = "$($p.current)"
    if ($p.currentSince) { try { $o.For = Format-Span ($now - [datetime]$p.currentSince).TotalSeconds } catch { } }
    # Elapsed counts from the job's start (what the wait has been); the pace
    # for the ETA counts from the first test (setup is not per test time).
    $first = $null; $job = $null
    if ($p.started) { try { $first = [datetime]$p.started } catch { } }
    if ($p.jobStarted) { try { $job = [datetime]$p.jobStarted } catch { } }
    if (-not $job) { $job = if ($j.Since) { $j.Since } else { $first } }
    if ($job) { $o.Elapsed = ($now - $job).TotalSeconds }
    if (-not $first -or ($job -and $first -lt $job)) { $first = $job }
    if ($o.Total -gt 0) {
        # [double] both sides: [math]::Min(1, 0.8) picks the Int32 overload and gives 1.
        $o.Frac = [math]::Min([double]1, [double]$o.Done / [double]$o.Total)
        if ($o.Done -gt 0 -and $first) { $o.Eta = [math]::Max([double]0, ($now - $first).TotalSeconds / $o.Done * ($o.Total - $o.Done)); $o.Finish = $now.AddSeconds($o.Eta).ToString('HH:mm') }
    }
    return $o
}
function Hit([int]$y, [int]$x1, [int]$x2, [string]$act, $arg) { $script:Hits.Add([pscustomobject]@{ Y = $y; X1 = $x1; X2 = $x2; Act = $act; Arg = $arg }) }

function Render($runs, [int]$runSel, [int]$shardSel, [int]$W, [int]$H) {
    $script:Hits = [System.Collections.Generic.List[object]]::new()
    $now = Get-Date
    $lines = [System.Collections.Generic.List[string]]::new()
    $phase = if ($runs.Count) { "sweep $($runSel + 1) of $($runs.Count)" } else { 'no sweep running' }
    $lines.Add($C.hdr + (Fit " $Title   |   $phase   |   $($now.ToString('HH:mm:ss'))   |   window up $(Format-Span ($now - $roundStart).TotalSeconds)" $W) + $R)
    $msH = 0
    $ns = Get-NowStatus
    $vmByName = @{}; foreach ($v in $vmState.List) { $vmByName[$v.Name] = $v }
    $vmCells = @($vmState.List | ForEach-Object {
        $col = switch ($_.State) { 'Running' { $C.ok } 'Off' { $C.dim } 'Saved' { $C.dim } default { $C.warn } }
        $extra = if ($_.State -eq 'Running') { " $($_.Cpu)% $($_.MemGB)G" } else { '' }
        "$B$($_.Name -replace '^psmux-', '')$R $col$($_.State.ToLower())$extra$R" })
    $vmLine = if ($vmCells.Count) { ($vmCells -join "$($C.dim)  |  $R") } elseif ($vmState.Err) { "$($C.warn)Get-VM: $($vmState.Err)$R" } else { "$($C.dim)(reading Hyper-V...)$R" }
    $jobRows = @()
    $live = @(Get-LiveJobs)
    $liveNames = @($live | Where-Object Alive | ForEach-Object Name)
    $script:JobList = @($live | Sort-Object { -not $_.Alive }, Name)
    if ($script:JobSel -ge $script:JobList.Count) { $script:JobSel = [math]::Max(0, $script:JobList.Count - 1) }
    $selJob = if ($script:JobList.Count) { $script:JobList[$script:JobSel] } else { $null }
    # Live rows first: what the build and VM scripts say they are doing now.
    # Then the hand written notes from now.txt, labelled as notes: a note says
    # what an agent meant to do, not that anything is running.
    foreach ($j in @($live | Sort-Object { -not $_.Alive }, Name) + @($ns.Jobs | Where-Object { $_.Name -notin $liveNames })) {
        $age = if ($j.Since) { Format-Span ($now - $j.Since).TotalSeconds } else { '?' }
        $flag = ''
        if ($j.Live) {
            $st = if ($j.Alive) { "$($C.ok)live   $R" } else { "$($C.bad)gone   $R" }
            if (-not $j.Alive) { $flag = "  $($C.bad)(its process ended)$R" }
        } else {
            $st = "$($C.dim)note   $R"
            $flag = "  $($C.dim)(no live job)$R"
        }
        if ($j.VM -and $vmByName.Count) {
            $vmn = if ($vmByName.ContainsKey($j.VM)) { $j.VM } elseif ($vmByName.ContainsKey("psmux-$($j.VM)")) { "psmux-$($j.VM)" } else { $null }
            if ($vmn -and $vmByName[$vmn].State -ne 'Running' -and $j.Live -and $j.Alive -and $j.What -notmatch '^(restoring|starting)') { $flag += "  $($C.warn)VM $($vmByName[$vmn].State.ToLower())$R" }
        }
        # A VM job's heartbeat (Wait-FarmDesktopJob) says STALL after 10 quiet minutes.
        if ($j.What -match '^STALL') { $st = "$($C.bad)STALL  $R" }
        # A heartbeat older than 2 minutes from a live job means its host side stopped reporting.
        elseif ($j.Live -and $j.Alive -and $j.Updated -and ($now - $j.Updated).TotalSeconds -gt 120 -and $j.What -match '^running') { $flag += "  $($C.warn)(no heartbeat for $(Format-Span ($now - $j.Updated).TotalSeconds))$R" }
        $jn = Get-JobNumbers $j $now
        $mark = if ($selJob -and $j.Live -and $j.Name -eq $selJob.Name -and $script:Focus -eq 'job') { $C.acc + '>' + $R } else { ' ' }
        if ($jn.Has -and $j.Alive) {
            $gc = if ($jn.Fail) { $C.bad } else { $C.gfull }
            $cnt = if ($jn.Total) { '{0,4}/{1,-4}' -f $jn.Done, $jn.Total } else { '{0,4} done' -f $jn.Done }
            $gauge = if ($jn.Total) { Gauge $jn.Frac 16 $gc } else { $C.dim + ('.' * 16) + $R }
            $fcol = if ($jn.Fail) { $C.bad } else { $C.dim }
            $eta = if ($null -ne $jn.Eta) { "ETA $(Format-Span $jn.Eta) ~$($jn.Finish)" } elseif ($jn.Total) { 'ETA ?' } else { 'total ?' }
            # The test name gets whatever width the rest of the row leaves.
            $curW = [math]::Max(12, $W - 8 - 17 - 1 - 4 - 1 - 7 - 7 - 1 - 12 - 1 - 9 - 1 - 4 - 2 - 7 - 2 - $eta.Length - 2)
            $cur = if ($jn.Current) { $jn.Current } else { '(between tests)' }
            if ($cur.Length -gt $curW) { $cur = $cur.Substring(0, $curW - 1) + '~' }
            $what = if ($j.What -match '^STALL') { "$($C.bad)$($j.What)$R  " } else { '' }
            $gauge = if ($jn.Total) { Gauge $jn.Frac 12 $gc } else { $C.dim + ('.' * 12) + $R }
            $jobRows += ("$mark$($C.acc){0,-17}$R {1,-4} {2}{3,-7} {4} {5} {6}{7,3}F$R  {8} {9,7}  {10}  {11}{12}" -f $j.Name, ($j.VM -replace '^psmux-', ''), $st, $age, $gauge, $cnt, $fcol, $jn.Fail, $cur.PadRight($curW), $jn.For, $eta, $what, $flag)
        } else {
            $jobRows += ("$mark$($C.acc){0,-18}$R {1,-9} {2}{3,-7} {4}{5}" -f $j.Name, ($j.VM -replace '^psmux-', ''), $st, $age, $j.What, $flag)
        }
    }
    # The phase is computed from live data on every frame: the sweeps the farm
    # is running and the newest line of the milestone log. now.txt only adds
    # notes, shown with their age, so a stale note never hides what runs.
    $auto = @()
    foreach ($rn in $runs) {
        $t = [int](($rn.Shards | Measure-Object Total -Sum).Sum); $d = [int](($rn.Shards | Measure-Object Done -Sum).Sum); $f = [int](($rn.Shards | Measure-Object Fail -Sum).Sum)
        $fc = if ($f) { $C.bad } else { $C.ok }
        $st2 = if ($rn.Finished) { "$($C.ok)finished$R" } else { "$($C.acc)running$R  ETA $(Format-Span $rn.Eta) (~$($now.AddSeconds($rn.Eta).ToString('HH:mm')))" }
        $auto += "$B$($rn.Id)$R [$($rn.Mode)] $st2  $d/$t done  $fc$f fail$R"
    }
    if (-not $auto.Count) { $auto += "$($C.dim)no sweep running$R" }
    $lastEv = ''
    if ($MilestoneLog -and (Test-Path $MilestoneLog)) {
        $ll = @((Read-Shared $MilestoneLog) -split "`r?`n" | Where-Object { $_ }) | Select-Object -Last 1
        $mAge = ($now - (Get-Item $MilestoneLog).LastWriteTime).TotalSeconds
        if ($ll) { $lastEv = "$($C.dim)last event$R $ll  $($C.dim)($(Format-Span $mAge) ago)$R" }
    }
    $phaseTxt = ($auto -join "$($C.dim)   |   $R")
    $noteAge = if ($null -ne $ns.Age) { Format-Span $ns.Age } else { '' }
    $noteRows = @(@($ns.Phase) + @($ns.Notes) | Where-Object { $_ } | ForEach-Object { "$($C.dim)note ($noteAge old)$R $_" })
    $stale = ''
    if ($runs.Count -eq 0) {
        $head = @("$($C.dim)phase$R  $phaseTxt", $lastEv) + @($noteRows | Select-Object -First 3) + @('')
        $jr = if ($jobRows.Count) { @($jobRows | Select-Object -First 8) } else { @("$($C.dim)no active jobs: a VM job (Invoke-InVM) or a sweep (Invoke-ShardedSweep) shows up here by itself$R") }
        $body = $head + $jr + @('', "$($C.dim)VMs$R  $vmLine")
        $y0 = $lines.Count + 1 + $head.Count
        for ($i = 0; $i -lt [math]::Min($jobRows.Count, 8); $i++) { if ($i -lt $script:JobList.Count) { Hit ($y0 + $i) 0 $W 'job' $i } }
        $lines.AddRange([string[]](Box 'NOW' $body $W ($body.Count + 2)))
        if ($selJob) {
            $jn = Get-JobNumbers $selJob $now
            $jb = @()
            $stTxt = if (-not $selJob.Alive) { "$($C.bad)$($B)ENDED$R" } elseif ($selJob.What -match '^STALL') { "$($C.bad)$($B)STALL$R  $($selJob.What)" } else { "$($C.acc)$($B)RUNNING$R  $($C.dim)$($selJob.What)$R" }
            $jb += $stTxt
            if ($jn.Total) { $jb += ((Gauge $jn.Frac ($W - 14) $(if ($jn.Fail) { $C.bad } else { $C.gfull })) + ('  {0,6:P1}' -f $jn.Frac)) }
            elseif ($jn.Has) { $jb += "$($C.dim)planned total unknown (the script can write TOTAL n to `$env:PSMUX_FARM_PROGRESS or total.txt)$R" }
            $ft = if ($jn.Fail) { "$($C.bad)$($jn.Fail) fail$R" } else { "$($C.ok)0 fail$R" }
            $left = if ($jn.Total) { "   $($C.dim)left$R $B$($jn.Total - $jn.Done)$R" } else { '' }
            $jb += "$($C.dim)done$R $B$($jn.Done)$R$(if ($jn.Total) { '/' + $jn.Total })$left   $($C.ok)$($jn.Pass) pass$R   $ft   $($C.dim)$($jn.Skip) skip$R"
            $cur = if ($jn.Current) { "$B$($jn.Current)$R  $($C.dim)for$R $($jn.For)" } else { "$($C.dim)(between tests)$R" }
            $jb += "$($C.dim)now$R $cur"
            $etaTxt = if ($null -ne $jn.Eta) { "$B$(Format-Span $jn.Eta)$R  $($C.dim)finish about $($jn.Finish)$R" } else { "$($C.dim)?$R" }
            $hbAge = if ($selJob.Updated) { Format-Span ($now - $selJob.Updated).TotalSeconds } else { '?' }
            $jb += "$($C.dim)elapsed$R $B$(Format-Span $jn.Elapsed)$R   $($C.dim)ETA$R $etaTxt   $($C.dim)heartbeat$R $hbAge ago"
            $lines.AddRange([string[]](Box "JOB  $($selJob.Name) on $($selJob.VM)" $jb $W ($jb.Count + 2)))
            # Leave room for the milestones panel and the button row.
            if ($MilestoneLog -and (Test-Path $MilestoneLog)) { $msH = [math]::Min($MilestoneLines + 2, 8) }
            $restH = $H - $lines.Count - $msH - 1
            if ($restH -lt 6 -and $msH) { $msH = [math]::Max(0, $msH - (6 - $restH)); if ($msH -lt 3) { $msH = 0 }; $restH = $H - $lines.Count - $msH - 1 }
            if ($restH -ge 4) {
                $leftW = [int][math]::Floor($W * 0.62); $rightW = $W - $leftW
                $tl = @(); if ($selJob.Progress) { $tl = @($selJob.Progress.tail) }
                $n = [math]::Max(1, $restH - 2)
                $maxScroll = [math]::Max(0, $tl.Count - $n); if ($script:LogScroll -gt $maxScroll) { $script:LogScroll = $maxScroll }
                $vis = @($tl | Select-Object -First ([math]::Max(0, $tl.Count - $script:LogScroll)) | Select-Object -Last $n | ForEach-Object { Color-Line " $_" })
                $script:LogBox = @{ Y1 = $lines.Count; Y2 = $lines.Count + $restH - 1; X2 = $leftW; Rows = $n }
                $sc = if ($script:LogScroll) { "  (scrolled up $($script:LogScroll), End to follow)" } else { '' }
                $lb = Box "LIVE LOG  $($selJob.Name)$sc" $vis $leftW $restH
                $fl = @(); if ($selJob.Progress) { $fl = @($selJob.Progress.failed | ForEach-Object { "$($C.bad)$_$R" }) }
                if (-not $fl.Count) { $fl = @("$($C.ok)no failures so far$R") }
                $rb = Box "FAILURES  $($jn.Fail)" @($fl | Select-Object -Last ($restH - 2)) $rightW $restH
                $lines.AddRange([string[]](Join-Columns $lb $rb))
            }
        }
    } else {
        $nowHead = @("$($C.dim)phase$R  $phaseTxt", $lastEv) + @($noteRows | Select-Object -First 2)
        $nowJobs = @($jobRows | Select-Object -First 4)
        $nowBody = $nowHead + $nowJobs + @("$($C.dim)VMs$R  $vmLine")
        $y0 = $lines.Count + 1 + $nowHead.Count
        for ($i = 0; $i -lt $nowJobs.Count; $i++) { if ($i -lt $script:JobList.Count) { Hit ($y0 + $i) 0 $W 'job' $i } }
        $lines.AddRange([string[]](Box 'NOW' $nowBody $W ($nowBody.Count + 2)))
        $run = $runs[$runSel]
        $sum = { param($p) [int](($run.Shards | Measure-Object $p -Sum).Sum) }
        $total = & $sum Total; $done = & $sum Done; $pass = & $sum Pass; $fail = & $sum Fail; $skip = & $sum Skip
        $running = @($run.Shards | Where-Object { -not $_.Outcome }).Count
        $endT = if ($run.Ended) { $run.Ended } else { $now }
        $elapsed = if ($run.Started) { ($endT - $run.Started).TotalSeconds } else { 0 }
        $frac = if ($total) { $done / $total } else { 0 }
        $state = if ($run.Finished) { "$($C.ok)$($B)FINISHED$R" } else { "$($C.acc)$($B)RUNNING$R" }
        $etaTxt = if ($run.Finished) { "$($C.ok)done$R" } else { "$B$(Format-Span $run.Eta)$R  $($C.dim)finish about $($now.AddSeconds($run.Eta).ToString('HH:mm'))$R" }
        $failTxt = if ($fail) { "$($C.bad)$fail fail$R" } else { "$($C.ok)0 fail$R" }
        $body = @(
            "$state   $($C.dim)shards in parallel$R $B$running$R of $($run.Shards.Count)   $($C.dim)on$R $((@($run.Shards | ForEach-Object { $_.VM }) -join ', '))",
            ((Gauge $frac ($W - 14)) + ('  {0,6:P1}' -f $frac)),
            "$($C.dim)done$R $B$done$R/$total   $($C.dim)left$R $B$($total - $done)$R   $($C.ok)$pass pass$R   $failTxt   $($C.dim)$skip skip$R",
            "$($C.dim)elapsed$R $B$(Format-Span $elapsed)$R   $($C.dim)ETA$R $etaTxt"
        )
        $lines.AddRange([string[]](Box "SWEEP  $($run.Id)" $body $W 6))

        $rows = @("$($C.dim)  {0,-2} {1,-12} {2,-26} {3,9} {4,5}  {5,-34} {6,7} {7,7}$R" -f '#', 'VM', 'progress', 'done', 'fail', 'running now', 'for', 'ETA')
        for ($i = 0; $i -lt $run.Shards.Count; $i++) {
            $s = $run.Shards[$i]
            $f = if ($s.Total) { $s.Done / $s.Total } else { 0 }
            $cur = if ($s.Outcome) { $s.Outcome } elseif ($s.Current) { $s.Current } else { '(between suites)' }
            if ($cur.Length -gt 34) { $cur = $cur.Substring(0, 33) + '~' }
            $for = if (-not $s.Outcome -and $s.Current -and $s.CurrentSince) { Format-Span ($now - $s.CurrentSince).TotalSeconds } else { '' }
            $eta = if ($s.Outcome) { 'done' } elseif ($null -ne $s.Eta) { Format-Span $s.Eta } else { '?' }
            $gc = if ($s.Fail) { $C.bad } elseif ($s.Outcome) { $C.ok } else { $C.gfull }
            $fc = if ($s.Fail) { $C.bad + ('{0,5}' -f $s.Fail) + $R } else { $C.dim + ('{0,5}' -f 0) + $R }
            $mark = if ($i -eq $shardSel -and $script:Focus -ne 'job') { $C.acc + '>' + $R } else { ' ' }
            $row = "$mark {0,-2} {1,-12} {2} {3,4}/{4,-4} {5}  {6,-34} {7,7} {8,7}" -f $s.Index, $s.VM, (Gauge $f 26 $gc), $s.Done, $s.Total, $fc, $cur, $for, $eta
            if ($i -eq $shardSel -and $script:Focus -ne 'job') { $row = $C.sel + $row.Replace($R, $R + $C.sel) }
            $rows += $row
        }
        for ($i = 0; $i -lt $run.Shards.Count; $i++) { Hit ($lines.Count + 2 + $i) 0 $W 'shard' $i }
        $lines.AddRange([string[]](Box 'SHARDS' $rows $W ($rows.Count + 2)))

        $msH = [math]::Min($MilestoneLines + 2, 9)
        $restH = $H - $lines.Count - $msH - 1
        if ($restH -lt 6) { $msH = [math]::Max(0, $msH - (6 - $restH)); $restH = $H - $lines.Count - $msH - 1 }
        $leftW = [int][math]::Floor($W * 0.58); $rightW = $W - $leftW
        $ss = $run.Shards[$shardSel]
        $n = [math]::Max(1, $restH - 2)
        if ($script:Focus -eq 'job' -and $selJob -and $selJob.Progress) { $src = @($selJob.Progress.tail); $lt = "LIVE LOG  job $($selJob.Name)" }
        else { $src = @($ss.Tail); $lt = "LIVE LOG  shard $($ss.Index) on $($ss.VM)" }
        $maxScroll = [math]::Max(0, $src.Count - $n); if ($script:LogScroll -gt $maxScroll) { $script:LogScroll = $maxScroll }
        if ($script:LogScroll) { $lt += "  (scrolled up $($script:LogScroll), End to follow)" }
        $tail = @($src | Select-Object -First ([math]::Max(0, $src.Count - $script:LogScroll)) | Select-Object -Last $n | ForEach-Object { Color-Line $_ })
        $script:LogBox = @{ Y1 = $lines.Count; Y2 = $lines.Count + $restH - 1; X2 = $leftW; Rows = $n }
        $left = Box $lt $tail $leftW $restH
        $fl = @($run.Shards | ForEach-Object { $sh = $_; $_.FailNames | ForEach-Object { "$($C.bad)s$($sh.Index)$R $_" } })
        if (-not $fl.Count) { $fl = @("$($C.ok)no failures so far$R") }
        $notes = @($run.Notes | Select-Object -Last 3 | ForEach-Object { $C.warn + $_ + $R })
        $rb = @($fl | Select-Object -Last ([math]::Max(1, $restH - 3 - $notes.Count)))
        if ($notes.Count) { $rb += ''; $rb += $notes }
        $right = Box "FAILURES  $fail" $rb $rightW $restH
        $lines.AddRange([string[]](Join-Columns $left $right))
    }
    if ($MilestoneLog -and (Test-Path $MilestoneLog)) {
        if (-not $msH) { $msH = [math]::Max(3, $H - $lines.Count - 1) }
        if ($msH -ge 3) {
            $ml = @((Read-Shared $MilestoneLog) -split "`r?`n" | Where-Object { $_ } | Select-Object -Last ($msH - 2) |
                ForEach-Object { if ($_ -match '^(\d\d:\d\d) (\S+)\s+(.*)$') { "$($C.dim)$($Matches[1])$R $($C.acc)$($Matches[2])$R $($Matches[3])" } else { $_ } })
            $lines.AddRange([string[]](Box "MILESTONES  $(Split-Path $MilestoneLog -Leaf)" $ml $W $msH))
        }
    }
    while ($lines.Count -lt $H - 1) { $lines.Add('') }
    # The button row is always the last row on screen (clicks map to it).
    while ($lines.Count -gt $H - 1) { $lines.RemoveAt($lines.Count - 1) }
    $armed = $script:QuitArm -and ((Get-Date) - $script:QuitArm).TotalSeconds -lt 3
    $btns = @(@('quit', $(if ($armed) { ' CLICK AGAIN TO QUIT ' } else { ' quit ' })), @('prev', ' prev '), @('next', ' next '), @('job', ' next job '), @('sweep', ' next sweep '), @('up', ' log up '), @('down', ' log down '), @('end', ' follow '), @('reload', ' reload '))
    $x = 1; $foot = ' '
    foreach ($b in $btns) {
        $col = if ($b[0] -eq 'quit' -and $armed) { "$esc[1;38;5;16;48;5;203m" } else { "$esc[38;5;16;48;5;110m" }
        $foot += "$col$($b[1])$R "
        Hit ($H - 1) $x ($x + $b[1].Length - 1) 'btn' $b[0]
        $x += $b[1].Length + 1
    }
    $hint = ' click a row to follow it, wheel scrolls the log; keys Up Down j Tab PgUp PgDn End r q'
    if ($x + $hint.Length -lt $W) { $foot += "$($C.dim)$hint$R" }
    $lines.Add($foot)
    return @($lines | Select-Object -First $H | ForEach-Object { Fit $_ $W })
}

# ---------------------------------------------------------------- input
# Mouse and keys come from ReadConsoleInput (mouse events need
# ENABLE_MOUSE_INPUT and quick edit off; conhost and Windows Terminal both
# deliver them that way). Each event is "K:<vk>:<char>" or
# "M:<x>:<y>:<buttons>:<flags>".
if (-not $Once -and -not ('PsmuxDashIn' -as [type])) {
    Add-Type -TypeDefinition @'
using System; using System.Runtime.InteropServices; using System.Collections.Generic;
public static class PsmuxDashIn {
    [StructLayout(LayoutKind.Explicit, CharSet = CharSet.Unicode)]
    public struct KEY { [FieldOffset(0)] public int Down; [FieldOffset(4)] public ushort Repeat; [FieldOffset(6)] public ushort Vk; [FieldOffset(8)] public ushort Scan; [FieldOffset(10)] public char Ch; [FieldOffset(12)] public uint Ctrl; }
    [StructLayout(LayoutKind.Sequential)]
    public struct MOUSE { public short X; public short Y; public uint Buttons; public uint Ctrl; public uint Flags; }
    [StructLayout(LayoutKind.Explicit)]
    public struct REC { [FieldOffset(0)] public ushort Type; [FieldOffset(4)] public KEY Key; [FieldOffset(4)] public MOUSE Mouse; }
    [DllImport("kernel32.dll")] static extern IntPtr GetStdHandle(int n);
    [DllImport("kernel32.dll")] static extern bool GetConsoleMode(IntPtr h, out uint m);
    [DllImport("kernel32.dll")] static extern bool SetConsoleMode(IntPtr h, uint m);
    [DllImport("kernel32.dll")] static extern bool GetNumberOfConsoleInputEvents(IntPtr h, out uint n);
    [DllImport("kernel32.dll", EntryPoint = "ReadConsoleInputW")] static extern bool ReadConsoleInput(IntPtr h, [Out] REC[] b, uint len, out uint read);
    static IntPtr h; static uint saved; static bool on;
    public static bool Enable() {
        h = GetStdHandle(-10);
        if (!GetConsoleMode(h, out saved)) return false;
        // + ENABLE_MOUSE_INPUT, ENABLE_WINDOW_INPUT, ENABLE_EXTENDED_FLAGS;
        // - ENABLE_QUICK_EDIT_MODE, ENABLE_VIRTUAL_TERMINAL_INPUT, line/echo.
        uint m = (saved | 0x0010u | 0x0008u | 0x0080u) & ~(0x0040u | 0x0200u | 0x0002u | 0x0004u);
        on = SetConsoleMode(h, m);
        return on;
    }
    public static void Restore() { if (on) SetConsoleMode(h, saved); }
    public static string[] Poll() {
        var list = new List<string>();
        uint n;
        if (!GetNumberOfConsoleInputEvents(h, out n) || n == 0) return list.ToArray();
        var b = new REC[n]; uint r;
        if (!ReadConsoleInput(h, b, n, out r)) return list.ToArray();
        for (int i = 0; i < r; i++) {
            if (b[i].Type == 1 && b[i].Key.Down != 0) list.Add("K:" + b[i].Key.Vk + ":" + (int)b[i].Key.Ch);
            else if (b[i].Type == 2) list.Add("M:" + b[i].Mouse.X + ":" + b[i].Mouse.Y + ":" + b[i].Mouse.Buttons + ":" + b[i].Mouse.Flags);
        }
        return list.ToArray();
    }
}
'@
}

# ---------------------------------------------------------------- loop
[Console]::OutputEncoding = [Text.Encoding]::UTF8
$runSel = 0; $shardSel = 0; $states = @(); $lastLoad = [datetime]::MinValue
$script:Focus = 'shard'; $script:JobSel = 0; $script:JobList = @(); $script:LogScroll = 0; $script:LogBox = $null; $script:QuitArm = $null
$script:Hits = [System.Collections.Generic.List[object]]::new()
$mouseOn = $false
if (-not $Once) {
    try { $mouseOn = [PsmuxDashIn]::Enable() } catch { $mouseOn = $false }
    # Any-event tracking so a terminal that reports mouse as VT sequences
    # (Windows Terminal with VT input) still sends it as input records.
    [Console]::Write("$esc[?1049h$esc[?25l")
}
$errLog = Join-Path $StatusDir 'tui-error.log'
$script:QuitAsked = $false
$script:LastError = ''
try {
    while (-not $script:QuitAsked) {
      # One frame and its input. An error in it is logged and the next frame
      # runs: no data or input surprise may close the window.
      try {
        if (((Get-Date) - $lastLoad).TotalSeconds -ge $RefreshSeconds) {
            $states = @(Get-ActiveRuns | ForEach-Object { Get-RunState $_ })
            $lastLoad = Get-Date
        }
        if ($runSel -ge $states.Count) { $runSel = 0 }
        $nSh = if ($states.Count) { $states[$runSel].Shards.Count } else { 0 }
        if ($shardSel -ge $nSh) { $shardSel = [math]::Max(0, $nSh - 1) }
        if ($Once) { $W = 140; $H = 45 } else {
            $W = try { $Host.UI.RawUI.WindowSize.Width } catch { 140 }
            $H = try { $Host.UI.RawUI.WindowSize.Height } catch { 45 }
        }
        $frame = Render $states $runSel $shardSel ($W - 1) $H
        if ($Once) { $frame -join "`n"; $script:QuitAsked = $true; continue }
        [Console]::Write("$esc[H" + ($frame -join "`n"))
        # Redraw every 500 ms (the clock, elapsed and ETA move on screen) and
        # at once after any key or click.
        $until = (Get-Date).AddMilliseconds(500)
        $acted = $false
        while ((Get-Date) -lt $until -and -not $acted) {
            $evs = @()
            if ($mouseOn) { $evs = [PsmuxDashIn]::Poll() }
            elseif ([Console]::KeyAvailable) { $k = [Console]::ReadKey($true); $evs = @("K:$([int]$k.Key):$([int]$k.KeyChar)") }
            foreach ($e in $evs) {
                $p = $e -split ':'
                $act = $null; $arg = $null
                if ($p[0] -eq 'K') {
                    $vk = [int]$p[1]; $ch = [char][int]$p[2]
                    $act = switch ($vk) { 38 { 'prev' } 40 { 'next' } 9 { 'sweep' } 33 { 'up' } 34 { 'down' } 35 { 'end' } 36 { 'home' } default { $null } }
                    if (-not $act) { $act = switch -CaseSensitive ("$ch".ToLower()) { 'r' { 'reload' } 'q' { 'quitnow' } 'j' { 'job' } 'k' { 'prevjob' } default { $null } } }
                } else {
                    $mx = [int]$p[1]; $my = [int]$p[2]; $btn = [uint32]$p[3]; $fl = [int]$p[4]
                    if ($fl -band 4) {
                        # Wheel: the high word of the button state is the signed delta.
                        # Signed by hand: [int16] of 0xFF88 (wheel down) throws an
                        # overflow, and that closed the window (2026-12-19).
                        $delta = [int](($btn -shr 16) -band 0xFFFF); if ($delta -ge 0x8000) { $delta -= 0x10000 }
                        $act = if ($delta -gt 0) { 'wheelup' } else { 'wheeldown' }
                    } elseif ($fl -eq 0 -and ($btn -band 1)) {
                        $h = @($script:Hits | Where-Object { $_.Y -eq $my -and $mx -ge $_.X1 -and $mx -le $_.X2 }) | Select-Object -First 1
                        if ($h) { switch ($h.Act) { 'shard' { $act = 'clickshard'; $arg = $h.Arg } 'job' { $act = 'clickjob'; $arg = $h.Arg } 'btn' { $act = $h.Arg } } }
                    }
                }
                if (-not $act) { continue }
                $acted = $true
                $page = if ($script:LogBox) { [math]::Max(1, $script:LogBox.Rows - 1) } else { 10 }
                switch ($act) {
                    'prev' { if ($script:Focus -eq 'job') { if ($script:JobSel -gt 0) { $script:JobSel-- } } elseif ($shardSel -gt 0) { $shardSel-- }; $script:LogScroll = 0 }
                    'next' { if ($script:Focus -eq 'job') { if ($script:JobSel -lt $script:JobList.Count - 1) { $script:JobSel++ } } elseif ($shardSel -lt $nSh - 1) { $shardSel++ }; $script:LogScroll = 0 }
                    'job' { if ($script:JobList.Count) { if ($script:Focus -eq 'job') { $script:JobSel = ($script:JobSel + 1) % $script:JobList.Count } else { $script:Focus = 'job' } }; $script:LogScroll = 0 }
                    'prevjob' { if ($script:JobList.Count) { $script:Focus = 'job'; $script:JobSel = ($script:JobSel - 1 + $script:JobList.Count) % $script:JobList.Count }; $script:LogScroll = 0 }
                    'sweep' { if ($states.Count) { $runSel = ($runSel + 1) % $states.Count; $shardSel = 0; $script:Focus = 'shard' }; $script:LogScroll = 0 }
                    'clickshard' { $shardSel = [int]$arg; $script:Focus = 'shard'; $script:LogScroll = 0 }
                    'clickjob' { $script:JobSel = [int]$arg; $script:Focus = 'job'; $script:LogScroll = 0 }
                    'up' { $script:LogScroll += $page }
                    'down' { $script:LogScroll = [math]::Max(0, $script:LogScroll - $page) }
                    'wheelup' { $script:LogScroll += 3 }
                    'wheeldown' { $script:LogScroll = [math]::Max(0, $script:LogScroll - 3) }
                    'end' { $script:LogScroll = 0 }
                    'home' { $script:LogScroll = 100000 }
                    'reload' { $lastLoad = [datetime]::MinValue }
                    'quitnow' { $script:QuitAsked = $true }
                    'quit' { if ($script:QuitArm -and ((Get-Date) - $script:QuitArm).TotalSeconds -lt 3) { $script:QuitAsked = $true } else { $script:QuitArm = Get-Date } }
                }
            }
            if (-not $acted) { Start-Sleep -Milliseconds 30 }
        }
      } catch {
        # The same error on every frame is logged once, or the log grows by
        # megabytes a day.
        $what = '{0} at {1}' -f $_.Exception.Message, $_.InvocationInfo.PositionMessage
        if ($what -ne $script:LastError) {
            $script:LastError = $what
            try { Add-Content -Path $errLog -Value ("[{0}] {1}" -f (Get-Date -Format 'yyyy-MM-dd HH:mm:ss'), $what) } catch { }
        }
        if ($Once) { throw }
        Start-Sleep -Milliseconds 500
      }
    }
    # A quit asked for on purpose: the launcher reads this and does not start
    # the window again (any other end of this script is a crash it restarts).
    if (-not $Once) { try { Set-Content -Path (Join-Path $StatusDir 'tui-quit.flag') -Value (Get-Date -Format s) } catch { } }
} finally {
    if ($vmJob) { Stop-Job $vmJob -ErrorAction SilentlyContinue; Remove-Job $vmJob -Force -ErrorAction SilentlyContinue }
    if (-not $Once) { [Console]::Write("$R$esc[?25h$esc[?1049l"); try { [PsmuxDashIn]::Restore() } catch { } }
}
