# #798 step 3 (#897 D): a held EMPTY server, in BOTH server modes.
#
# tmux (server.c server_loop, cmd-kill-server.c, client.c): `start-server`
# is CMD_STARTSERVER and the whole queued list runs in the started server.
# With `exit-empty off` the server stays up with no session at all and
# answers commands that need no session (display-message -p '#{pid}',
# show-options -g, list-sessions = nothing, rc 0). With `exit-empty on`
# (the default) a server with no session exits once its clients are gone.
# kill-session of the last session leaves a server with exit-empty off up.
#
# Checked here for three -L namespaces at once, each holding three sessions:
#   1. start-server ; set -g exit-empty off   rc 0, no output
#   2. the empty server answers display -p '#{pid}', show -g, ls (nothing)
#   3. it is still up 1.5 s later (same pid)
#   4. new-session x3 land in that same server (same pid), ls lists only own
#   5. kill-session of all three: the server stays up (exit-empty off), ls
#      empty, same pid; a new session after that is in the same server
#   6. set -g exit-empty on, then kill the last session: the server exits
#   7. a queued start-server ; set ; new-session ; display runs in order
#   8. plain start-server (exit-empty on) leaves nothing to query
#   9. kill-server ends a held empty server
#  10. set -g exit-empty on on a held empty server withdraws it
#  11. the default namespace is unchanged
#
# Run with -Mode default, -Mode shared, or -Mode both (the default).
# Isolation: private USERPROFILE, PSMUX_DATA_DIR and config, unique -L names,
# cleanup only by `-L <ns> kill-server` and pids recorded in the scratch data
# dir (never by name).
param(
    [ValidateSet('default', 'shared', 'both')] [string]$Mode = 'both',
    [string]$Exe = $(if ($env:PSMUX_TEST_EXE) { $env:PSMUX_TEST_EXE } elseif ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source })
)
$ErrorActionPreference = "Continue"
$Exe = (Resolve-Path $Exe).Path
$script:Passed = 0; $script:Failed = 0
function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:Passed++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:Failed++ }
function Check($ok, $m, $detail) { if ($ok) { Write-Pass $m } else { Write-Fail "$m ($detail)" } }

foreach ($v in 'TMUX', 'TMUX_PANE', 'PSMUX_TARGET_SESSION', 'PSMUX_TARGET_FULL', 'PSMUX_SESSION_NAME', 'PSMUX_SESSION', 'PSMUX_PANE', 'PSMUX_SOCKET_PATH', 'PSMUX_ROUTE_WARM') { Remove-Item "Env:\$v" -EA SilentlyContinue }
$saved = @{ PSMUX_DATA_DIR = $env:PSMUX_DATA_DIR; PSMUX_SERVER_MODE = $env:PSMUX_SERVER_MODE; PSMUX_CONFIG_FILE = $env:PSMUX_CONFIG_FILE; USERPROFILE = $env:USERPROFILE; PSMUX_RUN_NOPAUSE = $env:PSMUX_RUN_NOPAUSE }
Remove-Item Env:\PSMUX_SERVER_MODE -EA SilentlyContinue
$defaultBefore = (& $Exe ls 2>&1 | Out-String).Trim()

$tag = Get-Random
$root = Join-Path $env:TEMP "psmux_es$tag"
New-Item -ItemType Directory $root -Force | Out-Null
$env:USERPROFILE = Join-Path $root "home"
New-Item -ItemType Directory $env:USERPROFILE -Force | Out-Null
$env:PSMUX_DATA_DIR = Join-Path $root "data"
New-Item -ItemType Directory $env:PSMUX_DATA_DIR -Force | Out-Null
$env:PSMUX_RUN_NOPAUSE = "1"
$cfg = Join-Path $root "plain.conf"
Set-Content $cfg "set -g default-shell cmd.exe" -Encoding ASCII
$env:PSMUX_CONFIG_FILE = $cfg

function Run { $o = (& $Exe @args 2>&1 | ForEach-Object { "$_" }) -join "`n"; @{ Out = $o.Trim(); Rc = $LASTEXITCODE } }
function Alive($p) { $p -match '^\d+$' -and [bool](Get-Process -Id ([int]$p) -EA SilentlyContinue) }
function WaitFor([scriptblock]$cond, [int]$ms = 6000) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt $ms) { if (& $cond) { return $true }; Start-Sleep -Milliseconds 100 }
    return $false
}
$allNs = @()

function Test-Mode([string]$m) {
    Write-Host "`n######## mode: $m ########" -ForegroundColor Cyan
    if ($m -eq 'shared') { $env:PSMUX_SERVER_MODE = 'shared' } else { Remove-Item Env:\PSMUX_SERVER_MODE -EA SilentlyContinue }
    $ns = @(1..3 | ForEach-Object { "es$($m.Substring(0,1))$_$tag" })
    $script:allNs += $ns
    $held = @{}

    Write-Host "`n=== 1-3: held empty server per namespace ===" -ForegroundColor Yellow
    foreach ($x in $ns) {
        $r = Run -L $x start-server ';' set-option -g exit-empty off
        Check ($r.Rc -eq 0 -and $r.Out -eq '') "[$m $x] start-server ; set -g exit-empty off rc 0, no output" "rc=$($r.Rc) '$($r.Out)'"
        $d = Run -L $x display-message -p '#{pid}'
        Check ($d.Rc -eq 0 -and (Alive $d.Out)) "[$m $x] the empty server answers display -p #{pid}" "rc=$($d.Rc) '$($d.Out)'"
        $held[$x] = $d.Out
        $o = Run -L $x show-options -g exit-empty
        Check ($o.Rc -eq 0 -and $o.Out -eq 'exit-empty off') "[$m $x] the queued set-option ran" "rc=$($o.Rc) '$($o.Out)'"
        $ls = Run -L $x list-sessions
        Check ($ls.Rc -eq 0 -and $ls.Out -eq '') "[$m $x] ls on the empty server: nothing, rc 0" "rc=$($ls.Rc) '$($ls.Out)'"
        if ($m -eq 'shared') {
            $sm = Run -L $x show -s -v server-mode
            Check ($sm.Out -eq 'shared') "[$m $x] the empty server is the shared server" "'$($sm.Out)'"
        }
    }
    $pids = @($ns | ForEach-Object { $held[$_] } | Where-Object { $_ } | Select-Object -Unique)
    Check ($pids.Count -eq 3) "[$m] three namespaces, three distinct held servers" ($pids -join ',')
    Start-Sleep -Milliseconds 1500
    foreach ($x in $ns) {
        $d = Run -L $x display-message -p '#{pid}'
        Check ($d.Rc -eq 0 -and $d.Out -eq $held[$x]) "[$m $x] still up after 1.5 s, same pid" "rc=$($d.Rc) '$($d.Out)' held '$($held[$x])'"
    }

    if ($m -eq 'shared') {
        Write-Host "`n=== 3b: the held server is a server with no session (tmux 3.4) ===" -ForegroundColor Yellow
        $x = $ns[0]
        $sn = Run -L $x display-message -p '[#{session_name}]'
        Check ($sn.Rc -eq 0 -and $sn.Out -eq '[]') "[$m $x] #{session_name} is empty on the empty server" "rc=$($sn.Rc) '$($sn.Out)'"
        foreach ($c in @(@('new-window'), @('split-window'), @('capture-pane', '-p'))) {
            $r = Run -L $x @c
            Check ($r.Rc -ne 0 -and $r.Out -match 'no current target') "[$m $x] '$($c -join ' ')' fails with no current target" "rc=$($r.Rc) '$($r.Out)'"
        }
        # The CLI prints these two replies as they come and exits 0 (its
        # list arms do so for any server reply, in both modes); the text is
        # tmux's error.
        foreach ($c in @(@('list-windows'), @('list-panes'))) {
            $r = Run -L $x @c
            Check ($r.Out -match 'no current target') "[$m $x] '$($c -join ' ')' answers no current target" "rc=$($r.Rc) '$($r.Out)'"
        }
        foreach ($c in @(@('list-windows', '-a'), @('list-panes', '-a'))) {
            $r = Run -L $x @c
            Check ($r.Rc -eq 0 -and $r.Out -eq '') "[$m $x] '$($c -join ' ')' lists nothing, rc 0 (tmux)" "rc=$($r.Rc) '$($r.Out)'"
        }
        # send-keys (the CLI does not wait for a reply) and kill-session (the
        # CLI waits up to 5 s for the session's files to go) do nothing.
        $r = Run -L $x send-keys x
        Write-Host "  [INFO] send-keys x on the empty server: rc=$($r.Rc) '$($r.Out)'" -ForegroundColor DarkGray
        $r = Run -L $x kill-session
        Check ($r.Rc -ne 0) "[$m $x] kill-session with no session fails" "rc=$($r.Rc) '$($r.Out)'"
        Write-Host "  [INFO] kill-session on the empty server: '$($r.Out)'" -ForegroundColor DarkGray
        $lk = Run -L $x list-keys
        Check ($lk.Rc -eq 0 -and $lk.Out -match 'bind-key') "[$m $x] list-keys works on the empty server" "rc=$($lk.Rc)"
        $sg = Run -L $x set -g '@r28held' 'v1'
        $sv = Run -L $x show -gv '@r28held'
        Check ($sg.Rc -eq 0 -and $sv.Out -eq 'v1') "[$m $x] set -g / show -g on the empty server" "set rc=$($sg.Rc) show '$($sv.Out)'"
        $srcFile = Join-Path $root "held_src_$x.conf"
        Set-Content $srcFile "set -g @r28src sourced" -Encoding ASCII
        $sf = Run -L $x source-file $srcFile
        $sv2 = Run -L $x show -gv '@r28src'
        Check ($sf.Rc -eq 0 -and $sv2.Out -eq 'sourced') "[$m $x] source-file on the empty server" "rc=$($sf.Rc) '$($sf.Out)' show '$($sv2.Out)'"
        $att = Start-Process -FilePath $Exe -ArgumentList '-L', $x, 'attach' -PassThru
        $ended = $att.WaitForExit(8000)
        if (-not $ended) { Stop-Process -Id $att.Id -Force -EA SilentlyContinue }
        Check ($ended -and $att.ExitCode -ne 0) "[$m $x] attach to the empty server fails (tmux: no sessions)" "ended=$ended code=$(if ($ended) { $att.ExitCode })"
        $d = Run -L $x display-message -p '#{pid}'
        Check ($d.Out -eq $held[$x]) "[$m $x] the empty server is unchanged after the refusals" "'$($d.Out)'"
        $ls = Run -L $x list-sessions
        Check ($ls.Rc -eq 0 -and $ls.Out -eq '') "[$m $x] still no session listed" "rc=$($ls.Rc) '$($ls.Out)'"
    }

    Write-Host "`n=== 4: three sessions per namespace land in the held server ===" -ForegroundColor Yellow
    foreach ($x in $ns) {
        foreach ($s in 's1', 's2', 's3') {
            $n = Run -L $x new-session -d -s $s
            Check ($n.Rc -eq 0) "[$m $x] new-session $s rc 0" "rc=$($n.Rc) '$($n.Out)'"
        }
    }
    foreach ($x in $ns) {
        $names = ((Run -L $x list-sessions -F '#{session_name}').Out -split "`n" | Sort-Object) -join ','
        Check ($names -eq 's1,s2,s3') "[$m $x] ls lists exactly its own three sessions" "'$names'"
        if ($m -eq 'shared') {
            $sp = @('s1', 's2', 's3' | ForEach-Object { (Run -L $x display -t "=$_" -p '#{pid}').Out } | Select-Object -Unique)
            Check ($sp.Count -eq 1 -and $sp[0] -eq $held[$x]) "[$m $x] all three sessions are in the held server (pid $($held[$x]))" ($sp -join ',')
        } else {
            $p1 = (Run -L $x display -t '=s1' -p '#{pid}').Out
            Check ($p1 -eq $held[$x]) "[$m $x] the first session took over the held server (pid $($held[$x]))" "'$p1'"
        }
        if ($m -eq 'shared') {
            $o = Run -L $x show-options -g exit-empty
            Check ($o.Out -eq 'exit-empty off') "[$m $x] exit-empty still off with sessions" "'$($o.Out)'"
            if ($x -eq $ns[0]) {
                $gv = (Run -L $x show -gv -t '=s2' '@r28held').Out
                Check ($gv -eq 'v1') "[$m $x] a session made later has the empty server's set -g" "'$gv'"
            }
        }
    }

    # The default mode is one server per session: s2 and s3 are servers of
    # their own that never heard the held server's `set -g`, and killing the
    # last session ends its own server. Steps 5 and 6 are shared mode only.
    if ($m -ne 'shared') { Write-Host "  [INFO] [$m] steps 5-6 (one server holding many sessions) apply to the shared mode only" -ForegroundColor DarkGray }
    else {
    Write-Host "`n=== 5: kill every session, the server stays (exit-empty off) ===" -ForegroundColor Yellow
    foreach ($x in $ns) {
        foreach ($s in 's1', 's2', 's3') { Run -L $x kill-session -t "=$s" | Out-Null }
        Start-Sleep -Milliseconds 800
        $ls = Run -L $x list-sessions
        $d = Run -L $x display-message -p '#{pid}'
        Check ($ls.Rc -eq 0 -and $ls.Out -eq '' -and $d.Rc -eq 0 -and (Alive $d.Out)) "[$m $x] after killing all sessions: ls empty rc 0, a server still answers" "ls rc=$($ls.Rc) '$($ls.Out)'; display rc=$($d.Rc) '$($d.Out)'"
        if ($m -eq 'shared') {
            Check ($d.Out -eq $held[$x]) "[$m $x] it is the same shared server" "'$($d.Out)' vs '$($held[$x])'"
        }
        $n = Run -L $x new-session -d -s again
        $pa = (Run -L $x display -t '=again' -p '#{pid}').Out
        Check ($n.Rc -eq 0 -and $pa -eq $d.Out) "[$m $x] a new session after that is in the server that held on" "rc=$($n.Rc) pid '$pa' held '$($d.Out)'"
    }

    Write-Host "`n=== 6: exit-empty on, then the last session ends the server ===" -ForegroundColor Yellow
    foreach ($x in $ns) {
        $sp = (Run -L $x display -t '=again' -p '#{pid}').Out
        Run -L $x set -g exit-empty on | Out-Null
        $still = Run -L $x display -t '=again' -p '#{pid}'
        Check ($still.Rc -eq 0 -and $still.Out -eq $sp) "[$m $x] exit-empty on with a session: server stays" "rc=$($still.Rc) '$($still.Out)'"
        Run -L $x kill-session -t '=again' | Out-Null
        $gone = WaitFor { -not (Alive $sp) }
        $d = Run -L $x display-message -p '#{pid}'
        Check ($gone -and $d.Rc -ne 0) "[$m $x] last session killed with exit-empty on: server exits" "alive=$(Alive $sp) display rc=$($d.Rc) '$($d.Out)'"
    }
    }
    foreach ($x in $ns) { Run -L $x kill-server | Out-Null }

    Write-Host "`n=== 7: queued start-server list runs in order ===" -ForegroundColor Yellow
    $xq = "esq$($m.Substring(0,1))$tag"; $script:allNs += $xq
    $q = Run -L $xq start-server ';' set -g exit-empty off ';' new-session -d -s z ';' display-message -p 'tail #{session_name}'
    Check ($q.Rc -eq 0 -and $q.Out -eq 'tail z') "[$m] start-server ; set ; new-session ; display runs the whole queue" "rc=$($q.Rc) '$($q.Out)'"
    $o = Run -L $xq show-options -g exit-empty
    Check ($o.Out -eq 'exit-empty off') "[$m] the queued set ran in that server" "'$($o.Out)'"
    Run -L $xq kill-server | Out-Null

    Write-Host "`n=== 8-10: plain start-server, kill-server, withdraw ===" -ForegroundColor Yellow
    $xp = "esp$($m.Substring(0,1))$tag"; $script:allNs += $xp
    $p = Run -L $xp start-server
    Start-Sleep -Milliseconds 1500
    $d = Run -L $xp display-message -p '#{pid}'
    Check ($p.Rc -eq 0 -and $d.Rc -ne 0) "[$m] plain start-server leaves nothing to query (tmux exits)" "start rc=$($p.Rc) display rc=$($d.Rc) '$($d.Out)'"

    Run -L $xp start-server ';' set -g exit-empty off | Out-Null
    $d2 = Run -L $xp display-message -p '#{pid}'
    $on = Run -L $xp set -g exit-empty on
    $w = WaitFor { (Run -L $xp display-message -p '#{pid}').Rc -ne 0 } 4000
    Check ($d2.Rc -eq 0 -and $on.Rc -eq 0 -and $w) "[$m] set -g exit-empty on withdraws a held empty server, the set itself exits 0" "held rc=$($d2.Rc) '$($d2.Out)' set rc=$($on.Rc) '$($on.Out)'"

    Run -L $xp start-server ';' set -g exit-empty off | Out-Null
    $d3 = Run -L $xp display-message -p '#{pid}'
    $k = Run -L $xp kill-server
    $gone = WaitFor { -not (Alive $d3.Out) }
    Check ($d3.Rc -eq 0 -and $k.Rc -eq 0 -and $gone) "[$m] kill-server ends a held empty server" "held rc=$($d3.Rc) '$($d3.Out)' kill rc=$($k.Rc) gone=$gone"
}

try {
    if ($Mode -in 'default', 'both') { Test-Mode 'default' }
    if ($Mode -in 'shared', 'both') { Test-Mode 'shared' }
} finally {
    foreach ($x in $script:allNs) { & $Exe -L $x kill-server 2>&1 | Out-Null }
    Start-Sleep -Milliseconds 500
    Get-ChildItem $env:PSMUX_DATA_DIR -Recurse -Include *.pid, *.server -EA SilentlyContinue | ForEach-Object {
        $txt = Get-Content $_.FullName -Raw -EA SilentlyContinue
        $p = 0
        $m = [regex]::Match("$txt", '(?m)^(?:pid[=: ]*)?(\d+)')
        if ($m.Success -and [int]::TryParse($m.Groups[1].Value, [ref]$p) -and $p -gt 0) {
            $proc = Get-Process -Id $p -EA SilentlyContinue
            if ($proc -and $proc.Path -and ((Split-Path $proc.Path -Leaf) -in @('psmux.exe', 'tmux.exe', 'pmux.exe'))) {
                Write-Host "  [INFO] stopping leftover scratch server $p ($($_.Name))" -ForegroundColor DarkGray
                Stop-Process -Id $p -Force -EA SilentlyContinue
            }
        }
    }
    foreach ($k in $saved.Keys) { if ($null -ne $saved[$k]) { Set-Item "Env:\$k" $saved[$k] } else { Remove-Item "Env:\$k" -EA SilentlyContinue } }
    Start-Sleep -Milliseconds 300
    Remove-Item -Recurse -Force $root -EA SilentlyContinue
}

$defaultAfter = (& $Exe ls 2>&1 | Out-String).Trim()
Check ($defaultAfter -eq $defaultBefore) "the default namespace is unchanged" "before '$defaultBefore' after '$defaultAfter'"
Write-Host ("`nResults: {0} passed, {1} failed" -f $script:Passed, $script:Failed)
exit $script:Failed
