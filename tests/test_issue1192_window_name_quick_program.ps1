# Issue #1192: with automatic-rename on, a program that starts and prints at once
# left the window with the shell's name until it printed again.
#
# The name check runs once a second at most and reads the process table of the
# check before it, while a new one is taken behind it. A check on a table from
# before the output has to run again. When the program started and printed
# within about 100 ms of the previous check, the check was dated after the
# output and did not.
#
# A stand in for the shell (window_name_quick_child.cs) prints a line, which
# starts a check, waits a few ms and starts a child that prints one line. The
# wait is swept, since how soon after the check the child appears depends on
# the machine. Every wait must end with the child's name on the window, and
# with the parent's name again after the child exits.
#
# A client has to be attached: without one the server dates output up to a
# second late, which hides the miss. tests/conptycap.cs holds it in a
# pseudoconsole, so no window opens.
#
# Default mode and PSMUX_SERVER_MODE=shared. Isolation: private USERPROFILE,
# PSMUX_DATA_DIR and config, a unique -L namespace per mode, cleanup by
# `-L <ns> kill-server` and the pids started here. PSMUX_TEST_BIN tests another
# binary.

$ErrorActionPreference = "Continue"
$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }
$script:TestsPassed = 0; $script:TestsFailed = 0
function Write-Pass($msg) { Write-Host "  [PASS] $msg" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($msg) { Write-Host "  [FAIL] $msg" -ForegroundColor Red; $script:TestsFailed++ }
function Write-Info($msg) { Write-Host "  [INFO] $msg" -ForegroundColor DarkCyan }

Write-Host "binary: $PSMUX ($(& $PSMUX -V))" -ForegroundColor Cyan
Get-ChildItem Env: | Where-Object Name -match '^(PSMUX_|TMUX)|^NO_COLOR$|^SHELL$' | ForEach-Object { Remove-Item "Env:$($_.Name)" }
$savedProfile = $env:USERPROFILE
$TAG  = [guid]::NewGuid().ToString('N').Substring(0, 6)
$root = Join-Path ([System.IO.Path]::GetTempPath()) "psmux_wnq_$TAG"
New-Item -ItemType Directory -Force (Join-Path $root 'data') | Out-Null
$csc = 'C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe'
foreach ($n in 'rootx', 'childx') { & $csc /nologo "/out:$root\$n.exe" (Join-Path $PSScriptRoot 'window_name_quick_child.cs') | Out-Null }
& $csc /nologo "/out:$root\conptycap.exe" (Join-Path $PSScriptRoot 'conptycap.cs') | Out-Null
if (-not (Test-Path "$root\childx.exe") -or -not (Test-Path "$root\conptycap.exe")) { Write-Fail 'could not build the stand in programs'; exit 1 }
$env:USERPROFILE = $root
$env:PSMUX_DATA_DIR = Join-Path $root 'data'
$conf = Join-Path $root 'on.conf'
'set -g automatic-rename on' | Set-Content $conf
$env:PSMUX_CONFIG_FILE = $conf

$namespaces = New-Object System.Collections.Generic.List[string]
$script:ns = ''
function P { (& $PSMUX -L $script:ns @args 2>&1 | Out-String).Trim() }
function Screen { P capture-pane -p -t s }
function Wait-Text([string]$text, [int]$ms = 10000) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt $ms) { if ((Screen).Contains($text)) { return $true }; Start-Sleep -Milliseconds 50 }
    $false
}

# An attached client with no window. Returns the process that holds it.
$holders = New-Object System.Collections.Generic.List[object]
function Start-Client($mode) {
    $psi = [System.Diagnostics.ProcessStartInfo]::new("$root\conptycap.exe", "`"$root\client_$mode.bin`" 100 40 0 `"$PSMUX`" -L $($script:ns) attach-session -t s")
    $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true
    $psi.Environment['CONPTYCAP_DRAIN_MS'] = '600000'
    $p = [System.Diagnostics.Process]::Start($psi)
    $holders.Add($p)
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt 10000) { if (P list-clients -t s) { return $true }; Start-Sleep -Milliseconds 100 }
    $false
}

function Test-Mode($mode) {
    Write-Host "`n--- [$mode] the child's name, and the parent's after it ---" -ForegroundColor Yellow
    $env:PSMUX_SERVER_MODE = if ($mode -eq 'shared') { 'shared' } else { $null }
    $script:ns = "wnq$mode$TAG"; $namespaces.Add($script:ns)
    P new-session -d -s s -x 100 -y 40 '--' "$root\rootx.exe" | Out-Null
    if (-not (Wait-Text 'root ready')) { Write-Fail "[$mode] the stand in did not start: $(Screen)"; return }
    if (-not (Start-Client $mode)) { Write-Fail "[$mode] no client attached"; return }
    $waits = 0, 15, 30, 45, 60, 75, 90, 110, 140, 200
    $stuck = @(); $notBack = @(); $round = 0
    # One child first, so that the parent's name counts as the one to go back to.
    foreach ($ms in @(300) + $waits) {
        Start-Sleep -Milliseconds 2200       # the next check finds an old table
        P send-keys -t s "$ms $round" Enter | Out-Null
        if (-not (Wait-Text "child $round up")) { Write-Fail "[$mode] wait ${ms}: the child did not start"; return }
        Start-Sleep -Milliseconds 2600       # two checks, and no query before the answer
        $name = P display-message -t s -p '#{window_name}'
        if ($name -ne 'childx') { $stuck += $ms; Write-Info "wait ${ms} ms: window_name is '$name' while childx runs" }
        P send-keys -t s '' Enter | Out-Null
        Start-Sleep -Milliseconds 400
        # The exit itself prints nothing, so something has to for the check.
        P send-keys -t s 'x' Enter | Out-Null
        Start-Sleep -Milliseconds 2600
        $name = P display-message -t s -p '#{window_name}'
        if ($name -ne 'rootx') { $notBack += $ms; Write-Info "wait ${ms} ms: window_name is '$name' after childx exited" }
        $round++
    }
    if ($stuck.Count) { Write-Fail "[$mode] the window kept the old name in $($stuck.Count) of $round starts (waits: $($stuck -join ', ') ms)" }
    else { Write-Pass "[$mode] the window took the child's name in $round of $round starts" }
    if ($notBack.Count) { Write-Fail "[$mode] the window kept the child's name in $($notBack.Count) of $round exits" }
    else { Write-Pass "[$mode] the window went back to the parent's name in $round of $round exits" }
    if (-not (P list-clients -t s)) { Write-Fail "[$mode] the client did not stay attached" }
    P kill-server | Out-Null
}

try {
    Test-Mode 'default'
    Test-Mode 'shared'
} finally {
    $env:PSMUX_SERVER_MODE = $null
    foreach ($n in $namespaces) { & $PSMUX -L $n kill-server 2>&1 | Out-Null }
    Start-Sleep -Milliseconds 800
    foreach ($p in $holders) { if (-not $p.HasExited) { $p.Kill($true) } }
    $env:USERPROFILE = $savedProfile
    Remove-Item -Recurse -Force $root -EA SilentlyContinue
}
Write-Host "`n=== Results: $script:TestsPassed passed, $script:TestsFailed failed ===" -ForegroundColor Cyan
exit $script:TestsFailed
