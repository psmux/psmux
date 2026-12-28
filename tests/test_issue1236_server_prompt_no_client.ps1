# Issue #1236: command-prompt with no client attached: tmux refuses it with
# `no current client`, and nothing else changes. A bare rename-window from a
# copy mode key opens a prompt that is drawn.
#
# THE ORACLE: tmux 3.8a (f07aba2f9). command-prompt finds its target client
# before it runs (cmd-queue.c:646 at tag 3.8a) and fails with `no current
# client` when there is none (cmd-find.c:1302). A hook that runs it with nobody
# attached fails the same way, and the pane keeps its mode.
#
#   tmux 3.8a, measured with no client attached                expected here
#   `command-prompt` from the command line                      no current client
#   a hook runs `command-prompt`, then select-pane to a pane     its clock is still shown
#     whose clock is up
#   a hook runs `command-prompt` while the focused pane shows    the clock stays
#     its clock
#
# psmux opened a command prompt of the server's own here, which no client drew
# and no key reached. It took the server's mode slot, so the focused pane's
# clock was dropped, and a pane the focus moved to was not handed its own
# clock back, until something else reset the mode.
#
# With a client attached the prompt opens on it, as before (#789 follow up),
# and is checked here too.
#
# A bare `rename-window` is psmux's prefix `,` (tmux has no bare form: it needs
# a name, `too few arguments`). From a copy mode key it opened the server's own
# rename prompt, just as unseen: copy mode went, and what was typed was lost.
# It runs tmux's `,` now (key-bindings.c:402 at tag 3.8a), which in copy mode
# is copy mode's own prompt, so the window is renamed and copy mode stays.
#
# Keys go in through tests\injector.cs.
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
$root = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_spn_" + $TAG)
New-Item -ItemType Directory -Force (Join-Path $root 'data') | Out-Null
$env:USERPROFILE = $root
$env:PSMUX_DATA_DIR = Join-Path $root 'data'
$conf = Join-Path $root 'spn.conf'
$shell = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
"set -g default-shell $shell`nset -g status-interval 0`nset -g mode-keys vi`nbind -T copy-mode-vi R rename-window" | Set-Content $conf -Encoding ascii
$env:PSMUX_CONFIG_FILE = $conf
$env:PSMUX_NO_WARM = '1'
Push-Location $root

$csc = Join-Path ([Runtime.InteropServices.RuntimeEnvironment]::GetRuntimeDirectory()) 'csc.exe'
if (-not (Test-Path $csc)) { $csc = "$env:SystemRoot\Microsoft.NET\Framework64\v4.0.30319\csc.exe" }
& $csc /nologo /optimize "/out:$root\injector.exe" (Join-Path $PSScriptRoot 'injector.cs') 2>&1 | Out-Null
if (-not (Test-Path "$root\injector.exe")) {
    Write-Fail "could not build tests\injector.cs"
    $env:USERPROFILE = $savedProfile
    exit 1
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
function Keys([string]$spec, [int]$settle = 300) {
    & "$root\injector.exe" $script:client.Id $spec | Out-Null
    Start-Sleep -Milliseconds $settle
}
function PaneMode([string]$pane) { P display-message -p -t $pane '#{pane_mode}' }
function Focus { P display-message -p -t $S '#{pane_id}' }
# Runs `command-prompt` from a hook, the way a configuration does: renaming the
# window fires after-rename-window.
function Fire-Hook {
    P set-hook -g after-rename-window 'command-prompt -I hidden' | Out-Null
    P rename-window -t "${S}:0" "w$([guid]::NewGuid().ToString('N').Substring(0, 4))" | Out-Null
    P set-hook -gu after-rename-window | Out-Null
    Start-Sleep -Milliseconds 400
}
function Set-Focus([string]$pane) {
    P select-pane -t $pane | Out-Null
    Wait-Until { (Focus) -eq $pane } 3000 | Out-Null
    Start-Sleep -Milliseconds 200
}
function Pane-Has([string]$pane, [string]$line) {
    Wait-Until { @((P capture-pane -p -t $pane) -split "`n" | Where-Object { $_ -match "^$line\s*$" }).Count -gt 0 } 6000
}

function Test-Mode([string]$mode) {
    Write-Host "`n===== $mode server =====" -ForegroundColor Cyan
    $script:ns = "spn$mode$TAG"; $namespaces.Add($script:ns)
    P new-session -d -s $S -x 100 -y 30 | Out-Null
    Wait-Until { (P capture-pane -p -t $S) -match 'PS [A-Z]:\\' } 15000 | Out-Null
    P split-window -h -t $S | Out-Null
    $left  = P display-message -p -t "${S}:0.0" '#{pane_id}'
    $right = P display-message -p -t "${S}:0.1" '#{pane_id}'
    Wait-Until { (P capture-pane -p -t $right) -match 'PS [A-Z]:\\' } 15000 | Out-Null

    Write-Head "$mode : no client attached"
    Is 'command-prompt from the command line' (P command-prompt) 'psmux: no current client'
    # The left pane shows its clock, the focus is on the right one.
    Set-Focus $left
    P clock-mode -t $left | Out-Null
    Set-Focus $right
    Fire-Hook
    Set-Focus $left
    Is 'a hook ran command-prompt: the pane the focus moves to shows its clock' "$(Focus) $(PaneMode $left)" "$left clock-mode"
    Fire-Hook
    Is 'a hook ran command-prompt on the clock: the clock stays' "$(Focus) $(PaneMode $left)" "$left clock-mode"
    Set-Focus $right
    Set-Focus $left
    Is 'and the focus can leave and come back to it' "$(Focus) $(PaneMode $left)" "$left clock-mode"
    Set-Focus $right
    P send-keys -t $right 'echo sent1' Enter | Out-Null
    Is 'send-keys still reaches the pane' (Pane-Has $right 'sent1') 'True'

    Write-Head "$mode : a client attached"
    $script:client = Start-Process -FilePath $PSMUX -ArgumentList '-L', $script:ns, 'attach-session', '-t', $S -PassThru
    $clients.Add($script:client)
    Wait-Until { (P display-message -p -t $S '#{session_attached}') -eq '1' } 20000 | Out-Null
    Start-Sleep -Milliseconds 1500
    Keys 'echo typed1{ENTER}' 800
    Is 'the client types into the pane' (Pane-Has $right 'typed1') 'True'
    Keys '^b{SLEEP:300}o' 600
    Is 'prefix o: the left pane shows its clock' "$(Focus) $(PaneMode $left)" "$left clock-mode"
    Keys '^b{SLEEP:300}o' 600
    # The hook's prompt opens on the client, which runs what is typed.
    Fire-Hook
    Keys '^a^krename-window viaprompt{ENTER}' 800
    Is 'a hook ran command-prompt: it opened on the client' (P display-message -p -t $S '#{window_name}') 'viaprompt'
    Keys 'echo typed2{ENTER}' 800
    Is 'and the client types into the pane after it' (Pane-Has $right 'typed2') 'True'
    # A bare rename-window (psmux's prefix `,`) from a copy mode key: copy
    # mode's own prompt on the window's name, and copy mode stays.
    P copy-mode -t $right | Out-Null
    Wait-Until { (PaneMode $right) -eq 'copy-mode' } 3000 | Out-Null
    Keys 'R' 500
    Keys '2{ENTER}' 800
    Is 'copy mode R (bare rename-window): the window is renamed, copy mode stays' "$(P display-message -p -t $S '#{window_name}') $(PaneMode $right)" 'viaprompt2 copy-mode'
    P send-keys -t $right -X cancel | Out-Null
    Wait-Until { (PaneMode $right) -eq '' } 3000 | Out-Null
    Keys 'echo typed3{ENTER}' 800
    Is 'and the client types into the pane after copy mode' (Pane-Has $right 'typed3') 'True'
    try { if (-not $script:client.HasExited) { $script:client.Kill() } } catch {}
    P kill-server | Out-Null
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
