# Issue #798 step 2: the shared server.
#
# PSMUX_SERVER_MODE=shared (or `set -s server-mode shared` in the config) runs
# ONE server process per namespace that holds every session of the namespace.
# This suite proves, against the real binary:
#
#   * two and three sessions in one namespace live in exactly one server
#     process (counted by PID and command line under this suite's data dir),
#     with today's per session registry files, and window and pane ids unique
#     across the server;
#   * new-window, split-window, send-keys and capture-pane act on each session
#     independently; list-sessions and has-session see every session;
#   * a pane gets ITS session's PSMUX_TARGET_SESSION and start directory, never
#     another session's, and PSMUX_SERVER_MODE in a pane is what the launching
#     shell had (set, or unset when the config chose the mode);
#   * `set -g`, `setenv -g` reach every session (tmux: one global table per
#     server), including a session created later, while a session option stays
#     in its session;
#   * kill-session of one session leaves the others; the server exits with its
#     last session;
#   * a real visible client attaches to each session;
#   * two namespaces side by side each get their own single shared server;
#   * a command the shared server does not run yet is answered byte for byte in
#     the per session server's unknown command shape, with the same CLI exit
#     code;
#   * a shared request is never served by the per session warm standby.
#
# Every step runs under its own -L namespace in a PSMUX_DATA_DIR of its own,
# with an isolated config, and cleans up only with `-L <ns> kill-server`.
# PSMUX_TEST_EXE picks the binary (default: psmux on PATH).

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
$CFG_DEFAULT = $env:PSMUX_CONFIG_FILE

$ROOT = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_798s_" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force $ROOT | Out-Null
$script:Namespaces = @()
$script:Windows = @()

# The user's default namespace, read passively: its registry file names only.
function Default-Snapshot {
    $d = Join-Path $env:USERPROFILE ".psmux"
    (Get-ChildItem $d -Filter *.port -Name -EA SilentlyContinue | Where-Object { $_ -notmatch '__' } | Sort-Object) -join ','
}
$DEFAULT_BEFORE = Default-Snapshot

Write-Host "`n=== Issue #798 step 2: the shared server ===" -ForegroundColor Cyan
Write-Host "  Binary: $PSMUX"
Write-Host "  Root:   $ROOT"

function New-Ns($tag) {
    $ns = "s798" + $tag + [guid]::NewGuid().ToString('N').Substring(0, 6)
    $dir = Join-Path $ROOT $ns
    New-Item -ItemType Directory -Force $dir | Out-Null
    $script:Namespaces += , @($ns, $dir)
    return @{ Ns = $ns; Dir = $dir }
}

# Run the binary with a switch value. '<unset>' removes the variable. The
# variable is only ever set for the one command and removed right after.
function Run($ctx, $mode, [string[]]$a) {
    $env:PSMUX_DATA_DIR = $ctx.Dir
    if ($mode -eq '<unset>') { Remove-Item Env:PSMUX_SERVER_MODE -EA SilentlyContinue } else { $env:PSMUX_SERVER_MODE = $mode }
    $out = & $PSMUX -L $ctx.Ns @a 2>&1
    $code = $LASTEXITCODE
    Remove-Item Env:PSMUX_SERVER_MODE -EA SilentlyContinue
    return @{ Code = $code; Out = (($out | ForEach-Object { "$_" }) -join "`n").Trim() }
}
function S($ctx, [string[]]$a) { Run $ctx '<unset>' $a }

# Every psmux server process of a namespace started from this binary.
function Server-Procs($ns) {
    @(Get-CimInstance Win32_Process -Filter "Name='psmux.exe'" -EA SilentlyContinue |
        Where-Object { $_.ExecutablePath -eq $PSMUX -and $_.CommandLine -match ' server ' -and $_.CommandLine -match "-L $ns(\s|$)" })
}
function Shared-Procs($ns) { @(Server-Procs $ns | Where-Object { $_.CommandLine -match '--shared-server' }) }

function Pid-Of($ctx, $session) {
    $f = Join-Path $ctx.Dir "$($ctx.Ns)__$session.pid"
    if (-not (Test-Path $f)) { return $null }
    return [int](((Get-Content $f -Raw).Trim() -split ':')[0])
}

# Raw request on a session's own listener; returns the exact reply text.
function Tcp-Raw($ctx, $session, [string[]]$lines, $timeoutMs = 4000) {
    $port = [int](Get-Content (Join-Path $ctx.Dir "$($ctx.Ns)__$session.port")).Trim()
    $key = (Get-Content (Join-Path $ctx.Dir "$($ctx.Ns)__$session.key")).Trim()
    $t = New-Object Net.Sockets.TcpClient; $t.Connect('127.0.0.1', $port)
    $s = $t.GetStream(); $s.ReadTimeout = $timeoutMs
    $payload = "AUTH $key`n" + (($lines | ForEach-Object { "$_`n" }) -join '')
    $b = [Text.Encoding]::UTF8.GetBytes($payload); $s.Write($b, 0, $b.Length); $s.Flush()
    $ms = New-Object IO.MemoryStream; $buf = New-Object byte[] 4096
    try { while (($n = $s.Read($buf, 0, $buf.Length)) -gt 0) { $ms.Write($buf, 0, $n) } } catch {}
    $t.Close()
    return [Text.Encoding]::UTF8.GetString($ms.ToArray())
}

function Wait-Until([scriptblock]$cond, $ms = 5000) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt $ms) { if (& $cond) { return $true }; Start-Sleep -Milliseconds 100 }
    return (& $cond)
}

function Capture($ctx, $target) { (S $ctx @('capture-pane', '-p', '-t', $target)).Out }

try {
    Head "Part 0: the default path is untouched (owner ruling)"
    # Every commit of this work since the step 1 base touches src/ only inside
    # src/server/shared. Checked per commit, so it stays true after a merge.
    # The work is the commits whose subject says so (#798, or a "shared:"
    # prefix). A fix for the default path that also brings the shared server
    # along (an auth, format or command fix touching both) is not this work.
    $repo = Split-Path $PSScriptRoot -Parent
    $base = if ($env:PSMUX_798_BASE) { $env:PSMUX_798_BASE } else { '0145958f' }
    $git = Get-Command git -EA SilentlyContinue
    if ($git -and (git -C $repo rev-parse --verify --quiet "$base^{commit}" 2>$null)) {
        $commits = @(git -C $repo log --format='%H %s' "$base..HEAD" -- src/server/shared |
            Where-Object { $_ -match '^\S+ (shared[:(]|.*#798)' } | ForEach-Object { $_.Split(' ')[0] })
        # Reviewed exceptions, one file per commit, each inert on the default
        # path. 780c995a: apply_job_env reads a thread local that only the
        # shared server sets; a per session server never sets it, so its jobs
        # take JOB_ENV exactly as before (unit test
        # without_a_connection_identity_the_job_env_is_unchanged).
        # 21c6f5b6 (#1006): new-session asks queue_loop_start first, which
        # returns false on its first check (IN_SHARED_SERVER, set only by the
        # shared server's run) before touching anything, so a per session
        # server creates the session exactly as before.
        # f4e450dd: the rename-session arm takes its old in-memory rename only
        # when shared::in_shared_server_process() is true; a per session
        # server keeps 2a70181c's rename through its own server.
        # e97a275e (round 21): new-session -t and kill-session -g. The commands.rs
        # and connection.rs arms ask shared:: first, which returns at its first
        # check (IN_SHARED_SERVER) in a per session server; main.rs sends the
        # same kill-session line as before unless -g is given under the shared
        # switch (unit test the_cli_line_is_masters_without_g_and_under_the_default_mode),
        # and its list-keys positional keeps the first key name as before.
        # 4c83608d (round 21): source-file. config::parse_config_line calls
        # shared::note_config_line on each line it applies, which returns at
        # its first check (IN_SHARED_SERVER) in a per session server (unit
        # test outside_the_shared_server_a_parse_notes_nothing).
        # d4f36563 (round 22): rename-session. Only the body of the
        # in_shared_server_process() branch of the commands.rs rename arm
        # changes (the line goes to the listener, as the default branch
        # sends it); a per session server never enters that branch.
        # 86e1a2dc (round 23): the CLI join-pane. shared::cli_join_in_process
        # returns None unless a live shared marker and both sessions' pid
        # files name the same server, and with None main.rs takes the old
        # branch unchanged (unit test outside_a_shared_server_the_cli_join_is_left_alone).
        # 9c732cb9 (round 24): the CLI in a moved pane. main.rs passes its
        # pane session through shared::cli_pane_session, which returns it
        # unchanged unless TMUX_PANE is set, a live shared marker exists for
        # the namespace and the $TMUX pid is that marker's (unit test
        # outside_a_shared_server_the_pane_session_is_left_alone).
        # 0e8b2c7f (round 24): %unlinked-window-*. types.rs and control.rs
        # gain three ControlNotification variants and their wire lines; only
        # src/server/shared builds them (unit test
        # the_unlinked_lines_are_tmux_wire_lines).
        $allowed = @('780c995a src/commands.rs', '21c6f5b6 src/commands.rs', 'f4e450dd src/commands.rs', '295264a5 src/commands.rs',
            'e97a275e src/commands.rs', 'e97a275e src/server/connection.rs', 'e97a275e src/main.rs', '4c83608d src/config.rs',
            'd4f36563 src/commands.rs', '86e1a2dc src/main.rs', '9c732cb9 src/main.rs', '0e8b2c7f src/types.rs', '0e8b2c7f src/control.rs')
        $outside = @()
        foreach ($c in $commits) {
            $outside += @(git -C $repo diff-tree --no-commit-id --name-only -r $c -- src ':!src/server/shared' | ForEach-Object { "$($c.Substring(0, 8)) $_" } | Where-Object { $allowed -notcontains $_ })
        }
        Check ($commits.Count -gt 0) "found the shared server commits since $base ($($commits.Count))"
        Check ($outside.Count -eq 0) "none of them changes a file under src/ outside src/server/shared" ($outside -join ', ')
        $diff = @(git -C $repo diff --name-only $base -- src ':!src/server/shared')
        Write-Host "      src/ outside src/server/shared changed since ${base} (all commits): $(if ($diff.Count) { $diff -join ', ' } else { 'nothing' })"
    } else {
        Write-Host "      (skipped: no git or base $base not in this checkout)" -ForegroundColor DarkGray
    }

    Head "Part 1: three sessions, one server process"
    $ctx = New-Ns "a"
    $dirA = Join-Path $ROOT "dirA"; $dirB = Join-Path $ROOT "dir B"; $dirC = Join-Path $ROOT "dirC"
    foreach ($d in $dirA, $dirB, $dirC) { New-Item -ItemType Directory -Force $d | Out-Null }
    $r = Run $ctx 'shared' @('new-session', '-d', '-s', 'A', '-x', '120', '-y', '30', '-c', $dirA)
    Check ($r.Code -eq 0) "new-session A under shared exits 0" "($($r.Code)) $($r.Out)"
    Check (@(Shared-Procs $ctx.Ns).Count -eq 1) "one shared server after the first session" (@(Server-Procs $ctx.Ns).CommandLine -join ' | ')
    $r = Run $ctx 'shared' @('new-session', '-d', '-s', 'B', '-x', '120', '-y', '30', '-c', $dirB)
    Check ($r.Code -eq 0) "new-session B joins it" "($($r.Code)) $($r.Out)"
    $r = Run $ctx 'shared' @('new-session', '-d', '-s', 'C', '-x', '120', '-y', '30', '-c', $dirC)
    Check ($r.Code -eq 0) "new-session C joins it" "($($r.Code)) $($r.Out)"
    $procs = Server-Procs $ctx.Ns
    Check ($procs.Count -eq 1 -and $procs[0].CommandLine -match '--shared-server') "exactly ONE server process holds A, B and C" ($procs.CommandLine -join ' | ')
    $spid = if ($procs.Count -ge 1) { $procs[0].ProcessId } else { -1 }
    Check ((Pid-Of $ctx 'A') -eq $spid -and (Pid-Of $ctx 'B') -eq $spid -and (Pid-Of $ctx 'C') -eq $spid) "every session's .pid names that process ($spid)"
    $reg = (Get-ChildItem $ctx.Dir -File -Name | Where-Object { $_ -match '\.(port|key|pid|sid)$' } | Sort-Object) -join ','
    $expect = (@('A', 'B', 'C') | ForEach-Object { $s = $_; 'key', 'pid', 'port', 'sid' | ForEach-Object { "$($ctx.Ns)__$s.$_" } }) -join ','
    Check ($reg -eq $expect) "today's four registry files per session" $reg
    $ports = @('A', 'B', 'C') | ForEach-Object { (Get-Content (Join-Path $ctx.Dir "$($ctx.Ns)__$_.port")).Trim() }
    Check (@($ports | Select-Object -Unique).Count -eq 3) "each session has its own listener port" ($ports -join ',')
    Check (Test-Path (Join-Path $ctx.Dir "shared\L-$($ctx.Ns).server")) "the namespace marker is shared\L-<ns>.server"
    Check ((Run $ctx 'shared' @('new-session', '-d', '-s', 'B')).Out -match 'duplicate session: B') "a second B is a duplicate session"
    Check (@(Server-Procs $ctx.Ns).Count -eq 1) "still one process after the refused duplicate"

    Head "Part 2: list-sessions, has-session, ids unique across the server"
    $r = S $ctx @('ls', '-F', '#{session_name}')
    Check ($r.Code -eq 0 -and (($r.Out -split "`n" | Sort-Object) -join ',') -eq 'A,B,C') "ls lists A, B, C" $r.Out
    $r = S $ctx @('ls')
    Check ($r.Out -match '(?m)^A: 1 windows' -and $r.Out -match '(?m)^B: 1 windows' -and $r.Out -match '(?m)^C: 1 windows') "plain ls lines" $r.Out
    foreach ($s in 'A', 'B', 'C') { Check ((S $ctx @('has-session', '-t', $s)).Code -eq 0) "has-session -t $s exits 0" }
    Check ((S $ctx @('has-session', '-t', 'Z')).Code -eq 1) "has-session -t Z exits 1"
    $ids = @('A', 'B', 'C') | ForEach-Object { (S $ctx @('display-message', '-p', '-t', $_, '#{session_name} #{window_id} #{pane_id}')).Out }
    Write-Host "      $($ids -join ' | ')"
    $panes = $ids | ForEach-Object { ($_ -split ' ')[2] }; $wins = $ids | ForEach-Object { ($_ -split ' ')[1] }
    Check (@($panes | Select-Object -Unique).Count -eq 3 -and @($wins | Select-Object -Unique).Count -eq 3) "window and pane ids are unique across the server" ($ids -join ' | ')
    Check ((S $ctx @('show', '-sv', 'server-mode')).Out -eq 'shared') "show -sv server-mode answers shared"

    Head "Part 3: windows, panes, keys and captures per session"
    foreach ($s in 'A', 'B', 'C') {
        Check ((S $ctx @('new-window', '-t', $s)).Code -eq 0) "new-window -t $s"
        Check ((S $ctx @('split-window', '-t', $s)).Code -eq 0) "split-window -t $s"
    }
    foreach ($s in 'A', 'B', 'C') {
        $w = (S $ctx @('list-windows', '-t', $s, '-F', '#{window_index}:#{window_panes}')).Out -replace "`n", ' '
        Check ($w -eq '0:1 1:2') "$s has its own two windows, the second split" $w
    }
    $all = @('A', 'B', 'C') | ForEach-Object { (S $ctx @('list-panes', '-s', '-t', $_, '-F', '#{pane_id}')).Out -split "`n" } | Where-Object { $_ }
    Check ($all.Count -eq 9 -and @($all | Select-Object -Unique).Count -eq 9) "nine panes, nine distinct %ids" ($all -join ',')
    # A window made without -c and without a client directory (raw TCP, as
    # a script or plugin sends it) starts in the SESSION's directory, as a per
    # session server's does: each request runs with its own session's cwd.
    foreach ($s in 'B', 'A', 'C') { $null = Tcp-Raw $ctx $s @('new-window -d') }
    $probe = '$p=(Get-Location).Path; "CWD=$p"; "TS=$env:PSMUX_TARGET_SESSION"; "MODE=[$env:PSMUX_SERVER_MODE]"; "MARK-'
    foreach ($s in 'A', 'B', 'C') {
        foreach ($w in '1', '2') { S $ctx @('send-keys', '-t', "${s}:$w", ($probe + $s + '"'), 'Enter') | Out-Null }
    }
    foreach ($s in 'A', 'B', 'C') {
        $dir = @{ A = $dirA; B = $dirB; C = $dirC }[$s]
        $ok = Wait-Until { (Capture $ctx "${s}:1") -match "(?m)^MARK-$s" } 15000
        $cap = Capture $ctx "${s}:1"
        Check $ok "send-keys reached ${s}:1 and capture-pane shows it"
        $others = @('A', 'B', 'C') | Where-Object { $_ -ne $s } | ForEach-Object { "(?m)^MARK-$_" }
        Check (-not ($others | Where-Object { $cap -match $_ })) "${s}:1 shows none of the other sessions' output"
        Check ($cap -match "(?m)^TS=$($ctx.Ns)__$s\s*$") "a pane of $s gets ITS PSMUX_TARGET_SESSION" (($cap -split "`n" | Select-String '^TS=') -join ' ')
        Check ($cap -match '(?m)^MODE=\[shared\]') "PSMUX_SERVER_MODE in a pane is the launching shell's value (shared)"
        $null = Wait-Until { (Capture $ctx "${s}:2") -match "(?m)^MARK-$s" } 15000
        $cap2 = Capture $ctx "${s}:2"
        Check ($cap2 -match ("(?m)^CWD=" + [regex]::Escape($dir) + "\s*$")) "a window made over TCP without -c starts in $s's own directory" (($cap2 -split "`n" | Select-String '^CWD=') -join ' ')
    }

    Head "Part 4: server wide and session scoped options"
    Check ((S $ctx @('set', '-g', '-t', 'A', '@g1', 'fromA')).Code -eq 0) "set -g -t A @g1 fromA"
    $vals = @('A', 'B', 'C') | ForEach-Object { (S $ctx @('show', '-gv', '-t', $_, '@g1')).Out }
    Check (($vals -join ',') -eq 'fromA,fromA,fromA') "set -g reaches every session (tmux global table)" ($vals -join ',')
    S $ctx @('set', '-g', 'status-left', 'GLOBAL-LEFT') | Out-Null
    $vals = @('A', 'B', 'C') | ForEach-Object { (S $ctx @('show', '-gv', '-t', $_, 'status-left')).Out }
    Check (($vals -join ',') -eq 'GLOBAL-LEFT,GLOBAL-LEFT,GLOBAL-LEFT') "set -g status-left is server wide" ($vals -join ',')
    S $ctx @('set', '-t', 'B', '@s1', 'onlyB') | Out-Null
    Check ((S $ctx @('show', '-v', '-t', 'B', '@s1')).Out -eq 'onlyB') "a session option is set on B"
    Check ((S $ctx @('show', '-v', '-t', 'A', '@s1')).Out -ne 'onlyB') "and stays out of A"
    S $ctx @('setenv', '-g', 'S798_GLOBAL', 'genv') | Out-Null
    $vals = @('A', 'C') | ForEach-Object { (S $ctx @('showenv', '-g', '-t', $_, 'S798_GLOBAL')).Out }
    Check (($vals -join ',') -eq 'S798_GLOBAL=genv,S798_GLOBAL=genv') "setenv -g reaches every session" ($vals -join ',')
    $r = Run $ctx 'shared' @('new-session', '-d', '-s', 'D', '-x', '120', '-y', '30')
    Check ($r.Code -eq 0 -and (S $ctx @('show', '-gv', '-t', 'D', '@g1')).Out -eq 'fromA') "a session created later sees the earlier set -g"
    Check (@(Server-Procs $ctx.Ns).Count -eq 1) "D joined the same process"

    Head "Part 5: unknown and unsupported commands, per session shape"
    $pctx = New-Ns "p"
    $r = Run $pctx '<unset>' @('new-session', '-d', '-s', 'P', '-x', '100', '-y', '30')
    Check ($r.Code -eq 0) "a per session server for comparison"
    $perLine = Tcp-Raw $pctx 'P' @('bogus ; list-windows')
    $shLine = Tcp-Raw $ctx 'A' @('bogus ; list-windows')
    Write-Host "      per-session: $(($perLine -replace "`n", '\n'))   shared: $(($shLine -replace "`n", '\n'))"
    Check ($perLine -ceq "OK`nERROR: unknown command: bogus`n") "per session reply to an unknown command in a list" ($perLine -replace "`n", '\n')
    Check ($shLine -ceq $perLine) "shared reply is byte for byte the same" ($shLine -replace "`n", '\n')
    # rotate-window runs in shared mode since 3b2d300e, break-pane since #798
    # round 22, a join-pane from session B since round 23 (stage 2);
    # lock-server still does not (link-window within a session runs since r27).
    $sh2 = Tcp-Raw $ctx 'A' @('lock-server')
    Check ($sh2 -ceq "OK`nERROR: unknown command: lock-server`n") "a command step 2 does not run gets the same shape" ($sh2 -replace "`n", '\n')
    $sh3 = Tcp-Raw $ctx 'A' @('TARGET A:0', 'lock-server')
    Check ($sh3 -ceq "OK`nERROR: unknown command: lock-server`n") "also behind a TARGET line" ($sh3 -replace "`n", '\n')
    $rp = Run $pctx '<unset>' @('bogus'); $rs = S $ctx @('bogus')
    Check ($rp.Code -eq $rs.Code -and $rp.Out -eq $rs.Out) "CLI: an unknown command exits the same in both modes ($($rp.Code))" "$($rp.Out) / $($rs.Out)"
    $rp = Run $pctx '<unset>' @('display-message', '-p', '-t', 'P', 'x', ';', 'bogus'); $rs = S $ctx @('display-message', '-p', '-t', 'A', 'x', ';', 'bogus')
    Check ($rp.Code -eq $rs.Code) "CLI: a list naming an unknown command exits the same in both modes ($($rp.Code) / $($rs.Code))" "$($rp.Out) / $($rs.Out)"
    Check ((Capture $ctx 'A:0') -ne $null) "the server still answers after the refusals"

    Head "Part 5b: save-buffer and show-buffer answer as a per session server does (#896)"
    # The CLI's save-buffer sends show-buffer and writes the reply into the
    # file, so a refused show-buffer used to land in the user's file at exit 0.
    # P (per session) and D (shared) are compared byte for byte.
    $keepHex = [BitConverter]::ToString([Text.Encoding]::ASCII.GetBytes('KEEP'))
    function Save-Buffer($c, $session, $tag, [string[]]$flags) {
        $f = Join-Path $c.Dir "save-$tag.txt"
        [IO.File]::WriteAllText($f, 'KEEP')
        $r = S $c (@('save-buffer', '-t', $session) + $flags + @($f))
        return @{ Code = $r.Code; Out = $r.Out; Hex = [BitConverter]::ToString([IO.File]::ReadAllBytes($f)) }
    }
    $cases = @(@{ Tag = 'plain'; Flags = @() }, @{ Tag = 'nosuch'; Flags = @('-b', 'nosuch') }, @{ Tag = 'append'; Flags = @('-a') })
    foreach ($k in $cases) {
        $p = Save-Buffer $pctx 'P' "empty-$($k.Tag)" $k.Flags
        $s = Save-Buffer $ctx 'D' "empty-$($k.Tag)" $k.Flags
        Check ($p.Code -eq $s.Code -and $p.Hex -ceq $s.Hex -and $p.Out -ceq $s.Out) "no buffer, save-buffer $($k.Tag): the same exit, file bytes and output ($($p.Code))" "per-session [$($p.Code) $($p.Hex) $($p.Out)] shared [$($s.Code) $($s.Hex) $($s.Out)]"
    }
    $s = Save-Buffer $ctx 'D' 'empty-nosuch-again' @('-b', 'nosuch')
    Check ($s.Code -eq 1 -and $s.Hex -ceq $keepHex -and $s.Out -match 'no buffer nosuch') "shared: a missing -b name keeps the file and exits 1" "[$($s.Code) $($s.Hex) $($s.Out)]"
    foreach ($pair in @(@($pctx, 'P'), @($ctx, 'D'))) {
        $c = $pair[0]; $sess = $pair[1]
        S $c @('send-keys', '-t', "${sess}:0", "Write-Output BUF896-$sess", 'Enter') | Out-Null
        Check (Wait-Until { (Capture $c "${sess}:0") -match "(?m)^BUF896-$sess" } 10000) "$sess shows its marker"
        Check ((S $c @('capture-pane', '-t', "${sess}:0")).Code -eq 0) "capture-pane -t $sess fills a buffer"
        $plain = Save-Buffer $c $sess 'full-plain' @()
        $text = [Text.Encoding]::UTF8.GetString([IO.File]::ReadAllBytes((Join-Path $c.Dir 'save-full-plain.txt')))
        Check ($plain.Code -eq 0 -and $text -match "(?m)^BUF896-$sess") "$sess save-buffer writes the buffer (exit $($plain.Code))" $text
        $named = Save-Buffer $c $sess 'full-named' @('-b', 'buffer0')
        Check ($named.Code -eq 0 -and $named.Hex -ceq $plain.Hex) "$sess save-buffer -b buffer0 writes the same bytes" "[$($named.Code)]"
        $append = Save-Buffer $c $sess 'full-append' @('-a')
        Check ($append.Code -eq 0 -and $append.Hex -ceq "$keepHex-$($plain.Hex)") "$sess save-buffer -a appends the buffer to KEEP" "[$($append.Code)]"
        $missing = Save-Buffer $c $sess 'full-nosuch' @('-b', 'nosuch')
        Check ($missing.Code -eq 1 -and $missing.Hex -ceq $keepHex) "$sess save-buffer -b nosuch still keeps the file and exits 1" "[$($missing.Code) $($missing.Hex)]"
        $shown = S $c @('show-buffer', '-t', $sess)
        Check ($shown.Code -eq 0 -and $shown.Out -match "(?m)^BUF896-$sess" -and $shown.Out -notmatch 'unknown command') "$sess show-buffer prints the buffer" "[$($shown.Code)] $($shown.Out)"
    }
    # Since #925 the shared server keeps one set of buffers, as tmux does
    # (paste.c), so C saves the buffer D's capture-pane made ($plain is D's,
    # the loop's last pass).
    $other = Save-Buffer $ctx 'C' 'other-session' @()
    Check ($other.Code -eq 0 -and $other.Hex -ceq $plain.Hex) "shared: C sees D's buffer, one set of buffers for the server (#925)" "[$($other.Code) $($other.Hex)]"

    Head "Part 6: a real attached client on each session"
    foreach ($s in 'A', 'C') {
        $env:PSMUX_DATA_DIR = $ctx.Dir
        $p = Start-Process -FilePath $PSMUX -ArgumentList @('-L', $ctx.Ns, 'attach-session', '-t', $s) -PassThru
        $script:Windows += $p
        $ok = Wait-Until { (S $ctx @('display-message', '-p', '-t', $s, '#{session_attached}')).Out -eq '1' } 10000
        Check $ok "a visible client attached to $s (pid $($p.Id))"
        $other = if ($s -eq 'A') { 'C' } else { 'A' }
        Check ((S $ctx @('display-message', '-p', '-t', $other, '#{session_attached}')).Out -eq '0') "and not to $other"
        S $ctx @('send-keys', '-t', "${s}:0", "Write-Output ATTACHED-$s", 'Enter') | Out-Null
        Check (Wait-Until { (Capture $ctx "${s}:0") -match "ATTACHED-$s" } 10000) "keys still reach $s while attached"
        Stop-Process -Id $p.Id -Force -EA SilentlyContinue
        $p.WaitForExit(5000) | Out-Null
        Check (Wait-Until { (S $ctx @('display-message', '-p', '-t', $s, '#{session_attached}')).Out -eq '0' } 10000) "closing the client detaches it from $s"
    }

    # Protocol level: two persistent clients, one per session, as the attached
    # client speaks it. A frame of A's screen must reach A's client by push,
    # and never C's client (a per session server pushes to every client of its
    # process, which here would cross sessions).
    function Open-Persistent($session) {
        $port = [int](Get-Content (Join-Path $ctx.Dir "$($ctx.Ns)__$session.port")).Trim()
        $key = (Get-Content (Join-Path $ctx.Dir "$($ctx.Ns)__$session.key")).Trim()
        $t = New-Object Net.Sockets.TcpClient; $t.Connect('127.0.0.1', $port)
        $st = $t.GetStream(); $w = New-Object IO.StreamWriter($st); $w.NewLine = "`n"
        $w.WriteLine("AUTH $key"); $w.WriteLine("PERSISTENT"); $w.WriteLine("client-size 120 30"); $w.WriteLine("client-attach"); $w.WriteLine("dump-state"); $w.Flush()
        return @{ T = $t; W = $w; R = (New-Object IO.StreamReader($st)); S = $st; Lines = (New-Object Collections.Generic.List[string]) }
    }
    function Pump($c, $ms) {
        $c.S.ReadTimeout = 200
        $sw = [Diagnostics.Stopwatch]::StartNew()
        while ($sw.ElapsedMilliseconds -lt $ms) { try { $l = $c.R.ReadLine(); if ($null -eq $l) { break }; $c.Lines.Add($l) } catch { } }
    }
    $ca = Open-Persistent 'A'; $cc = Open-Persistent 'C'
    Pump $ca 1500; Pump $cc 300
    Check (@($ca.Lines | Where-Object { $_ -like '{*' }).Count -ge 1) "a persistent client of A gets its first frame" "($($ca.Lines.Count) lines)"
    $ca.Lines.Clear(); $cc.Lines.Clear()
    S $ctx @('send-keys', '-t', 'A', 'Write-Output PUSHEDONLYTOA', 'Enter') | Out-Null
    Pump $ca 3000; Pump $cc 1500
    $aGot = @($ca.Lines | Where-Object { $_ -like '{*' -and $_ -match 'PUSHEDONLYTOA' }).Count
    $cGot = @($cc.Lines | Where-Object { $_ -match 'PUSHEDONLYTOA' }).Count
    Check ($aGot -ge 1) "A's client receives the pushed frame with A's output (no dump-state asked)" "($aGot of $($ca.Lines.Count) lines)"
    Check ($cGot -eq 0) "C's client never receives A's frames" "($cGot)"
    # switch-client between two sessions of the same shared server: the
    # attached client is told to move (the SWITCH directive it follows today
    # between per session servers), and the destination is never asked over
    # TCP by the loop that serves it.
    $ca.Lines.Clear()
    $ca.W.WriteLine("switch-client -t C"); $ca.W.Flush()
    Pump $ca 2000
    Check (@($ca.Lines | Where-Object { $_ -eq "SWITCH $($ctx.Ns)__C" }).Count -eq 1) "switch-client -t C sends A's client to C" (($ca.Lines | Where-Object { $_ -notlike '{*' }) -join ' | ')
    $ca.Lines.Clear()
    $ca.W.WriteLine("switch-client -n"); $ca.W.Flush()
    Pump $ca 2000
    Check (@($ca.Lines | Where-Object { $_ -like "SWITCH $($ctx.Ns)__*" }).Count -eq 1) "switch-client -n moves it to the next session" (($ca.Lines | Where-Object { $_ -notlike '{*' }) -join ' | ')
    Check ((S $ctx @('display-message', '-p', '-t', 'C', '#{session_name}')).Out -eq 'C') "the server answers at once afterwards (no wait on itself)"
    foreach ($c in $ca, $cc) { try { $c.W.WriteLine("client-detach"); $c.W.Flush() } catch {}; $c.T.Close() }

    Head "Part 7: kill-session leaves the others; the last one ends the server"
    $r = S $ctx @('kill-session', '-t', 'B')
    Check ($r.Code -eq 0) "kill-session -t B exits 0" $r.Out
    $r = S $ctx @('ls', '-F', '#{session_name}')
    Check ((($r.Out -split "`n" | Sort-Object) -join ',') -eq 'A,C,D') "A, C and D remain" $r.Out
    Check (-not (Test-Path (Join-Path $ctx.Dir "$($ctx.Ns)__B.port"))) "B's registry files are gone"
    Check (@(Server-Procs $ctx.Ns).Count -eq 1 -and (Server-Procs $ctx.Ns)[0].ProcessId -eq $spid) "the same one process still runs"
    S $ctx @('send-keys', '-t', 'C:0', 'Write-Output AFTER-KILL', 'Enter') | Out-Null
    Check (Wait-Until { (Capture $ctx 'C:0') -match '(?m)^AFTER-KILL' } 10000) "C still works after B was killed"
    foreach ($s in 'A', 'C') { S $ctx @('kill-session', '-t', $s) | Out-Null }
    Check (@(Server-Procs $ctx.Ns).Count -eq 1) "D alone keeps the server up"
    S $ctx @('kill-session', '-t', 'D') | Out-Null
    Check (Wait-Until { @(Server-Procs $ctx.Ns).Count -eq 0 } 5000) "the server exits with its last session"
    Check (-not (Test-Path (Join-Path $ctx.Dir "shared\L-$($ctx.Ns).server"))) "and removes its namespace marker"
    Check (@(Get-ChildItem $ctx.Dir -Filter *.port -Name).Count -eq 0) "no .port file is left"
    $r = S $ctx @('ls'); Check ($r.Code -eq 1 -and $r.Out -match 'no server running') "ls: no server running" $r.Out

    Head "Part 8: two namespaces side by side, one through the config"
    $c1 = New-Ns "x"; $c2 = New-Ns "y"
    foreach ($s in 'X1', 'X2') { Run $c1 'shared' @('new-session', '-d', '-s', $s) | Out-Null }
    $cfgShared = Join-Path $ROOT "shared.conf"
    Set-Content $cfgShared "set -g default-shell $POWERSHELL`nset -s server-mode shared" -Encoding ASCII
    $env:PSMUX_CONFIG_FILE = $cfgShared
    foreach ($s in 'Y1', 'Y2', 'Y3') { $r = Run $c2 '<unset>' @('new-session', '-d', '-s', $s); Check ($r.Code -eq 0) "config shared: new-session $s" $r.Out }
    $p1 = Server-Procs $c1.Ns; $p2 = Server-Procs $c2.Ns
    Check ($p1.Count -eq 1 -and $p2.Count -eq 1 -and $p1[0].ProcessId -ne $p2[0].ProcessId) "each namespace has its own single shared server" "($($p1.Count), $($p2.Count))"
    Check ((((Run $c1 '<unset>' @('ls', '-F', '#{session_name}')).Out -split "`n" | Sort-Object) -join ',') -eq 'X1,X2') "namespace 1 lists only X1, X2"
    Check ((((Run $c2 '<unset>' @('ls', '-F', '#{session_name}')).Out -split "`n" | Sort-Object) -join ',') -eq 'Y1,Y2,Y3') "namespace 2 lists only Y1, Y2, Y3"
    S $c2 @('send-keys', '-t', 'Y2', 'Write-Output ("MODE=[" + $env:PSMUX_SERVER_MODE + "]")', 'Enter') | Out-Null
    Check (Wait-Until { (Capture $c2 'Y2') -match 'MODE=\[\]' } 15000) "a mode chosen by the config is not planted in the panes' environment" ((Capture $c2 'Y2') -split "`n" | Select-String 'MODE=')
    $env:PSMUX_CONFIG_FILE = $CFG_DEFAULT
    $r = Run $c2 '<unset>' @('kill-server')
    Check ($r.Code -eq 0 -and (Wait-Until { @(Server-Procs $c2.Ns).Count -eq 0 } 5000)) "kill-server ends namespace 2's shared server" $r.Out
    Check (@(Server-Procs $c1.Ns).Count -eq 1) "and namespace 1's keeps running"

    Head "Part 9: the per session warm standby never serves a shared request"
    $w = New-Ns "w"
    $r = Run $w '<unset>' @('new-session', '-d', '-s', 'PS')
    Check ($r.Code -eq 0) "a per session session in a namespace"
    $warm = $null
    Wait-Until { $script:warm = @(Server-Procs $w.Ns | Where-Object { $_.CommandLine -match ' -s __warm__' }); $script:warm.Count -eq 1 } 8000 | Out-Null
    $warmPid = if ($script:warm.Count -ge 1) { $script:warm[0].ProcessId } else { $null }
    Check ($null -ne $warmPid) "its warm standby is up (pid $warmPid)"
    $r = Run $w 'shared' @('new-session', '-d', '-s', 'SH')
    Check ($r.Code -eq 0) "a shared new-session in the same namespace" $r.Out
    Start-Sleep -Milliseconds 500
    $after = @(Server-Procs $w.Ns | Where-Object { $_.CommandLine -match ' -s __warm__' })
    Check ($after.Count -eq 1 -and $after[0].ProcessId -eq $warmPid) "the standby is the same process, unclaimed" (($after | ForEach-Object { "$($_.ProcessId) $($_.CommandLine)" }) -join ' | ')
    Check ((Pid-Of $w 'SH') -eq (Shared-Procs $w.Ns)[0].ProcessId) "SH lives in the shared server, not in the standby"
    Check ((((Run $w '<unset>' @('ls', '-F', '#{session_name}')).Out -split "`n" | Sort-Object) -join ',') -eq 'PS,SH') "ls sees both kinds in a mixed namespace"

    Head "Part 10: master's fixes since 0145958f, in shared mode"
    $k = New-Ns "k"
    foreach ($s in 'H', 'J') { Run $k 'shared' @('new-session', '-d', '-s', $s, '-x', '120', '-y', '30') | Out-Null }
    Check (@(Server-Procs $k.Ns).Count -eq 1) "H and J in one shared server"

    # cc32087b: a set-option run from a hook applies once.
    S $k @('set-hook', '-t', 'H', 'after-new-window', 'set -ga @hk a') | Out-Null
    S $k @('new-window', '-t', 'H') | Out-Null
    $null = Wait-Until { (S $k @('show', '-gv', '-t', 'H', '@hk')).Out -ne '' } 5000
    Start-Sleep -Milliseconds 300
    $v = (S $k @('show', '-gv', '-t', 'H', '@hk')).Out
    Check ($v -eq 'a') "set -ga from an after-new-window hook appends once (cc32087b)" "[$v]"

    # 8c3708bb: select-window -T on the current window selects the last one.
    $cur = { (S $k @('display-message', '-p', '-t', 'H', '#{window_index}')).Out }
    $before = & $cur
    S $k @('select-window', '-T', '-t', 'H:1') | Out-Null
    $after1 = & $cur
    Check ($before -eq '1' -and $after1 -eq '0') "select-window -T on the current window goes to the last window (8c3708bb)" "($before -> $after1)"
    S $k @('select-window', '-T', '-t', 'H:1') | Out-Null
    Check ((& $cur) -eq '1') "select-window -T on another window selects it"
    $r = S $k @('select-window', '-T', '-t', 'J:0')
    Check ($r.Out -match 'no last window') "select-window -T with no last window is tmux's error" "($($r.Code)) $($r.Out)"

    # 7cd8dc4e: set -w pane-base-index renumbers that window only.
    S $k @('split-window', '-t', 'H:0') | Out-Null
    S $k @('split-window', '-t', 'H:1') | Out-Null
    S $k @('set', '-w', '-t', 'H:1', 'pane-base-index', '1') | Out-Null
    $p1 = ((S $k @('list-panes', '-t', 'H:1', '-F', '#{pane_index}')).Out -split "`n") -join ' '
    $p0 = ((S $k @('list-panes', '-t', 'H:0', '-F', '#{pane_index}')).Out -split "`n") -join ' '
    Check ($p1 -eq '1 2' -and $p0 -eq '0 1') "set -w pane-base-index renumbers that window only (7cd8dc4e)" "H:1=[$p1] H:0=[$p0]"
    Check ((S $k @('select-pane', '-t', 'H:0.0')).Code -eq 0) "and H:0.0 still names a pane"

    # 063ca702: a pane's OSC 52 write reaches its session's attached client.
    function Open-Client($c, $session) {
        $port = [int](Get-Content (Join-Path $c.Dir "$($c.Ns)__$session.port")).Trim()
        $key = (Get-Content (Join-Path $c.Dir "$($c.Ns)__$session.key")).Trim()
        $t = New-Object Net.Sockets.TcpClient; $t.Connect('127.0.0.1', $port)
        $st = $t.GetStream(); $wr = New-Object IO.StreamWriter($st); $wr.NewLine = "`n"
        $wr.WriteLine("AUTH $key"); $wr.WriteLine("PERSISTENT"); $wr.WriteLine("client-size 120 30"); $wr.WriteLine("client-attach"); $wr.WriteLine("dump-state"); $wr.Flush()
        return @{ T = $t; W = $wr; R = (New-Object IO.StreamReader($st)); S = $st; Lines = (New-Object Collections.Generic.List[string]) }
    }
    function Pump-Client($c, $ms) {
        $c.S.ReadTimeout = 200
        $sw = [Diagnostics.Stopwatch]::StartNew()
        while ($sw.ElapsedMilliseconds -lt $ms) { try { $l = $c.R.ReadLine(); if ($null -eq $l) { break }; $c.Lines.Add($l) } catch { } }
    }
    S $k @('set', '-g', 'set-clipboard', 'on') | Out-Null
    $ch = Open-Client $k 'H'; $cj = Open-Client $k 'J'
    Pump-Client $ch 1500; Pump-Client $cj 300
    $ch.Lines.Clear(); $cj.Lines.Clear()
    $b64 = [Convert]::ToBase64String([Text.Encoding]::UTF8.GetBytes('OSCSHARED798'))
    S $k @('send-keys', '-t', 'H', ("[Console]::Write([char]27 + ']52;c;' + '" + $b64 + "' + [char]7)"), 'Enter') | Out-Null
    Pump-Client $ch 4000; Pump-Client $cj 1000
    $hasClip = @($ch.Lines | Where-Object { $_ -match ('"clipboard_osc52":"' + [regex]::Escape($b64) + '"') }).Count
    $jClip = @($cj.Lines | Where-Object { $_ -match 'clipboard_osc52' }).Count
    Check ($hasClip -ge 1) "an OSC 52 write in H reaches H's attached client as clipboard_osc52 (063ca702)" "($hasClip of $($ch.Lines.Count) lines)"
    Check ($jClip -eq 0) "and never J's client" "($jClip)"
    foreach ($c in $ch, $cj) { try { $c.W.WriteLine("client-detach"); $c.W.Flush() } catch {}; $c.T.Close() }

    # e3a0498c: C-Space reaches a pane in extended key mode 2 as CSI 27;5;32~.
    # Windows 10 (a build before 22000, the inbox conhost): that host holds a
    # request written on its own, so the recorder writes text after it, and it
    # drops the extended forms, so psmux writes the legacy bytes there (#1116).
    # It hands a VT reader no NUL either, so C-a stands in for C-Space.
    $win10 = [Environment]::OSVersion.Version.Build -lt 22000 -and -not $env:PSMUX_CONPTY_DIR
    $csc = "C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe"
    if (-not (Test-Path $csc)) { $csc = Join-Path ([Runtime.InteropServices.RuntimeEnvironment]::GetRuntimeDirectory()) "csc.exe" }
    $REC = Join-Path $ROOT "rec860.exe"
    & $csc /nologo /platform:x64 /out:$REC "$PSScriptRoot\rec860.cs" 2>&1 | Out-Null
    if (Test-Path $REC) {
        S $k @('set', '-g', 'extended-keys', 'on') | Out-Null
        $log = Join-Path $ROOT "rec798.txt"
        S $k @('new-window', '-t', 'J', '--', $REC, 'vt', $log, $(if ($win10) { '\e[>4;2mready' } else { '\e[>4;2m' })) | Out-Null
        $null = Wait-Until { (Get-Content $log -EA SilentlyContinue) -match 'READY' } 10000
        Start-Sleep -Milliseconds 700
        Check ((S $k @('display-message', '-p', '-t', 'J', '#{pane_key_mode}')).Out -eq 'Ext 2') "the recorder pane is in extended key mode 2"
        foreach ($key in '|', $(if ($win10) { 'C-a' } else { 'C-Space' }), '|') { S $k @('send-keys', '-t', 'J', $key) | Out-Null; Start-Sleep -Milliseconds 150 }
        Start-Sleep -Milliseconds 800
        $bytes = @()
        foreach ($l in (Get-Content $log -EA SilentlyContinue)) {
            if ($l -match '^BYTES .*hex=\[ ([0-9A-Fa-f ]+) \]') { $bytes += ($Matches[1].Trim() -split '\s+') }
        }
        $stream = ($bytes -join ' ').ToUpper()
        if ($win10) {
            Check ($stream -match [regex]::Escape('7C 01 7C')) "send-keys C-a reaches it as the legacy 01 on this host (#1116)" "[$stream]"
        } else {
            $want = '7C 1B 5B 32 37 3B 35 3B 33 32 7E 7C'
            Check ($stream -match [regex]::Escape($want)) "send-keys C-Space reaches it as CSI 27;5;32~ (e3a0498c)" "[$stream]"
        }
    } else {
        Fail "could not build tests\rec860.cs for the extended keys check"
    }
    $r = Run $k '<unset>' @('kill-server')
    Check ($r.Code -eq 0 -and (Wait-Until { @(Server-Procs $k.Ns).Count -eq 0 } 5000)) "kill-server ends that shared server"

    Head "Part 11: job-environ answers with the session's own identity (#895)"
    $j = New-Ns "j"
    foreach ($s in 'A', 'B') { Run $j 'shared' @('new-session', '-d', '-s', $s, '-x', '120', '-y', '30') | Out-Null }
    Check (@(Shared-Procs $j.Ns).Count -eq 1) "A and B in one shared server"
    $jPort = @{}
    foreach ($s in 'A', 'B') { $jPort[$s] = (Get-Content (Join-Path $j.Dir "$($j.Ns)__$s.port")).Trim() }

    function Job-Environ($c, $session) {
        $port = [int](Get-Content (Join-Path $c.Dir "$($c.Ns)__$session.port")).Trim()
        $key = (Get-Content (Join-Path $c.Dir "$($c.Ns)__$session.key")).Trim()
        $t = New-Object Net.Sockets.TcpClient; $t.Connect('127.0.0.1', $port)
        $st = $t.GetStream(); $st.ReadTimeout = 4000
        $b = [Text.Encoding]::UTF8.GetBytes("AUTH $key`njob-environ`n"); $st.Write($b, 0, $b.Length); $st.Flush()
        $ms = New-Object IO.MemoryStream; $buf = New-Object byte[] 4096
        $eof = $false; $err = ''
        try { while (($n = $st.Read($buf, 0, $buf.Length)) -gt 0) { $ms.Write($buf, 0, $n) }; $eof = $true } catch { $err = $_.Exception.Message }
        $t.Close()
        return @{ Text = [Text.Encoding]::UTF8.GetString($ms.ToArray()); Eof = $eof; Err = $err }
    }
    function Env-Entries($b64) {
        try { $bytes = [Convert]::FromBase64String($b64) } catch { return @() }
        @([Text.Encoding]::Unicode.GetString($bytes) -split "`0" | Where-Object { $_ })
    }
    function Env-Values($entries, $name) {
        @($entries | Where-Object { $_ -match ('^(?i)' + [regex]::Escape($name) + '=') } | ForEach-Object { $_.Substring($name.Length + 1) })
    }

    foreach ($pair in @(('B', 'A'), ('A', 'B'))) {
        $s = $pair[0]; $other = $pair[1]
        S $j @('display-message', '-p', '-t', $other, 'x') | Out-Null
        $reply = Job-Environ $j $s
        Check $reply.Eof "raw job-environ to $s ends at EOF, not a read timeout" $reply.Err
        $lines = $reply.Text -split "`n"
        Check ($lines.Count -eq 3 -and $lines[0] -ceq 'OK' -and $lines[1] -match '^[A-Za-z0-9+/]+=*$' -and $lines[2] -eq '') "the reply to $s is OK and one base64 line" (($reply.Text -replace "`n", '\n') -replace '^(.{120}).*$', '$1...')
        $entries = @(Env-Entries $lines[1])
        $tmux = @(Env-Values $entries 'TMUX')
        $target = @(Env-Values $entries 'PSMUX_TARGET_SESSION')
        $excl = @(Env-Values $entries 'MSYS2_ENV_CONV_EXCL')
        Check ($tmux.Count -eq 1 -and $tmux[0] -match (',' + $jPort[$s] + ',0$')) "its TMUX is there once and names $s's port $($jPort[$s])" ($tmux -join ' | ')
        Check ($target.Count -eq 1 -and $target[0] -ceq "$($j.Ns)__$s") "its PSMUX_TARGET_SESSION is there once and names $s" ($target -join ' | ')
        Check ($excl.Count -eq 1 -and $excl[0] -ceq 'TMUX') "its MSYS2_ENV_CONV_EXCL is there once" ($excl -join ' | ')
        Check ($entries.Count -gt 0 -and @(Env-Values $entries 'PSMUX_SOCKET_PATH').Count -eq 0) "it has no PSMUX_SOCKET_PATH" "($($entries.Count) entries)"
    }

    $jobOut = Join-Path $ROOT "job895.txt"; $condOut = Join-Path $ROOT "cond895.txt"
    $jobCmd = Join-Path $ROOT "job895.cmd"; $condCmd = Join-Path $ROOT "cond895.cmd"
    $plainCmd = Join-Path $ROOT "plain895.cmd"; $runner = Join-Path $ROOT "fromA895.cmd"
    Set-Content -Encoding ASCII $jobCmd @(
        "@echo off",
        ">`"$jobOut`" echo TMUX=%TMUX%",
        ">>`"$jobOut`" echo TS=%PSMUX_TARGET_SESSION%",
        "`"$PSMUX`" -L $($j.Ns) new-window -d -n FROMJOB")
    Set-Content -Encoding ASCII $condCmd @("@echo off", ">`"$condOut`" echo TMUX=%TMUX%", "exit /b 0")
    Set-Content -Encoding ASCII $plainCmd @("@`"$PSMUX`" -L $($j.Ns) new-window -d -n NOTARGET")
    Set-Content -Encoding ASCII $runner @(
        "@`"$PSMUX`" -L $($j.Ns) run-shell -t B `"$jobCmd`"",
        "@`"$PSMUX`" -L $($j.Ns) if-shell -t B `"$condCmd`" `"set -t B @if895 yes`"",
        "@`"$PSMUX`" -L $($j.Ns) run-shell `"$plainCmd`"",
        "@echo DONE895")
    S $j @('send-keys', '-t', 'A:0', "& '$runner'", 'Enter') | Out-Null
    $done = Wait-Until { (Capture $j 'A:0') -match '(?m)^DONE895' } 30000
    Check $done "the jobs started from a pane of A finished"
    $names = { param($sess) @((S $j @('list-windows', '-t', $sess, '-F', '#{window_name}')).Out -split "`n" | Where-Object { $_ }) }
    $winsA = @(& $names 'A'); $winsB = @(& $names 'B')
    Check (@($winsB | Where-Object { $_ -eq 'FROMJOB' }).Count -eq 1 -and $winsB.Count -eq 2) "run-shell -t B from A: the job's untargeted new-window is made in B" ($winsB -join ',')
    Check (@($winsA | Where-Object { $_ -eq 'FROMJOB' }).Count -eq 0) "and not in A" ($winsA -join ',')
    Check (@($winsA | Where-Object { $_ -eq 'NOTARGET' }).Count -eq 1 -and $winsA.Count -eq 2) "run-shell without -t from A still makes it in A" ($winsA -join ',')
    $jobLines = @(Get-Content $jobOut -EA SilentlyContinue)
    Check (($jobLines | Where-Object { $_ -match (',' + $jPort['B'] + ',0\s*$') -and $_ -match '^TMUX=' }).Count -eq 1) "the job saw B's TMUX" ($jobLines -join ' | ')
    Check (($jobLines | Where-Object { $_ -match ('^TS=' + [regex]::Escape("$($j.Ns)__B") + '\s*$') }).Count -eq 1) "the job saw B's PSMUX_TARGET_SESSION" ($jobLines -join ' | ')
    $condLines = @(Get-Content $condOut -EA SilentlyContinue)
    Check (($condLines | Where-Object { $_ -match (',' + $jPort['B'] + ',0\s*$') -and $_ -match '^TMUX=' }).Count -eq 1) "if-shell -t B: the condition saw B's TMUX" ($condLines -join ' | ')
    Check ((S $j @('show', '-v', '-t', 'B', '@if895')).Out -eq 'yes') "and its branch ran"
    $r = Run $j '<unset>' @('kill-server')
    Check ($r.Code -eq 0 -and (Wait-Until { @(Server-Procs $j.Ns).Count -eq 0 } 5000)) "kill-server ends that shared server"

    Head "Part 12: a status line #() job runs with its own session's context (#895)"
    $q = New-Ns "q"
    $qDirA = Join-Path $ROOT "dir12A"; $qDirB = Join-Path $ROOT "dir12 B"
    New-Item -ItemType Directory -Force $qDirA, $qDirB | Out-Null
    $qLog = Join-Path $ROOT "job12.log"; $qCmd = Join-Path $ROOT "job12.cmd"
    Set-Content -Encoding ASCII $qCmd @(
        "@echo off",
        ">>`"$qLog`" echo T=%PSMUX_TARGET_SESSION%^|X=%TMUX%^|D=%CD%",
        "echo ok")
    Run $q 'shared' @('new-session', '-d', '-s', 'A', '-x', '120', '-y', '30', '-c', $qDirA) | Out-Null
    Run $q 'shared' @('new-session', '-d', '-s', 'B', '-x', '120', '-y', '30', '-c', $qDirB) | Out-Null
    S $q @('set-option', '-t', 'A', 'status-interval', '1') | Out-Null
    S $q @('set-option', '-t', 'A', 'status-right', "#($qCmd)") | Out-Null
    $rightA = (S $q @('show-options', '-v', '-t', 'A', 'status-right')).Out
    $rightB = (S $q @('show-options', '-v', '-t', 'B', 'status-right')).Out
    Check ($ROOT -notmatch '\s' -and @(Shared-Procs $q.Ns).Count -eq 1 -and $rightA -ceq "#($qCmd)" -and $rightB -notmatch 'job12') "the #() job is set on A only, in one shared server" "A=[$rightA] B=[$rightB] root=$ROOT"
    $qPortA = (Get-Content (Join-Path $q.Dir "$($q.Ns)__A.port")).Trim()
    for ($i = 0; $i -lt 12; $i++) {
        if ($i -gt 0) { Start-Sleep -Milliseconds 1200 }
        Tcp-Raw $q 'A' @('dump-state') | Out-Null
    }
    $enough = Wait-Until { @(Get-Content $qLog -EA SilentlyContinue).Count -ge 10 } 15000
    $qLines = @(Get-Content $qLog -EA SilentlyContinue)
    Write-Host "      job log ($($qLines.Count) lines): $qLog"
    $qLines | ForEach-Object { Write-Host "        $_" }
    Check $enough "the job ran at least 10 times within 15 s of the last request" "($($qLines.Count) lines)"
    $parsed = @($qLines | ForEach-Object { if ($_ -match '^T=([^|]*)\|X=([^|]*)\|D=(.*?)\s*$') { , @($Matches[1], $Matches[2], $Matches[3]) } else { , @('?', '?', '?') } })
    Check ($parsed.Count -ge 10 -and @($parsed | Where-Object { $_[0] -cne "$($q.Ns)__A" }).Count -eq 0) "every job line names A as its target session"
    Check ($parsed.Count -ge 10 -and @($parsed | Where-Object { $_[1] -cnotmatch (',' + $qPortA + ',0$') }).Count -eq 0) "every job line has A's TMUX (port $qPortA)"
    Check ($parsed.Count -ge 10 -and @($parsed | Where-Object { $_[2] -ne $qDirA }).Count -eq 0) "every job line ran in A's directory"
    $r = Run $q '<unset>' @('kill-server')
    Check ($r.Code -eq 0 -and (Wait-Until { @(Server-Procs $q.Ns).Count -eq 0 } 5000)) "kill-server ends that shared server"
} finally {
    Remove-Item Env:PSMUX_SERVER_MODE -EA SilentlyContinue
    foreach ($p in $script:Windows) { if (-not $p.HasExited) { Stop-Process -Id $p.Id -Force -EA SilentlyContinue } }
    foreach ($pair in $script:Namespaces) {
        $env:PSMUX_DATA_DIR = $pair[1]
        & $PSMUX -L $pair[0] kill-server 2>&1 | Out-Null
    }
    Start-Sleep -Milliseconds 500
    $DEFAULT_AFTER = Default-Snapshot
    if ($DEFAULT_AFTER -ne $DEFAULT_BEFORE) { Fail "the default namespace changed: before=$DEFAULT_BEFORE after=$DEFAULT_AFTER" }
    else { Pass "the default namespace is untouched ($DEFAULT_BEFORE)" }
    Remove-Item -Recurse -Force $ROOT -EA SilentlyContinue
    if (Get-Command Remove-PsmuxIsolatedConfig -EA SilentlyContinue) { Remove-PsmuxIsolatedConfig }
}

Write-Host "`n=== Results: $script:Passed passed, $script:Failed failed ===" -ForegroundColor Cyan
exit $script:Failed
