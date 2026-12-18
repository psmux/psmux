#!/usr/bin/env pwsh
# new-window -P / split-window -P must print the new window or pane however
# long the spawn takes.
#
# The bug: `new-window -P -F '#{window_name}'` sometimes printed an empty
# line (test_tmux_compat failed on it now and then on Windows 10). The window
# name was never empty: list-windows showed `pwsh` for every window. The
# server's connection thread waited only 2 s for the loop to create the
# window, and a spawn that took longer (a loaded machine, a slow
# before-new-window hook) closed the connection with NO output at exit 0,
# while the window was created anyway. tmux's client waits for its command.
#
# Legs:
#   1. Sequential: Rounds x PerRound `new-window -P` on fresh servers, every
#      output must be `<index>|<name>` with the name list-windows shows.
#      Also reports new-window latency (p50/p90).
#   2. Starved server: its process at IDLE priority while one busy process
#      per CPU runs for -StarveSec seconds around each call, so each spawn
#      takes seconds but never a minute. -P must still print, and
#      each window must exist exactly once. (A slow before-new-window hook is
#      no use here: the server forwards a hook's if-shell to itself and does
#      not wait for it.)
#   3. Optional load (-Burn N): leg 1 again with N busy processes running
#      (their PIDs are recorded and only they are stopped). VM only.
#
# Every psmux call uses its own -L namespace; cleanup is kill-server on that
# namespace only.
param([int]$Rounds = 18, [int]$PerRound = 10, [int]$Burn = 0, [int]$Starve = [Environment]::ProcessorCount, [int]$SlowCalls = 4, [int]$StarveSec = 6)

$ErrorActionPreference = 'Continue'
$PSMUX = $env:PSMUX_EXE
if (-not $PSMUX -or -not (Test-Path $PSMUX)) { $PSMUX = Join-Path $PSScriptRoot '..\target\release\psmux.exe' }
if (-not (Test-Path $PSMUX)) { $PSMUX = (Get-Command psmux -ErrorAction SilentlyContinue).Source }
if (-not $PSMUX -or -not (Test-Path $PSMUX)) { Write-Host 'psmux binary not found' -ForegroundColor Red; exit 1 }
Write-Host "binary: $PSMUX"

$pass = 0; $fail = 0
function Check([string]$Name, [bool]$Ok, [string]$Detail = '') {
    if ($Ok) { $script:pass++; Write-Host "  PASS: $Name" -ForegroundColor Green }
    else { $script:fail++; Write-Host "  FAIL: $Name  $Detail" -ForegroundColor Red }
}
$tag = 'nwpn' + [guid]::NewGuid().ToString('N').Substring(0, 8)

function Invoke-SequentialLeg([string]$Label) {
    $bad = 0; $total = 0; $mismatch = 0
    $lat = New-Object System.Collections.Generic.List[double]
    for ($r = 0; $r -lt $Rounds; $r++) {
        $ns = "$tag$Label$r"
        & $PSMUX -L $ns new-session -d -s t -x 120 -y 30 2>&1 | Out-Null
        # Under load the server can be slow to come up; that is not what this
        # leg measures, so wait for it (and start it again once) first.
        $up = $false
        foreach ($try in 1..2) {
            $deadline = (Get-Date).AddSeconds(30)
            while ((Get-Date) -lt $deadline) {
                & $PSMUX -L $ns has-session -t t 2>&1 | Out-Null
                if ($LASTEXITCODE -eq 0) { $up = $true; break }
                Start-Sleep -Milliseconds 250
            }
            if ($up) { break }
            & $PSMUX -L $ns new-session -d -s t -x 120 -y 30 2>&1 | Out-Null
        }
        if (-not $up) { Write-Host "    round $r : server never came up, round skipped" -ForegroundColor Yellow; continue }
        $printed = @{}
        for ($i = 0; $i -lt $PerRound; $i++) {
            $sw = [Diagnostics.Stopwatch]::StartNew()
            $out = (& $PSMUX -L $ns new-window -t t -P -F '#{window_index}|#{window_name}' 2>&1 | Out-String).Trim()
            $sw.Stop(); $lat.Add($sw.Elapsed.TotalMilliseconds)
            $total++
            if ($out -match '^(\d+)\|(.+)$') { $printed[$Matches[1]] = $Matches[2] }
            else { $bad++; Write-Host "    round $r call $i printed '$out' after $([int]$sw.Elapsed.TotalMilliseconds) ms" -ForegroundColor Yellow }
        }
        $lw = @(& $PSMUX -L $ns list-windows -t t -F '#{window_index}|#{window_name}' 2>&1)
        foreach ($line in $lw) {
            if ($line -match '^(\d+)\|(.*)$' -and $printed.ContainsKey($Matches[1]) -and $printed[$Matches[1]] -ne $Matches[2]) {
                # automatic-rename may legitimately move on later; count only a
                # printed name that list-windows never had.
                if ($Matches[2] -eq '' ) { $mismatch++ }
            }
        }
        & $PSMUX -L $ns kill-server 2>&1 | Out-Null
    }
    $s = $lat | Sort-Object
    $p50 = $s[[int]($s.Count * 0.5)]; $p90 = $s[[int]([math]::Min($s.Count - 1, $s.Count * 0.9))]
    Write-Host ("  [{0}] empty or bad -P output: {1} of {2}; empty names in list-windows: {3}; new-window p50 {4:N1} ms p90 {5:N1} ms" -f $Label, $bad, $total, $mismatch, $p50, $p90)
    Check "[$Label] every new-window -P printed index|name ($bad of $total bad)" ($bad -eq 0)
    Check "[$Label] list-windows never shows an empty name" ($mismatch -eq 0)
}

Write-Host "`n[Leg 1] sequential new-window -P, $Rounds x $PerRound" -ForegroundColor Cyan
Invoke-SequentialLeg 'seq'

Write-Host "`n[Leg 2] starved server: idle priority under $Starve busy processes" -ForegroundColor Cyan
# The server's process gets IDLE priority while one busy process per CPU runs
# at normal priority, so creating a window takes seconds, as on a loaded
# machine. -P must still print and each window must be made exactly once.
#
# The starvation is BOUNDED: each call gets its own set of busy processes that
# stop by themselves after $StarveSec seconds. Unbounded starvation (the
# busy processes running for the whole leg) measured nothing more and broke
# the leg on slow guests: an idle class process under one busy process per
# CPU runs only on the scheduler's anti starvation boosts, and so does every
# pane, conhost and warm standby it spawns (they inherit the idle class). On
# a 4 vCPU Windows 10 VM a call then took 13 to 70 s, and the ones past the
# server's 60 s wait ended in "no response from server (timed out)" although
# the window was made (discussion #1074; 2 of 3 runs failed). No psmux runs
# at idle class by itself: the server sets its own class at startup and the
# `priority` option offers only normal, above-normal and high.
$ns = "${tag}slow"
& $PSMUX -L $ns new-session -d -s t -x 160 -y 50 2>&1 | Out-Null
Start-Sleep -Milliseconds 500
$spid = [int]((& $PSMUX -L $ns display -p '#{pid}' 2>&1 | Out-String).Trim())
$burnScript = "`$end=(Get-Date).AddSeconds($StarveSec); while((Get-Date) -lt `$end){`$x=1;for(`$i=0;`$i -lt 200000;`$i++){`$x=`$x*3%7}}"
$allBurners = New-Object System.Collections.Generic.List[object]
function Start-Starvation {
    $b = @(1..$Starve | ForEach-Object {
        Start-Process pwsh -ArgumentList '-NoProfile', '-Command', $burnScript -WindowStyle Hidden -PassThru
    })
    foreach ($p in $b) { $script:allBurners.Add($p) }
    # Wait until every busy process is really spinning, so the call below
    # starts starved.
    $deadline = (Get-Date).AddSeconds(15)
    while ((Get-Date) -lt $deadline) {
        $busy = @($b | Where-Object { try { $_.Refresh(); $_.TotalProcessorTime.TotalMilliseconds -gt 300 } catch { $false } }).Count
        if ($busy -eq $b.Count) { break }
        Start-Sleep -Milliseconds 100
    }
}
$slowBad = 0; $slowMax = 0
$origClass = (Get-Process -Id $spid).PriorityClass
try {
    (Get-Process -Id $spid).PriorityClass = 'Idle'
    for ($k = 0; $k -lt $SlowCalls; $k++) {
        Start-Starvation
        $sw = [Diagnostics.Stopwatch]::StartNew()
        $out = (& $PSMUX -L $ns new-window -d -t t -P -F '#{window_index}|#{window_name}' 2>&1 | Out-String).Trim()
        $ms = [int]$sw.Elapsed.TotalMilliseconds; $code = $LASTEXITCODE
        if ($ms -gt $slowMax) { $slowMax = $ms }
        Write-Host "    starved call $k : $ms ms"
        if (-not ($out -match '^\d+\|.+$' -and $code -eq 0)) { $slowBad++; Write-Host "    starved call $k printed '$out' exit $code after $ms ms" -ForegroundColor Yellow }
        $allBurners | ForEach-Object { $_.WaitForExit(($StarveSec + 30) * 1000) | Out-Null }
    }
    Start-Starvation
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $sp = (& $PSMUX -L $ns split-window -d -t t -P -F '#{pane_id}' 2>&1 | Out-String).Trim()
    $spMs = [int]$sw.Elapsed.TotalMilliseconds; $spCode = $LASTEXITCODE
    Write-Host "    starved split-window: $spMs ms"
} finally {
    $allBurners | ForEach-Object { Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue }
    try { (Get-Process -Id $spid).PriorityClass = $origClass } catch {}
}
$windows = @(& $PSMUX -L $ns list-windows -t t 2>&1).Count
Write-Host "  starved: bad -P output $slowBad of $SlowCalls, slowest call $slowMax ms, windows $windows"
Check "starved new-window -P printed index|name every time ($slowBad of $SlowCalls bad)" ($slowBad -eq 0)
Check "starved new-window made each window exactly once ($windows windows for $SlowCalls calls + 1)" ($windows -eq $SlowCalls + 1)
Check "starved split-window -P printed the pane id (got '$sp' after $spMs ms, exit $spCode)" ($sp -match '^%\d+$' -and $spCode -eq 0)
Check "the starvation really pushed a call past the old 2 s wait (slowest $slowMax ms)" ($slowMax -gt 2000)
& $PSMUX -L $ns kill-server 2>&1 | Out-Null

if ($Burn -gt 0) {
    Write-Host "`n[Leg 3] sequential under load, $Burn busy processes" -ForegroundColor Cyan
    $burners = @(1..$Burn | ForEach-Object {
        Start-Process pwsh -ArgumentList '-NoProfile', '-Command', 'while($true){$x=1;for($i=0;$i -lt 1000000;$i++){$x=$x*3%7}}' -WindowStyle Hidden -PassThru
    })
    try { Invoke-SequentialLeg 'load' }
    finally { $burners | ForEach-Object { Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue } }
}

Write-Host "`nResults: $pass passed, $fail failed"
if ($fail -gt 0) { exit 1 }
exit 0
