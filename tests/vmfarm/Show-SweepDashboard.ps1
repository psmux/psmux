<#
.SYNOPSIS
Live progress dashboard for sharded VM sweeps and the round's milestone log.

.DESCRIPTION
Redraws every -RefreshSeconds. Reads only files the sweep already writes
under %USERPROFILE%\.psmux-test-data\vmfarm\<run id>\ (orchestrator.log and
each shard's mirrored progress.log), so it never touches a VM or a psmux
server. For every active run (no merged_summary.txt yet, or finished in the
last -KeepFinishedMinutes) it shows an overall bar, elapsed, suites done and
left, pass/fail counts and an ETA, then one row per shard: VM, bar, done/total,
the suite running now and for how long, failures, and the shard's own ETA.

ETA: each shard's planned seconds come from its "Shard i/n: N suites,
estimated S s" line; done work is measured in planned seconds from
suite_durations.json, so the remaining time is (planned left) x (actual pace
so far / planned pace). The overall ETA is the slowest shard's.

-MilestoneLog adds the tail of a round's milestone log (agent steps, merges,
replies) under the sweep table, and is shown alone between sweeps.
#>
[CmdletBinding()]
param(
    [string]$FarmDir = (Join-Path $env:USERPROFILE '.psmux-test-data\vmfarm'),
    [string]$MilestoneLog,
    [string]$Title = 'psmux MASTER PROGRESS',
    [int]$RefreshSeconds = 5,
    [int]$KeepFinishedMinutes = 120,
    [int]$MilestoneLines = 12,
    [string]$DurationsFile = (Join-Path $PSScriptRoot 'suite_durations.json'),
    [switch]$Once,
    [string[]]$RunId
)
$ErrorActionPreference = 'Continue'
$Host.UI.RawUI.WindowTitle = $Title
$esc = [char]27
$roundStart = Get-Date

$durations = @{}
if (Test-Path $DurationsFile) {
    try {
        $j = Get-Content $DurationsFile -Raw | ConvertFrom-Json
        if ($j.PSObject.Properties['seconds']) { $j = $j.seconds }
        foreach ($p in $j.PSObject.Properties) {
            $v = $p.Value
            if ($v -is [psobject] -and $v.PSObject.Properties['Seconds']) { $v = $v.Seconds }
            elseif ($v -is [psobject] -and $v.PSObject.Properties['seconds']) { $v = $v.seconds }
            try { $durations[$p.Name] = [double]$v } catch { }
        }
    } catch { }
}
$defaultSuiteSec = if ($durations.Count) { ($durations.Values | Measure-Object -Average).Average } else { 40 }

function Format-Span([double]$sec) {
    if ($sec -lt 0 -or [double]::IsNaN($sec) -or [double]::IsInfinity($sec)) { return '--:--' }
    $t = [TimeSpan]::FromSeconds([math]::Round($sec))
    if ($t.TotalHours -ge 1) { return ('{0}h{1:00}m' -f [int][math]::Floor($t.TotalHours), $t.Minutes) }
    return ('{0}m{1:00}s' -f $t.Minutes, $t.Seconds)
}
function Get-Bar([double]$frac, [int]$width) {
    if ($frac -lt 0) { $frac = 0 } elseif ($frac -gt 1) { $frac = 1 }
    $full = [int][math]::Floor($frac * $width)
    return ('#' * $full) + ('.' * ($width - $full))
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

function Get-RunState($dir) {
    $orch = Join-Path $dir 'orchestrator.log'
    $text = Read-Shared $orch
    $lines = $text -split "`r?`n"
    $run = [ordered]@{ Id = Split-Path $dir -Leaf; Dir = $dir; Started = $null; Shards = @(); Finished = Test-Path (Join-Path $dir 'merged_summary.txt'); Ended = $null; Notes = @() }
    if ($lines.Count) { $run.Started = Get-LineTime $lines[0] }
    $run.Ended = $null
    if ($run.Finished) { $run.Ended = (Get-Item (Join-Path $dir 'merged_summary.txt')).LastWriteTime }
    $vmOf = @{}; $estOf = @{}; $outcome = @{}
    foreach ($l in $lines) {
        if ($l -match 'shard (\d+) started on (\S+) \((\d+) suites, est ([\d,]+) min') { $vmOf[[int]$Matches[1]] = $Matches[2]; $estOf[[int]$Matches[1]] = [double]($Matches[4] -replace ',', '') * 60 }
        elseif ($l -match 'shard (\d+) (finished|deadline-stopped) \(runner exit (-?\d+)\)') { $outcome[[int]$Matches[1]] = "$($Matches[2]) exit $($Matches[3])" }
        elseif ($l -match 'shard (\d+).*(FAILED TO START|runner died)') { $outcome[[int]$Matches[1]] = $Matches[2] }
        if ($l -cmatch 'STALL|DEADLINE|FAILED|died|did not stop') { $run.Notes += ($l -replace '^\[\d{4}-\d\d-\d\d ', '[') }
    }
    $shardDirs = Get-ChildItem $dir -Directory -Filter 'shard*' -ErrorAction SilentlyContinue | Sort-Object { [int]($_.Name -replace '\D', '') }
    $idx = @($vmOf.Keys) + @($shardDirs | ForEach-Object { [int]($_.Name -replace '\D', '') }) | Sort-Object -Unique
    foreach ($i in $idx) {
        $sh = [ordered]@{ Index = $i; VM = $vmOf[$i]; Total = 0; Done = 0; Pass = 0; Fail = 0; Skip = 0; FailNames = @(); Current = $null; CurrentSince = $null
            EstTotal = $estOf[$i]; EstDone = 0.0; ActualDone = 0.0; First = $null; Last = $null; Outcome = $outcome[$i]; LastLine = $null }
        $pl = Join-Path $dir "shard$i\progress.log"
        foreach ($l in ((Read-Shared $pl) -split "`r?`n")) {
            if (-not $l) { continue }
            $t = Get-LineTime $l
            if ($t) { if (-not $sh.First) { $sh.First = $t }; $sh.Last = $t }
            if ($l -match '\] Shard \d+/\d+: (\d+) suites, estimated ([\d,]+)s') { $sh.Total = [int]$Matches[1]; $sh.EstTotal = [double]($Matches[2] -replace ',', '') }
            elseif ($l -match '\] --- \[\d+/(\d+)\] Queuing') { if (-not $sh.Total) { $sh.Total = [int]$Matches[1] } }
            elseif ($l -match '\] START (\S+)') { $sh.Current = $Matches[1]; $sh.CurrentSince = $t }
            elseif ($l -match '\] (PASS|FAIL|TIMEOUT|ERROR|SKIP)\s+(test_\S+)(.*)$') {
                $st = $Matches[1]; $name = $Matches[2]; $rest = $Matches[3]
                $secs = if ($rest -match '\s([\d.]+)s(\s|$)') { [double]$Matches[1] } else { 0 }
                $sh.Done++
                switch ($st) { 'PASS' { $sh.Pass++ } 'SKIP' { $sh.Skip++ } default { $sh.Fail++; $sh.FailNames += "$name ($st)" } }
                $sh.EstDone += $(if ($durations.ContainsKey($name)) { $durations[$name] } else { $defaultSuiteSec })
                $sh.ActualDone += $secs
                if ($sh.Current -eq $name) { $sh.Current = $null }
                $sh.LastLine = "$st $name"
            }
        }
        $run.Shards += [pscustomobject]$sh
    }
    [pscustomobject]$run
}

function Show-Run($run, [int]$w) {
    $now = Get-Date
    $total = ($run.Shards | Measure-Object Total -Sum).Sum
    $done = ($run.Shards | Measure-Object Done -Sum).Sum
    $pass = ($run.Shards | Measure-Object Pass -Sum).Sum
    $fail = ($run.Shards | Measure-Object Fail -Sum).Sum
    $skip = ($run.Shards | Measure-Object Skip -Sum).Sum
    $running = @($run.Shards | Where-Object { -not $_.Outcome }).Count
    $endT = if ($run.Ended) { $run.Ended } else { $now }
    $elapsed = if ($run.Started) { ($endT - $run.Started).TotalSeconds } else { 0 }
    $etaMax = 0.0
    foreach ($s in $run.Shards) {
        $s | Add-Member -NotePropertyName Eta -NotePropertyValue $null -Force
        if ($s.Outcome) { $s.Eta = 0; continue }
        if (-not $s.EstTotal) { continue }
        $pace = if ($s.EstDone -gt 60 -and $s.First) { (($now - $s.First).TotalSeconds) / $s.EstDone } else { 1.0 }
        if ($pace -lt 0.3) { $pace = 0.3 } elseif ($pace -gt 4) { $pace = 4 }
        $left = [math]::Max(0, $s.EstTotal - $s.EstDone)
        $s.Eta = $left * $pace
        if ($s.Eta -gt $etaMax) { $etaMax = $s.Eta }
    }
    $frac = if ($total) { $done / $total } else { 0 }
    $state = if ($run.Finished) { "${esc}[32mFINISHED${esc}[0m" } else { "${esc}[36mRUNNING${esc}[0m" }
    "${esc}[1mSWEEP $($run.Id)${esc}[0m  $state  shards running in parallel: $running of $($run.Shards.Count)"
    $barW = [math]::Max(20, $w - 40)
    $failTxt = if ($fail) { "${esc}[31m$fail fail${esc}[0m" } else { '0 fail' }
    ('  [{0}] {1,5:P1}' -f (Get-Bar $frac $barW), $frac)
    ('  done {0}/{1} suites, left {2}   {3} pass, {4}, {5} skip' -f $done, $total, ($total - $done), $pass, $failTxt, $skip)
    $etaTxt = if ($run.Finished) { 'done' } else { (Format-Span $etaMax) + '  (finish ~' + $now.AddSeconds($etaMax).ToString('HH:mm') + ')' }
    ('  elapsed {0}   ETA {1}' -f (Format-Span $elapsed), $etaTxt)
    ''
    '  shard  VM              progress                    done/total  fail  now running                          for     ETA'
    foreach ($s in $run.Shards) {
        $f = if ($s.Total) { $s.Done / $s.Total } else { 0 }
        $cur = if ($s.Outcome) { $s.Outcome } elseif ($s.Current) { $s.Current } else { '(between suites)' }
        if ($cur.Length -gt 36) { $cur = $cur.Substring(0, 35) + '~' }
        $for = if (-not $s.Outcome -and $s.Current -and $s.CurrentSince) { Format-Span ($now - $s.CurrentSince).TotalSeconds } else { '' }
        $eta = if ($s.Outcome) { 'done' } elseif ($null -ne $s.Eta) { Format-Span $s.Eta } else { '?' }
        $fc = if ($s.Fail) { "${esc}[31m{0,4}${esc}[0m" -f $s.Fail } else { '{0,4}' -f 0 }
        ('  {0,-5}  {1,-14}  [{2}] {3,5}/{4,-5}  {5}  {6,-36} {7,-7} {8}' -f $s.Index, $s.VM, (Get-Bar $f 24), $s.Done, $s.Total, $fc, $cur, $for, $eta)
    }
    $fails = @($run.Shards | ForEach-Object { $sh = $_; $_.FailNames | ForEach-Object { "s$($sh.Index) $_" } })
    if ($fails.Count) {
        ''
        "  ${esc}[31mfailures:${esc}[0m"
        $fails | Select-Object -Last 10 | ForEach-Object { "    $_" }
    }
    if ($run.Notes.Count) {
        ''
        '  orchestrator notes:'
        $run.Notes | Select-Object -Last 4 | ForEach-Object { "    ${esc}[33m$_${esc}[0m" }
    }
    ''
}

try { [Console]::CursorVisible = $false } catch { }
while ($true) {
    $w = try { $Host.UI.RawUI.WindowSize.Width } catch { 120 }
    $out = New-Object System.Collections.Generic.List[string]
    $now = Get-Date
    $out.Add("${esc}[1m$Title${esc}[0m   $($now.ToString('HH:mm:ss'))   window up $(Format-Span ($now - $roundStart).TotalSeconds)   refresh ${RefreshSeconds}s")
    $out.Add('=' * [math]::Min($w - 1, 140))
    $runs = @()
    if (Test-Path $FarmDir) {
        foreach ($d in (Get-ChildItem $FarmDir -Directory | Sort-Object LastWriteTime -Descending | Select-Object -First 8)) {
            $orch = Join-Path $d.FullName 'orchestrator.log'
            if (-not (Test-Path $orch)) { continue }
            $fin = Join-Path $d.FullName 'merged_summary.txt'
            $recent = (Get-Item $orch).LastWriteTime -gt $now.AddMinutes(-$KeepFinishedMinutes)
            if (-not (Test-Path $fin)) { if ((Get-Item $orch).LastWriteTime -gt $now.AddHours(-12)) { $runs += $d.FullName } }
            elseif ((Get-Item $fin).LastWriteTime -gt $now.AddMinutes(-$KeepFinishedMinutes)) { $runs += $d.FullName }
        }
    }
    if ($RunId) { $runs = @($RunId | ForEach-Object { Join-Path $FarmDir $_ }) }
    if ($runs.Count -eq 0) { $out.Add('No sweep running. Phase: individual issue work (see milestones).'); $out.Add('') }
    foreach ($r in $runs) { foreach ($l in (Show-Run (Get-RunState $r) $w)) { $out.Add($l) } }
    if ($MilestoneLog -and (Test-Path $MilestoneLog)) {
        $out.Add("${esc}[1mMILESTONES${esc}[0m ($(Split-Path $MilestoneLog -Leaf))")
        $ml = @((Read-Shared $MilestoneLog) -split "`r?`n" | Where-Object { $_ })
        foreach ($l in ($ml | Select-Object -Last $MilestoneLines)) {
            $max = [math]::Max(40, $w - 3)
            $out.Add('  ' + $(if ($l.Length -gt $max) { $l.Substring(0, $max - 1) + '~' } else { $l }))
        }
    }
    [Console]::Write("${esc}[H${esc}[2J" + ($out -join "`n"))
    if ($Once) { try { [Console]::CursorVisible = $true } catch { }; break }
    Start-Sleep -Seconds $RefreshSeconds
}
