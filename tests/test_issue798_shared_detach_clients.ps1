# Issue #798: detach-client, list-clients and set-hook -ga on a shared server.
#
# tmux (one server, many sessions):
#   * list-clients -t S lists only the clients attached to session S; plain
#     list-clients lists every client of the server;
#   * detach-client -t C detaches exactly client C;
#   * detach-client -s S detaches every client attached to S and no other;
#   * detach-client -a -t C detaches every client of the server except C,
#     whatever session they are on;
#   * set-hook -ga appends ONE entry to the global hook array, and a hook
#     fires once per event.
#
# The same session level checks run in the default (per session server) mode
# to prove it unchanged; there each session is its own server, so -a only
# reaches the clients of C's session, which is that mode's tmux behaviour per
# server.
#
# Real attached clients are visible windows (Start-Process). Each step runs in
# its own -L namespace and PSMUX_DATA_DIR, and cleans up only with
# `-L <ns> kill-server` plus the client PIDs this suite started.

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

$ROOT = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_798d_" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force $ROOT | Out-Null
$script:Namespaces = @()
$script:ClientPids = @()

function Default-Snapshot {
    $d = Join-Path $env:USERPROFILE ".psmux"
    (Get-ChildItem $d -Filter *.port -Name -EA SilentlyContinue | Where-Object { $_ -notmatch '__' } | Sort-Object) -join ','
}
$DEFAULT_BEFORE = Default-Snapshot

Write-Host "`n=== Issue #798: detach-client / list-clients / set-hook -ga ===" -ForegroundColor Cyan
Write-Host "  Binary: $PSMUX"

function New-Ns($tag, $mode) {
    $ns = "d798" + $tag + [guid]::NewGuid().ToString('N').Substring(0, 6)
    $dir = Join-Path $ROOT $ns
    New-Item -ItemType Directory -Force $dir | Out-Null
    $ctx = @{ Ns = $ns; Dir = $dir; Mode = $mode }
    $script:Namespaces += , $ctx
    return $ctx
}

function Set-ModeEnv($ctx) {
    $env:PSMUX_DATA_DIR = $ctx.Dir
    if ($ctx.Mode -eq 'shared') { $env:PSMUX_SERVER_MODE = 'shared' } else { Remove-Item Env:PSMUX_SERVER_MODE -EA SilentlyContinue }
}
function S($ctx, [string[]]$a) {
    Set-ModeEnv $ctx
    $out = & $PSMUX -L $ctx.Ns @a 2>&1
    $code = $LASTEXITCODE
    Remove-Item Env:PSMUX_SERVER_MODE -EA SilentlyContinue
    return @{ Code = $code; Out = (($out | ForEach-Object { "$_" }) -join "`n").Trim() }
}
function Wait-Until([scriptblock]$cond, $ms = 5000) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt $ms) { if (& $cond) { return $true }; Start-Sleep -Milliseconds 150 }
    return (& $cond)
}

# A real client window attached to a session; returns its process.
function Attach($ctx, $session) {
    Set-ModeEnv $ctx
    $p = Start-Process -FilePath $PSMUX -ArgumentList @('-L', $ctx.Ns, 'attach-session', '-t', $session) -PassThru
    Remove-Item Env:PSMUX_SERVER_MODE -EA SilentlyContinue
    $script:ClientPids += $p.Id
    return $p
}
function Alive($p) { try { -not (Get-Process -Id $p.Id -EA Stop).HasExited } catch { $false } }

# Clients of a session as objects (Name, Pid, Session).
function Clients($ctx, $session) {
    $a = @('list-clients', '-F', '#{client_name}|#{client_pid}|#{session_name}')
    if ($session) { $a += @('-t', $session) }
    $r = S $ctx $a
    @($r.Out -split "`n" | Where-Object { $_ -match '\|' } | ForEach-Object {
            $f = $_ -split '\|'; [pscustomobject]@{ Name = $f[0]; Pid = $f[1]; Session = $f[2] } })
}
function Name-Of($ctx, $session, $p) {
    $c = Clients $ctx $session | Where-Object { $_.Pid -eq "$($p.Id)" } | Select-Object -First 1
    if ($c) { return $c.Name }
    return $null
}
function Desc($ctx, $session) { (Clients $ctx $session | ForEach-Object { "$($_.Name)@$($_.Session)" }) -join ', ' }

function Run-Mode($mode) {
    Head "Mode: $mode"
    $ctx = New-Ns ($mode.Substring(0, 2)) $mode
    foreach ($s in 'A', 'B', 'C') {
        $r = S $ctx @('new-session', '-d', '-s', $s)
        Check ($r.Code -eq 0) "[$mode] new-session $s" $r.Out
    }

    # Attach: two on A, two on B, one on C.
    $a1 = Attach $ctx 'A'; $a2 = Attach $ctx 'A'; $b1 = Attach $ctx 'B'; $b2 = Attach $ctx 'B'; $c1 = Attach $ctx 'C'
    $ok = Wait-Until { (Clients $ctx 'A').Count -ge 2 -and (Clients $ctx 'B').Count -ge 2 -and (Clients $ctx 'C').Count -ge 1 } 20000
    Check $ok "[$mode] five clients attached (A: $(Desc $ctx 'A') / B: $(Desc $ctx 'B') / C: $(Desc $ctx 'C'))"
    Start-Sleep -Milliseconds 500

    Head "[$mode] list-clients -t <session>"
    $la = Clients $ctx 'A'; $lb = Clients $ctx 'B'; $lc = Clients $ctx 'C'
    Check ($la.Count -eq 2 -and @($la | Where-Object { $_.Session -ne 'A' }).Count -eq 0) "[$mode] list-clients -t A lists exactly A's two clients" "(got: $(Desc $ctx 'A'))"
    Check ($lb.Count -eq 2 -and @($lb | Where-Object { $_.Session -ne 'B' }).Count -eq 0) "[$mode] list-clients -t B lists exactly B's two clients" "(got: $(Desc $ctx 'B'))"
    Check ($lc.Count -eq 1 -and $lc[0].Session -eq 'C') "[$mode] list-clients -t C lists exactly C's client" "(got: $(Desc $ctx 'C'))"
    $pidsA = @($la | ForEach-Object { $_.Pid }) | Sort-Object
    $wantA = @("$($a1.Id)", "$($a2.Id)") | Sort-Object
    Check (($pidsA -join ',') -eq ($wantA -join ',')) "[$mode] A's listed client pids are A's windows" "(listed $($pidsA -join ','), started $($wantA -join ','))"
    $names = @($la + $lb + $lc | ForEach-Object { $_.Name })
    Check ((@($names | Sort-Object -Unique)).Count -eq 5) "[$mode] five distinct client names" "($($names -join ','))"
    if ($mode -eq 'shared') {
        $all = Clients $ctx $null
        Check ($all.Count -eq 5) "[shared] plain list-clients lists all five clients of the server" "(got $($all.Count): $(($all | ForEach-Object { "$($_.Name)@$($_.Session)" }) -join ', '))"
    }

    Head "[$mode] detach-client -t <client>"
    $nA2 = Name-Of $ctx 'A' $a2
    Check ($null -ne $nA2) "[$mode] found A2's client name" "($nA2)"
    if ($nA2) {
        $r = S $ctx @('detach-client', '-t', $nA2)
        Check ($r.Code -eq 0) "[$mode] detach-client -t $nA2 succeeds" $r.Out
        Check (Wait-Until { -not (Alive $a2) } 8000) "[$mode] A2's window exits"
        Start-Sleep -Milliseconds 800
        Check ((Alive $a1) -and (Alive $b1) -and (Alive $b2) -and (Alive $c1)) "[$mode] the other four clients stay" "(a1 $(Alive $a1) b1 $(Alive $b1) b2 $(Alive $b2) c1 $(Alive $c1))"
        Check ((Clients $ctx 'A').Count -eq 1) "[$mode] list-clients -t A now lists one" "($(Desc $ctx 'A'))"
    }

    Head "[$mode] detach-client -s <session>"
    $r = S $ctx @('detach-client', '-s', 'B')
    Check ($r.Code -eq 0) "[$mode] detach-client -s B succeeds" $r.Out
    Check (Wait-Until { -not (Alive $b1) -and -not (Alive $b2) } 8000) "[$mode] both B windows exit" "(b1 $(Alive $b1) b2 $(Alive $b2))"
    Start-Sleep -Milliseconds 800
    Check ((Alive $a1) -and (Alive $c1)) "[$mode] A's and C's clients stay" "(a1 $(Alive $a1) c1 $(Alive $c1))"
    Check ((Clients $ctx 'B').Count -eq 0) "[$mode] list-clients -t B is empty" "($(Desc $ctx 'B'))"
    Check ((S $ctx @('has-session', '-t', 'B')).Code -eq 0) "[$mode] session B itself lives on"

    Head "[$mode] detach-client -a -t <client>"
    $a3 = Attach $ctx 'A'
    Check (Wait-Until { (Clients $ctx 'A').Count -ge 2 } 15000) "[$mode] a third A client attached" "($(Desc $ctx 'A'))"
    Start-Sleep -Milliseconds 500
    $nA1 = Name-Of $ctx 'A' $a1
    Check ($null -ne $nA1) "[$mode] found A1's client name" "($nA1)"
    if ($nA1) {
        $r = S $ctx @('detach-client', '-a', '-t', $nA1)
        Check ($r.Code -eq 0) "[$mode] detach-client -a -t $nA1 succeeds" $r.Out
        Check (Wait-Until { -not (Alive $a3) } 8000) "[$mode] the other A client (A3) exits"
        if ($mode -eq 'shared') {
            Check (Wait-Until { -not (Alive $c1) } 8000) "[shared] C's client exits too (tmux: every other client of the server)"
        } else {
            Start-Sleep -Milliseconds 800
            Check (Alive $c1) "[default] C's client (its own server) stays"
        }
        Start-Sleep -Milliseconds 800
        Check (Alive $a1) "[$mode] A1 itself stays attached"
        Check ((Clients $ctx 'A').Count -eq 1) "[$mode] list-clients -t A lists only A1" "($(Desc $ctx 'A'))"
    }

    if ($mode -eq 'shared') {
        Head "[shared] bare detach-client -a keeps one client of the server"
        $b3 = Attach $ctx 'B'; $c3 = Attach $ctx 'C'
        Check (Wait-Until { (Clients $ctx $null).Count -ge 3 } 15000) "[shared] three clients on A, B and C" "($(Desc $ctx $null))"
        Start-Sleep -Milliseconds 500
        $r = S $ctx @('detach-client', '-a')
        Check ($r.Code -eq 0) "[shared] detach-client -a succeeds" $r.Out
        Check (Wait-Until { @(@($a1, $b3, $c3) | Where-Object { Alive $_ }).Count -eq 1 } 8000) "[shared] exactly one of the three windows stays" "(a1 $(Alive $a1) b3 $(Alive $b3) c3 $(Alive $c3))"
        Check ((Clients $ctx $null).Count -eq 1) "[shared] list-clients lists that one client" "($(Desc $ctx $null))"
    }

    Head "[$mode] set-hook -ga fires once per event"
    # Shared: one global table for the server, so the hook fires in every
    # session. Default: each session is its own server with its own globals,
    # so the checks stay in A and name it with -t.
    $T = if ($mode -eq 'shared') { @() } else { @('-t', 'A') }
    $fireIn = if ($mode -eq 'shared') { @('A', 'C') } else { @('A') }
    $lastIn = if ($mode -eq 'shared') { 'B' } else { 'A' }
    S $ctx (@('set', '-g') + $T + @('@hits', '.')) | Out-Null
    $r = S $ctx (@('set-hook', '-ga') + $T + @('after-new-window', 'set -ga @hits x'))
    Check ($r.Code -eq 0) "[$mode] set-hook -ga after-new-window" $r.Out
    $hooks = (S $ctx (@('show-hooks', '-g') + $T)).Out
    $entries = @($hooks -split "`n" | Where-Object { $_ -match '^after-new-window' })
    Check ($entries.Count -eq 1) "[$mode] show-hooks -g has ONE after-new-window entry" "($($entries -join ' | '))"
    foreach ($s in $fireIn) {
        S $ctx (@('set', '-g') + $T + @('@hits', '.')) | Out-Null
        S $ctx @('new-window', '-d', '-t', $s) | Out-Null
        Start-Sleep -Milliseconds 800
        $h = (S $ctx (@('show', '-gv') + $T + @('@hits'))).Out
        Check ($h -eq '.x') "[$mode] one new-window in $s fires the hook once" "(@hits = '$h')"
    }
    $r = S $ctx (@('set-hook', '-ga') + $T + @('after-new-window', 'set -ga @hits y'))
    $hooks = (S $ctx (@('show-hooks', '-g') + $T)).Out
    $entries = @($hooks -split "`n" | Where-Object { $_ -match '^after-new-window' })
    Check ($entries.Count -eq 2) "[$mode] a second -ga makes TWO entries" "($($entries -join ' | '))"
    S $ctx (@('set', '-g') + $T + @('@hits', '.')) | Out-Null
    S $ctx @('new-window', '-d', '-t', $lastIn) | Out-Null
    Start-Sleep -Milliseconds 800
    $h = (S $ctx (@('show', '-gv') + $T + @('@hits'))).Out
    Check ($h -eq '.xy') "[$mode] new-window in $lastIn runs both entries once each" "(@hits = '$h')"

    # Cleanup this namespace.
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
    foreach ($id in $script:ClientPids) { Stop-Process -Id $id -Force -EA SilentlyContinue }
    if (Get-Command Remove-PsmuxIsolatedConfig -EA SilentlyContinue) { Remove-PsmuxIsolatedConfig }
}

$DEFAULT_AFTER = Default-Snapshot
Check ($DEFAULT_BEFORE -eq $DEFAULT_AFTER) "the default namespace is untouched" "(before '$DEFAULT_BEFORE' after '$DEFAULT_AFTER')"
Write-Host "`nPassed: $script:Passed  Failed: $script:Failed"
if ($script:Failed -gt 0) { exit 1 } else { exit 0 }
