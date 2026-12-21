# The shared server (#798, PSMUX_SERVER_MODE=shared) must sleep while a
# persistent connection sits idle, as the per session server does.
#
# Round 29: the shared loop points the reader threads' host colours at the
# session it enters before every pass, through set_shared_host_colors, and PR
# 1205 (#1204) made that call wake the loop (pane_theme::request_check). With
# a frame receiver open (any PERSISTENT connection, an attached client) every
# pass woke the next one: a full core for as long as the connection stayed
# open (test_issue943_failing_kinds_tcp 0/32, test_issue658 idle server 111
# percent). The default mode never had it; the suite runs in either mode and
# asserts the same numbers.
#
# Cases: an idle PERSISTENT connection with no command, one after a command
# that works, one after a command that fails, and in shared mode a server
# with two sessions (the loop enters both on every pass). Each measures the
# server's CPU over 3 s with the connection open and 2 s after it closes.
#
# Private USERPROFILE, PSMUX_DATA_DIR and empty config, a -L namespace per
# case; cleanup is `-L <ns> kill-server`, then the server's own PID if it is
# still there. PSMUX_EXE picks the binary (defaults to target\release\psmux.exe).

$ErrorActionPreference = "Continue"
foreach ($name in @(Get-ChildItem Env: | Where-Object { $_.Name -like 'PSMUX_*' -and $_.Name -ne 'PSMUX_SERVER_MODE' -and $_.Name -ne 'PSMUX_EXE' -or $_.Name -like 'TMUX*' } | ForEach-Object Name)) {
    Remove-Item "Env:$name"
}
$PSMUX = $env:PSMUX_EXE
if (-not $PSMUX) { $PSMUX = (Resolve-Path "$PSScriptRoot\..\target\release\psmux.exe" -EA SilentlyContinue).Path }
if (-not $PSMUX) { Write-Error "psmux binary not found"; exit 1 }
$mode = if ($env:PSMUX_SERVER_MODE -eq 'shared') { 'shared' } else { 'default' }

$script:TestsPassed = 0
$script:TestsFailed = 0
function Write-Pass($msg) { Write-Host "  [PASS] $msg" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($msg) { Write-Host "  [FAIL] $msg" -ForegroundColor Red; $script:TestsFailed++ }

$TempHome = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_sliw_" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force $TempHome | Out-Null
$env:USERPROFILE = $TempHome
$env:PSMUX_DATA_DIR = $TempHome
$env:PSMUX_CONFIG_FILE = Join-Path $TempHome "empty.conf"
Set-Content -Path $env:PSMUX_CONFIG_FILE -Value ""

# CPU seconds the server may spend in the open window (3 s) and after close
# (2 s). An idle server spends a few hundredths; the spin spent 3.6.
$OpenLimit = 0.6
$AfterLimit = 0.4

function Server-Cpu($proc, $seconds) {
    $proc.Refresh(); $t0 = $proc.TotalProcessorTime
    Start-Sleep -Seconds $seconds
    $proc.Refresh()
    return [math]::Round(($proc.TotalProcessorTime - $t0).TotalSeconds, 2)
}

$cases = @(
    @{ Name = 'idle PERSISTENT connection, no command'; Cmd = $null; Second = $false }
    @{ Name = 'idle after a command that works'; Cmd = 'set -g @x 1'; Second = $false }
    @{ Name = 'idle after a command that fails'; Cmd = 'show-options codepoint-width'; Second = $false }
)
if ($mode -eq 'shared') {
    $cases += @{ Name = 'two sessions on the shared server, idle connection to one'; Cmd = 'set -g @x 1'; Second = $true }
}

Write-Host "`n=== the server sleeps while a persistent connection is idle ($mode mode) ===" -ForegroundColor Cyan
Write-Host "  Binary: $PSMUX"
$started = @()
try {
    $k = 0
    foreach ($case in $cases) {
        $k++
        $ns = "sliw_" + [guid]::NewGuid().ToString('N').Substring(0, 6)
        & $PSMUX -L $ns new-session -d -s s -x 100 -y 30 2>&1 | Out-Null
        if ($case.Second) { & $PSMUX -L $ns new-session -d -s t -x 100 -y 30 2>&1 | Out-Null }
        Start-Sleep -Seconds 2
        $serverPid = [int]((& $PSMUX -L $ns display -p -t s '#{pid}') | Select-Object -Last 1)
        $proc = Get-Process -Id $serverPid -EA SilentlyContinue
        if (-not $proc) { Write-Fail "[$k] $($case.Name): server did not start"; continue }
        $started += $serverPid
        if ($case.Second) {
            $tPid = [int]((& $PSMUX -L $ns display -p -t t '#{pid}') | Select-Object -Last 1)
            if ($mode -eq 'shared' -and $tPid -ne $serverPid) { Write-Fail "[$k] sessions s and t are not on one shared server ($serverPid, $tPid)"; continue }
        }
        $port = [int](Get-Content (Join-Path $TempHome "${ns}__s.port") -Raw).Trim()
        $key = (Get-Content (Join-Path $TempHome "${ns}__s.key") -Raw).Trim()
        $client = New-Object System.Net.Sockets.TcpClient("127.0.0.1", $port)
        $stream = $client.GetStream(); $stream.ReadTimeout = 3000
        $w = New-Object System.IO.StreamWriter($stream); $w.NewLine = "`n"; $w.AutoFlush = $true
        $r = New-Object System.IO.StreamReader($stream)
        $w.WriteLine("AUTH $key"); $ok = $r.ReadLine()
        $w.WriteLine("PERSISTENT")
        if ($case.Cmd) { $w.WriteLine($case.Cmd) }
        Start-Sleep -Milliseconds 500
        $cpu = Server-Cpu $proc 3
        # The connection still works: the next line runs.
        try { $w.WriteLine("set-option -g @alive $k") } catch {}
        Start-Sleep -Milliseconds 800
        $alive = (& $PSMUX -L $ns show -gv '@alive' 2>&1) -join ''
        $client.Close()
        Start-Sleep -Milliseconds 1500
        $cpuAfter = Server-Cpu $proc 2
        $good = ($ok -eq 'OK') -and ($alive -eq "$k") -and $cpu -lt $OpenLimit -and $cpuAfter -lt $AfterLimit
        $detail = "(OK: $($ok -eq 'OK'), next line ran: $($alive -eq "$k"), server cpu $cpu s in 3 s open, $cpuAfter s in 2 s after close)"
        if ($good) { Write-Pass "[$k] $($case.Name) $detail" } else { Write-Fail "[$k] $($case.Name) $detail" }
        & $PSMUX -L $ns kill-server 2>&1 | Out-Null
        Start-Sleep -Milliseconds 500
    }
}
finally {
    foreach ($id in $started) {
        $p = Get-Process -Id $id -EA SilentlyContinue
        if ($p -and $p.Path -eq (Get-Item $PSMUX).FullName) { Stop-Process -Id $id -Force -EA SilentlyContinue }
    }
    Remove-Item -Recurse -Force $TempHome -EA SilentlyContinue
}

Write-Host "`n=== Results: $($script:TestsPassed) passed, $($script:TestsFailed) failed ===" -ForegroundColor Cyan
exit $script:TestsFailed
