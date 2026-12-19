# Issue #1140: Ctrl+C is lost in a shell pane for 10 s after an unrelated ssh.exe or wsl.exe starts
#
# The Ctrl+C router's boot-window guard (issue #579) is for a WSL bridge the
# pane is booting that no pane-scoped check can see. Bounded by age alone
# (30eab992), it took ANY wsl.exe or ssh.exe that had started on the machine
# in the last 10 s for that bridge whenever the pane shell had no child: a
# `git fetch` over SSH, a `wsl` typed in another pane or window. The router
# then stripped ENABLE_PROCESSED_INPUT and sent only the raw 0x03, which a
# pwsh inside Start-Sleep ignores, so the press was lost (1 in 24 on a machine
# that pulls a repository over SSH once a minute).
#
# The guard now leaves out a fresh bridge whose parent is alive, is no younger
# than the bridge and is not wslservice: that parent started it, and it is not
# in the asking pane, where the descendant walk would have found the bridge.
# It still counts a bridge under wslservice, a bridge whose parent has exited,
# and one whose parent cannot be told from a recycled pid.
#
#   [1] ssh.exe another live process started   -> Start-Sleep is interrupted
#   [2] wsl.exe another live process started   -> Start-Sleep is interrupted
#   [3] guard: wsl.exe under wslservice.exe    -> the guard holds the signal back
#   [4] guard: wsl.exe whose parent has exited -> the guard holds the signal back
#   [5] control: no bridge at all              -> Start-Sleep is interrupted
#
# Each case runs 3 times. The bridges are synthetic, as in
# test_ctrlc_unrelated_bridge.ps1: ping.exe copied as ssh.exe and wsl.exe into
# a private temp directory, and cmd.exe copied as wslservice.exe to give [3]
# its parent. The router goes by image name and by parent, so this is the code
# path of the real ones, with no WSL distribution and no network (the copies
# ping 127.0.0.1). In [1] and [2] this script is the live parent.
#
# PSMUX_EXE (else psmux on PATH) picks the binary. Own PSMUX_DATA_DIR and a -L
# namespace per run; cleanup is `-L <ns> kill-server` plus the copies' PIDs,
# found by their unique exe path.

$ErrorActionPreference = "Continue"
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)
foreach ($name in @(Get-ChildItem Env: | Where-Object { $_.Name -like 'PSMUX_*' -and $_.Name -ne 'PSMUX_SERVER_MODE' -and $_.Name -ne 'PSMUX_EXE' -or $_.Name -like 'TMUX*' } | ForEach-Object Name)) {
    Remove-Item "Env:$name"
}
Remove-Item Env:SHELL -EA SilentlyContinue
$PSMUX = $env:PSMUX_EXE
if (-not $PSMUX) { $PSMUX = (Get-Command psmux -EA SilentlyContinue).Source }
if (-not $PSMUX) { Write-Error "psmux binary not found (set PSMUX_EXE)"; exit 1 }

$RUNS = 3
# The router's boot window (src/platform.rs BRIDGE_BOOT_WINDOW) is 10 s.
$BootWindowSec = 10
$script:TestsPassed = 0
$script:TestsFailed = 0
$script:Namespaces = @()
function Write-Pass($msg) { Write-Host "  [PASS] $msg" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($msg) { Write-Host "  [FAIL] $msg" -ForegroundColor Red; $script:TestsFailed++ }

$Temp = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_ctrlc_bl_" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force $Temp | Out-Null
$env:PSMUX_DATA_DIR = $Temp
$env:PSMUX_NO_WARM = "1"
$env:PSMUX_RUN_NOPAUSE = "1"

$Cmd = Join-Path $env:WINDIR "System32\cmd.exe"
$SshExe = Join-Path $Temp "ssh.exe"
$WslExe = Join-Path $Temp "wsl.exe"
$ServiceExe = Join-Path $Temp "wslservice.exe"
Copy-Item (Join-Path $env:WINDIR "System32\PING.EXE") $SshExe -Force -EA SilentlyContinue
Copy-Item (Join-Path $env:WINDIR "System32\PING.EXE") $WslExe -Force -EA SilentlyContinue
Copy-Item $Cmd $ServiceExe -Force -EA SilentlyContinue
if (-not ((Test-Path $SshExe) -and (Test-Path $WslExe) -and (Test-Path $ServiceExe))) {
    Write-Host "SKIP: could not stage the synthetic bridge executables" -ForegroundColor Yellow
    Remove-Item -Recurse -Force $Temp -EA SilentlyContinue
    exit 0
}
# 90 echo requests: a copy that cleanup missed still ends by itself.
$BridgeArgs = "-n 90 127.0.0.1"

function Cap($ns) { (& $PSMUX -L $ns capture-pane -p -t d -S -200 2>$null) -join "`n" }
function WaitFor($ns, $re, $ms) {
    $dl = [DateTime]::UtcNow.AddMilliseconds($ms)
    do { if ((Cap $ns) -match $re) { return $true }; Start-Sleep -Milliseconds 150 } while ([DateTime]::UtcNow -lt $dl)
    return $false
}
$BridgeNames = "Name LIKE 'wsl%' OR Name = 'ssh.exe' OR Name = 'ubuntu.exe' OR Name = 'debian.exe' OR Name = 'kali.exe'"
function Is-Mine($p) { $p.ExecutablePath -and $p.ExecutablePath.StartsWith($Temp, [StringComparison]::OrdinalIgnoreCase) }
function Copies { @(Get-CimInstance Win32_Process -Filter $BridgeNames -EA SilentlyContinue | Where-Object { Is-Mine $_ }) }
function Stop-Copies { foreach ($c in Copies) { Stop-Process -Id $c.ProcessId -Force -EA SilentlyContinue } }

# The guard looks at the whole machine, so a bridge of the machine's own that
# is under 10 s old (a real `git fetch` over SSH, a WSL that just booted) would
# decide a run in place of the copy the case starts. Wait for none to be left.
function Wait-NoFreshBridge([int]$ms) {
    $dl = [DateTime]::UtcNow.AddMilliseconds($ms)
    do {
        $now = Get-Date
        $fresh = @(Get-CimInstance Win32_Process -Filter $BridgeNames -EA SilentlyContinue | Where-Object {
            $_.Name -ne 'wslservice.exe' -and -not (Is-Mine $_) -and $_.CreationDate -and
            ($now - $_.CreationDate).TotalSeconds -lt ($BootWindowSec + 2)
        })
        if ($fresh.Count -eq 0) { return $true }
        Start-Sleep -Milliseconds 500
    } while ([DateTime]::UtcNow -lt $dl)
    return $false
}

# Starts one copy in the given shape and returns its Win32_Process, or a text
# that says why the shape was not reached.
function Start-Bridge([string]$shape) {
    switch ($shape) {
        'launched-ssh' { $starter = Start-Process -FilePath $SshExe -ArgumentList $BridgeArgs -WindowStyle Hidden -PassThru }
        'launched-wsl' { $starter = Start-Process -FilePath $WslExe -ArgumentList $BridgeArgs -WindowStyle Hidden -PassThru }
        # The copy of cmd.exe runs the bridge and waits for it.
        'service'      { $starter = Start-Process -FilePath $ServiceExe -ArgumentList "/c `"$WslExe`" $BridgeArgs" -WindowStyle Hidden -PassThru }
        # `start /b` hands the bridge to the console and cmd.exe exits at once.
        'orphan'       { $starter = Start-Process -FilePath $Cmd -ArgumentList "/c start `"`" /b `"$WslExe`" $BridgeArgs" -WindowStyle Hidden -PassThru }
    }
    if ($shape -eq 'orphan') { $null = $starter.WaitForExit(5000) }
    $dl = [DateTime]::UtcNow.AddSeconds(10)
    do {
        $bridge = if ($shape -like 'launched-*') { Copies | Where-Object { $_.ProcessId -eq $starter.Id } }
                  else { Copies | Where-Object { $_.Name -eq 'wsl.exe' -and $_.ParentProcessId -eq $starter.Id } }
        $bridge = @($bridge)[0]
        if (-not $bridge) { Start-Sleep -Milliseconds 100 }
    } until ($bridge -or [DateTime]::UtcNow -gt $dl)
    if (-not $bridge) { return "the bridge did not start" }
    $parent = Get-CimInstance Win32_Process -Filter "ProcessId=$($bridge.ParentProcessId)" -EA SilentlyContinue
    switch -Wildcard ($shape) {
        'launched-*' { if (-not $parent -or $parent.ProcessId -ne $PID) { return "the bridge's parent is not this script" } }
        'service'    { if (-not $parent -or $parent.Name -ne 'wslservice.exe') { return "the bridge's parent is not wslservice.exe" } }
        'orphan'     { if ($parent) { return "the bridge's parent $($parent.Name) is still alive" } }
    }
    return $bridge
}

# One run: a pane whose shell sits in Start-Sleep with no child, the bridge in
# its shape, C-c, then whether the prompt came back. Returns
# "interrupted", "ran on" or a setup failure text.
function Run-Case([string]$shape, [int]$i) {
    $ns = "cbl" + [guid]::NewGuid().ToString('N').Substring(0, 8)
    $script:Namespaces += $ns
    try {
        & $PSMUX -L $ns -f NUL new-session -d -s d -x 120 -y 30
        if (-not (WaitFor $ns '(?m)>\s*$' 30000)) { return "no prompt" }
        & $PSMUX -L $ns send-keys -t d "Write-Output ('CBL'+'SLEEP$i'); Start-Sleep 100" Enter
        if (-not (WaitFor $ns "(?m)^CBLSLEEP$i\s*$" 20000)) { return "Start-Sleep did not start" }
        if (-not (Wait-NoFreshBridge 30000)) { return "the machine keeps starting bridges of its own" }
        if ($shape -ne 'none') {
            $bridge = Start-Bridge $shape
            if ($bridge -is [string]) { return $bridge }
        }
        & $PSMUX -L $ns send-keys -t d C-c
        if ($shape -ne 'none') {
            $age = ((Get-Date) - $bridge.CreationDate).TotalSeconds
            if ($age -ge ($BootWindowSec - 2)) { return ("the bridge was {0:N1} s old at the press" -f $age) }
            if (-not (Get-Process -Id $bridge.ProcessId -EA SilentlyContinue)) { return "the bridge was gone at the press" }
        }
        # Interrupted = the prompt is back after the marker.  Typing the next
        # line at once and waiting for it to run is not proof either way: a
        # Ctrl+C that reaches pwsh as ONE event (issue #1156, and what a
        # native console sends) races that typeahead, and pwsh drops it when
        # the interrupt lands after it (measured on master with
        # `send-keys -l` 0x03: Start-Sleep cancelled, prompt back, the typed
        # line gone, 1 run in 25).
        if (WaitFor $ns "(?s)\nCBLSLEEP$i\s*\n.*>\s*$" 6000) { return "interrupted" }
        & $PSMUX -L $ns has-session -t d 2>$null
        if ($LASTEXITCODE -ne 0) { return "server gone" }
        return "ran on"
    } finally {
        Stop-Copies
        & $PSMUX -L $ns kill-server 2>&1 | Out-Null
    }
}

function Case([string]$label, [string]$shape, [string]$want) {
    Write-Host "`n$label" -ForegroundColor Yellow
    # Only "interrupted" and "ran on" are verdicts. A run whose setup failed
    # says nothing about Ctrl+C, so it is redone, at most 3 times per case,
    # and then counts as a failure.
    $ok = 0; $bad = @(); $redo = @(); $i = 0
    while (($ok + $bad.Count) -lt $RUNS) {
        $i++
        $r = Run-Case $shape $i
        if ($r -eq $want) { $ok++ }
        elseif ($r -eq 'interrupted' -or $r -eq 'ran on') { $bad += "run ${i}: Start-Sleep $r" }
        elseif ($redo.Count -lt 3) { $redo += "run ${i}: $r"; Write-Host "    redo, setup failed: $r" -ForegroundColor DarkYellow }
        else { $bad += "run ${i}: $r" }
    }
    if ($bad.Count -eq 0) { Write-Pass "$label ($RUNS of $RUNS $want)" }
    else { Write-Fail "$label ($ok of $RUNS $want; $($bad -join '; '))" }
}

Write-Host "=== Ctrl+C and a fresh VT bridge another process started ($PSMUX) ===" -ForegroundColor Cyan
try {
    Case "[1] ssh.exe another live process started, Start-Sleep 100" 'launched-ssh' 'interrupted'
    Case "[2] wsl.exe another live process started, Start-Sleep 100" 'launched-wsl' 'interrupted'
    Case "[3] guard: wsl.exe under wslservice.exe, the signal is held back" 'service' 'ran on'
    Case "[4] guard: wsl.exe whose parent has exited, the signal is held back" 'orphan' 'ran on'
    Case "[5] control: no bridge, Start-Sleep 100" 'none' 'interrupted'
}
catch {
    Write-Fail "exception: $_"
}
finally {
    Stop-Copies
    Get-CimInstance Win32_Process -Filter "Name = 'wslservice.exe'" -EA SilentlyContinue | Where-Object { Is-Mine $_ } |
        ForEach-Object { Stop-Process -Id $_.ProcessId -Force -EA SilentlyContinue }
    foreach ($n in $script:Namespaces) { & $PSMUX -L $n kill-server 2>&1 | Out-Null }
    Remove-Item -Recurse -Force $Temp -EA SilentlyContinue
}

Write-Host "`n=== Results: $($script:TestsPassed) passed, $($script:TestsFailed) failed ===" -ForegroundColor Cyan
exit $script:TestsFailed
