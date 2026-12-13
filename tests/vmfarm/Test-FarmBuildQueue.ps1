<#
.SYNOPSIS
Host test of the build queue in Get-FarmBuild.ps1, without cargo or VMs.

.DESCRIPTION
Runs Get-FarmBuild.ps1 with -StubBuildSeconds (a sleep instead of the checkout
and cargo), a private -LockName and a temporary USERPROFILE, so the builds
root and the job status files live in a temp folder and the real farm lock is
never touched. Three scenarios:

  1. order    four callers started 700 ms apart are built in arrival order;
  2. killed   a queued caller killed hard (its ticket stays behind) does not
              block the callers after it, and its ticket is dropped;
  3. same     a caller whose inputs match a build ahead of it returns the
              cached result as soon as that build ends, without waiting for
              the builds still queued in between.

Kills only the processes it starts. Exit code is the number of failed checks.
#>
[CmdletBinding()]
param([int]$BuildSeconds = 3, [int]$StaggerMs = 700)
$ErrorActionPreference = 'Stop'
$script:failed = 0
function Check([bool]$ok, [string]$what) {
    if ($ok) { Write-Host "  PASS $what" -ForegroundColor Green } else { Write-Host "  FAIL $what" -ForegroundColor Red; $script:failed++ }
}

$repo = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$sha = (git -C $repo rev-parse HEAD).Trim()
$tmp = Join-Path ([IO.Path]::GetTempPath()) ("farmq-" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory $tmp | Out-Null
$root = Join-Path $tmp '.psmux-test-data\vmfarm\builds'
$jobs = Join-Path $tmp '.psmux-test-data\status\jobs'
$lock = "Local\psmux-farm-build-test-$([guid]::NewGuid().ToString('N'))"
$script:started = @()
Write-Host "temp $tmp, lock $lock, commit $sha"

function Start-Caller([string]$name, [string]$tag, [int]$seconds = $BuildSeconds) {
    $log = Join-Path $tmp "$name.log"
    $si = [Diagnostics.ProcessStartInfo]::new('pwsh')
    foreach ($a in '-NoProfile', '-File', (Join-Path $PSScriptRoot 'Get-FarmBuild.ps1'), '-Ref', $sha, '-Path', $repo,
        '-Job', $name, '-StubBuildSeconds', "$seconds", '-StubTag', $tag, '-LockName', $lock) { $si.ArgumentList.Add($a) }
    $si.Environment['USERPROFILE'] = $tmp
    $si.UseShellExecute = $false; $si.RedirectStandardOutput = $true; $si.RedirectStandardError = $true
    $p = [Diagnostics.Process]::Start($si)
    $o = $p.StandardOutput.ReadToEndAsync(); $e = $p.StandardError.ReadToEndAsync()
    $c = [pscustomobject]@{ Name = $name; Tag = $tag; Process = $p; Out = $o; Err = $e; Log = $log; Arrived = Get-Date }
    $script:started += $c
    Write-Host ("  {0:HH:mm:ss.fff} started {1} (tag {2}, pid {3})" -f $c.Arrived, $name, $tag, $p.Id)
    $c
}
function Wait-Callers($callers) {
    foreach ($c in $callers) {
        if (-not $c.Process.WaitForExit(120000)) { throw "$($c.Name) did not finish" }
        $c | Add-Member -Force Ended $c.Process.ExitTime
        "$($c.Out.Result)`n$($c.Err.Result)" | Set-Content $c.Log
        if ($c.Process.ExitCode -ne 0) { Write-Host "    $($c.Name) exit $($c.Process.ExitCode):"; Get-Content $c.Log | ForEach-Object { Write-Host "      | $_" } }
    }
}
function Get-Starts { @(Get-Content (Join-Path $root 'stub-order.log') -ErrorAction SilentlyContinue | Where-Object { $_ -match ' start ' }) }
function Get-Status([string]$job) { try { (Get-Content (Join-Path $jobs "$job.json") -Raw | ConvertFrom-Json).what } catch { '' } }

try {
    Write-Host "`n1. four callers, $StaggerMs ms apart, are served in arrival order" -ForegroundColor Cyan
    $c = @()
    foreach ($i in 1..4) { $c += Start-Caller "order$i" "o$i"; Start-Sleep -Milliseconds $StaggerMs }
    # Wait until every waiter has taken its ticket and reported its place.
    $deadline = (Get-Date).AddSeconds(15)
    while ((Get-Date) -lt $deadline -and @(2..4 | Where-Object { (Get-Status "order$_") -match 'position' }).Count -lt 3) { Start-Sleep -Milliseconds 200 }
    foreach ($i in 2..4) { Write-Host "    status order$i : $(Get-Status "order$i")" }
    Write-Host "    building.txt: $(Get-Content (Join-Path $root 'building.txt') -ErrorAction SilentlyContinue)"
    Write-Host "    queue: $((Get-ChildItem (Join-Path $root 'queue') -Filter *.ticket).Name -join ', ')"
    $pos = @(2..4 | ForEach-Object { if ((Get-Status "order$_") -match 'position (\d+) of') { [int]$Matches[1] } else { 0 } })
    Check (($pos -join ',') -eq '2,3,4') "the status board shows queue positions 2, 3, 4 for order2..4 (got $($pos -join ','))"
    Wait-Callers $c
    $starts = Get-Starts
    $starts | ForEach-Object { Write-Host "    $_" }
    $order = @($starts | ForEach-Object { if ($_ -match 'stubo(\d)') { $Matches[1] } }) -join ','
    Check ($order -eq '1,2,3,4') "builds started in arrival order 1,2,3,4 (got $order)"
    Check (@($c | Where-Object { $_.Process.ExitCode -ne 0 }).Count -eq 0) 'every caller exited 0'
    Check (@(Get-ChildItem (Join-Path $root 'queue') -Filter *.ticket).Count -eq 0) 'the queue is empty afterwards'

    Write-Host "`n2. a queued caller killed hard does not block the ones after it" -ForegroundColor Cyan
    Remove-Item (Join-Path $root 'stub-order.log') -ErrorAction SilentlyContinue
    $k1 = Start-Caller 'kill1' 'k1' ($BuildSeconds + 2); Start-Sleep -Milliseconds $StaggerMs
    $k2 = Start-Caller 'kill2' 'k2'; Start-Sleep -Milliseconds $StaggerMs
    $k3 = Start-Caller 'kill3' 'k3'; Start-Sleep -Milliseconds $StaggerMs
    $k4 = Start-Caller 'kill4' 'k4'
    $deadline = (Get-Date).AddSeconds(15)
    while ((Get-Date) -lt $deadline -and @(Get-ChildItem (Join-Path $root 'queue') -Filter *.ticket).Count -lt 4) { Start-Sleep -Milliseconds 200 }
    Write-Host "    queue before the kill: $((Get-ChildItem (Join-Path $root 'queue') -Filter *.ticket).Name -join ', ')"
    # Our own child: a hard kill, so its finally block never removes its ticket.
    Stop-Process -Id $k3.Process.Id -Force
    $killedAt = Get-Date
    Write-Host ("  {0:HH:mm:ss.fff} killed kill3 (pid {1})" -f $killedAt, $k3.Process.Id)
    $left = @(Get-ChildItem (Join-Path $root 'queue') -Filter "*-$($k3.Process.Id)-*.ticket")
    Check ($left.Count -eq 1) "kill3's ticket is still on disk right after the kill ($($left.Name))"
    Wait-Callers @($k1, $k2, $k4)
    $starts = Get-Starts
    $starts | ForEach-Object { Write-Host "    $_" }
    $order = @($starts | ForEach-Object { if ($_ -match 'stubk(\d)') { $Matches[1] } }) -join ','
    Check ($order -eq '1,2,4') "builds started in order 1,2,4 and kill3 never built (got $order)"
    $doneK2 = [datetime]::ParseExact((@(Get-Content (Join-Path $root 'stub-order.log') | Where-Object { $_ -match 'done  \S+stubk2' })[0] -split ' ')[0], 'HH:mm:ss.fff', $null)
    $startK4 = [datetime]::ParseExact(@($starts | Where-Object { $_ -match 'stubk4' })[0].Split(' ')[0], 'HH:mm:ss.fff', $null)
    $gap = ($startK4 - $doneK2).TotalMilliseconds
    Check ($gap -lt 4000) ("kill4 started {0:n0} ms after kill2 finished" -f $gap)
    $dropped = Select-String -Path ($k1.Log, $k2.Log, $k4.Log) -Pattern 'dropping the stale ticket' | Select-Object -First 1
    Check ($null -ne $dropped) "a live caller dropped the stale ticket: $($dropped.Line)"
    Check (@(Get-ChildItem (Join-Path $root 'queue') -Filter *.ticket).Count -eq 0) 'the queue is empty afterwards'

    Write-Host "`n3. a caller whose inputs are being built ahead of it leaves as soon as that build is done" -ForegroundColor Cyan
    Remove-Item (Join-Path $root 'stub-order.log') -ErrorAction SilentlyContinue
    $s1 = Start-Caller 'same1' 'x1' ($BuildSeconds + 1); Start-Sleep -Milliseconds $StaggerMs
    $s2 = Start-Caller 'same2' 'y1' ($BuildSeconds + 3); Start-Sleep -Milliseconds $StaggerMs
    $s3 = Start-Caller 'same3' 'x1'
    Wait-Callers @($s1, $s2, $s3)
    $starts = Get-Starts
    $starts | ForEach-Object { Write-Host "    $_" }
    Check (@($starts | Where-Object { $_ -match 'stubx1' }).Count -eq 1) 'the x1 inputs were built once'
    Check ((Get-Content $s3.Log -Raw) -match 'finished by another caller') "same3 took the cached build: $((Get-Content $s3.Log | Select-String 'finished by another caller').Line)"
    Check ($s3.Ended -lt $s2.Ended) ("same3 ended at {0:HH:mm:ss.fff}, before same2 (queued ahead of it) ended at {1:HH:mm:ss.fff}" -f $s3.Ended, $s2.Ended)
} finally {
    foreach ($c in $script:started) { if (-not $c.Process.HasExited) { Stop-Process -Id $c.Process.Id -Force -ErrorAction SilentlyContinue } }
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
}
Write-Host "`n$script:failed check(s) failed"
exit $script:failed
