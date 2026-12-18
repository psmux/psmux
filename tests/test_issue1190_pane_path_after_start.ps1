# Issue #1190: #{pane_current_path} and #{pane_current_command} asked once, right after a
# program started in the pane, answered for the shell in front of it.
#
# Both formats look the pane's program up in a table of the running processes.
# A command's answer may reuse a table up to 250 ms old, and since #1162
# automatic-rename takes one as soon as a shell prints, which is just before
# the program it starts exists. The table is young and does not hold the
# program, so the answer was the shell's. tmux asks the terminal when the
# command runs.
#
# A pane where `wsl` starts has the same gap and had it before #1162: the folder
# a shell inside announces (OSC 7) counts only while a table shows `wsl.exe` in
# the pane.
#
# Parts 1 to 4 ask as soon as the program's output is on the screen. Part 5
# counts the tables the server takes (PSMUX_PTY_TRACE, `W` lines), since each
# costs milliseconds on the thread that also writes the keys: one command takes
# one at most, however many panes it lists.
#
# Every part runs in the default mode and in PSMUX_SERVER_MODE=shared. Part 4 is
# skipped without a WSL distro.
#
# Isolation: private USERPROFILE, PSMUX_DATA_DIR and config, a unique -L
# namespace per mode, cleanup by `-L <ns> kill-server` only. No window opens.
# Set PSMUX_TEST_BIN to test another binary.

$ErrorActionPreference = "Continue"
$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }
$script:TestsPassed = 0; $script:TestsFailed = 0

function Write-Pass($msg) { Write-Host "  [PASS] $msg" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($msg) { Write-Host "  [FAIL] $msg" -ForegroundColor Red; $script:TestsFailed++ }
function Write-Head($msg) { Write-Host "`n--- $msg ---" -ForegroundColor Yellow }
function Write-Info($msg) { Write-Host "  [INFO] $msg" -ForegroundColor DarkCyan }

Write-Host "binary: $PSMUX ($(& $PSMUX -V))" -ForegroundColor Cyan
Get-ChildItem Env: | Where-Object Name -match '^(PSMUX_|TMUX)|^NO_COLOR$|^SHELL$' | ForEach-Object { Remove-Item "Env:$($_.Name)" }
$savedProfile = $env:USERPROFILE
$TAG  = [guid]::NewGuid().ToString('N').Substring(0, 6)
$root = Join-Path ([System.IO.Path]::GetTempPath()) "psmux_pas_$TAG"
New-Item -ItemType Directory -Force (Join-Path $root 'data') | Out-Null
$env:USERPROFILE = $root
$env:PSMUX_DATA_DIR = Join-Path $root 'data'
$emptyConf = Join-Path $root 'empty.conf'
'' | Set-Content $emptyConf
$env:PSMUX_CONFIG_FILE = $emptyConf

$namespaces = New-Object System.Collections.Generic.List[string]
$script:ns = ''
function P { (& $PSMUX -L $script:ns @args 2>&1 | Out-String).Trim() }
# The active pane's screen without white space, so a wrapped path still matches.
function Cap { (P capture-pane -p -t s) -replace '\s', '' }
function Wait-Text([string]$pattern, [int]$ms = 20000) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt $ms) { if ((Cap) -match $pattern) { return $true }; Start-Sleep -Milliseconds 30 }
    $false
}
# A shell script that announces a folder, for part 4.
[IO.File]::WriteAllText((Join-Path $root 'announce.sh'), "printf '\033]7;file://h/tmp\007'`necho ANNOUNCED`nsleep 20`n")
$env:WSL_UTF8 = '1'
$wsl = try { $o = & wsl.exe -e uname -s 2>$null; "$o".Trim() -eq 'Linux' } catch { $false }

$script:dirs = 0
function New-Dir {
    $script:dirs++
    $d = Join-Path $root ("w{0}_{1}" -f $script:dirs, (Get-Random -Maximum 99999))
    New-Item -ItemType Directory -Force $d | Out-Null
    $d
}
# A pane running cmd.exe under the default shell, moved to a new folder, as
# soon as its prompt shows the folder. Returns the folder's name, or $null.
function Start-Cmd {
    $leaf = Split-Path ($d = New-Dir) -Leaf
    P split-window -h -t s cmd.exe | Out-Null
    if (-not (Wait-Text '>$')) { return $null }
    P send-keys -t s "cd /d `"$d`"" Enter | Out-Null
    if (-not (Wait-Text "$leaf>`$")) { return $null }
    $leaf
}
function Verdict($what, [int]$wrong, [int]$asked, [int]$wanted) {
    if ($asked -lt $wanted) { Write-Fail "${what}: only $asked of $wanted tries got ready" }
    elseif ($wrong) { Write-Fail "${what}: answered for the shell in $wrong of $asked tries" }
    else { Write-Pass "${what}: right in $asked of $asked tries" }
}

function Test-Mode($mode) {
    $env:PSMUX_SERVER_MODE = if ($mode -eq 'shared') { 'shared' } else { $null }
    $env:PSMUX_PTY_TRACE = Join-Path $root "trace_$mode"
    $script:ns = "pas$mode$TAG"; $namespaces.Add($script:ns)
    P new-session -d -s s -x 200 -y 50 | Out-Null
    & $PSMUX -L $script:ns has-session -t s 2>$null
    if ($LASTEXITCODE -ne 0) { Write-Fail "[$mode] the session did not start"; return }
    if (-not (Wait-Text 'PS.*>')) { Write-Info "[$mode] no pwsh prompt seen" }

    Write-Head "[$mode] Part 1: #{pane_current_path}"
    $rounds = 12; $asked = 0; $dm = 0; $lp = 0
    for ($i = 1; $i -le $rounds; $i++) {
        $leaf = Start-Cmd
        if ($leaf) {
            $asked++
            $got = P display-message -t s -p '#{pane_current_path}'
            if ($got -notmatch $leaf) { $dm++; Write-Info "try ${i}: display-message gave $got" }
            $got = (& $PSMUX -L $script:ns list-panes -t s -F '#{pane_active} #{pane_current_path}' 2>&1 | Where-Object { $_ -match '^1 ' }) -join ''
            if ($got -notmatch $leaf) { $lp++; Write-Info "try ${i}: list-panes gave $got" }
        }
        P kill-pane -t s | Out-Null
        Start-Sleep -Milliseconds 300
    }
    Verdict "[$mode] display-message -p" $dm $asked $rounds
    Verdict "[$mode] list-panes -F" $lp $asked $rounds

    Write-Head "[$mode] Part 2: split-window -c '#{pane_current_path}'"
    $rounds = 8; $asked = 0; $wrong = 0
    for ($i = 1; $i -le $rounds; $i++) {
        $leaf = Start-Cmd
        if ($leaf) {
            $asked++
            P split-window -v -t s -c '#{pane_current_path}' cmd.exe | Out-Null
            if (-not (Wait-Text '>$')) { $wrong++; Write-Info "try ${i}: no prompt in the new pane" }
            elseif ((Cap) -notmatch "$leaf>`$") { $wrong++; Write-Info "try ${i}: opened in $((Cap) -replace '^.*reserved\.', '')" }
            P kill-pane -t s | Out-Null
        }
        P kill-pane -t s | Out-Null
        Start-Sleep -Milliseconds 300
    }
    Verdict "[$mode] split-window -c" $wrong $asked $rounds

    Write-Head "[$mode] Part 3: #{pane_current_command}"
    $rounds = 12; $asked = 0; $wrong = 0
    for ($i = 1; $i -le $rounds; $i++) {
        P split-window -h -t s cmd.exe | Out-Null
        if (Wait-Text '>$') {
            Start-Sleep -Milliseconds 700
            P send-keys -t s 'ping -n 30 127.0.0.1' Enter | Out-Null
            if (Wait-Text 'TTL=') {
                $asked++
                $got = P display-message -t s -p '#{pane_current_command}'
                if ($got -ne 'ping') { $wrong++; Write-Info "try ${i}: gave $got" }
            }
        }
        P kill-pane -t s | Out-Null
        Start-Sleep -Milliseconds 300
    }
    Verdict "[$mode] display-message -p" $wrong $asked $rounds

    Write-Head "[$mode] Part 4: #{pane_current_path} with wsl in the pane"
    $rounds = 8; $asked = 0; $wrong = 0
    if (-not $wsl) { Write-Info 'no WSL distro, skipped'; $rounds = 0 }
    for ($i = 1; $i -le $rounds; $i++) {
        P split-window -h -t s cmd.exe | Out-Null
        if (Wait-Text '>$') {
            Start-Sleep -Milliseconds 700
            P send-keys -t s "wsl.exe --cd `"$root`" -e sh ./announce.sh" Enter | Out-Null
            if (Wait-Text 'ANNOUNCED$') {
                $asked++
                $got = P display-message -t s -p '#{pane_current_path}'
                if ($got -notmatch '\\\\wsl.*\\tmp$') { $wrong++; Write-Info "try ${i}: gave $got" }
            }
        }
        P kill-pane -t s | Out-Null
        Start-Sleep -Milliseconds 300
    }
    if ($wsl) { Verdict "[$mode] display-message -p" $wrong $asked $rounds }

    Write-Head "[$mode] Part 5: process tables per command"
    $trace = "$env:PSMUX_PTY_TRACE.$(P display-message -t s -p '#{pid}')"
    function Walks { @([IO.File]::Open($trace, 'Open', 'Read', 'ReadWrite') | ForEach-Object { $r = [IO.StreamReader]::new($_); $t = $r.ReadToEnd(); $r.Dispose(); $t -split "`n" } | Where-Object { $_ -cmatch '^\d+ W ' }).Count }
    # -cmatch: PowerShell's -match ignores case, and a lower case 'w' line is a
    # write to a pane, not a process table walk.
    # Six windows, each with a program that keeps printing.
    for ($i = 1; $i -le 6; $i++) { P new-window -d -t s: 'cmd.exe /c ping -t 127.0.0.1' | Out-Null }
    Start-Sleep -Seconds 4
    # What the server takes for itself (automatic-rename) in the same time.
    $before = Walks; $sw = [Diagnostics.Stopwatch]::StartNew()
    Start-Sleep -Seconds 3
    $perSecond = ((Walks) - $before) / $sw.Elapsed.TotalSeconds
    $before = Walks; $sw.Restart(); $calls = 20
    for ($i = 1; $i -le $calls; $i++) { $rows = @(& $PSMUX -L $script:ns list-panes -s -t s -F '#{pane_current_command} #{pane_current_path}') }
    $secs = $sw.Elapsed.TotalSeconds
    Start-Sleep -Milliseconds 200
    $walks = (Walks) - $before
    $own = [math]::Ceiling($perSecond * ($secs + 0.2)) + 3
    Write-Info ("{0} commands over {1} panes in {2:N1} s: {3} tables, up to {4} of them the server's own" -f $calls, $rows.Count, $secs, $walks, $own)
    if ($rows.Count -lt 7) { Write-Fail "[$mode] only $($rows.Count) panes were listed" }
    elseif (@($rows -match '^ping ').Count -lt 6) { Write-Fail "[$mode] the rows do not name ping: $($rows -join ' | ')" }
    elseif ($walks -le $calls + $own) { Write-Pass "[$mode] one command takes one table at most" }
    else { Write-Fail "[$mode] $walks tables for $calls commands" }
    P kill-server | Out-Null
}

try {
    Test-Mode 'default'
    Test-Mode 'shared'
} finally {
    $env:PSMUX_SERVER_MODE = $null; $env:PSMUX_PTY_TRACE = $null
    foreach ($n in $namespaces) { & $PSMUX -L $n kill-server 2>&1 | Out-Null }
    Start-Sleep -Milliseconds 800
    $env:USERPROFILE = $savedProfile
    Remove-Item -Recurse -Force $root -EA SilentlyContinue
}

Write-Host "`n=== Results: $script:TestsPassed passed, $script:TestsFailed failed ===" -ForegroundColor Cyan
exit $script:TestsFailed
