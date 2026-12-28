# Issue #1233: modes over copy mode: customize mode, a clock, a menu, a popup, a confirm
# prompt or display-panes opened from copy mode hands the pane back to copy
# mode when it closes, at the place copy mode had reached, and leaves no copy
# mode indicator behind once copy mode itself is left.
#
# THE ORACLE: tmux 3.8a (f07aba2f9), measured with the same keys in a nested
# client. A pane's modes stack (window_pane_set_mode, window.c:1744 at tag
# 3.8a): customize-mode, clock-mode, the choosers and display-panes go on top
# of copy mode, and closing the top one gives the pane back to the mode under
# it (window_pane_reset_mode, window.c:1798). A menu, popup or confirm prompt
# is drawn by the client and leaves the pane's mode alone.
#
#   tmux 3.8a, measured: copy mode, 5 lines up, then        after the close
#   customize-mode, q                                       copy mode, scroll 5
#   clock-mode, q                                           copy mode, scroll 5
#   (and while it is up, the clock is drawn over the pane)
#   choose-client, q                                        copy mode, scroll 5
#   display-menu, q                                         copy mode, scroll 5
#   display-popup, C-c                                      copy mode, scroll 5
#   confirm-before, n                                       copy mode, scroll 5
#   display-panes, q                                        copy mode, scroll 5
#
# Before, each of these replaced copy mode: closing it left the pane in no
# mode, scrolled back to the bottom, and the copy mode indicator stayed on the
# pane even after more keys.
#
# Each one is opened by a copy-mode-vi key binding, as a user opens it from
# copy mode; customize-mode is also opened from the command line. The keys go
# in through tests\injector.cs to a real conhost client, and the indicator is
# read from that client's console (tests\conread.cs).
#
# Every check runs in the default server mode and with PSMUX_SERVER_MODE=shared.
# Set PSMUX_TEST_BIN to test a binary that is not on PATH.

[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$OutputEncoding = [System.Text.Encoding]::UTF8
$ErrorActionPreference = "Continue"
$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }
$script:TestsPassed = 0; $script:TestsFailed = 0; $script:TestsSkipped = 0

function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:TestsFailed++ }
function Write-Head($m) { Write-Host "`n--- $m ---" -ForegroundColor Yellow }
function Is($label, $got, $want) {
    if ([string]$got -ceq [string]$want) { Write-Pass "$label -> [$want]" } else { Write-Fail "$label gave [$got], expected [$want]" }
}

Write-Host "binary: $PSMUX ($((& $PSMUX -V) -join ' '))" -ForegroundColor Cyan
Get-ChildItem Env: | Where-Object Name -match '^(PSMUX_|TMUX)|^NO_COLOR$|^SHELL$' | ForEach-Object { Remove-Item "Env:$($_.Name)" }
$savedProfile = $env:USERPROFILE
$TAG  = [guid]::NewGuid().ToString('N').Substring(0, 6)
$root = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_moc_" + $TAG)
New-Item -ItemType Directory -Force (Join-Path $root 'data') | Out-Null
$env:USERPROFILE = $root
$env:PSMUX_DATA_DIR = Join-Path $root 'data'
$conf = Join-Path $root 'moc.conf'
$shell = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
# display-panes stays up until a key closes it, so the check never races its
# timeout.
"set -g default-shell $shell`nset -g status-interval 0`nset -g mode-keys vi`nset -g display-panes-time 60000" | Set-Content $conf -Encoding ascii
$env:PSMUX_CONFIG_FILE = $conf
$env:PSMUX_NO_WARM = '1'
Push-Location $root

$csc = Join-Path ([Runtime.InteropServices.RuntimeEnvironment]::GetRuntimeDirectory()) 'csc.exe'
if (-not (Test-Path $csc)) { $csc = "$env:SystemRoot\Microsoft.NET\Framework64\v4.0.30319\csc.exe" }
foreach ($tool in 'conread', 'injector') {
    & $csc /nologo /optimize "/out:$root\$tool.exe" (Join-Path $PSScriptRoot "$tool.cs") 2>&1 | Out-Null
    if (-not (Test-Path "$root\$tool.exe")) {
        Write-Fail "could not build tests\$tool.cs"
        $env:USERPROFILE = $savedProfile
        exit 1
    }
}

$S = 'm'
$script:ns = ''; $script:client = $null
$namespaces = New-Object System.Collections.Generic.List[string]
$clients = New-Object System.Collections.Generic.List[object]

function P { (& $PSMUX -L $script:ns @args 2>&1 | Out-String).TrimEnd("`r", "`n") }
function Wait-Until([scriptblock]$cond, [int]$ms = 10000) {
    $deadline = (Get-Date).AddMilliseconds($ms)
    while ((Get-Date) -lt $deadline) { if (& $cond) { return $true }; Start-Sleep -Milliseconds 80 }
    [bool](& $cond)
}
function Keys([string]$spec, [int]$settle = 900) {
    & "$root\injector.exe" $script:client.Id $spec | Out-Null
    Start-Sleep -Milliseconds $settle
}
function Screen {
    $o = Join-Path $root 'screen.txt'
    Start-Process -FilePath "$root\conread.exe" -ArgumentList "$($script:client.Id)", '-u' -Wait -WindowStyle Hidden -RedirectStandardOutput $o | Out-Null
    Get-Content $o -Encoding UTF8
}
# The pane's mode and how far copy mode is scrolled.
function St { P display-message -p -t $S '#{pane_mode} #{scroll_position}' }
# The top row of the client, where the pane's copy mode indicator is drawn.
function Top { $l = @(Screen); "$($l[0])".TrimEnd() }
function Indicator { if ((Top) -match '\[copy mode\]|\[\d+/\d+\]\s*$') { 'indicator' } else { 'none' } }
# The clock owns the pane: none of the numbered lines shows, and only the rows
# of big digits have text. The last row is the status line.
function ShowsClock {
    $rows = @(Screen)
    $rows = $rows[0..($rows.Count - 2)]
    $lines = @($rows | Where-Object { $_ -match 'line\d' }).Count
    $drawn = @($rows | Where-Object { $_.Trim() -ne '' }).Count
    if ($lines -eq 0 -and $drawn -ge 1 -and $drawn -le 7) { 'clock' } else { "output ($lines numbered rows)" }
}
function InMode { P display-message -p -t $S '#{pane_in_mode}' }
function Enter-Scrolled {
    P copy-mode -t $S | Out-Null
    Wait-Until { (InMode) -eq '1' } 3000 | Out-Null
    for ($i = 0; $i -lt 5; $i++) { P send-keys -t $S -X scroll-up | Out-Null }
    Start-Sleep -Milliseconds 400
}
function Leave-Copy {
    for ($i = 0; $i -lt 3 -and (InMode) -eq '1'; $i++) { P send-keys -t $S -X cancel | Out-Null; Start-Sleep -Milliseconds 300 }
    Start-Sleep -Milliseconds 300
}
function Start-Client {
    $script:client = Start-Process -FilePath $PSMUX -ArgumentList '-L', $script:ns, 'attach-session', '-t', $S -PassThru
    $clients.Add($script:client)
    if (-not (Wait-Until { (P display-message -p -t $S '#{session_attached}') -eq '1' } 20000)) { Write-Fail 'the client never attached'; return $false }
    Start-Sleep -Milliseconds 800
    $true
}
# Open something from copy mode with `$open`, close it with `$close`, and
# check that copy mode is back where it was, then that leaving it leaves no
# indicator.
function Check-Over([string]$label, [string]$open, [string]$close) {
    Enter-Scrolled
    Keys $open
    Keys $close
    Is "$label, then closed: copy mode at the same place" (St) 'copy-mode 5'
    Leave-Copy
    Is "$label, then copy mode left: no indicator" "$(InMode) / $(Indicator)" '0 / none'
}

function Test-Mode([string]$mode) {
    Write-Host "`n========== $mode ==========" -ForegroundColor Cyan
    $script:ns = "moc$mode$TAG"; $namespaces.Add($script:ns)
    P new-session -d -s $S -n first -x 100 -y 30 | Out-Null
    $script:client = $null
    if (-not (Start-Client)) { return }
    Wait-Until { (P capture-pane -p -t $S) -match 'PS [A-Z]:\\' } 20000 | Out-Null
    P send-keys -t $S '1..60 | % { "line$_" }' Enter | Out-Null
    Start-Sleep -Milliseconds 1200
    P bind -T copy-mode-vi F1 customize-mode | Out-Null
    P bind -T copy-mode-vi F2 clock-mode | Out-Null
    P bind -T copy-mode-vi F3 choose-client | Out-Null
    P bind -T copy-mode-vi F4 'display-menu -T menu one 1 "display x" two 2 "display y"' | Out-Null
    P bind -T copy-mode-vi F5 'display-popup -w 30 -h 6 "powershell -NoProfile -Command Start-Sleep 30"' | Out-Null
    P bind -T copy-mode-vi F6 'confirm-before "display z"' | Out-Null
    P bind -T copy-mode-vi F7 display-panes | Out-Null

    Write-Head 'pane modes over copy mode'
    Check-Over 'customize-mode, q' '{F1}' 'q'
    Check-Over 'clock-mode, q' '{F2}' 'q'
    Enter-Scrolled
    Keys '{F2}'
    Is 'clock-mode over copy mode: the clock is drawn' (ShowsClock) 'clock'
    Keys 'q'
    Leave-Copy

    Write-Head 'the client''s overlays over copy mode'
    Check-Over 'choose-client, q' '{F3}' 'q'
    Check-Over 'display-menu, q' '{F4}' 'q'
    Check-Over 'display-popup, C-c' '{F5}' '^c'
    Check-Over 'confirm-before, n' '{F6}' 'n'
    Check-Over 'display-panes, q' '{F7}' 'q'

    Write-Head 'customize-mode from the command line'
    Enter-Scrolled
    P customize-mode -t $S | Out-Null
    Start-Sleep -Milliseconds 900
    Keys 'q'
    Is 'customize-mode -t, then q: copy mode at the same place' (St) 'copy-mode 5'

    Write-Head 'a menu over the clock over copy mode'
    P clock-mode -t $S | Out-Null
    Start-Sleep -Milliseconds 500
    P display-menu -T menu one 1 'display x' | Out-Null
    Start-Sleep -Milliseconds 700
    Keys 'q'
    Is 'closing the menu gives back the clock' (P display-message -p -t $S '#{pane_mode}') 'clock-mode'
    Keys 'q'
    Is 'closing the clock gives back copy mode' (St) 'copy-mode 5'

    Leave-Copy

    Write-Head 'copy mode keeps its screen while customize mode is up'
    # The shell prints a line every 300 ms while copy mode is open and
    # customize mode is over it.
    P send-keys -t $S '1..12 | % { "tick$_"; Start-Sleep -Milliseconds 300 }' Enter | Out-Null
    Start-Sleep -Milliseconds 700
    Enter-Scrolled
    $before = Top
    Keys '{F1}' 2500
    Keys 'q'
    Is 'the top row after the close is the one before it' (Top) $before
    Leave-Copy
}

try {
    Test-Mode 'default'
    $env:PSMUX_SERVER_MODE = 'shared'
    Test-Mode 'shared'
}
finally {
    foreach ($c in $clients) { try { if (-not $c.HasExited) { $c.Kill() } } catch {} }
    foreach ($mode in 'shared', $null) {
        if ($mode) { $env:PSMUX_SERVER_MODE = $mode } else { Remove-Item Env:PSMUX_SERVER_MODE -EA SilentlyContinue }
        foreach ($n in $namespaces) { & $PSMUX -L $n kill-server 2>$null | Out-Null }
    }
    Start-Sleep -Milliseconds 500
    Remove-Item Env:PSMUX_DATA_DIR, Env:PSMUX_CONFIG_FILE, Env:PSMUX_NO_WARM -ErrorAction SilentlyContinue
    $env:USERPROFILE = $savedProfile
    Pop-Location
    Remove-Item -Recurse -Force $root -ErrorAction SilentlyContinue
}

Write-Host "`nResults: $script:TestsPassed passed, $script:TestsFailed failed, 0 skipped"
exit $script:TestsFailed
