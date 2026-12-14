# Issue #798: a hook's server wide writes on a shared server reach every
# session in the order the hook ran them, and once.
#
# tmux keeps ONE global table per server. A hook that runs
#   set -ga @o 1 ; set -ga @o 2 ; ... ; set -ga @o 6
# leaves @o = 123456 for every session, and a session-created hook's
# `set -ga @sc x` appends one x per session made.
#
# The shared server keeps a copy of the globals per session and spreads a
# hook's writes to the other sessions. This suite checks the order and the
# count every session ends with. The default mode half runs the same hooks in
# one session (each session is its own server there) to show it unchanged.
#
# Each mode runs in its own -L namespace and PSMUX_DATA_DIR and is cleaned up
# only with `-L <ns> kill-server`.

param([int]$Rounds = 12)
$ErrorActionPreference = "Continue"
$script:Passed = 0; $script:Failed = 0
function Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:Passed++ }
function Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:Failed++ }
function Check($ok, $m, $detail = "") { if ($ok) { Pass $m } else { Fail "$m $detail" } }
function Head($m) { Write-Host "`n--- $m ---" -ForegroundColor Yellow }

$PSMUX = $env:PSMUX_TEST_EXE
if (-not $PSMUX) { $c = Get-Command psmux -EA SilentlyContinue; if ($c) { $PSMUX = $c.Source } }
if (-not $PSMUX) { Write-Error "psmux binary not found"; exit 1 }
$PSMUX = (Resolve-Path $PSMUX).Path

foreach ($v in 'PSMUX_SESSION_NAME', 'PSMUX_SESSION', 'PSMUX_PANE', 'PSMUX_TARGET_SESSION',
    'PSMUX_TARGET_FULL', 'TMUX', 'TMUX_PANE', 'PSMUX_SERVER_MODE', 'PSMUX_NO_WARM', 'PSMUX_REMOTE_ATTACH') {
    Remove-Item "Env:$v" -EA SilentlyContinue
}
$POWERSHELL = Join-Path $env:SystemRoot "System32\WindowsPowerShell\v1.0\powershell.exe"
. "$PSScriptRoot\isolated_config.ps1" -Lines @("set -g default-shell $POWERSHELL")

$ROOT = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_798o_" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force $ROOT | Out-Null
$script:Namespaces = @()

function Default-Snapshot {
    $d = Join-Path $env:USERPROFILE ".psmux"
    (Get-ChildItem $d -Filter *.port -Name -EA SilentlyContinue | Where-Object { $_ -notmatch '__' } | Sort-Object) -join ','
}
$DEFAULT_BEFORE = Default-Snapshot

Write-Host "`n=== Issue #798: hook write order and count on a shared server ===" -ForegroundColor Cyan
Write-Host "  Binary: $PSMUX  Rounds: $Rounds"

function New-Ns($tag, $mode) {
    $ns = "o798" + $tag + [guid]::NewGuid().ToString('N').Substring(0, 6)
    $dir = Join-Path $ROOT $ns
    New-Item -ItemType Directory -Force $dir | Out-Null
    $ctx = @{ Ns = $ns; Dir = $dir; Mode = $mode }
    $script:Namespaces += , $ctx
    return $ctx
}
function S($ctx, [string[]]$a) {
    $env:PSMUX_DATA_DIR = $ctx.Dir
    if ($ctx.Mode -eq 'shared') { $env:PSMUX_SERVER_MODE = 'shared' } else { Remove-Item Env:PSMUX_SERVER_MODE -EA SilentlyContinue }
    $out = & $PSMUX -L $ctx.Ns @a 2>&1
    $code = $LASTEXITCODE
    Remove-Item Env:PSMUX_SERVER_MODE -EA SilentlyContinue
    return @{ Code = $code; Out = (($out | ForEach-Object { "$_" }) -join "`n").Trim() }
}
function Opt($ctx, $session, $name) { (S $ctx @('show', '-gv', '-t', $session, $name)).Out }
function Wait-Value($ctx, $sessions, $name, $want, $ms = 6000) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt $ms) {
        $vals = @($sessions | ForEach-Object { Opt $ctx $_ $name })
        if (@($vals | Where-Object { $_ -ne $want }).Count -eq 0) { return $vals }
        Start-Sleep -Milliseconds 200
    }
    return @($sessions | ForEach-Object { Opt $ctx $_ $name })
}

function Run-Mode($mode) {
    Head "Mode: $mode"
    $ctx = New-Ns ($mode.Substring(0, 2)) $mode
    $sessions = if ($mode -eq 'shared') { @('A', 'B', 'C') } else { @('A') }
    foreach ($s in $sessions) {
        $r = S $ctx @('new-session', '-d', '-s', $s)
        Check ($r.Code -eq 0) "[$mode] new-session $s" $r.Out
    }
    $T = @('-t', 'A')

    Head "[$mode] a hook's six appends, in order, in every session ($Rounds rounds)"
    $r = S $ctx (@('set-hook', '-g') + $T + @('after-new-window', 'set -ga @o 1 ; set -ga @o 2 ; set -ga @o 3 ; set -ga @o 4 ; set -ga @o 5 ; set -ga @o 6'))
    Check ($r.Code -eq 0) "[$mode] set-hook after-new-window with six appends" $r.Out
    $bad = @()
    for ($i = 1; $i -le $Rounds; $i++) {
        S $ctx (@('set', '-g') + $T + @('@o', '.')) | Out-Null
        [void](Wait-Value $ctx $sessions '@o' '.' 4000)
        $at = $sessions[$i % $sessions.Count]
        S $ctx @('new-window', '-d', '-t', $at) | Out-Null
        $vals = @(Wait-Value $ctx $sessions '@o' '.123456')
        $wrong = @(for ($k = 0; $k -lt $sessions.Count; $k++) { if ($vals[$k] -ne '.123456') { "$($sessions[$k])='$($vals[$k])'" } })
        if ($wrong.Count) { $bad += "round $i (hook in $at): $($wrong -join ' ')" }
    }
    Check ($bad.Count -eq 0) "[$mode] every session reads @o = .123456 after each round" "($($bad.Count)/$Rounds wrong: $($bad -join '; '))"
    S $ctx (@('set-hook', '-gu') + $T + @('after-new-window')) | Out-Null

    Head "[$mode] six -ga hook entries run in entry order ($Rounds rounds)"
    foreach ($n in 1..6) { S $ctx (@('set-hook', '-ga') + $T + @('after-new-window', "set -ga @e $n")) | Out-Null }
    $bad = @()
    for ($i = 1; $i -le $Rounds; $i++) {
        S $ctx (@('set', '-g') + $T + @('@e', '.')) | Out-Null
        [void](Wait-Value $ctx $sessions '@e' '.' 4000)
        $at = $sessions[$i % $sessions.Count]
        S $ctx @('new-window', '-d', '-t', $at) | Out-Null
        $vals = @(Wait-Value $ctx $sessions '@e' '.123456')
        $wrong = @(for ($k = 0; $k -lt $sessions.Count; $k++) { if ($vals[$k] -ne '.123456') { "$($sessions[$k])='$($vals[$k])'" } })
        if ($wrong.Count) { $bad += "round $i (hook in $at): $($wrong -join ' ')" }
    }
    Check ($bad.Count -eq 0) "[$mode] every session reads @e = .123456 after each round" "($($bad.Count)/$Rounds wrong: $($bad -join '; '))"
    S $ctx (@('set-hook', '-gu') + $T + @('after-new-window')) | Out-Null

    if ($mode -eq 'shared') {
        Head "[shared] a session-created hook's -ga appends once per new session"
        S $ctx @('set', '-g', '-t', 'A', '@sc', '.') | Out-Null
        [void](Wait-Value $ctx $sessions '@sc' '.' 4000)
        $r = S $ctx @('set-hook', '-g', '-t', 'A', 'session-created', 'set -ga @sc x')
        Check ($r.Code -eq 0) "[shared] set-hook session-created" $r.Out
        $made = @()
        foreach ($s in 'D', 'E', 'F') {
            $r = S $ctx @('new-session', '-d', '-s', $s)
            Check ($r.Code -eq 0) "[shared] new-session $s" $r.Out
            $made += $s
            $want = '.' + ('x' * $made.Count)
            $all = $sessions + $made
            $vals = @(Wait-Value $ctx $all '@sc' $want)
            $wrong = @(for ($k = 0; $k -lt $all.Count; $k++) { if ($vals[$k] -ne $want) { "$($all[$k])='$($vals[$k])'" } })
            Check ($wrong.Count -eq 0) "[shared] after new-session $s every session reads @sc = $want" "($($wrong -join ' '))"
        }
        Start-Sleep -Milliseconds 1500
        $all = $sessions + $made
        $vals = @($all | ForEach-Object { Opt $ctx $_ '@sc' })
        $wrong = @(for ($k = 0; $k -lt $all.Count; $k++) { if ($vals[$k] -ne '.xxx') { "$($all[$k])='$($vals[$k])'" } })
        Check ($wrong.Count -eq 0) "[shared] 1.5 s later still .xxx everywhere (no late replay)" "($($wrong -join ' '))"

        Head "[shared] a plain set -g in the new session's hook keeps its value"
        S $ctx @('set-hook', '-gu', '-t', 'A', 'session-created') | Out-Null
        S $ctx @('set', '-g', '-t', 'A', '@last', 'old') | Out-Null
        # A literal value: in psmux a hook command's `#{` starts a comment in
        # process (the value is stored empty, default mode too) while the
        # listener keeps it, a parsing difference that is not this check's.
        S $ctx @('set-hook', '-g', '-t', 'A', 'session-created', 'set -g @last G') | Out-Null
        S $ctx @('new-session', '-d', '-s', 'G') | Out-Null
        $all = $sessions + $made + @('G')
        $vals = @(Wait-Value $ctx $all '@last' 'G')
        Check (@($vals | Where-Object { $_ -ne 'G' }).Count -eq 0) "[shared] every session reads @last = G" "($($vals -join ','))"
    }

    S $ctx @('kill-server') | Out-Null
}

try {
    Run-Mode 'shared'
    Run-Mode 'default'
} finally {
    foreach ($ctx in $script:Namespaces) {
        $env:PSMUX_DATA_DIR = $ctx.Dir
        & $PSMUX -L $ctx.Ns kill-server 2>&1 | Out-Null
    }
    Remove-Item Env:PSMUX_DATA_DIR -EA SilentlyContinue
    if (Get-Command Remove-PsmuxIsolatedConfig -EA SilentlyContinue) { Remove-PsmuxIsolatedConfig }
}

$DEFAULT_AFTER = Default-Snapshot
Check ($DEFAULT_BEFORE -eq $DEFAULT_AFTER) "the default namespace is untouched" "(before '$DEFAULT_BEFORE' after '$DEFAULT_AFTER')"
Write-Host "`nPassed: $script:Passed  Failed: $script:Failed"
if ($script:Failed -gt 0) { exit 1 } else { exit 0 }
