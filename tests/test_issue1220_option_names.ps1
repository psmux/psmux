# Issue #1220: set-option and show-options accept clear-on-attach and after-swap-window, as tmux 3.8a does.
#
# tmux refuses only a name its options table does not know (cmd-set-option.c,
# cmd-show-options.c: "invalid option: NAME"). psmux keeps a copy of that
# table's names (TMUX_OPTION_NAMES), taken before tmux added
# `clear-on-attach` (4157b6475, options-table.c:312 at tag 3.8a, a server
# flag, default on) and the `after-swap-window` hook (5269e1411,
# OPTIONS_TABLE_AFTER_HOOK at options-table.c:1963). So `set -g
# clear-on-attach off`, a line a tmux 3.8a config may carry, failed with
# "invalid option", and show-hooks -g left after-swap-window out of its list.
#
# psmux does not implement clear-on-attach; it keeps the value as text, as it
# does for every tmux option it does not implement.
#
# Expected values are what tmux 3.8a prints for the same commands (measured
# in WSL). Only the CLI is used, under a namespace of its own, with a config
# file of its own. Run it again with PSMUX_SERVER_MODE=shared for the shared
# server. Set PSMUX_BIN (or PSMUX_TEST_BIN) to test a binary not on PATH.

$ErrorActionPreference = "Continue"
$PSMUX = if ($env:PSMUX_BIN) { $env:PSMUX_BIN } elseif ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }
$script:TestsPassed = 0; $script:TestsFailed = 0

function Write-Pass($msg) { Write-Host "  [PASS] $msg" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($msg) { Write-Host "  [FAIL] $msg" -ForegroundColor Red; $script:TestsFailed++ }
function Write-Head($msg) { Write-Host "`n--- $msg ---" -ForegroundColor Yellow }

Write-Host "binary: $PSMUX" -ForegroundColor Cyan
Write-Host "server mode: $(if ($env:PSMUX_SERVER_MODE) { $env:PSMUX_SERVER_MODE } else { 'default' })" -ForegroundColor Cyan

$env:PSMUX_SESSION_NAME = $null
$env:PSMUX_SESSION      = $null
$env:PSMUX_PANE         = $null
$env:TMUX               = $null
$env:TMUX_PANE          = $null

$NS = "o38a-" + [guid]::NewGuid().ToString('N').Substring(0, 6)
$savedConfig = $env:PSMUX_CONFIG_FILE
$conf = Join-Path ([IO.Path]::GetTempPath()) "$NS.conf"
Set-Content -Path $conf -Value 'set -g clear-on-attach off' -Encoding ascii
$env:PSMUX_CONFIG_FILE = $conf

function PX {
    $o = (& $PSMUX -L $NS @args 2>&1 | ForEach-Object { "$_" }) -join "`n"
    return @{ out = $o.Trim(); rc = $LASTEXITCODE }
}
# One command against what tmux 3.8a gives: exit status and exact output
# (or a substring when -contains).
function Expect($label, $r, [int]$rc, [string]$out, [switch]$contains) {
    $ok = $r.rc -eq $rc -and $(if ($contains) { $r.out.Contains($out) } else { $r.out -ceq $out })
    $shown = $r.out -replace "`n", ' | '
    if ($ok) { Write-Pass "$label -> rc=$($r.rc) [$shown]" }
    else { Write-Fail "$label -> rc=$($r.rc) [$shown]; tmux 3.8a: rc=$rc [$out]" }
}

try {
    & $PSMUX -L $NS new-session -d -s s -x 80 -y 20 2>&1 | Out-Null
    for ($i = 0; $i -lt 40; $i++) {
        Start-Sleep -Milliseconds 150
        & $PSMUX -L $NS has-session -t s 2>&1 | Out-Null
        if ($LASTEXITCODE -eq 0) { break }
    }

    Write-Head "1. clear-on-attach from a config file and the command line"
    Expect "config 'set -g clear-on-attach off', then show -gv" (PX show -gv clear-on-attach) 0 'off'
    Expect "set -g clear-on-attach on" (PX set -g clear-on-attach on) 0 ''
    Expect "show -gv clear-on-attach" (PX show -gv clear-on-attach) 0 'on'
    Expect "set -s clear-on-attach off" (PX set -s clear-on-attach off) 0 ''
    Expect "show -sv clear-on-attach" (PX show -sv clear-on-attach) 0 'off'
    Expect "show -g clear-on-attach" (PX show -g clear-on-attach) 0 'clear-on-attach off'
    Expect "set -gu clear-on-attach" (PX set -gu clear-on-attach) 0 ''

    Write-Head "2. after-swap-window is a hook of tmux's table"
    $all = PX show-hooks -g
    $lines = @($all.out -split "`n")
    $at = [array]::IndexOf($lines, 'after-swap-window')
    if ($at -gt 0 -and $lines[$at - 1] -ceq 'after-split-window' -and $lines[$at + 1] -ceq 'after-unbind-key') {
        Write-Pass "show-hooks -g lists after-swap-window between after-split-window and after-unbind-key"
    } else {
        Write-Fail "show-hooks -g: after-swap-window at line $at of $($lines.Count) (tmux 3.8a: between after-split-window and after-unbind-key)"
    }
    Expect "set-hook -g after-swap-window 'set-option -g @hsw yes'" (PX set-hook -g after-swap-window 'set-option -g @hsw yes') 0 ''
    Expect "show-hooks -g after-swap-window" (PX show-hooks -g after-swap-window) 0 'after-swap-window[0] set-option -g @hsw yes'
    Expect "show -g after-swap-window" (PX show -g after-swap-window) 0 'after-swap-window[0] set-option -g @hsw yes'
    # `set -gu` on a hook name leaves every psmux hook in place (set-hook
    # alone writes hooks), so the hook is cleared the way psmux clears one.
    Expect "set-hook -gu after-swap-window" (PX set-hook -gu after-swap-window) 0 ''
    Expect "show-hooks -g after-swap-window (unset)" (PX show-hooks -g after-swap-window) 0 'after-swap-window'
    Expect "show -g after-swap-window (unset)" (PX show -g after-swap-window) 0 'after-swap-window'

    Write-Head "3. what must keep working"
    Expect "set -g zzbogus 1 is still refused" (PX set -g zzbogus 1) 1 'invalid option: zzbogus' -contains
    Expect "show -gv zzbogus is still refused" (PX show -gv zzbogus) 1 'invalid option: zzbogus' -contains
    Expect "set-hook -g after-swap-window again" (PX set-hook -g after-swap-window 'set-option -g @hsw yes') 0 ''
    PX new-window -d | Out-Null
    PX swap-window -s s:0 -t s:1 | Out-Null
    $fired = $false
    for ($i = 0; $i -lt 30 -and -not $fired; $i++) {
        Start-Sleep -Milliseconds 100
        $fired = (PX show -gv '@hsw').out -ceq 'yes'
    }
    if ($fired) { Write-Pass "swap-window runs after-swap-window" } else { Write-Fail "swap-window did not run after-swap-window (@hsw=$((PX show -gv '@hsw').out))" }
}
finally {
    & $PSMUX -L $NS kill-server 2>&1 | Out-Null
    $env:PSMUX_CONFIG_FILE = $savedConfig
    Remove-Item $conf -ErrorAction SilentlyContinue
}

Write-Host "`nPassed: $script:TestsPassed  Failed: $script:TestsFailed"
exit $script:TestsFailed
