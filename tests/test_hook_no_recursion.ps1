# Commands run by a hook must not fire hooks (tmux runs hook commands with
# CMDQ_STATE_NOHOOKS, hooks.c hooks_insert / cmd-queue.c cmdq_insert_hook,
# and hooks_event_cb skips notification hooks while a NOHOOKS item runs).
# An EXTERNAL client started from a hook (run-shell 'psmux ...') is a new
# client, so its command DOES fire hooks again, as in tmux.
#
# Each case sets one hook whose command list re-triggers that same hook and
# appends one 'x' to a user option per run. tmux runs each hook once.
# Runs in default mode and PSMUX_SERVER_MODE=shared, isolated: private
# USERPROFILE, PSMUX_DATA_DIR, a unique -L namespace, cleanup by -L kill-server.
param([string]$Exe)
$ErrorActionPreference = 'Continue'
if (-not $Exe) { $Exe = (Get-Command psmux -ErrorAction SilentlyContinue).Source }
if (-not $Exe) { $Exe = Join-Path $PSScriptRoot '..\target\release\psmux.exe' }
$Exe = (Resolve-Path $Exe).Path
"psmux = $Exe"
& $Exe -V

$root = Join-Path $env:TEMP ("hooknorec-" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory $root | Out-Null
$savedProfile = $env:USERPROFILE
$savedData = $env:PSMUX_DATA_DIR
$savedMode = $env:PSMUX_SERVER_MODE
$fail = 0; $pass = 0

function Count-Runs([string]$ns, [string]$t, [string]$opt) {
    $v = & $Exe -L $ns show-options -t $t -gv $opt 2>$null
    if (-not $v) { return 0 }
    return ([string]$v).Trim().Length
}
function Check([string]$name, [int]$got, [int]$want, [string]$mode) {
    if ($got -eq $want) { "PASS $name [$mode] ran $got time(s)"; $script:pass++ }
    else { "FAIL $name [$mode] ran $got time(s), want $want"; $script:fail++ }
}
function Check-Alive([string]$ns, [string]$t, [string]$name, [string]$mode) {
    $a = & $Exe -L $ns display-message -p -t $t '#{session_name}' 2>&1
    if ($a -eq $t) { "PASS $name-alive [$mode]"; $script:pass++ }
    else { "FAIL $name-alive [$mode]: $a"; $script:fail++ }
}

# One case in a fresh session $t (two windows). The hook list appends one x
# to @c per run, then runs $list (with {T} replaced by the session name).
# $trigger gets the session name. Returns nothing; prints PASS/FAIL.
function Run-Case([string]$ns, [string]$name, [string]$hook, [string]$list, [scriptblock]$trigger, [string]$mode, [scriptblock]$extra = $null) {
    $t = "c$name"
    & $Exe -L $ns new-session -d -s $t -x 120 -y 40 2>&1
    Start-Sleep -Milliseconds 800
    & $Exe -L $ns new-window -d -t "${t}:" -n second 2>&1
    & $Exe -L $ns set-option -t $t -g '@c' '' 2>&1 | Out-Null
    $l = $list.Replace('{T}', $t)
    & $Exe -L $ns set-hook -t $t -g $hook "set-option -ga @c x ; $l" 2>&1
    & $trigger $t
    Start-Sleep -Milliseconds 3500
    & $Exe -L $ns set-hook -t $t -gu $hook 2>&1
    Start-Sleep -Milliseconds 300
    Check $name (Count-Runs $ns $t '@c') 1 $mode
    if ($extra) { & $extra $t }
    Check-Alive $ns $t $name $mode
    & $Exe -L $ns kill-session -t $t 2>&1
    Start-Sleep -Milliseconds 300
}

foreach ($mode in 'default', 'shared') {
    $ns = "hooknorec$mode" + (Get-Random -Max 99999)
    $env:PSMUX_DATA_DIR = Join-Path $root "data-$mode"; New-Item -ItemType Directory $env:PSMUX_DATA_DIR -Force | Out-Null
    $env:USERPROFILE = Join-Path $root "home-$mode"; New-Item -ItemType Directory $env:USERPROFILE -Force | Out-Null
    if ($mode -eq 'shared') { $env:PSMUX_SERVER_MODE = 'shared' } else { Remove-Item Env:PSMUX_SERVER_MODE -ErrorAction SilentlyContinue }
    "===== mode $mode ns $ns"
    # An anchor session keeps the shared server up between cases.
    & $Exe -L $ns -f NUL new-session -d -s anchor -x 120 -y 40 2>&1
    Start-Sleep -Milliseconds 1500

    # after-<command> hooks whose list runs the same command.
    Run-Case $ns 'renamesession' 'after-rename-session' 'rename-session -t {T} {T}' { param($t) & $Exe -L $ns rename-session -t $t $t 2>&1 } $mode
    Run-Case $ns 'renamewindow' 'after-rename-window' 'rename-window -t {T}:0 rw' { param($t) & $Exe -L $ns rename-window -t "${t}:0" rw 2>&1 } $mode
    # The hook selects another window (pane) than its trigger, so on a build
    # without the fix its own select fires it once more.
    Run-Case $ns 'selectwindow' 'after-select-window' 'select-window -t {T}:0' { param($t) & $Exe -L $ns select-window -t "${t}:1" 2>&1 } $mode
    Run-Case $ns 'selectpane' 'after-select-pane' 'select-pane -t {T}:0.0' {
        param($t)
        & $Exe -L $ns split-window -d -t "${t}:0" 2>&1
        Start-Sleep -Milliseconds 500
        & $Exe -L $ns select-pane -t "${t}:0.1" 2>&1 } $mode
    Run-Case $ns 'newwindow' 'after-new-window' 'new-window -d -t {T}:' { param($t) & $Exe -L $ns new-window -d -t "${t}:" 2>&1 } $mode {
        param($t); $n = @(& $Exe -L $ns list-windows -t $t 2>$null).Count; Check 'newwindow-windows' $n 4 $mode }
    Run-Case $ns 'splitwindow' 'after-split-window' 'split-window -d -t {T}:0' { param($t) & $Exe -L $ns split-window -d -t "${t}:0" 2>&1 } $mode {
        param($t); $n = @(& $Exe -L $ns list-panes -t "${t}:0" 2>$null).Count; Check 'splitwindow-panes' $n 3 $mode }

    # r28-teacher case R: a list mixing a forwarded command and the trigger.
    Run-Case $ns 'mixedlist' 'after-rename-session' 'new-window -d -n R -t {T}: ; rename-window -t {T}:R Rx ; rename-session -t {T} {T}' { param($t) & $Exe -L $ns rename-session -t $t $t 2>&1 } $mode {
        param($t); $rn = @(& $Exe -L $ns list-windows -t $t -F '#{window_name}' 2>$null | Where-Object { $_ -match '^R' }); Check 'mixedlist-windows' $rn.Count 1 $mode }

    # A hook that triggers a DIFFERENT hook in process: also suppressed (tmux:
    # every command a hook runs carries NOHOOKS).
    Run-Case $ns 'crosshook' 'after-select-window' 'set-hook -t {T} -g after-rename-window "set-option -ga @d x" ; rename-window -t {T}:0 cross' { param($t) & $Exe -L $ns select-window -t "${t}:0" 2>&1 } $mode {
        param($t); & $Exe -L $ns set-hook -t $t -gu after-rename-window 2>&1; Check 'crosshook-other' (Count-Runs $ns $t '@d') 0 $mode }

    # External client from a hook: tmux fires hooks for it (it is a new client).
    $cmdFile = Join-Path $root "ext-$mode.cmd"
    Set-Content -Path $cmdFile -Encoding ASCII -Value "@`"$Exe`" -L $ns rename-window -t cext:0 ext"
    Run-Case $ns 'ext' 'after-new-window' "set-hook -t {T} -g after-rename-window 'set-option -ga @e x' ; run-shell -b '$cmdFile'" { param($t) & $Exe -L $ns new-window -d -t "${t}:" 2>&1 } $mode {
        param($t)
        $wn = & $Exe -L $ns display-message -p -t "${t}:0" '#{window_name}' 2>&1
        "-- window 0 name after external rename: $wn"
        & $Exe -L $ns set-hook -t $t -gu after-rename-window 2>&1
        Check 'ext-client-fires-hooks' (Count-Runs $ns $t '@e') 1 $mode }

    & $Exe -L $ns kill-server 2>&1
    Start-Sleep -Milliseconds 800
}

$env:USERPROFILE = $savedProfile
if ($savedData) { $env:PSMUX_DATA_DIR = $savedData } else { Remove-Item Env:PSMUX_DATA_DIR -ErrorAction SilentlyContinue }
if ($savedMode) { $env:PSMUX_SERVER_MODE = $savedMode } else { Remove-Item Env:PSMUX_SERVER_MODE -ErrorAction SilentlyContinue }
Remove-Item $root -Recurse -Force -ErrorAction SilentlyContinue
"TOTAL PASS = $pass FAIL = $fail"
exit $fail
