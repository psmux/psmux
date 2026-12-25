<#
.SYNOPSIS
Run tests\run_all_tests.ps1 sharded across the farm VMs and merge the results.

.DESCRIPTION
For each shard VM: restore its "clean" checkpoint, copy in the psmux, tmux and
pmux binaries currently installed on the host (~\.cargo\bin) and this tests
tree, then start run_all_tests.ps1 -ShardIndex i -ShardCount n on the VM's
interactive desktop (Normal priority, PSMUX_TEST_SANDBOX=1, which is only ever
set inside the VM). While the shards run, each shard's progress.log is mirrored
to the host and its result lines are echoed; a shard whose progress.log has not
changed for -StallMinutes prints a STALL line. A shard past its deadline is
asked to stop through the runner's stop flag, then turned off. Finally every
shard's run folder and metrics are copied to
%USERPROFILE%\.psmux-test-data\vmfarm\<run id>\ and one merged summary is
printed and written there (merged_summary.txt, merged_results.jsonl).

Suites listed in host_only_suites.txt (timing gates, WSL) are excluded from the
shards unless -IncludeHostOnly; -ListHostOnly prints the -Only regex to run
them on the host.

PERF PHASE. After the shards finish, the perf group (run_all_tests.ps1
-PerfOnly: launch, keystroke, creation, idle CPU, memory, and psmux against
Windows Terminal and WezTerm) runs on ONE VM (-PerfVM, default the first shard
VM), restored to 'clean' first and alone on the host, so no shard competes for
the CPU it is timing. The portable Windows Terminal zip in
C:\vmfarm\installers is unpacked into that guest when it has no wt.exe. The
run folder lands in <run id>\perf\, every metrics JSON is also copied to
%USERPROFILE%\.psmux-test-data\metrics\vmfarm\ (kept apart from the host's
own runs), and tests\perf_compare.ps1 prints the leaderboard and the trend
against the previous farm runs into <run id>\perf\perf_compare.txt. Perf
results are reported in the merged summary but do not change the exit code.
-SkipPerf opts out; a sweep given -Only or -IncludeHostOnly skips it too.

.EXAMPLE
.\Invoke-ShardedSweep.ps1                          # full sweep, 5 Windows 11 shards
.\Invoke-ShardedSweep.ps1 -Os w10                  # same on the Windows 10 shard set
.\Invoke-ShardedSweep.ps1 -Only '^test_(all|tmux_compat)$' -ShardCount 2
#>
[CmdletBinding()]
param(
    [ValidateSet('w11', 'w10')] [string]$Os = 'w11',
    [int]$ShardCount = 5,
    [string[]]$VMNames,                 # default: psmux-s1..N (w11) or psmux-w10-s1..N (w10)
    [string]$Only,
    [string]$Exclude,                   # extra exclusions, OR'd with the host only list
    [switch]$IncludeHostOnly,
    [string]$BinDir = (Join-Path $env:USERPROFILE '.cargo\bin'),
    [string]$TestsDir = (Join-Path $PSScriptRoot '..'),
    [string]$RunnerArgs = '',           # extra arguments for run_all_tests.ps1
    [ValidateSet('default', 'shared')] [string]$ServerMode = 'default',  # shared: every suite runs with PSMUX_SERVER_MODE=shared (#798)
    [double]$DeadlineFactor = 1.6,      # deadline = estimate * factor + DeadlineSlackMinutes
    [int]$DeadlineSlackMinutes = 30,
    [int]$DeadlineMinutes = 0,          # fixed per shard deadline (overrides the estimate)
    [int]$StallMinutes = 20,
    [int]$PollSeconds = 30,
    [string]$RunId = (Get-Date -Format 'yyyy-MM-dd_HH-mm-ss'),
    [switch]$KeepNetwork,              # leave the guests' NIC connected (default: unplugged for the run)
    [switch]$KeepRunning,              # leave the shard VMs running afterwards (default: saved, to free host RAM and CPU)
    [switch]$ListHostOnly,
    [switch]$PlanOnly,
    [switch]$NoTui,                     # do not open the progress window
    [switch]$SkipPerf,                  # do not run the perf group on one VM after the shards
    [string]$PerfVM = '',               # the VM for the perf group (default: the first shard VM)
    [int]$PerfDeadlineMinutes = 240
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'FarmCommon.ps1')
. (Join-Path $PSScriptRoot 'ShardPlan.ps1')

$TestsDir = (Resolve-Path $TestsDir).Path
$hostOnly = @(Get-Content (Join-Path $PSScriptRoot 'host_only_suites.txt') | ForEach-Object { ($_ -replace '#.*$', '').Trim() } | Where-Object { $_ })
$hostOnlyRegex = '^(' + (($hostOnly | ForEach-Object { [regex]::Escape($_) }) -join '|') + ')$'
if ($ListHostOnly) { $hostOnlyRegex; return }

$excludeParts = @()
if (-not $IncludeHostOnly) { $excludeParts += $hostOnlyRegex }
if ($Exclude) { $excludeParts += "(?:$Exclude)" }
$excludeRegex = ($excludeParts | ForEach-Object { "(?:$_)" }) -join '|'

if (-not $VMNames) {
    $VMNames = @(1..$ShardCount | ForEach-Object { if ($Os -eq 'w11') { "psmux-s$_" } else { "psmux-w10-s$_" } })
}
if ($VMNames.Count -ne $ShardCount) { throw "-VMNames has $($VMNames.Count) names for $ShardCount shards" }

# The same plan the runner computes inside each VM, for the estimates and deadlines.
$suites = @(Get-ChildItem (Join-Path $TestsDir 'test_*.ps1') | ForEach-Object BaseName | Sort-Object)
if ($Only) { $suites = @($suites | Where-Object { $_ -match $Only }) }
if ($excludeRegex) { $suites = @($suites | Where-Object { $_ -notmatch $excludeRegex }) }
$durations = Read-SuiteDurations (Join-Path $TestsDir 'vmfarm\suite_durations.json')
$plan = @(Get-ShardPlan -Suites $suites -ShardCount $ShardCount -Durations $durations)
Write-Host ("Plan: {0} suites over {1} shards ({2}); excluded host only: {3}" -f $suites.Count, $ShardCount, $Os, $(if ($IncludeHostOnly) { 'no' } else { $hostOnly.Count })) -ForegroundColor Cyan
foreach ($p in $plan) { Write-Host ("  shard {0} on {1}: {2} suites, est {3:N1} min" -f $p.Index, $VMNames[$p.Index - 1], $p.Suites.Count, ($p.Seconds / 60)) }
if ($PlanOnly) { return }

$out = Join-Path $script:FarmDataDir $RunId
New-Item -ItemType Directory -Force $out | Out-Null
$log = Join-Path $out 'orchestrator.log'
function Say([string]$m, [string]$color = 'Gray') {
    $l = "[{0}] {1}" -f (Get-Date -Format 'yyyy-MM-dd HH:mm:ss'), $m
    Add-Content -Path $log -Value $l
    Write-Host $l -ForegroundColor $color
}
Say "run $RunId, results in $out"
# r27: no sweep between 2026-12-10 and 12-15 ran the perf phase, because they
# were started from the broker's copy of this script (C:\ProgramData\
# psmux-vmbroker-r25\vmfarm, copied 12-10 before the phase merged) and the log
# never said so. Name the script and the phase up front.
Say ("sweep script {0}; perf phase {1}" -f $PSCommandPath, $(if ($SkipPerf) { 'off (-SkipPerf)' } elseif ($Only) { 'off (-Only)' } elseif ($IncludeHostOnly) { 'off (-IncludeHostOnly)' } else { 'ON after the shards (run_all_tests -PerfOnly on one VM)' }))
if (-not $NoTui) { try { $tuiPid = Start-ProgressTui; Say "progress window pid $tuiPid (Show-SweepDashboard.ps1)" } catch { Say "progress window not opened: $($_.Exception.Message)" 'DarkYellow' } }

foreach ($b in 'psmux.exe', 'tmux.exe', 'pmux.exe') { if (-not (Test-Path (Join-Path $BinDir $b))) { throw "missing $b in $BinDir" } }
$binVer = & (Join-Path $BinDir 'psmux.exe') -V 2>&1
Say "binaries from $BinDir ($binVer)"

# One zip of the tests tree (thousands of small files copy far faster as one).
$zip = Join-Path $out 'tests.zip'
Compress-Archive -Path (Join-Path $TestsDir '*') -DestinationPath $zip -CompressionLevel Fastest -Force
Say ("tests tree zipped: {0:N1} MB" -f ((Get-Item $zip).Length / 1MB))
# Some suites also read the repo next to tests (..\src, ..\docs, ..\crates,
# ..\Cargo.toml) to check code or docs, so the guest gets those too, laid out
# as in the repo under C:\psmux. Never target, .git or agent worktrees.
$repoRoot = Split-Path (Resolve-Path $TestsDir).Path -Parent
# test_issue226_full_proof needs key_diag.exe and the guests have no Rust, so
# build it here when a cleaned target tree no longer has it.
if (-not (Test-Path (Join-Path $repoRoot 'target\debug\examples\key_diag.exe'))) {
    Say 'building key_diag example (missing from target\debug\examples)'
    Push-Location $repoRoot
    try { & cargo build --example key_diag 2>&1 | Select-Object -Last 2 | ForEach-Object { Say "  $_" } } finally { Pop-Location }
}
$ctxItems = @('src', 'docs', 'crates', 'tests-rs', 'assets', 'scripts', '.github', 'Cargo.toml', 'Cargo.lock', 'README.md', 'build.rs') |
    ForEach-Object { Join-Path $repoRoot $_ } | Where-Object { Test-Path $_ }
$ctxZip = Join-Path $out 'repo.zip'
if ($ctxItems) {
    Compress-Archive -Path $ctxItems -DestinationPath $ctxZip -CompressionLevel Fastest -Force
    Say ("repo context zipped: {0:N1} MB" -f ((Get-Item $ctxZip).Length / 1MB))
}

# ---- reset and start every shard VM in parallel ----
foreach ($vm in $VMNames) {
    if (-not (Get-VMSnapshot -VMName $vm -Name 'clean' -ErrorAction SilentlyContinue)) { throw "$vm has no 'clean' checkpoint" }
}
# Lease every VM the sweep uses (the shards and the perf VM) for the whole
# run, with the same Global\psmux-farm-vm-<name> mutex Invoke-InVM takes. The
# sweep used to restore and use them without it, so an agent's Invoke-InVM job
# could lease a sweep VM mid run and restore its checkpoint: r27final2 lost
# shard 1 and shard 2 that way. A VM an agent holds now makes the sweep wait
# for it, and an agent's job waits for the sweep. A sweep that dies leaves
# abandoned mutexes, which the next caller simply takes.
$sweepLeases = @()
foreach ($vm in (@($VMNames) + @($PerfVM) | Where-Object { $_ } | Select-Object -Unique)) {
    Say "leasing $vm for the sweep"
    $sweepLeases += Enter-FarmVM -Name $vm -Job "sweep-$RunId" -TimeoutSec 7200
}
$VMNames | ForEach-Object -Parallel {
    Restore-VMSnapshot -VMName $_ -Name 'clean' -Confirm:$false
    if ((Get-VM -Name $_).State -ne 'Running') { Start-VM -Name $_ }
    # No network during the run: nothing in the guest can start downloading
    # updates, and the suites only use loopback. PowerShell Direct needs none.
    if (-not $using:KeepNetwork) { Get-VMNetworkAdapter -VMName $_ | Disconnect-VMNetworkAdapter }
} -ThrottleLimit $ShardCount
Say "checkpoints restored, VMs running"
# The guest runner's environment: the sandbox flag, plus PSMUX_SERVER_MODE for a
# shared mode sweep (every suite then talks to one server per namespace, #798).
# PSMUX_ALLOW_DESTRUCTIVE_TESTS: a guest is put back to its checkpoint before and
# after a run, so the suites that ask for a disposable machine have one.
$guestEnv = @{ PSMUX_TEST_SANDBOX = '1'; PSMUX_ALLOW_DESTRUCTIVE_TESTS = '1' }
if ($ServerMode -eq 'shared') { $guestEnv['PSMUX_SERVER_MODE'] = 'shared' }
Say "server mode: $ServerMode"
# About 40 suites run a second time against OpenConsole when they are told where
# it is, and skip that half without a word on the result line when they are not:
# no sweep up to round 30 told them. The files are conpty.dll and OpenConsole.exe
# (x64) from the Microsoft.Windows.Console.ConPTY package on nuget.org.
$conptyDir = Get-ChildItem (Join-Path $env:USERPROFILE '.psmux-test-data\conpty') -Directory -ErrorAction SilentlyContinue |
    Where-Object { (Test-Path "$($_.FullName)\conpty.dll") -and (Test-Path "$($_.FullName)\OpenConsole.exe") } |
    Sort-Object { [version]($_.Name -replace '[^0-9.]') } | Select-Object -Last 1
if ($conptyDir) { $guestEnv['PSMUX_CONPTY_DIR_FOR_TEST'] = $guestEnv['PSMUX_TEST_CONPTY_DIR'] = 'C:\psmux-conpty'; Say "OpenConsole $($conptyDir.Name) for the suites that take it" }
else { Say "no OpenConsole under ~\.psmux-test-data\conpty: about 40 suites will SKIP their OpenConsole half" 'Yellow' }

# Lay out C:\psmux in a guest: the tests tree, the repo context, the binaries
# under test and the prebuilt example helpers, as every shard and the perf
# phase need them.
function Initialize-FarmGuestTree($s) {
    Invoke-Command -Session $s { Remove-Item C:\psmux -Recurse -Force -ErrorAction SilentlyContinue; New-Item -ItemType Directory -Force C:\psmux\tests, C:\psmux\target\release | Out-Null }
    Copy-Item $zip -Destination 'C:\psmux\tests.zip' -ToSession $s
    if ($conptyDir) {
        Invoke-Command -Session $s { New-Item -ItemType Directory -Force C:\psmux-conpty | Out-Null }
        foreach ($f in 'conpty.dll', 'OpenConsole.exe') { Copy-Item (Join-Path $conptyDir.FullName $f) -Destination "C:\psmux-conpty\$f" -ToSession $s }
    }
    if (Test-Path $ctxZip) {
        Copy-Item $ctxZip -Destination 'C:\psmux\repo.zip' -ToSession $s
        Invoke-Command -Session $s { Expand-Archive C:\psmux\repo.zip -DestinationPath C:\psmux -Force; Remove-Item C:\psmux\repo.zip }
    }
    foreach ($b in 'psmux.exe', 'tmux.exe', 'pmux.exe') { Copy-Item (Join-Path $BinDir $b) -Destination "C:\psmux\target\release\$b" -ToSession $s }
    # Symbols for the idle suite's per thread stacks, when the build has them.
    if (Test-Path (Join-Path $BinDir 'psmux.pdb')) { Copy-Item (Join-Path $BinDir 'psmux.pdb') -Destination 'C:\psmux\target\release\psmux.pdb' -ToSession $s }
    # Suites that need a small diag helper (key_diag, enter_diag, ...) look in
    # (key_diag itself is built on the host before this loop if it is missing.)
    # target\<profile>\examples and would otherwise try to cargo build it; the
    # guests have no Rust, so copy the prebuilt helpers from the host repo.
    foreach ($prof in 'debug', 'release') {
        $exDir = Join-Path $repoRoot "target\$prof\examples"
        $exes = @(Get-ChildItem $exDir -Filter '*.exe' -File -ErrorAction SilentlyContinue | Where-Object { $_.BaseName -notmatch '-[0-9a-f]{16}$' })
        if ($exes) {
            Invoke-Command -Session $s -ArgumentList $prof { param($p) New-Item -ItemType Directory -Force "C:\psmux\target\$p\examples" | Out-Null }
            foreach ($x in $exes) { Copy-Item $x.FullName -Destination "C:\psmux\target\$prof\examples\$($x.Name)" -ToSession $s }
        }
    }
    # Some suites look only where cargo install puts psmux, so put it there too.
    $guestCargoBin = Invoke-Command -Session $s { $d = Join-Path $env:USERPROFILE '.cargo\bin'; New-Item -ItemType Directory -Force $d | Out-Null; $d }
    foreach ($b in 'psmux.exe', 'tmux.exe', 'pmux.exe') { Copy-Item (Join-Path $BinDir $b) -Destination (Join-Path $guestCargoBin $b) -ToSession $s }
    Invoke-Command -Session $s { Expand-Archive C:\psmux\tests.zip -DestinationPath C:\psmux\tests -Force; Remove-Item C:\psmux\tests.zip
        Remove-Item (Join-Path $env:TEMP 'psmux-test-logs') -Recurse -Force -ErrorAction SilentlyContinue }
}

$shards = @()
for ($i = 1; $i -le $ShardCount; $i++) {
    $vm = $VMNames[$i - 1]
    try {
    Wait-FarmGuest -Name $vm -TimeoutSec 600 | Out-Null
    $s = New-FarmSession $vm
    Initialize-FarmGuestTree $s
    $argline = "-ShardIndex $i -ShardCount $ShardCount"
    if ($Only) { $argline += " -Only '$($Only -replace "'", "''")'" }
    if ($excludeRegex) { $argline += " -Exclude '$($excludeRegex -replace "'", "''")'" }
    if ($RunnerArgs) { $argline += " $RunnerArgs" }
    $task = Start-FarmDesktopJob -Session $s -GuestScript 'C:\psmux\tests\run_all_tests.ps1' -WorkDir 'C:\vmfarm-shard' -Arguments $argline `
        -Environment $guestEnv -NoRedirect -TaskName 'vmfarm-shard'
    $est = $plan[$i - 1].Seconds
    $deadlineMin = if ($DeadlineMinutes -gt 0) { $DeadlineMinutes } else { [math]::Ceiling($est / 60 * $DeadlineFactor + $DeadlineSlackMinutes) }
    $dir = Join-Path $out "shard$i"
    New-Item -ItemType Directory -Force $dir | Out-Null
    $shards += [pscustomobject]@{
        Index = $i; VM = $vm; Session = $s; Started = Get-Date; Deadline = (Get-Date).AddMinutes($deadlineMin)
        DeadlineMin = $deadlineMin; Dir = $dir; GuestRunDir = $null; ProgressLen = 0; LastChange = Get-Date
        Done = $false; ExitCode = $null; Outcome = 'running'; Finished = $null; StallReported = $false; StopSent = $null
    }
    Say ("shard {0} started on {1} ({2} suites, est {3:N0} min, deadline {4} min)" -f $i, $vm, $plan[$i - 1].Suites.Count, ($est / 60), $deadlineMin) 'Cyan'
    } catch {
        Say ("shard {0} on {1} FAILED TO START: {2}" -f $i, $vm, $_.Exception.Message) 'Red'
        $dir = Join-Path $out "shard$i"; New-Item -ItemType Directory -Force $dir | Out-Null
        $shards += [pscustomobject]@{ Index = $i; VM = $vm; Session = $null; Started = Get-Date; Deadline = Get-Date; DeadlineMin = 0; Dir = $dir
            GuestRunDir = $null; ProgressLen = 0; LastChange = Get-Date; Done = $true; ExitCode = $null; Outcome = 'start-failed'; Finished = Get-Date; StallReported = $false; StopSent = $null }
    }
}

function Get-GuestState($sh) {
    Invoke-Command -Session $sh.Session -ArgumentList $sh.GuestRunDir, $sh.ProgressLen -ScriptBlock {
        param($runDir, $from)
        $r = @{ RunDir = $runDir; Delta = ''; Len = $from; Exit = $null }
        if (-not $runDir) {
            $lf = Join-Path $env:TEMP 'psmux-test-logs\latest_run.txt'
            if (Test-Path $lf) { $r.RunDir = Join-Path $env:TEMP ('psmux-test-logs\' + (Get-Content $lf -Raw).Trim()) }
        }
        if ($r.RunDir) {
            $p = Join-Path $r.RunDir 'progress.log'
            if (Test-Path $p) {
                $fs = [IO.File]::Open($p, 'Open', 'Read', 'ReadWrite')
                try {
                    if ($fs.Length -gt $from) {
                        $fs.Seek($from, 'Begin') | Out-Null
                        $buf = [byte[]]::new($fs.Length - $from); $n = $fs.Read($buf, 0, $buf.Length)
                        $r.Delta = [Text.Encoding]::UTF8.GetString($buf, 0, $n); $r.Len = $from + $n
                    }
                } finally { $fs.Close() }
            }
        }
        $e = 'C:\vmfarm-shard\exit.txt'
        if (Test-Path $e) { $r.Exit = (Get-Content $e -Raw).Trim() }
        $t = Get-ScheduledTask -TaskName 'vmfarm-shard' -ErrorAction SilentlyContinue
        $r.TaskState = if ($t) { [string]$t.State } else { 'missing' }
        $r
    }
}

function Reopen($sh) {
    try { Remove-PSSession $sh.Session -ErrorAction SilentlyContinue } catch { }
    $sh.Session = New-FarmSession $sh.VM
}

# ---- monitor ----
# Polls every run in $runs (the shards, later the perf run) until each has an
# exit code, died, or passed its deadline.
function Watch-FarmRuns($runs) {
while (@($runs | Where-Object { -not $_.Done }).Count -gt 0) {
    foreach ($sh in ($runs | Where-Object { -not $_.Done })) {
        $st = $null
        try { $st = Get-GuestState $sh } catch {
            Say ("shard {0}: guest query failed ({1}); reopening session" -f $sh.Index, $_.Exception.Message) 'DarkYellow'
            try { Reopen $sh } catch { }
        }
        $now = Get-Date
        if ($st) {
            if ($st.RunDir -and -not $sh.GuestRunDir) { $sh.GuestRunDir = $st.RunDir }
            if ($st.Delta) {
                [IO.File]::AppendAllText((Join-Path $sh.Dir 'progress.log'), $st.Delta)
                $sh.ProgressLen = $st.Len; $sh.LastChange = $now; $sh.StallReported = $false
                foreach ($line in ($st.Delta -split "`r?`n")) {
                    if ($line -match '\]\s(PASS|FAIL|TIMEOUT|ERROR)\s') {
                        $c = if ($Matches[1] -eq 'PASS') { 'DarkGreen' } else { 'Red' }
                        Write-Host ("[s{0}] {1}" -f $sh.Index, ($line -replace '^\[[^\]]+\]\s*', '')) -ForegroundColor $c
                    }
                }
            }
            if ($null -ne $st.Exit -and "$($st.Exit)" -ne '') {
                $sh.Done = $true; $sh.ExitCode = [int]$st.Exit; $sh.Finished = $now
                $sh.Outcome = if ($sh.StopSent) { 'deadline-stopped' } else { 'finished' }
                Say ("shard {0} {1} (runner exit {2}) after {3:N1} min" -f $sh.Index, $sh.Outcome, $sh.ExitCode, ($now - $sh.Started).TotalMinutes) 'Cyan'
                continue
            }
            if ($st.TaskState -ne 'Running' -and ($now - $sh.Started).TotalSeconds -gt 60) {
                $sh.Done = $true; $sh.Finished = $now; $sh.Outcome = 'runner-died'
                Say ("shard {0}: the desktop task is {1} but wrote no exit code; the runner died" -f $sh.Index, $st.TaskState) 'Red'
                continue
            }
        }
        $idle = ($now - $sh.LastChange).TotalMinutes
        if ($idle -ge $StallMinutes -and -not $sh.StallReported) {
            Say ("STALL shard {0} on {1}: progress.log unchanged for {2:N0} min" -f $sh.Index, $sh.VM, $idle) 'Yellow'
            $sh.StallReported = $true
        }
        if ($now -gt $sh.Deadline) {
            if (-not $sh.StopSent) {
                Say ("DEADLINE shard {0} on {1} after {2} min: asking the runner to stop" -f $sh.Index, $sh.VM, $sh.DeadlineMin) 'Red'
                try { Invoke-Command -Session $sh.Session { Set-Content (Join-Path $env:TEMP 'psmux-teststop.flag') 'vmfarm deadline' } } catch { }
                $sh.StopSent = $now
            } elseif (($now - $sh.StopSent).TotalMinutes -ge 5) {
                Say ("shard {0} did not stop within 5 min of the stop flag; collecting what exists" -f $sh.Index) 'Red'
                $sh.Done = $true; $sh.Outcome = 'deadline-killed'; $sh.Finished = $now
            }
        }
    }
    if (@($runs | Where-Object { -not $_.Done }).Count -gt 0) { Start-Sleep -Seconds $PollSeconds }
}
}
Watch-FarmRuns $shards

# ---- collect ----
function Save-FarmRunResults($sh) {
    try {
        try { Invoke-Command -Session $sh.Session { 1 } | Out-Null } catch { Reopen $sh }
        if ($sh.GuestRunDir) {
            Copy-Item -FromSession $sh.Session -Path $sh.GuestRunDir -Destination (Join-Path $sh.Dir 'run') -Recurse -Force
        }
        $hasMetrics = Invoke-Command -Session $sh.Session { Test-Path (Join-Path $env:USERPROFILE '.psmux-test-data\metrics') }
        if ($hasMetrics) {
            $gm = Invoke-Command -Session $sh.Session { Join-Path $env:USERPROFILE '.psmux-test-data\metrics' }
            Copy-Item -FromSession $sh.Session -Path $gm -Destination (Join-Path $sh.Dir 'metrics') -Recurse -Force
        }
        Invoke-Command -Session $sh.Session { Unregister-ScheduledTask -TaskName 'vmfarm-shard' -Confirm:$false -ErrorAction SilentlyContinue }
    } catch { Say ("shard {0}: collect failed: {1}" -f $sh.Index, $_.Exception.Message) 'Red' }
    if ($sh.Outcome -eq 'deadline-killed') { Stop-VM -Name $sh.VM -TurnOff -Force -ErrorAction SilentlyContinue }
    try { Remove-PSSession $sh.Session } catch { }
}
foreach ($sh in $shards) { Save-FarmRunResults $sh }

# ---- merge ----
$all = @()
foreach ($sh in $shards) {
    $rj = Join-Path $sh.Dir 'run\results.jsonl'
    $recs = @()
    if (Test-Path $rj) { $recs = @(Get-Content $rj | Where-Object { $_.Trim() } | ForEach-Object { $_ | ConvertFrom-Json }) }
    foreach ($r in $recs) {
        $hostLog = if ($r.Log) { Join-Path (Join-Path $sh.Dir 'run\suites') (Split-Path $r.Log -Leaf) } else { $null }
        $r | Add-Member -NotePropertyName Shard -NotePropertyValue $sh.Index -Force
        $r | Add-Member -NotePropertyName HostLog -NotePropertyValue $hostLog -Force
        $all += $r
    }
    $sh | Add-Member -NotePropertyName Records -NotePropertyValue $recs.Count -Force
    $sh | Add-Member -NotePropertyName Planned -NotePropertyValue $plan[$sh.Index - 1].Suites.Count -Force
}
$all | ForEach-Object { $_ | ConvertTo-Json -Compress } | Set-Content (Join-Path $out 'merged_results.jsonl') -Encoding UTF8

$failed = @($all | Where-Object { $_.Status -in 'FAIL', 'TIMEOUT', 'ERROR' })
$passedS = @($all | Where-Object { $_.Status -eq 'PASS' })
$skippedS = @($all | Where-Object { $_.Status -eq 'SKIP' })
$tp = ($all | Measure-Object -Property Passed -Sum).Sum
$tf = ($all | Measure-Object -Property Failed -Sum).Sum
$planned = ($plan | ForEach-Object { $_.Suites.Count } | Measure-Object -Sum).Sum
$missing = @()
foreach ($p in $plan) {
    $got = @{}; foreach ($r in ($all | Where-Object Shard -eq $p.Index)) { $got[$r.Name] = $true }
    $missing += @($p.Suites | Where-Object { -not $got.ContainsKey($_) } | ForEach-Object { "$_ (shard $($p.Index))" })
}

$lines = [System.Collections.Generic.List[string]]::new()
$lines.Add(('=' * 78))
$lines.Add("SHARDED SWEEP $RunId  ($Os, $ShardCount shards, binaries: $binVer)")
$lines.Add(('=' * 78))
$lines.Add(("Suites: {0} planned, {1} with a result: {2} passed, {3} failed, {4} skipped, {5} not run" -f $planned, $all.Count, $passedS.Count, $failed.Count, $skippedS.Count, $missing.Count))
$lines.Add(("Tests:  {0} passed, {1} failed" -f $tp, $tf))
$wall = (($shards | ForEach-Object { if ($_.Finished) { $_.Finished } else { Get-Date } } | Measure-Object -Maximum).Maximum - ($shards | ForEach-Object Started | Measure-Object -Minimum).Minimum)
$lines.Add(("Wall:   {0:hh\:mm\:ss} for the slowest shard" -f $wall))
$lines.Add('')
$lines.Add('Per shard:')
foreach ($sh in $shards) {
    $w = if ($sh.Finished) { $sh.Finished - $sh.Started } else { (Get-Date) - $sh.Started }
    $sf = @($all | Where-Object { $_.Shard -eq $sh.Index -and $_.Status -in 'FAIL', 'TIMEOUT', 'ERROR' }).Count
    $lines.Add(("  shard {0} {1,-12} {2,-17} wall {3:hh\:mm\:ss} (est {4:N0} min)  {5}/{6} suites  {7} failed  runner exit {8}" -f `
        $sh.Index, $sh.VM, $sh.Outcome, $w, ($plan[$sh.Index - 1].Seconds / 60), $sh.Records, $sh.Planned, $sf, $sh.ExitCode))
}
if ($failed.Count) {
    $lines.Add('')
    $lines.Add('Failing suites:')
    foreach ($f in ($failed | Sort-Object Name)) {
        $lines.Add(("  [{0,-7}] {1,-48} {2}P/{3}F {4,7:N1}s  shard {5}" -f $f.Status, $f.Name, $f.Passed, $f.Failed, [double]$f.Duration, $f.Shard))
        foreach ($ff in @($f.FirstFailures | Select-Object -First 2)) { $lines.Add("      $ff") }
        $lines.Add("      log: $($f.HostLog)")
    }
}
if ($missing.Count) {
    $lines.Add('')
    $lines.Add('Planned but no result (shard stopped early or runner died):')
    foreach ($m in $missing) { $lines.Add("  $m") }
}
$lines.Add('')
$lines.Add("Results: $out")
$lines | Set-Content (Join-Path $out 'merged_summary.txt') -Encoding UTF8
$lines | ForEach-Object { Write-Host $_ }

# ---- perf phase: the perf group on one VM, alone on the host ----
$perfWhy = if ($SkipPerf) { '-SkipPerf' } elseif ($Only) { '-Only was given' } elseif ($IncludeHostOnly) { 'the shards ran the host only suites already' } else { '' }
if ($perfWhy) {
    Say "perf phase skipped: $perfWhy"
} else {
    $pvm = if ($PerfVM) { $PerfVM } else { $VMNames[0] }
    $pdir = Join-Path $out 'perf'
    New-Item -ItemType Directory -Force $pdir | Out-Null
    $perf = $null
    try {
        Say "perf phase on ${pvm}: restoring 'clean', then run_all_tests.ps1 -PerfOnly" 'Cyan'
        Restore-VMSnapshot -VMName $pvm -Name 'clean' -Confirm:$false
        if ((Get-VM -Name $pvm).State -ne 'Running') { Start-VM -Name $pvm }
        if (-not $KeepNetwork) { Get-VMNetworkAdapter -VMName $pvm | Disconnect-VMNetworkAdapter }
        Wait-FarmGuest -Name $pvm -TimeoutSec 600 | Out-Null
        $s = New-FarmSession $pvm
        Initialize-FarmGuestTree $s
        $wtZip = Get-ChildItem (Join-Path $script:FarmRoot 'installers') -Filter 'Microsoft.WindowsTerminal_*_x64.zip' -File -ErrorAction SilentlyContinue | Sort-Object Name -Descending | Select-Object -First 1
        $hasWt = Invoke-Command -Session $s { (Test-Path (Join-Path $env:LOCALAPPDATA 'Microsoft\WindowsApps\wt.exe')) -or (Test-Path 'C:\Program Files\WindowsTerminal\wt.exe') }
        if (-not $hasWt -and $wtZip) {
            Copy-Item $wtZip.FullName -Destination 'C:\psmux\wt.zip' -ToSession $s
            $r = Invoke-Command -Session $s -FilePath (Join-Path $PSScriptRoot 'guest\Install-WindowsTerminal.ps1') -ArgumentList 'C:\psmux\wt.zip'
            Invoke-Command -Session $s { Remove-Item C:\psmux\wt.zip -Force -ErrorAction SilentlyContinue }
            Say "perf phase: $r"
        } elseif (-not $hasWt) {
            Say "perf phase: no wt.exe in the guest and no Microsoft.WindowsTerminal_*_x64.zip in $(Join-Path $script:FarmRoot 'installers'); the Windows Terminal legs will be skipped" 'DarkYellow'
        }
        Start-FarmDesktopJob -Session $s -GuestScript 'C:\psmux\tests\run_all_tests.ps1' -WorkDir 'C:\vmfarm-shard' -Arguments '-PerfOnly' `
            -Environment $guestEnv -NoRedirect -TaskName 'vmfarm-shard' | Out-Null
        $perf = [pscustomobject]@{
            Index = 'perf'; VM = $pvm; Session = $s; Started = Get-Date; Deadline = (Get-Date).AddMinutes($PerfDeadlineMinutes)
            DeadlineMin = $PerfDeadlineMinutes; Dir = $pdir; GuestRunDir = $null; ProgressLen = 0; LastChange = Get-Date
            Done = $false; ExitCode = $null; Outcome = 'running'; Finished = $null; StallReported = $false; StopSent = $null
        }
        Watch-FarmRuns @($perf)
        Save-FarmRunResults $perf
    } catch { Say ("perf phase on {0} failed: {1}" -f $pvm, $_.Exception.Message) 'Red' }

    $plines = [System.Collections.Generic.List[string]]::new()
    $plines.Add('')
    $prj = Join-Path $pdir 'run\results.jsonl'
    if ($perf -and (Test-Path $prj)) {
        $precs = @(Get-Content $prj | Where-Object { $_.Trim() } | ForEach-Object { $_ | ConvertFrom-Json })
        $pfail = @($precs | Where-Object { $_.Status -in 'FAIL', 'TIMEOUT', 'ERROR' })
        $plines.Add(("Perf group on {0} ({1}, {2:hh\:mm\:ss}): {3} suites, {4} passed, {5} failed" -f $pvm, $perf.Outcome, ($perf.Finished - $perf.Started),
            $precs.Count, @($precs | Where-Object Status -eq 'PASS').Count, $pfail.Count))
        foreach ($f in ($pfail | Sort-Object Name)) {
            $plines.Add(("  [{0,-7}] {1,-48} {2}P/{3}F {4,7:N1}s" -f $f.Status, $f.Name, $f.Passed, $f.Failed, [double]$f.Duration))
            foreach ($ff in @($f.FirstFailures | Select-Object -First 2)) { $plines.Add("      $ff") }
        }
    } else {
        $plines.Add("Perf group on ${pvm}: no results (see orchestrator.log)")
    }
    # Every metrics JSON of the perf run, beside the farm's earlier ones.
    $pm = Join-Path $pdir 'metrics'
    if (Test-Path $pm) {
        $farmMetrics = Join-Path $env:USERPROFILE '.psmux-test-data\metrics\vmfarm'
        New-Item -ItemType Directory -Force $farmMetrics | Out-Null
        $js = @(Get-ChildItem $pm -Filter *.json -File -Recurse)
        foreach ($j in $js) { Copy-Item $j.FullName -Destination (Join-Path $farmMetrics $j.Name) -Force }
        $plines.Add(("Perf metrics: {0} JSON copied to {1}" -f $js.Count, $farmMetrics))
        $cmp = Join-Path $pdir 'perf_compare.txt'
        try {
            & pwsh -NoProfile -File (Join-Path $TestsDir 'perf_compare.ps1') -MetricsDir $farmMetrics *>&1 | Tee-Object -FilePath $cmp | Out-Host
            $plines.Add("Perf comparison (leaderboard and trend vs previous farm runs): $cmp")
            # One fixed path the main session reads after every sweep, and a
            # one line per run history of what the trend flagged.
            Copy-Item $cmp (Join-Path $farmMetrics 'perf_trend_latest.txt') -Force
            $flagged = @(Select-String -LiteralPath $cmp -Pattern 'REGRESSED|BEHIND' | ForEach-Object { $_.Line.Trim() })
            Add-Content (Join-Path $farmMetrics 'perf_runs.log') ("{0} {1} {2} on {3}: {4} flagged{5}" -f (Get-Date -Format 's'), (Split-Path $out -Leaf), $binVer, $pvm,
                $flagged.Count, $(if ($flagged.Count) { ': ' + ($flagged -join ' | ') } else { '' }))
        } catch { $plines.Add("perf_compare.ps1 failed: $($_.Exception.Message)") }
    }
    $plines | Add-Content (Join-Path $out 'merged_summary.txt') -Encoding UTF8
    $plines | ForEach-Object { Write-Host $_ }
}

# The shards are idle now: put each back on its 'clean' checkpoint. That gives
# RAM and CPU back to the host and resets the checkpoint's .avhdx diff, which a
# sweep grows by 8 to 13 GB per VM (saving the VM instead kept that diff plus a
# RAM state file on disk).
if (-not $KeepRunning) {
    foreach ($vm in ($VMNames + @($pvm) | Where-Object { $_ } | Select-Object -Unique)) {
        try {
            if (Get-VMSnapshot -VMName $vm -Name 'clean' -ErrorAction SilentlyContinue) {
                # Off first: a running VM resumes after a restore and grows a new diff.
                Stop-VM -Name $vm -TurnOff -Force -ErrorAction SilentlyContinue
                Restore-VMSnapshot -VMName $vm -Name 'clean' -Confirm:$false -ErrorAction Stop
                Say "$vm restored to clean (idle after the sweep)"
            } else {
                Stop-VM -Name $vm -Force -ErrorAction SilentlyContinue
                Say "$vm has no clean checkpoint; turned off"
            }
        } catch { Say "$vm could not be restored: $($_.Exception.Message)" }
    }
}
foreach ($l in $sweepLeases) { Exit-FarmVM $l }
if ($failed.Count -or $missing.Count) { exit 1 } else { exit 0 }
