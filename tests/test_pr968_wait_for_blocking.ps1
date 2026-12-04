# wait-for blocks until signalled, in both server modes (PR #968, round 22).
#
# tmux (cmd-wait-for.c): `wait-for ch` blocks until `wait-for -S ch`; a signal
# nobody waits for is latched for the next wait; one -S wakes every waiter;
# -L blocks while the channel is locked and the lock passes to the queued
# lockers in order; -U of an unlocked channel fails with
# "channel X not locked". Channels belong to the server.
#
# Before the fix every `wait-for ch` returned at once with exit 0.
#
# Usage: pwsh -File test_pr968_wait_for_blocking.ps1 [-Mode default|shared|both]
# PSMUX_EXE selects the binary (else psmux on PATH). Uses only its own -L
# namespaces and kills only the processes it started.
param([ValidateSet('default', 'shared', 'both')] [string]$Mode = 'both')
$ErrorActionPreference = 'Stop'
$exe = $env:PSMUX_EXE
if (-not $exe) { $exe = (Get-Command psmux -EA Stop).Source }
$exe = (Resolve-Path $exe).Path
$script:pass = 0
$script:fail = 0
$children = [Collections.Generic.List[object]]::new()

function Ok($cond, $msg) {
    if ($cond) { Write-Host "  [PASS] $msg" -ForegroundColor Green; $script:pass++ }
    else { Write-Host "  [FAIL] $msg" -ForegroundColor Red; $script:fail++ }
}

function Start-CLI([string]$ns, [string[]]$Words, [string]$ServerMode) {
    $info = [Diagnostics.ProcessStartInfo]::new($exe)
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    foreach ($key in @($info.Environment.Keys)) {
        if (($key -like 'PSMUX_*' -and $key -notin @('PSMUX_DATA_DIR')) -or $key -like 'TMUX*') {
            $info.Environment.Remove($key) | Out-Null
        }
    }
    if ($ServerMode -eq 'shared') { $info.Environment['PSMUX_SERVER_MODE'] = 'shared' }
    $info.ArgumentList.Add('-L'); $info.ArgumentList.Add($ns)
    foreach ($w in $Words) { $info.ArgumentList.Add($w) }
    $p = [Diagnostics.Process]::Start($info)
    $c = [pscustomobject]@{ Process = $p; Words = $Words; Out = $p.StandardOutput.ReadToEndAsync(); Err = $p.StandardError.ReadToEndAsync(); Started = [Diagnostics.Stopwatch]::StartNew() }
    $children.Add($c)
    return $c
}
function Finish($c, [int]$ms = 15000) {
    if (-not $c.Process.WaitForExit($ms)) { return [pscustomobject]@{ Code = 'TIMEOUT'; Out = ''; Err = ''; Ms = $c.Started.ElapsedMilliseconds } }
    $c.Process.WaitForExit()
    return [pscustomobject]@{ Code = $c.Process.ExitCode; Out = $c.Out.Result.TrimEnd("`r", "`n"); Err = $c.Err.Result.Trim(); Ms = $c.Started.ElapsedMilliseconds }
}
function Pending($c, [int]$ms = 400) { return (-not $c.Process.WaitForExit($ms)) }

function Run-Mode([string]$m) {
    $ns = "r22wf$m" + [guid]::NewGuid().ToString('N').Substring(0, 6)
    $other = $ns + 'x'
    Write-Host "=== mode $m (namespace $ns) ===" -ForegroundColor Cyan
    function P { $r = Finish (Start-CLI $ns $args $m); return $r }
    try {
        $r = P new-session -d -s a
        if ($m -eq 'shared') { $r = P new-session -d -s b }
        Start-Sleep -Milliseconds 800
        Ok ((P has-session -t a).Code -eq 0) "server up"

        # 1. block
        $w = Start-CLI $ns @('wait-for', 'ch1') $m
        Ok (Pending $w 1500) "wait-for ch1 is still waiting after 1.5 s with nobody signalling"
        $t = [Diagnostics.Stopwatch]::StartNew()
        $d = P display-message -p responsive
        Ok ($d.Out -eq 'responsive' -and $t.ElapsedMilliseconds -lt 3000) "other commands answer while a wait is pending ($($t.ElapsedMilliseconds) ms)"
        $s = P wait-for -S ch1
        $r = Finish $w 5000
        Ok ($r.Code -eq 0 -and $s.Code -eq 0) "-S releases it (exit $($r.Code))"

        # 2. latch
        $null = P wait-for -S latch
        $r = Finish (Start-CLI $ns @('wait-for', 'latch') $m) 3000
        Ok ($r.Code -eq 0 -and $r.Ms -lt 2000) "a signal sent first is latched: the wait returns at once ($($r.Ms) ms)"
        $w = Start-CLI $ns @('wait-for', 'latch') $m
        Ok (Pending $w 1000) "the latch is used up: the next wait blocks"
        $null = P wait-for -S latch; $null = Finish $w 5000

        # 3. broadcast
        $ws = @(1..5 | ForEach-Object { Start-CLI $ns @('wait-for', 'bc') $m })
        Start-Sleep -Milliseconds 1200
        Ok (@($ws | Where-Object { $_.Process.HasExited }).Count -eq 0) "5 waiters all pending"
        $null = P wait-for -S bc
        $rs = @($ws | ForEach-Object { Finish $_ 5000 })
        Ok (@($rs | Where-Object { $_.Code -eq 0 }).Count -eq 5) "one -S wakes all 5 waiters"

        # 4. lock FIFO and -U error
        $r = P wait-for -L lk
        Ok ($r.Code -eq 0 -and $r.Ms -lt 2000) "-L of a free channel returns at once"
        $l1 = Start-CLI $ns @('wait-for', '-L', 'lk') $m
        Start-Sleep -Milliseconds 300
        $l2 = Start-CLI $ns @('wait-for', '-L', 'lk') $m
        Ok ((Pending $l1 800) -and (Pending $l2 200)) "-L of a locked channel waits (two queued)"
        $null = P wait-for -U lk
        $r1 = Finish $l1 5000
        Ok ($r1.Code -eq 0 -and (Pending $l2 800)) "-U hands the lock to the first queued locker only"
        $null = P wait-for -U lk
        Ok ((Finish $l2 5000).Code -eq 0) "the next -U hands it to the second"
        $null = P wait-for -U lk
        $r = P wait-for -U lk
        Ok ($r.Code -eq 1 -and $r.Err -match 'channel lk not locked') "-U of an unlocked channel: exit $($r.Code) '$($r.Err)'"
        $r = P wait-for -U lk ';' display-message -p MUST-NOT-RUN
        Ok ($r.Code -ne 0 -and $r.Out -notmatch 'MUST-NOT-RUN') "the -U error stops its command list"

        # 5. command list
        $c = Start-CLI $ns @('display-message', '-p', 'BEFORE', ';', 'wait-for', 'chain', ';', 'display-message', '-p', 'AFTER') $m
        Ok (Pending $c 3500) "a list holding wait-for waits (past the 3 s one-shot read bound)"
        $null = P wait-for -S chain
        $r = Finish $c 5000
        Ok ($r.Code -eq 0 -and ($r.Out -replace "`r", '') -eq "BEFORE`nAFTER") "the list resumes after the signal: '$($r.Out -replace "`r?`n", '|')'"

        # 6. client killed while waiting
        $k = Start-CLI $ns @('wait-for', 'killed') $m
        Start-Sleep -Milliseconds 600
        $k.Process.Kill(); $k.Process.WaitForExit()
        Start-Sleep -Milliseconds 1500
        $r = P wait-for -S killed
        Ok ($r.Code -eq 0 -and (P display-message -p alive).Out -eq 'alive') "-S after the waiter's client was killed: server fine"
        $r = Finish (Start-CLI $ns @('wait-for', 'killed') $m) 3000
        Ok ($r.Code -eq 0 -and $r.Ms -lt 2000) "the dead waiter did not swallow the signal (latched, next wait returns in $($r.Ms) ms)"
        $null = P wait-for -L klk
        $k = Start-CLI $ns @('wait-for', '-L', 'klk') $m
        Start-Sleep -Milliseconds 600
        $k.Process.Kill(); $k.Process.WaitForExit()
        Start-Sleep -Milliseconds 1500
        $null = P wait-for -U klk
        $r = Finish (Start-CLI $ns @('wait-for', '-L', 'klk') $m) 3000
        Ok ($r.Code -eq 0 -and $r.Ms -lt 2000) "a killed queued locker never got the lock: a later -L is not stuck ($($r.Ms) ms)"
        $null = P wait-for -U klk

        # 7. channels per server
        $null = Finish (Start-CLI $other @('new-session', '-d', '-s', 'z') $m)
        Start-Sleep -Milliseconds 500
        $w = Start-CLI $ns @('wait-for', 'iso') $m
        Start-Sleep -Milliseconds 400
        $null = Finish (Start-CLI $other @('wait-for', '-S', 'iso') $m)
        Ok (Pending $w 1000) "a -S in another namespace does not wake this one's waiter"
        if ($m -eq 'shared') {
            $null = P wait-for -t b -S iso
            Ok ((Finish $w 5000).Code -eq 0) "shared: -S through session b wakes the waiter of session a"
        } else {
            $null = P wait-for -S iso
            $null = Finish $w 5000
        }

        # 8. idle CPU with 50 pending waits
        $spid = [int](P display-message -p '#{pid}').Out
        $sp = Get-Process -Id $spid
        $sp.Refresh(); $b0 = $sp.TotalProcessorTime.TotalMilliseconds
        Start-Sleep -Seconds 10
        $sp.Refresh(); $b1 = $sp.TotalProcessorTime.TotalMilliseconds
        $basePct = [math]::Round(($b1 - $b0) / 100, 2)
        $many = @(1..50 | ForEach-Object { Start-CLI $ns @('wait-for', 'many') $m })
        Start-Sleep -Seconds 3
        Ok (@($many | Where-Object { $_.Process.HasExited }).Count -eq 0) "50 waits pending"
        $sp.Refresh(); $c0 = $sp.TotalProcessorTime.TotalMilliseconds
        $cli0 = ($many | ForEach-Object { $_.Process.Refresh(); $_.Process.TotalProcessorTime.TotalMilliseconds } | Measure-Object -Sum).Sum
        Start-Sleep -Seconds 10
        $sp.Refresh(); $c1 = $sp.TotalProcessorTime.TotalMilliseconds
        $cli1 = ($many | ForEach-Object { $_.Process.Refresh(); $_.Process.TotalProcessorTime.TotalMilliseconds } | Measure-Object -Sum).Sum
        $pct = [math]::Round(($c1 - $c0) / 100, 2)
        $cpct = [math]::Round(($cli1 - $cli0) / 100, 2)
        Write-Host "  server cpu over 10 s: no waits $($b1 - $b0) ms ($basePct%), 50 waits $($c1 - $c0) ms ($pct% of a core); 50 clients together: $($cli1 - $cli0) ms ($cpct%)"
        Ok (($pct - $basePct) -lt 1.0) "50 pending waits add near zero server CPU ($basePct% -> $pct% of a core)"
        $t = [Diagnostics.Stopwatch]::StartNew()
        $null = P wait-for -S many
        $rs = @($many | ForEach-Object { Finish $_ 10000 })
        Ok (@($rs | Where-Object { $_.Code -eq 0 }).Count -eq 50) "one -S releases all 50 ($($t.ElapsedMilliseconds) ms)"
    } finally {
        foreach ($n in $ns, $other) { $null = Finish (Start-CLI $n @('kill-server') $m) 10000 }
    }
}

$before = (& $exe ls 2>&1 | Out-String)
try {
    $modes = if ($Mode -eq 'both') { @('default', 'shared') } else { @($Mode) }
    foreach ($m in $modes) { Run-Mode $m }
} finally {
    foreach ($c in $children) { if (-not $c.Process.HasExited) { try { $c.Process.Kill() } catch {} } }
}
$after = (& $exe ls 2>&1 | Out-String)
Ok ($before -eq $after) "default namespace unchanged"
Write-Host "RESULT: $script:pass passed, $script:fail failed"
exit ([int]($script:fail -gt 0))
