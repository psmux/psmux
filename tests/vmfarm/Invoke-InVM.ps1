<#
.SYNOPSIS
Run a test script inside a farm VM, on its INTERACTIVE desktop, and get the
output back.

.DESCRIPTION
Copies -Script (and any -CopyIn files) into a fresh work folder in the guest,
optionally copies a psmux build (-BinDir holding psmux.exe, tmux.exe, pmux.exe)
and puts it first on PATH, runs the script as the logged on desktop user
(elevated, Normal priority, a visible console), waits, prints its stdout and
stderr, copies the whole work folder back to the host and exits with the
script's exit code.

PowerShell Direct alone is a non interactive logon: windows it opens are not on
the desktop and console input injection does not work, so use this for any
suite that opens a window. Use -NoDesktop for plain CLI checks.

Do not build psmux yourself for a VM run. Pass -Ref (a commit, branch or tag)
or -BuildFrom (a worktree: its HEAD, plus its uncommitted diff with
-AllowDirty). Get-FarmBuild.ps1 builds each commit once for every caller and
caches it, so several agents testing the same commit share one build.

The VM is leased for the whole run (Enter-FarmVM): a second caller for the
same VM waits instead of colliding, and -VMName any takes the first free
psmux-s* VM. Unless -KeepState, the VM is restored to its clean checkpoint
first, so every run starts from the same state and the disk never grows.
Every step is written to the live status board under -Job.

.EXAMPLE
.\Invoke-InVM.ps1 -VMName any -Job r26-1161 -Ref master -Script ..\test_issue1161_copy_mode_e.ps1

.EXAMPLE
.\Invoke-InVM.ps1 -VMName psmux-s1 -Job r26-1161 -BuildFrom C:\work\psmux-r26-1161 -AllowDirty -Script ..\test_issue1161.ps1

.EXAMPLE
.\Invoke-InVM.ps1 -VMName psmux-w10 -Script ..\test_issue1077_foo.ps1 -BinDir C:\work\mybuild\target\release

.EXAMPLE
# whole folder (a suite plus the helpers it dot sources)
.\Invoke-InVM.ps1 -VMName psmux-w10 -Script C:\x\run.ps1 -CopyIn C:\x\helpers -TimeoutSec 900
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)] [string]$VMName,
    [Parameter(Mandatory)] [string]$Script,
    [string]$Arguments = '',
    [string[]]$CopyIn = @(),
    [string]$BinDir,
    # Build (once, cached, shared) and use this commit/branch/tag.
    [string]$Ref,
    # Build (once, cached, shared) and use this worktree's HEAD.
    [string]$BuildFrom,
    [switch]$AllowDirty,
    # Label on the live status board (default: the script name).
    [string]$Job,
    # Do not restore the clean checkpoint before the run.
    [switch]$KeepState,
    [int]$TimeoutSec = 1800,
    [switch]$NoDesktop,
    [string]$OutDir,
    # Leave the guest NIC plugged in and its update services running. By default
    # both are cut for the run: with the NIC connected, Windows Update, Edge
    # update, Delivery Optimization and BITS download gigabytes into the
    # differencing disk (w10 grew 18 GB in 30 minutes in round 25 and C: hit 0).
    [switch]$KeepNetwork
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'FarmCommon.ps1')

if (-not $Job) { $Job = [IO.Path]::GetFileNameWithoutExtension($Script) }
if ($BinDir -and ($Ref -or $BuildFrom)) { throw 'pass either -BinDir or -Ref/-BuildFrom' }
if ($Ref -or $BuildFrom) {
    $ga = @{ Job = $Job; AllowDirty = $AllowDirty }
    if ($BuildFrom) { $ga.Path = $BuildFrom }
    if ($Ref) { $ga.Ref = $Ref }
    $BinDir = & (Join-Path $PSScriptRoot 'Get-FarmBuild.ps1') @ga | Select-Object -Last 1
}

# Every VM job shows in the one progress window, not only sweeps: it is
# opened here unless it is already up (Start-ProgressTui reuses it). r28: an
# agent's 40 suite VM run had no window and looked stalled for 30 minutes.
if (-not $env:PSMUX_FARM_NO_TUI) { try { $null = Start-ProgressTui } catch { Write-Warning "progress window not opened: $($_.Exception.Message)" } }
$lease = Enter-FarmVM -Name $VMName -Job $Job -TimeoutSec $TimeoutSec
$VMName = $lease.Name
$code = $null
try {
if (-not $KeepState -and (Get-VMSnapshot -VMName $VMName -Name clean -ErrorAction SilentlyContinue)) {
    Set-FarmJobStatus -Job $Job -VM $VMName -What 'restoring clean checkpoint'
    Restore-VMSnapshot -VMName $VMName -Name clean -Confirm:$false
}
if ((Get-VM -Name $VMName).State -ne 'Running') {
    Set-FarmJobStatus -Job $Job -VM $VMName -What 'starting VM'
    Start-VM -Name $VMName; Wait-FarmGuest -Name $VMName -TimeoutSec 600 | Out-Null
}
Set-FarmJobStatus -Job $Job -VM $VMName -What "copying in $(Split-Path $Script -Leaf)$(if ($BinDir) { ' + ' + (Split-Path $BinDir -Leaf) })"
# Unplug the NIC as Invoke-ShardedSweep does; PowerShell Direct does not use it
# and the suites only use loopback. Reconnect with Connect-VMNetworkAdapter
# -SwitchName 'Default Switch' (the sweep does that when it finishes).
if (-not $KeepNetwork) { Get-VMNetworkAdapter -VMName $VMName | Disconnect-VMNetworkAdapter }

$id = (Get-Date -Format 'yyyyMMdd-HHmmss') + '-' + [guid]::NewGuid().ToString('N').Substring(0, 6)
$gwork = "C:\vmfarm-work\$id"
if (-not $OutDir) { $OutDir = Join-Path $env:TEMP "vmfarm-out\$VMName-$id" }

$s = New-FarmSession $VMName
try {
    if (-not $KeepNetwork) {
        # Downloads already queued keep writing from cache, so stop the update
        # services too. The guest is restored to its clean checkpoint afterwards.
        Invoke-Command -Session $s {
            foreach ($svc in 'wuauserv', 'UsoSvc', 'DoSvc', 'BITS', 'edgeupdate', 'edgeupdatem') {
                Set-Service $svc -StartupType Disabled -ErrorAction SilentlyContinue
                Stop-Service $svc -Force -NoWait -ErrorAction SilentlyContinue
            }
        }
    }
    Invoke-Command -Session $s -ArgumentList $gwork { param($w) New-Item -ItemType Directory -Force $w, "$w\bin" | Out-Null }
    $scriptItem = Get-Item $Script
    Copy-Item $scriptItem.FullName -Destination "$gwork\$($scriptItem.Name)" -ToSession $s
    foreach ($c in $CopyIn) { Copy-Item (Get-Item $c).FullName -Destination $gwork -ToSession $s -Recurse -Force }
    $envs = @{}
    if ($BinDir) {
        foreach ($b in 'psmux.exe', 'tmux.exe', 'pmux.exe', 'psmux.pdb') {
            $p = Join-Path $BinDir $b
            if (Test-Path $p) { Copy-Item $p -Destination "$gwork\bin\$b" -ToSession $s }
        }
        $envs['PSMUX_VMFARM_BIN'] = "$gwork\bin"
    }
    $gscript = "$gwork\$($scriptItem.Name)"
    $runWhat = "running $($scriptItem.Name)$(if ($BinDir) { ' on build ' + (Split-Path $BinDir -Leaf) })"
    Set-FarmJobStatus -Job $Job -VM $VMName -What $runWhat
    # Where a script may write its progress lines for the progress window
    # (Wait-FarmDesktopJob reads it): "[yyyy-MM-dd HH:mm:ss] TOTAL n", START,
    # PASS, FAIL, SKIP lines as run_all_tests writes them.
    $envs['PSMUX_FARM_PROGRESS'] = "$gwork\progress.log"

    if ($NoDesktop) {
        $code = Invoke-Command -Session $s -ArgumentList $gscript, $gwork, $Arguments, $BinDir -ScriptBlock {
            param($sc, $w, $a, $hasBin)
            if ($hasBin) { $env:Path = "$w\bin;" + $env:Path }
            Set-Location $w
            $cmd = "& pwsh -NoProfile -ExecutionPolicy Bypass -File '$sc' $a > '$w\out.log' 2> '$w\err.log'; `$LASTEXITCODE"
            Invoke-Expression $cmd
        }
    } else {
        if ($BinDir) {
            # Prepend the build dir inside the wrapper, after it resets PATH from the registry.
            $envs['PSMUX_VMFARM_PREPEND'] = "$gwork\bin"
        }
        $task = Start-FarmDesktopJob -Session $s -GuestScript $gscript -WorkDir $gwork -Arguments $Arguments -Environment $envs
        $code = Wait-FarmDesktopJob -Session $s -WorkDir $gwork -TaskName $task -TimeoutSec $TimeoutSec -Job $Job -VM $VMName -What $runWhat
        Invoke-Command -Session $s -ArgumentList $task { param($t) Unregister-ScheduledTask -TaskName $t -Confirm:$false -ErrorAction SilentlyContinue }
        if ($null -eq $code) { Write-Warning "timed out after $TimeoutSec s; the guest process may still be running (task folder $gwork)" }
    }

    Set-FarmJobStatus -Job $Job -VM $VMName -What 'copying results back'
    New-Item -ItemType Directory -Force $OutDir | Out-Null
    Copy-Item -FromSession $s -Path "$gwork\*" -Destination $OutDir -Recurse -Force -Exclude 'bin'
} finally { Remove-PSSession $s }
} finally {
    # Never leave a VM on a dirty diff: every run writes its changes into the
    # checkpoint's .avhdx (up to 12 GB a run), so put it back to clean here,
    # whether the run passed, failed, timed out or was interrupted.
    if (-not $KeepState -and (Get-VMSnapshot -VMName $VMName -Name clean -ErrorAction SilentlyContinue)) {
        try {
            Set-FarmJobStatus -Job $Job -VM $VMName -What 'restoring clean checkpoint (teardown)'
            # Turn off first: restoring a running VM resumes it, and it keeps
            # writing a new diff. Restored while off, it stays Saved at ~4 MB.
            Stop-VM -Name $VMName -TurnOff -Force -ErrorAction SilentlyContinue
            Restore-VMSnapshot -VMName $VMName -Name clean -Confirm:$false -ErrorAction Stop
        } catch { Write-Warning "teardown restore of $VMName failed: $($_.Exception.Message)" }
    }
    Exit-FarmVM $lease
    Clear-FarmJobStatus -Job $Job
}

foreach ($f in 'out.log', 'err.log') {
    $p = Join-Path $OutDir $f
    if ((Test-Path $p) -and (Get-Item $p).Length -gt 0) { Write-Host "----- $f -----"; Get-Content $p }
}
Write-Host "----- exit code $code; files in $OutDir -----"
if ($null -eq $code) { exit 124 }
exit $code
