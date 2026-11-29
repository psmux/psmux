# Issue #1131: a pane's console host ends when a program outside the pane's job writes on its way out.
#
# When a pseudo console's owner goes away, its conhost tells the programs
# still attached to close (CTRL_CLOSE) and then exits. The inbox conhost of
# Windows 10 could deadlock there: once both of its pipes were broken, its
# paint thread, in the middle of a frame whose write had just failed, ran the
# exit path itself and waited for its own frame to finish, and the other
# threads waited behind it. The conhost then stayed for good, with no client
# and no owner. It takes a program that still writes after the owner is gone,
# so one that is not in the pane's job: `ping -t` prints its statistics when
# it is told to close. Every program a Store pwsh starts is outside the job,
# which is how `test_pane_tree_dies_with_server` met it; from Windows
# PowerShell or cmd the programs are in the job and end before they can write.
#
# psmux now hands the conhost a handle to the write end of its own input pipe
# on Windows 10, so that pipe never reads as broken and the paint thread never
# runs the exit path; the conhost leaves through its signal thread.
#
# So that the suite does not depend on the machine's pwsh being the Store
# one, the writer is started through tests\run_outside_job.cs, which creates
# it with CREATE_BREAKAWAY_FROM_JOB: outside the pane's job from any shell.
# Each case then ends the pane (TerminateProcess of the server, kill-server,
# kill-pane, respawn-pane -k) and waits up to 10 s for the writer, the shell
# and the pane's conhost to end.
#
# Every server runs under -L in a PSMUX_DATA_DIR of its own. Only processes
# this suite recorded are stopped, by pid and start time. Set PSMUX_TEST_EXE
# (or PSMUX_TEST_BIN) to test a binary that is not on PATH.

$ErrorActionPreference = "Continue"
$script:TestsPassed = 0; $script:TestsFailed = 0; $script:TestsSkipped = 0

function Write-Pass($msg) { Write-Host "  [PASS] $msg" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($msg) { Write-Host "  [FAIL] $msg" -ForegroundColor Red; $script:TestsFailed++ }
function Write-Skip($msg) { Write-Host "  [SKIP] $msg" -ForegroundColor Yellow; $script:TestsSkipped++ }
function Write-Head($msg) { Write-Host "`n--- $msg ---" -ForegroundColor Yellow }
function Check($ok, $pass, $fail) { if ($ok) { Write-Pass $pass } else { Write-Fail $fail } }

. "$PSScriptRoot\isolated_config.ps1"

$PSMUX = $env:PSMUX_TEST_EXE
if (-not $PSMUX) { $PSMUX = $env:PSMUX_TEST_BIN }
if (-not $PSMUX) { $cmd = Get-Command psmux -EA SilentlyContinue; if ($cmd) { $PSMUX = $cmd.Source } }
if (-not $PSMUX) { Write-Error "psmux binary not found"; exit 1 }

foreach ($v in 'PSMUX_SESSION_NAME', 'PSMUX_SESSION', 'PSMUX_PANE', 'PSMUX_TARGET_SESSION', 'PSMUX_TARGET_FULL', 'TMUX', 'TMUX_PANE', 'PSMUX_NO_HOST_INPUT_HOLD') {
    Remove-Item "Env:$v" -EA SilentlyContinue
}
$env:PSMUX_NO_WARM = "1"

$TMP = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_ced_" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force $TMP | Out-Null
$env:PSMUX_DATA_DIR = Join-Path $TMP 'data'
New-Item -ItemType Directory -Force $env:PSMUX_DATA_DIR | Out-Null

Add-Type -TypeDefinition @'
using System; using System.Runtime.InteropServices;
public static class CedNative {
  [DllImport("kernel32.dll")] static extern IntPtr OpenProcess(uint a, bool i, int pid);
  [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr h);
  [DllImport("ntdll.dll")] static extern int NtQueryInformationProcess(IntPtr h, int c, out IntPtr v, int l, out int r);
  // The conhost a process is attached to (ProcessConsoleHostProcess), 0 if none.
  public static int ConsoleHost(int pid) {
    IntPtr h = OpenProcess(0x1000, false, pid); if (h == IntPtr.Zero) return 0;
    try { IntPtr v; int r; if (NtQueryInformationProcess(h, 49, out v, IntPtr.Size, out r) != 0) return 0; return (int)(v.ToInt64() & ~3L); }
    finally { CloseHandle(h); }
  }
}
'@

Write-Host "`n=== A pane's console host ends when a program outside the pane's job writes on its way out ===" -ForegroundColor Cyan
Write-Host "  Binary:   $PSMUX"
Write-Host "  Windows:  $([Environment]::OSVersion.Version)$(if ($env:PSMUX_CONPTY_DIR) { ", panes on $env:PSMUX_CONPTY_DIR" })"

# Every process this suite saw, as pid -> start time, so a pid is stopped only
# while it still names the same process.
$script:Seen = @{}
function Remember([int]$id) {
    $p = Get-Process -Id $id -EA SilentlyContinue
    if ($p) { $script:Seen[$id] = $p.StartTime }
}
function Alive([int]$id) {
    $p = Get-Process -Id $id -EA SilentlyContinue
    return [bool]($p -and $script:Seen.ContainsKey($id) -and $p.StartTime -eq $script:Seen[$id])
}
function Wait-Gone([int[]]$ids, [int]$ms = 10000) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    do {
        $left = @($ids | Where-Object { Alive $_ })
        if ($left.Count -eq 0) { return @() }
        Start-Sleep -Milliseconds 250
    } while ($sw.ElapsedMilliseconds -lt $ms)
    return $left
}
function Name-Of([int]$id) { $p = Get-Process -Id $id -EA SilentlyContinue; if ($p) { "$($p.ProcessName):$id" } else { "$id" } }

$script:Namespaces = @()
function New-Ns { $n = "ced" + [guid]::NewGuid().ToString('N').Substring(0, 8); $script:Namespaces += $n; $n }

# A started session and its panes' shell pids and conhost pids.
function Start-Server([int]$panes, [string]$config = '') {
    $ns = New-Ns
    [System.IO.File]::WriteAllText($PsmuxIsolatedConfig, $config, [System.Text.UTF8Encoding]::new($false))
    & $PSMUX -L $ns new-session -d -s s -x 120 -y 30 2>&1 | Out-Null
    for ($i = 1; $i -lt $panes; $i++) { & $PSMUX -L $ns split-window -t s 2>&1 | Out-Null }
    # Wait for every pane's shell to have a console host.
    $info = @()
    for ($t = 0; $t -lt 80; $t++) {
        $info = @(& $PSMUX -L $ns list-panes -a -F '#{pane_id} #{pane_pid}' 2>$null | ForEach-Object {
            $id, $pp = $_ -split ' '
            [pscustomobject]@{ Id = $id; Pid = [int]$pp; Host = [CedNative]::ConsoleHost([int]$pp) }
        })
        if ($info.Count -eq $panes -and -not @($info | Where-Object { $_.Host -eq 0 })) { break }
        Start-Sleep -Milliseconds 250
    }
    foreach ($x in $info) { Remember $x.Pid; if ($x.Host) { Remember $x.Host } }
    $srv = [int]((& $PSMUX -L $ns display-message -p -t s '#{pid}') -join '').Trim()
    Remember $srv
    return [pscustomobject]@{ Ns = $ns; Server = $srv; Panes = $info }
}

# Starts `ping -t` outside the pane's job from the pane's shell, and returns
# its pid once its replies show in the pane (0 when it never started).
function Start-Writer($s, $pane) {
    $pidFile = Join-Path $TMP ("w_" + [guid]::NewGuid().ToString('N').Substring(0, 8) + ".pid")
    $shell = (Get-Process -Id $pane.Pid -EA SilentlyContinue).ProcessName
    $line = if ($shell -eq 'cmd') { "`"$script:Runner`" `"$pidFile`" ping -t 127.0.0.1" } else { "& '$script:Runner' '$pidFile' ping -t 127.0.0.1" }
    & $PSMUX -L $s.Ns send-keys -t $pane.Id $line Enter 2>&1 | Out-Null
    $writer = 0
    for ($t = 0; $t -lt 80; $t++) {
        if (-not $writer -and (Test-Path $pidFile)) { $text = (Get-Content $pidFile -Raw -EA SilentlyContinue); if ($text -match '^\d+') { $writer = [int]$Matches[0]; Remember $writer } }
        if ($writer -and ((& $PSMUX -L $s.Ns capture-pane -p -t $pane.Id) -join "`n") -match '127\.0\.0\.1.*(bytes|TTL|ms)') { return $writer }
        Start-Sleep -Milliseconds 250
    }
    return 0
}

function Stop-Leftovers($s) {
    & $PSMUX -L $s.Ns kill-server 2>&1 | Out-Null
    foreach ($id in @($script:Seen.Keys)) { if (Alive $id) { Stop-Process -Id $id -Force -EA SilentlyContinue } }
}

# What is left of a pane 10 s after its ending: the writer, the shell, the host.
function Check-Ended([string]$what, [int]$writer, $pane) {
    $left = @(Wait-Gone @($writer, $pane.Pid, $pane.Host))
    Check ($left -notcontains $writer) "${what}: the program outside the job ended" "${what}: the program outside the job (pid $writer) still runs after 10 s"
    Check ($left -notcontains $pane.Pid) "${what}: the pane's shell ended" "${what}: the pane's shell (pid $($pane.Pid)) still runs after 10 s"
    Check ($left -notcontains $pane.Host) "${what}: the pane's console host ended" "${what}: the pane's console host (pid $($pane.Host)) still runs after 10 s, with nothing attached to it"
}

$csc = "C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe"
if (-not (Test-Path $csc)) { $csc = Join-Path ([Runtime.InteropServices.RuntimeEnvironment]::GetRuntimeDirectory()) "csc.exe" }
$script:Runner = Join-Path $TMP 'run_outside_job.exe'
if (Test-Path $csc) { & $csc -nologo -optimize "-out:$script:Runner" (Join-Path $PSScriptRoot 'run_outside_job.cs') 2>&1 | Out-Null }

try {
    if (-not (Test-Path $script:Runner)) {
        Write-Skip "tests\run_outside_job.cs could not be built (no csc.exe): nothing was checked"
    } else {
        foreach ($case in @(
                @{ Name = 'TerminateProcess of the server, the default shell'; Config = '' },
                @{ Name = 'TerminateProcess of the server, cmd'; Config = "set -g default-shell cmd.exe`n" })) {
            Write-Head $case.Name
            $s = Start-Server 1 $case.Config
            $pane = $s.Panes[0]
            $writer = Start-Writer $s $pane
            Check ($writer -and (Alive $writer)) "ping -t runs outside the pane's job (pid $writer, under $(Name-Of $pane.Pid), host $($pane.Host))" "ping -t did not start outside the pane's job"
            if ($writer) {
                Check ([CedNative]::ConsoleHost($writer) -eq $pane.Host) "it is attached to the pane's console host" "it is attached to console host $([CedNative]::ConsoleHost($writer)), not the pane's $($pane.Host)"
                Stop-Process -Id $s.Server -Force -EA SilentlyContinue
                Check-Ended 'after the server' $writer $pane
            }
            Stop-Leftovers $s
        }

        Write-Head "TerminateProcess of the server, the writer in one of two panes"
        $s = Start-Server 2
        $writer = Start-Writer $s $s.Panes[0]
        Check ([bool]$writer) "ping -t runs outside the first pane's job (pid $writer)" "ping -t did not start outside the pane's job"
        Stop-Process -Id $s.Server -Force -EA SilentlyContinue
        if ($writer) { Check-Ended 'the writer''s pane' $writer $s.Panes[0] }
        $left = @(Wait-Gone @($s.Panes[1].Pid, $s.Panes[1].Host))
        Check ($left.Count -eq 0) "the idle pane's shell and console host ended" "the idle pane left: $(($left | ForEach-Object { Name-Of $_ }) -join ', ')"
        Stop-Leftovers $s

        Write-Head "TerminateProcess of the server with the spare pool on"
        Remove-Item Env:PSMUX_NO_WARM -EA SilentlyContinue
        $s = Start-Server 1
        $env:PSMUX_NO_WARM = "1"
        $writer = Start-Writer $s $s.Panes[0]
        Check ([bool]$writer) "ping -t runs outside the pane's job (pid $writer)" "ping -t did not start outside the pane's job"
        # Every console host the server started: its panes', its spares' and its
        # own (OpenConsole.exe for the panes under PSMUX_CONPTY_DIR).
        $hosts = @(Get-CimInstance Win32_Process -Filter "ParentProcessId = $($s.Server) AND (Name = 'conhost.exe' OR Name = 'OpenConsole.exe')" -EA SilentlyContinue | ForEach-Object { [int]$_.ProcessId })
        foreach ($h in $hosts) { Remember $h }
        Stop-Process -Id $s.Server -Force -EA SilentlyContinue
        if ($writer) { Check-Ended 'the pane' $writer $s.Panes[0] }
        $left = @(Wait-Gone $hosts 2000)
        Check ($hosts.Count -ge 2 -and $left.Count -eq 0) "all $($hosts.Count) console hosts the server had started ended" "of $($hosts.Count) console hosts the server had started, still running: $($left -join ', ')"
        Stop-Leftovers $s
        # A standby server of this namespace that kill-server did not reach.
        Start-Sleep -Milliseconds 500
        Get-CimInstance Win32_Process -Filter "Name = 'psmux.exe'" -EA SilentlyContinue |
            Where-Object { $_.CommandLine -and $_.CommandLine.Contains($s.Ns) } |
            ForEach-Object { Stop-Process -Id $_.ProcessId -Force -EA SilentlyContinue }

        Write-Head "kill-server"
        $s = Start-Server 1
        $writer = Start-Writer $s $s.Panes[0]
        Check ([bool]$writer) "ping -t runs outside the pane's job (pid $writer)" "ping -t did not start outside the pane's job"
        & $PSMUX -L $s.Ns kill-server 2>&1 | Out-Null
        if ($writer) { Check-Ended 'after kill-server' $writer $s.Panes[0] }
        Stop-Leftovers $s

        Write-Head "kill-pane and respawn-pane -k, and the other pane keeps working"
        $s = Start-Server 2
        $a = $s.Panes[0]; $b = $s.Panes[1]
        $writer = Start-Writer $s $a
        Check ([bool]$writer) "ping -t runs outside the first pane's job (pid $writer)" "ping -t did not start outside the pane's job"
        & $PSMUX -L $s.Ns kill-pane -t $a.Id 2>&1 | Out-Null
        if ($writer) { Check-Ended 'kill-pane' $writer $a }
        Check (Alive $b.Host) "kill-pane: the other pane's console host is still running" "kill-pane: the other pane's console host $($b.Host) ended"
        $writer = Start-Writer $s $b
        Check ([bool]$writer) "the other pane runs ping -t outside its job (pid $writer)" "the other pane did not start ping -t"
        & $PSMUX -L $s.Ns respawn-pane -k -t $b.Id 2>&1 | Out-Null
        if ($writer) { Check-Ended 'respawn-pane -k' $writer $b }
        $m = 'CED' + (Get-Random)
        $answered = $false
        for ($t = 0; $t -lt 80 -and -not $answered; $t++) {
            if ($t % 8 -eq 4) { & $PSMUX -L $s.Ns send-keys -t $b.Id "'$m' + ':ok'" Enter 2>&1 | Out-Null }
            $answered = ((& $PSMUX -L $s.Ns capture-pane -p -t $b.Id) -join "`n") -match "(?m)^${m}:ok"
            if (-not $answered) { Start-Sleep -Milliseconds 250 }
        }
        Check $answered "respawn-pane -k: the new shell runs commands" "respawn-pane -k: the new shell did not answer"
        $newPid = [int]((& $PSMUX -L $s.Ns display-message -p -t $b.Id '#{pane_pid}') -join '').Trim()
        Remember $newPid
        $newHost = [CedNative]::ConsoleHost($newPid); if ($newHost) { Remember $newHost }
        $new = [pscustomobject]@{ Id = $b.Id; Pid = $newPid; Host = $newHost }
        $writer = Start-Writer $s $new
        Check ([bool]$writer) "the respawned pane runs ping -t outside its job (pid $writer)" "the respawned pane did not start ping -t"
        Stop-Process -Id $s.Server -Force -EA SilentlyContinue
        if ($writer) { Check-Ended 'the respawned pane, after the server' $writer $new }
        Stop-Leftovers $s
    }
} finally {
    foreach ($n in $script:Namespaces) { & $PSMUX -L $n kill-server 2>&1 | Out-Null }
    foreach ($id in @($script:Seen.Keys)) { if (Alive $id) { Stop-Process -Id $id -Force -EA SilentlyContinue } }
    Remove-PsmuxIsolatedConfig
    Remove-Item Env:PSMUX_DATA_DIR, Env:PSMUX_NO_WARM -EA SilentlyContinue
    Start-Sleep -Milliseconds 500
    Remove-Item $TMP -Recurse -Force -EA SilentlyContinue
}

Write-Host "`n=== Results: $($script:TestsPassed) passed, $($script:TestsFailed) failed, $($script:TestsSkipped) skipped ===" `
    -ForegroundColor $(if ($script:TestsFailed) { 'Red' } else { 'Green' })
exit $script:TestsFailed
