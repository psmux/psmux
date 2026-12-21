# A raw TCP client that sends AUTH alone, reads the OK and only then, after a
# pause, sends its command, gets its reply.
#
# The per session server read a connection's first line after OK with a 2 s
# deadline, so a client that paused longer (a script on a loaded machine, a VM
# paging back in after a restore) had its connection closed with no reply at
# all and its command unread: "An established connection was aborted" on the
# read. test_issue798_shared_ok_waiters met it in 2 of 4 runs on freshly
# restored VMs. tmux never drops a client for being slow to send its command.
#
# Checked in BOTH modes (default and PSMUX_SERVER_MODE=shared):
#   A  pauses of 0, 2.5 s and 6 s between OK and the command: exactly one OK
#      and the command's reply, every time
#   B  the command after the pause ran: `set -g @slow` then read back
#   C  a pipelined client (AUTH and command in one write) is unchanged
#
# Private USERPROFILE, PSMUX_DATA_DIR and config, a -L namespace per mode;
# cleanup is `-L <ns> kill-server`. PSMUX_EXE picks the binary (defaults to
# target\release\psmux.exe).

$ErrorActionPreference = "Continue"
foreach ($name in @(Get-ChildItem Env: | Where-Object { $_.Name -like 'PSMUX_*' -and $_.Name -ne 'PSMUX_SERVER_MODE' -and $_.Name -ne 'PSMUX_EXE' -or $_.Name -like 'TMUX*' } | ForEach-Object Name)) {
    Remove-Item "Env:$name"
}
Remove-Item Env:SHELL -EA SilentlyContinue
$PSMUX = $env:PSMUX_EXE
if (-not $PSMUX) { $PSMUX = (Resolve-Path "$PSScriptRoot\..\target\release\psmux.exe" -EA SilentlyContinue).Path }
if (-not $PSMUX) { Write-Error "psmux binary not found"; exit 1 }

$script:TestsPassed = 0
$script:TestsFailed = 0
$script:Namespaces = @()
function Write-Pass($msg) { Write-Host "  [PASS] $msg" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($msg) { Write-Host "  [FAIL] $msg" -ForegroundColor Red; $script:TestsFailed++ }
function Check($name, $got, $want) {
    if ("$got" -ceq "$want") { Write-Pass "$name = '$got'" } else { Write-Fail "$name`n      expected: [$want]`n      got:      [$got]" }
}

$TempHome = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_slowok_" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force $TempHome | Out-Null
$env:USERPROFILE = $TempHome
$env:PSMUX_DATA_DIR = $TempHome
$env:PSMUX_NO_WARM = "1"
$POWERSHELL = (Get-Command pwsh -EA SilentlyContinue).Source
if (-not $POWERSHELL) { $POWERSHELL = (Get-Command powershell).Source }
$conf = Join-Path $TempHome "slowok.conf"
"set -g default-shell '$POWERSHELL -NoLogo -NoProfile'" | Set-Content $conf -Encoding ASCII
$env:PSMUX_CONFIG_FILE = $conf

function Get-Listener([string]$Ns, [string]$Session) {
    $pf = Join-Path $TempHome "$($Ns)__$Session.port"; $kf = Join-Path $TempHome "$($Ns)__$Session.key"
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt 20000) {
        if ((Test-Path $pf) -and (Test-Path $kf)) {
            try {
                $p = [int](Get-Content $pf -Raw).Trim(); $k = (Get-Content $kf -Raw).Trim()
                if ($p -gt 0 -and $k) { return @{ Port = $p; Key = $k } }
            } catch { }
        }
        Start-Sleep -Milliseconds 100
    }
    return $null
}

# One raw connection: AUTH, then (with -WaitOk) read the OK and pause
# $PauseMs before the command. Every line received, and the error if any.
function Invoke-Raw {
    param($L, [string[]]$Lines, [switch]$WaitOk, [int]$PauseMs = 0)
    $tcp = New-Object System.Net.Sockets.TcpClient
    $tcp.NoDelay = $true
    $acc = New-Object System.Collections.Generic.List[string]
    $err = ''
    try {
        $tcp.Connect("127.0.0.1", $L.Port)
        $st = $tcp.GetStream(); $st.ReadTimeout = 15000
        $wr = New-Object System.IO.StreamWriter($st); $wr.NewLine = "`n"
        $rd = New-Object System.IO.StreamReader($st)
        $wr.WriteLine("AUTH $($L.Key)")
        if ($WaitOk) {
            $wr.Flush()
            $first = $rd.ReadLine()
            if ($null -ne $first) { $acc.Add($first) }
            if ($first -ne "OK") { return @{ lines = $acc.ToArray(); err = 'no OK' } }
            if ($PauseMs) { Start-Sleep -Milliseconds $PauseMs }
        }
        foreach ($l in $Lines) { $wr.WriteLine($l) }
        $wr.Flush()
        while ($true) { $l = $rd.ReadLine(); if ($null -eq $l) { break }; $acc.Add($l) }
    } catch { $err = ($_.Exception.InnerException.Message, $_.Exception.Message | Where-Object { $_ } | Select-Object -First 1) } finally { $tcp.Close() }
    return @{ lines = $acc.ToArray(); err = $err }
}
function OkCount($r) { @($r.lines | Where-Object { $_ -eq 'OK' }).Count }
function Body($r) { (@($r.lines | Where-Object { $_ -ne 'OK' -and $_ -ne '' }) -join '|') }
function P { (& $PSMUX -L $script:Ns @args 2>&1 | Out-String).TrimEnd("`r", "`n") }

Write-Host "`n=== OK waiter that pauses before its command ===" -ForegroundColor Cyan
Write-Host "  Binary: $PSMUX"

foreach ($mode in @('default', 'shared')) {
    if ($mode -eq 'shared') { $env:PSMUX_SERVER_MODE = 'shared' } else { Remove-Item Env:PSMUX_SERVER_MODE -EA SilentlyContinue }
    $script:Ns = "slowok" + $mode.Substring(0, 2) + [guid]::NewGuid().ToString('N').Substring(0, 6)
    $script:Namespaces += $script:Ns
    Write-Host "`n--- mode $mode (-L $($script:Ns)) ---" -ForegroundColor Cyan
    P new-session -d -s A -x 120 -y 30 | Out-Null
    $LA = Get-Listener $script:Ns 'A'
    if (-not $LA) { Write-Fail "[$mode] session A did not register"; continue }

    # A: pauses after OK.
    foreach ($pause in 0, 2500, 6000) {
        $r = Invoke-Raw $LA @("display-message -p slow-$pause") -WaitOk -PauseMs $pause
        $detail = if ($r.err) { " (error: $($r.err))" } else { '' }
        Check "[$mode] A: pause $pause ms, OK count$detail" (OkCount $r) 1
        Check "[$mode] A: pause $pause ms, reply$detail" (Body $r) "slow-$pause"
    }

    # B: the paused command ran.
    $r = Invoke-Raw $LA @('set-option -g @slow yes') -WaitOk -PauseMs 3000
    if ($r.err) { Write-Fail "[$mode] B: set -g after a 3 s pause: $($r.err)" } else { Write-Pass "[$mode] B: set -g after a 3 s pause answered" }
    Check "[$mode] B: @slow set" (P show-options -gv -t A '@slow') 'yes'

    # C: pipelined client.
    $r = Invoke-Raw $LA @('display-message -p pipe')
    Check "[$mode] C: pipelined OK count" (OkCount $r) 1
    Check "[$mode] C: pipelined reply" (Body $r) 'pipe'

    & $PSMUX -L $script:Ns kill-server 2>&1 | Out-Null
}
Remove-Item Env:PSMUX_SERVER_MODE -EA SilentlyContinue
foreach ($ns in $script:Namespaces) { & $PSMUX -L $ns kill-server 2>&1 | Out-Null }
Remove-Item $TempHome -Recurse -Force -EA SilentlyContinue

Write-Host "`nRESULT: $($script:TestsPassed) passed, $($script:TestsFailed) failed"
if ($script:TestsFailed -gt 0) { exit 1 } else { exit 0 }
