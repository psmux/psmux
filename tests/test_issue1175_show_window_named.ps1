#!/usr/bin/env pwsh
# test_issue1175_show_window_named.ps1
#
# tmux parity for a NAMED window option query (cmd-show-options.c:192-207),
# measured on tmux 3.4 (WSL) on a window that does not set the option:
#   show -wv  -t s:0 automatic-rename   -> (nothing)
#   show -w   -t s:0 automatic-rename   -> (nothing)
#   show -wA  -t s:0 automatic-rename   -> automatic-rename* on
#   show -wvA -t s:0 automatic-rename   -> on
# and on a window that sets it, `remain-on-exit on` without a marker.
# psmux printed the inherited value without -A and never printed the `*`
# marker on a named query (it did in the listing).
#
# Kept on purpose: pane-base-index, base-index and mouse still answer
# `show -wv` with the inherited value, for libtmux/tmuxp (#321).
#
# Own -L namespace only.

$ErrorActionPreference = 'Continue'
. "$PSScriptRoot\isolated_config.ps1"
$PSMUX = (Get-Command psmux -EA Stop).Source
$NS = "t1175sw$(Get-Random -Maximum 99999)"
$script:TestsPassed = 0
$script:TestsFailed = 0
function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:TestsFailed++ }
function P { & $PSMUX -L $NS @args 2>&1 | Out-String }
function Check($name, $actual, $expected) {
    $a = "$actual".TrimEnd("`r", "`n")
    if ($a -ceq $expected) { Write-Pass "$name -> '$a'" } else { Write-Fail "$name -> got '$a' want '$expected'" }
}

Write-Host "psmux: $PSMUX ($(& $PSMUX -V | Select-Object -Last 1)) namespace $NS"
& $PSMUX -L $NS kill-server 2>&1 | Out-Null
& $PSMUX -L $NS new-session -d -s s -x 100 -y 30
Start-Sleep -Milliseconds 800
& $PSMUX -L $NS new-window -t s
Start-Sleep -Milliseconds 500
$W0 = 's:0'; $W1 = 's:1'
& $PSMUX -L $NS set -w -t $W1 remain-on-exit on
& $PSMUX -L $NS set -w -t $W1 aggressive-resize on

Write-Host "`n=== window options the window does not set ===" -ForegroundColor Cyan
foreach ($o in 'automatic-rename', 'remain-on-exit', 'window-size', 'aggressive-resize', 'scroll-on-clear', 'pane-border-status') {
    $g = (P show -gwv $o).TrimEnd("`r", "`n")
    Check "show -wv $o" (P show -wv -t $W0 $o) ''
    Check "show -w $o" (P show -w -t $W0 $o) ''
    Check "show -wqv $o" (P show -wqv -t $W0 $o) ''
    Check "show -wA $o" (P show -wA -t $W0 $o) "$o* $g"
    Check "show -wvA $o" (P show -wvA -t $W0 $o) $g
    Check "showw -v $o" (P showw -v -t $W0 $o) ''
    Check "showw -A $o" (P showw -A -t $W0 $o) "$o* $g"
}

Write-Host "`n=== a window's own value ===" -ForegroundColor Cyan
Check "show -wv own" (P show -wv -t $W1 remain-on-exit) 'on'
Check "show -w own" (P show -w -t $W1 remain-on-exit) 'remain-on-exit on'
Check "show -wA own is unmarked" (P show -wA -t $W1 remain-on-exit) 'remain-on-exit on'
Check "show -wvA own" (P show -wvA -t $W1 aggressive-resize) 'on'
& $PSMUX -L $NS set -wu -t $W1 remain-on-exit
Check "after set -wu the window prints nothing" (P show -wv -t $W1 remain-on-exit) ''

Write-Host "`n=== session option under -w, as tmux ===" -ForegroundColor Cyan
Check "show -wv prefix" (P show -wv -t $W0 prefix) ''
Check "show -wA prefix" (P show -wA -t $W0 prefix) 'prefix* C-b'

Write-Host "`n=== kept for libtmux/tmuxp (#321) ===" -ForegroundColor Cyan
Check "show -wv pane-base-index" (P show -wv -t $W0 pane-base-index) '0'
Check "show -wv base-index" (P show -wv -t $W0 base-index) '0'

Write-Host "`n=== listing unchanged ===" -ForegroundColor Cyan
$l = P show -wA -t $W0
if ($l -match '(?m)^automatic-rename\* on\r?$') { Write-Pass "show -wA listing marks inherited automatic-rename" } else { Write-Fail "listing: $l" }
$l = P show -w -t $W0
if ($l -notmatch '(?m)^automatic-rename') { Write-Pass "show -w listing omits inherited options" } else { Write-Fail "listing: $l" }
Check "show -gwv still reads the global table" (P show -gwv automatic-rename) 'on'
Check "show -wv @user unset prints nothing (unchanged)" (P show -wqv -t $W0 '@nope') ''

& $PSMUX -L $NS kill-server 2>&1 | Out-Null
Remove-PsmuxIsolatedConfig
Write-Host "`nResults: $($script:TestsPassed) passed, $($script:TestsFailed) failed"
if ($script:TestsFailed -gt 0) { exit 1 } else { exit 0 }
