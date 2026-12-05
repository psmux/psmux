# #798 round 22: moves inside one session on the shared server
# (PSMUX_SERVER_MODE=shared): break-pane, join-pane, move-pane, swap-window,
# move-window and rename-session.
#
# Before this, in shared mode every one of them answered `unknown command:
# NAME` from the CLI and as a line on a session's listener, and an attached
# client's binding or prompt only put `not supported in shared server mode
# yet: NAME` on the status line. rename-session from the CLI exited 0 and
# renamed nothing.
#
# tmux (cmd-break-pane.c, cmd-join-pane.c, cmd-swap-window.c,
# cmd-move-window.c, cmd-rename-session.c): break-pane [-abdP] [-F] [-n]
# [-s] [-t]; join-pane / move-pane [-bdhv] [-l] [-s] [-t]; swap-window [-d]
# [-s] [-t]; move-window [-abdkr] [-s] [-t]; rename-session [-t] name, which
# refuses a duplicate name, and a session group keeps its name when one of
# its sessions is renamed.
#
# Each CLI scenario runs in the default mode too, on the same window layout,
# and the reply, exit code and windows after it must be the same. A move
# whose -s or -t names ANOTHER session (stage 2 of the plan) is served since
# round 23; tests/test_issue798_cross_session_moves.ps1 covers it.
#
# Isolation: unique -L names, a private PSMUX_DATA_DIR, the client window by
# PID, cleanup only with -L <ns> kill-server.
param([string]$Exe = $(if ($env:PSMUX_TEST_EXE) { $env:PSMUX_TEST_EXE } elseif ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }))

$ErrorActionPreference = "Continue"
$script:Passed = 0
$script:Failed = 0
function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:Passed++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:Failed++ }
function Check($ok, $m, $detail) { if ($ok) { Write-Pass $m } else { Write-Fail "$m ($detail)" } }
$Exe = (Resolve-Path $Exe).Path

$injector = Join-Path $env:TEMP "psmux_shared_inside_moves_injector.exe"
if (-not (Test-Path $injector)) {
    $csc = "C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe"
    & $csc /nologo /optimize "/out:$injector" (Join-Path $PSScriptRoot "injector.cs") 2>&1 | Out-Null
}

$saved = @{ PSMUX_DATA_DIR = $env:PSMUX_DATA_DIR; PSMUX_SERVER_MODE = $env:PSMUX_SERVER_MODE; PSMUX_CONFIG_FILE = $env:PSMUX_CONFIG_FILE; PSMUX_RUN_NOPAUSE = $env:PSMUX_RUN_NOPAUSE }
foreach ($v in 'TMUX', 'TMUX_PANE', 'PSMUX_TARGET_SESSION', 'PSMUX_SESSION_NAME', 'SHELL') { Remove-Item "Env:\$v" -EA SilentlyContinue }
Remove-Item Env:\PSMUX_DATA_DIR -EA SilentlyContinue
Remove-Item Env:\PSMUX_SERVER_MODE -EA SilentlyContinue
$defaultBefore = (& $Exe ls 2>&1 | Out-String).Trim()

$tag = Get-Random
$ns = "r22mvsh$tag"; $nsd = "r22mvdf$tag"
$data = Join-Path $env:TEMP "psmux_$ns"
New-Item -ItemType Directory $data -Force | Out-Null
$env:PSMUX_DATA_DIR = $data
$env:PSMUX_RUN_NOPAUSE = "1"
$cfg = Join-Path $data 'startup.conf'
Set-Content -Path $cfg -Value @('set -g default-shell cmd.exe', 'set -g display-time 60000') -Encoding ASCII
$env:PSMUX_CONFIG_FILE = $cfg

function P { $env:PSMUX_SERVER_MODE = "shared"; & $Exe -L $ns @args 2>&1 }
function D { Remove-Item Env:\PSMUX_SERVER_MODE -EA SilentlyContinue; & $Exe -L $nsd @args 2>&1 }
function Run($mode) { if ($mode -eq 'S') { $r = P @args } else { $r = D @args }; @{ Out = ((@($r) -join "`n").Trim()); Rc = $LASTEXITCODE } }
function One { ((P @args) -join "`n").Trim() }
function DOne { ((D @args) -join "`n").Trim() }
function Wins($mode, $s) { $r = Run $mode list-windows -t "=$s" -F '#{window_index}:#{window_name}:#{window_panes}'; $r.Out -replace "`n", ' ' }
function Names { ((P ls -F '#{session_name}') -join ',') }
function Has($s) { P has-session -t "=$s" | Out-Null; $LASTEXITCODE -eq 0 }
function Att($s) { ((P display -p -t "=$s" '#{session_attached}') -join '').Trim() }
function SM($s) { $d = (P dump-state -t "=$s") -join ''; if ($d -match '"status_message":"([^"]*)"') { $Matches[1] } else { '' } }
function WaitFor([scriptblock]$cond, [int]$ms = 6000) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt $ms) { if (& $cond) { return $true }; Start-Sleep -Milliseconds 100 }
    return $false
}
function Send-Line([string]$session, [string]$line) {
    $base = "$($ns)__$session"
    $port = (Get-Content (Join-Path $data "$base.port") -Raw -EA SilentlyContinue)
    $key = (Get-Content (Join-Path $data "$base.key") -Raw -EA SilentlyContinue)
    if (-not $port -or -not $key) { return '<no port>' }
    $c = [Net.Sockets.TcpClient]::new()
    try {
        if (-not $c.ConnectAsync('127.0.0.1', [int]$port.Trim()).Wait(3000)) { return '<no connect>' }
        $st = $c.GetStream(); $st.ReadTimeout = 4000
        $b = [Text.Encoding]::UTF8.GetBytes("AUTH $($key.Trim())`n$line`n")
        $st.Write($b, 0, $b.Length)
        try { [IO.StreamReader]::new($st).ReadToEnd() } catch { '' }
    } finally { $c.Close() }
}
# Session S in mode M with window 0 split in two and windows w1, w2.
function Layout($mode, $s) {
    [void](Run $mode new-session -d -s $s -x 120 -y 30)
    [void](WaitFor { (Run $mode has-session -t "=$s").Rc -eq 0 })
    [void](Run $mode split-window -d -t "=${s}:0")
    [void](Run $mode new-window -d -t "=${s}:1" -n w1)
    [void](Run $mode new-window -d -t "=${s}:2" -n w2)
}
# One CLI command in both modes: the same reply, exit code and windows after.
function Both([string]$what, [string[]]$shared, [string[]]$default) {
    $rs = Run 'S' @shared; $rd = Run 'D' @default
    $ws = Wins 'S' 'A'; $wd = Wins 'D' 'A'
    Check ($rs.Out -notmatch 'unknown command|not supported') "$what is served" "rc=$($rs.Rc) '$($rs.Out)'"
    Check ($rs.Rc -eq $rd.Rc -and $rs.Out -eq $rd.Out) "$what answers as the default mode" "shared rc=$($rs.Rc) '$($rs.Out)' default rc=$($rd.Rc) '$($rd.Out)'"
    Check ($ws -eq $wd) "$what leaves the same windows" "shared '$ws' default '$wd'"
    $rs
}

# The block a -CC client gets for one command, %begin/%end ids removed.
function Invoke-CC($mode, $s, $line) {
    $p2 = New-Object System.Diagnostics.ProcessStartInfo $Exe
    $p2.Arguments = "-L $(if ($mode -eq 'S') { $ns } else { $nsd }) -CC attach -t =$s"
    $p2.UseShellExecute = $false; $p2.RedirectStandardInput = $true; $p2.RedirectStandardOutput = $true; $p2.CreateNoWindow = $true
    if ($mode -eq 'S') { $p2.Environment['PSMUX_SERVER_MODE'] = 'shared' } else { [void]$p2.Environment.Remove('PSMUX_SERVER_MODE') }
    $pr = [System.Diagnostics.Process]::Start($p2)
    $rd = [R22MovesReader]::new($pr)
    [void](WaitFor { $rd.Text() -match '%session-changed' } 8000)
    $mark = $rd.Text().Length
    $pr.StandardInput.WriteLine($line); $pr.StandardInput.Flush()
    [void](WaitFor { $rd.Text().Substring($mark) -match '%(end|error) \d+ \d+ 1' } 4000)
    $block = $rd.Text().Substring($mark)
    try { $pr.StandardInput.Close() } catch { }
    if (-not $pr.WaitForExit(3000)) { Stop-Process -Id $pr.Id -Force -EA SilentlyContinue }
    $m = [regex]::Match($block, '(?s)%begin \d+ \d+ 1\r?\n(.*?)%(end|error) \d+ \d+ 1')
    if ($m.Success) { "$($m.Groups[1].Value.Trim())|$($m.Groups[2].Value)" } else { "<no block: $block>" }
}

Add-Type -TypeDefinition @"
public class R22MovesReader {
    readonly System.Text.StringBuilder buf = new System.Text.StringBuilder();
    public R22MovesReader(System.Diagnostics.Process p) {
        var t = new System.Threading.Thread(() => {
            string l;
            while ((l = p.StandardOutput.ReadLine()) != null) { lock (buf) { buf.AppendLine(l); } }
        });
        t.IsBackground = true;
        t.Start();
    }
    public string Text() { lock (buf) { return buf.ToString(); } }
}
"@

Write-Host "`n=== #798: moves inside one session on the shared server ===" -ForegroundColor Cyan
$proc = $null; $cc = $null
try {
    Layout 'S' 'A'; Layout 'D' 'A'
    Layout 'S' 'B'
    $pa = One display -p -t '=A' '#{pid}'; $pb = One display -p -t '=B' '#{pid}'
    Check ($pa -and $pa -eq $pb) "A and B are in one shared server" "A=$pa B=$pb"
    Check ((Wins 'S' 'A') -eq (Wins 'D' 'A')) "the same layout in both modes" "$(Wins 'S' 'A') / $(Wins 'D' 'A')"

    Write-Host "`n-- CLI: break-pane, join-pane, move-pane --" -ForegroundColor Yellow
    $r = Both "break-pane -d -P -n broke" @('break-pane', '-d', '-P', '-F', '#{window_index}:#{window_name}', '-n', 'broke', '-s', '=A:0.1', '-t', '=A:3') @('break-pane', '-d', '-P', '-F', '#{window_index}:#{window_name}', '-n', 'broke', '-s', '=A:0.1', '-t', '=A:3')
    Check ($r.Out -eq '3:broke' -and (Wins 'S' 'A') -match '0:cmd:1 .*3:broke:1') "the pane is in a new window 3 'broke'" "'$($r.Out)' $(Wins 'S' 'A')"
    [void](Both "join-pane -h -s :broke -t :0" @('join-pane', '-h', '-s', '=A:broke', '-t', '=A:0') @('join-pane', '-h', '-s', '=A:broke', '-t', '=A:0'))
    Check ((Wins 'S' 'A') -match '^0:\S+:2 1:w1:1 2:w2:1$') "joined back into window 0" (Wins 'S' 'A')
    [void](Both "move-pane -b in the same window" @('move-pane', '-b', '-s', '=A:0.1', '-t', '=A:0.0') @('move-pane', '-b', '-s', '=A:0.1', '-t', '=A:0.0'))
    [void](Both "break-pane -a -t :1" @('break-pane', '-a', '-d', '-s', '=A:0.1', '-t', '=A:1', '-n', 'after1') @('break-pane', '-a', '-d', '-s', '=A:0.1', '-t', '=A:1', '-n', 'after1'))
    Check ((Wins 'S' 'A') -match '^0:\S+:1 1:w1:1 2:after1:1 3:w2:1$') "-a put it after window 1, shuffling w2 up" (Wins 'S' 'A')
    [void](Both "join-pane -d -s :after1 -t :w1" @('join-pane', '-d', '-s', '=A:after1', '-t', '=A:w1') @('join-pane', '-d', '-s', '=A:after1', '-t', '=A:w1'))
    [void](Both "break-pane of a pane that does not exist" @('break-pane', '-s', '=A:0.9', '-t', '=A:4') @('break-pane', '-s', '=A:0.9', '-t', '=A:4'))
    [void](Both "join-pane into its own window" @('join-pane', '-s', '=A:1.0', '-t', '=A:1.1') @('join-pane', '-s', '=A:1.0', '-t', '=A:1.1'))

    Write-Host "`n-- CLI: swap-window, move-window --" -ForegroundColor Yellow
    Check ((Wins 'S' 'A') -match '^0:\S+:1 1:w1:2 3:w2:1$') "windows 0, w1 (two panes) and w2 at 3" (Wins 'S' 'A')
    [void](Both "swap-window -s :1 -t :3" @('swap-window', '-s', '=A:1', '-t', '=A:3') @('swap-window', '-s', '=A:1', '-t', '=A:3'))
    Check ((Wins 'S' 'A') -match '1:w2:1 3:w1:2$') "w1 and w2 traded places" (Wins 'S' 'A')
    [void](Both "swap-window -d" @('swap-window', '-d', '-s', '=A:1', '-t', '=A:0') @('swap-window', '-d', '-s', '=A:1', '-t', '=A:0'))
    $as = One display -p -t '=A' '#{window_index}'; $ad = DOne display -p -t '=A' '#{window_index}'
    Check ($as -eq $ad) "-d selects the same window in both modes" "shared $as default $ad"
    [void](Both "swap-window with a window that does not exist" @('swap-window', '-s', '=A:1', '-t', '=A:42') @('swap-window', '-s', '=A:1', '-t', '=A:42'))
    [void](Both "move-window -s :3 -t :7" @('move-window', '-s', '=A:3', '-t', '=A:7') @('move-window', '-s', '=A:3', '-t', '=A:7'))
    Check ((Wins 'S' 'A') -match '7:w1:2') "w1 is window 7" (Wins 'S' 'A')
    [void](Both "move-window onto a busy index" @('move-window', '-s', '=A:7', '-t', '=A:0') @('move-window', '-s', '=A:7', '-t', '=A:0'))
    [void](Both "move-window -k onto a busy index" @('move-window', '-k', '-s', '=A:7', '-t', '=A:1') @('move-window', '-k', '-s', '=A:7', '-t', '=A:1'))
    [void](Both "new-window for -r" @('new-window', '-d', '-t', '=A:5', '-n', 'five') @('new-window', '-d', '-t', '=A:5', '-n', 'five'))
    [void](Both "move-window -r" @('move-window', '-r', '-t', '=A') @('move-window', '-r', '-t', '=A'))
    Check ((Wins 'S' 'A') -match '^0:w2:1 1:w1:2 2:five:1$') "-k took index 1, -r renumbered 0,1,2" (Wins 'S' 'A')
    [void](Both "move-window -b -s :2 -t :0" @('move-window', '-b', '-s', '=A:2', '-t', '=A:0') @('move-window', '-b', '-s', '=A:2', '-t', '=A:0'))
    [void](Both "move-window -a -s :0 -t :2" @('move-window', '-a', '-d', '-s', '=A:0', '-t', '=A:2') @('move-window', '-a', '-d', '-s', '=A:0', '-t', '=A:2'))
    Check ((Wins 'S' 'B') -eq '0:cmd:2 1:w1:1 2:w2:1') "B still has its own layout" (Wins 'S' 'B')

    Write-Host "`n-- a line on A's listener --" -ForegroundColor Yellow
    $before = Wins 'S' 'A'
    $o = Send-Line 'A' 'swap-window -s :1 -t :2'
    Check ($o.Trim() -eq 'OK' -and (Wins 'S' 'A') -ne $before) "swap-window as a line runs" "'$o' $before -> $(Wins 'S' 'A')"
    $o = Send-Line 'A' 'break-pane -d -n lineb -s :w1.1'
    Check ($o -notmatch 'unknown|ERROR' -and (Wins 'S' 'A') -match 'lineb') "break-pane as a line runs" "'$o' $(Wins 'S' 'A')"
    $o = Send-Line 'A' 'join-pane -d -s :lineb -t :w1'
    Check ($o -notmatch 'unknown' -and (Wins 'S' 'A') -notmatch 'lineb') "join-pane as a line runs" "'$o' $(Wins 'S' 'A')"
    $o = Send-Line 'A' 'movew -r'
    Check ($o -notmatch 'unknown') "the alias movew is served" "'$o'"

    # Across sessions: served since round 23 (stage 2). The moves themselves
    # are tests/test_issue798_cross_session_moves.ps1; here only that none of
    # them is refused any more, on two throwaway sessions.
    Write-Host "`n-- across sessions: served since round 23 (stage 2) --" -ForegroundColor Yellow
    P new-session -d -s XA -x 120 -y 30 | Out-Null
    P new-session -d -s XB -x 120 -y 30 | Out-Null
    [void](WaitFor { (Has 'XA') -and (Has 'XB') })
    foreach ($w in 1..4) { P new-window -d -t "=XA:$w" | Out-Null }
    P split-window -d -t '=XA:0' | Out-Null
    $r = Run 'S' move-window -s '=XA:1' -t '=XB:5'
    Check ($r.Rc -eq 0 -and $r.Out -eq '') "CLI move-window XA -> XB is served" "rc=$($r.Rc) '$($r.Out)'"
    $r = Run 'S' swap-window -s '=XA:2' -t '=XB:0'
    Check ($r.Rc -eq 0 -and $r.Out -eq '') "CLI swap-window XA <-> XB is served" "rc=$($r.Rc) '$($r.Out)'"
    $r = Run 'S' break-pane -s '=XA:0.1' -t '=XB:4'
    Check ($r.Rc -eq 0 -and $r.Out -eq '') "CLI break-pane XA -> XB is served" "rc=$($r.Rc) '$($r.Out)'"
    $r = Run 'S' join-pane -s '=XA:3' -t '=XB:0'
    Check ($r.Rc -eq 0 -and $r.Out -eq '') "CLI join-pane XA -> XB is served" "rc=$($r.Rc) '$($r.Out)'"
    $o = Send-Line 'XA' 'movew -s =XA:4 -t XB:6'
    Check ($o -notmatch 'unknown command|ERROR') "a line on XA moving to XB is served" ($o -replace "`n", '
')
    P kill-session -t '=XA' | Out-Null
    P kill-session -t '=XB' | Out-Null

    Write-Host "`n-- hooks fire, and a hook's move runs --" -ForegroundColor Yellow
    P set-hook -t '=A' after-break-pane 'set @hbp yes' | Out-Null
    P set-hook -t '=A' after-join-pane 'set @hjp yes' | Out-Null
    P set-hook -t '=A' after-swap-window 'set @hsw yes' | Out-Null
    $o = One break-pane -d -s '=A:w1.1' -t '=A:6' -n hk
    Check ((Wins 'S' 'A') -match '6:hk:1') "break-pane -s :w1.1 -t :6" "'$o' $(Wins 'S' 'A')"
    $o = One join-pane -d -s '=A:hk' -t '=A:w1'
    Check ((Wins 'S' 'A') -notmatch 'hk') "join-pane -s :hk -t :w1" "'$o' $(Wins 'S' 'A')"
    P swap-window -s '=A:1' -t '=A:2' | Out-Null
    Check (WaitFor { (One show -v -t '=A' '@hbp') -eq 'yes' -and (One show -v -t '=A' '@hjp') -eq 'yes' -and (One show -v -t '=A' '@hsw') -eq 'yes' }) "after-break-pane, after-join-pane and after-swap-window fire" "$(One show -v -t '=A' '@hbp') $(One show -v -t '=A' '@hjp') $(One show -v -t '=A' '@hsw')"
    $before = Wins 'S' 'A'
    P set-hook -t '=A' after-rename-window 'swap-window -s :1 -t :2' | Out-Null
    P rename-window -t '=A:0' hookren | Out-Null
    Check (WaitFor { (Wins 'S' 'A') -ne $before -and (Wins 'S' 'A') -match 'hookren' }) "a hook's swap-window runs" "$before -> $(Wins 'S' 'A')"
    P set-hook -u -t '=A' after-rename-window | Out-Null

    Write-Host "`n-- rename-session: the registry rename --" -ForegroundColor Yellow
    $r = Run 'S' rename-session -t '=A' A2
    Check ($r.Rc -eq 0 -and $r.Out -eq '') "rename-session -t A A2 exits 0 quietly" "rc=$($r.Rc) '$($r.Out)'"
    Check (WaitFor { (Names) -eq 'A2,B' }) "ls lists A2 and B, not A" (Names)
    Check ((Has 'A2') -and -not (Has 'A')) "has-session finds A2 and not A" ""
    Check ((Test-Path (Join-Path $data "$($ns)__A2.port")) -and -not (Test-Path (Join-Path $data "$($ns)__A.port"))) "the .port file moved to A2" ((Get-ChildItem $data -Filter '*.port' | ForEach-Object Name) -join ',')
    Check ((Test-Path (Join-Path $data "$($ns)__A2.key")) -and -not (Test-Path (Join-Path $data "$($ns)__A.key"))) "and the .key file" ""
    Check ((One display -p -t '=A2' '#{session_name}:#{pid}') -eq "A2:$pa") "A2 answers from the same shared server" (One display -p -t '=A2' '#{session_name}:#{pid}')
    Check ((Wins 'S' 'A2') -match 'hookren') "with A's windows" (Wins 'S' 'A2')
    $o = Send-Line 'A2' 'display -p #{session_name}'
    Check ($o -match 'A2') "a line on its listener sees the new name" ($o -replace "`n", '\n')
    $r = Run 'S' new-session -d -s A -x 80 -y 20
    Check ($r.Rc -eq 0 -and (WaitFor { Has 'A' })) "the old name is free again: a new session A starts" "rc=$($r.Rc) '$($r.Out)'"
    $pn = One display -p -t '=A' '#{pid}'
    Check ($pn -eq $pa) "in the same shared server" "A=$pn server=$pa"
    $r = Run 'S' rename-session -t '=A' B
    Check ($r.Rc -eq 1 -and $r.Out -eq 'duplicate session: B') "a rename onto B is 'duplicate session: B'" "rc=$($r.Rc) '$($r.Out)'"
    Check ((Names) -eq 'A,A2,B') "and renames nothing" (Names)
    $o = Send-Line 'A' 'rename-session B'
    Start-Sleep -Milliseconds 500
    Check ((Names) -eq 'A,A2,B') "a line rename onto B renames nothing" "'$o' $(Names)"
    P set-hook -t '=A' after-rename-session 'set @hrs yes' | Out-Null
    $o = Send-Line 'A' 'rename-session A3'
    Check (WaitFor { (Names) -eq 'A2,A3,B' }) "a line on A's listener renames it to A3" "'$o' $(Names)"
    Check (WaitFor { (One show -v -t '=A3' '@hrs') -eq 'yes' }) "after-rename-session fires" (One show -v -t '=A3' '@hrs')
    $o = Send-Line 'A3' 'rename-session -t B BX'
    Check (WaitFor { (Names) -eq 'A2,A3,BX' }) "rename-session -t B on A3's listener renames B, as in tmux" "'$o' $(Names)"
    $o = Send-Line 'A3' 'rename-session -t =BX B'
    Check (WaitFor { (Names) -eq 'A2,A3,B' }) "and -t =BX renames it back" "'$o' $(Names)"
    $o = (Send-Line 'A3' 'job-environ') -replace '^OK\s*', ''
    $envText = try { $raw = [Convert]::FromBase64String($o.Trim()); [Text.Encoding]::Unicode.GetString($raw) + [Text.Encoding]::UTF8.GetString($raw) } catch { '' }
    Check ($envText -match "PSMUX_TARGET_SESSION=$($ns)__A3(`0|$|\s)") "a job started on A3's listener runs as A3" (($envText -split "`0" | Where-Object { $_ -match 'PSMUX_TARGET_SESSION' }) -join ' ')
    P set-hook -t '=A3' after-rename-window 'rename-session A4' | Out-Null
    P rename-window -t '=A3:0' x | Out-Null
    Check (WaitFor { (Names) -eq 'A2,A4,B' }) "a hook's rename-session renames it, files and all" (Names)
    P kill-session -t '=A4' | Out-Null
    Check (WaitFor { (Names) -eq 'A2,B' }) "kill-session of the renamed session" (Names)
    Check (-not (Test-Path (Join-Path $data "$($ns)__A4.port")) -and -not (Test-Path (Join-Path $data "$($ns)__A3.port"))) "leaves no file behind" ((Get-ChildItem $data -Filter '*.port' | ForEach-Object Name) -join ',')

    Write-Host "`n-- rename-session in a session group --" -ForegroundColor Yellow
    P new-session -d -t '=A2' -s G1 | Out-Null
    Check (WaitFor { Has 'G1' }) "G1 joins A2's group" (Names)
    $g = One display -p -t '=G1' '#{session_group}'
    P rename-session -t '=A2' A5 | Out-Null
    Check (WaitFor { (Names) -eq 'A5,B,G1' }) "A2 renamed to A5" (Names)
    $g1 = One display -p -t '=G1' '#{session_group}'; $g5 = One display -p -t '=A5' '#{session_group}'
    Check ($g -eq 'A2' -and $g1 -eq 'A2' -and $g5 -eq 'A2') "the group keeps its name A2, as in tmux" "before '$g' G1 '$g1' A5 '$g5'"
    $l = One display -p -t '=G1' '#{session_group_list}'
    Check ($l -eq 'A5,G1') "the group's list shows the new name" $l
    $r = Run 'S' new-session -d -t A2 -s G2
    Check ($r.Rc -eq 0 -and (WaitFor { Has 'G2' })) "new-session -t A2 joins the group by its name" "rc=$($r.Rc) '$($r.Out)'"
    Check ((One display -p -t '=G2' '#{session_group}:#{session_group_size}') -eq 'A2:3') "G2 is the third member of A2" (One display -p -t '=G2' '#{session_group}:#{session_group_size}')
    Check ((Wins 'S' 'G2') -eq (Wins 'S' 'A5')) "and shows the group's windows" "G2 $(Wins 'S' 'G2') A5 $(Wins 'S' 'A5')"
    P swap-window -s '=G1:1' -t '=G1:2' | Out-Null
    Check ((Wins 'S' 'A5') -eq (Wins 'S' 'G1')) "a swap-window in a member shows in every member" "A5 $(Wins 'S' 'A5') G1 $(Wins 'S' 'G1')"
    P kill-session -t '=G2' | Out-Null
    P kill-session -t '=G1' | Out-Null
    Check (WaitFor { (Names) -eq 'A5,B' }) "the members end, A5 keeps the windows" (Names)

    Write-Host "`n-- -CC control client --" -ForegroundColor Yellow
    $psi = New-Object System.Diagnostics.ProcessStartInfo $Exe
    $psi.Arguments = "-L $ns -CC attach -t =A5"
    $psi.UseShellExecute = $false
    $psi.RedirectStandardInput = $true
    $psi.RedirectStandardOutput = $true
    $psi.CreateNoWindow = $true
    $psi.Environment['PSMUX_SERVER_MODE'] = 'shared'
    $cc = [System.Diagnostics.Process]::Start($psi)
    $ccr = [R22MovesReader]::new($cc)
    [void](WaitFor { $ccr.Text() -match '%session-changed' } 8000)
    $before = Wins 'S' 'A5'
    $cc.StandardInput.WriteLine("swap-window -s :1 -t :2"); $cc.StandardInput.Flush()
    Check (WaitFor { (Wins 'S' 'A5') -ne $before }) "-CC swap-window runs" "$before -> $(Wins 'S' 'A5')"
    $cc.StandardInput.WriteLine("break-pane -d -n ccb -s :hookren.1"); $cc.StandardInput.Flush()
    Check (WaitFor { (Wins 'S' 'A5') -match 'ccb' }) "-CC break-pane runs" (Wins 'S' 'A5')
    $cc.StandardInput.WriteLine("join-pane -d -s :ccb -t :hookren"); $cc.StandardInput.Flush()
    Check (WaitFor { (Wins 'S' 'A5') -notmatch 'ccb' }) "-CC join-pane runs" (Wins 'S' 'A5')
    $cc.StandardInput.WriteLine("rename-session CC6"); $cc.StandardInput.Flush()
    Check (WaitFor { (Names) -eq 'B,CC6' }) "-CC rename-session renames A5 to CC6" (Names)
    Check (WaitFor { $ccr.Text() -match '%session-renamed' } 3000) "and the control client is told (%session-renamed)" ""
    Check ($ccr.Text() -notmatch '%error') "with no %error" $ccr.Text()
    # A -CC move-window is `unknown command` in the default mode too (its
    # control handler has no move-window arm): the same reply here.
    $ccShared = Invoke-CC 'S' 'CC6' 'move-window -r'
    $ccDefault = Invoke-CC 'D' 'A' 'move-window -r'
    Check ($ccShared -eq $ccDefault) "-CC move-window answers as in the default mode" "shared '$ccShared' default '$ccDefault'"

    try { $cc.StandardInput.Close() } catch { }
    if (-not $cc.WaitForExit(3000)) { Stop-Process -Id $cc.Id -Force -EA SilentlyContinue }

    Write-Host "`n-- an attached client: bindings, the prompt, prefix ! --" -ForegroundColor Yellow
    P bind -n F5 'break-pane -d -n kb' | Out-Null
    P bind -n F6 'swap-window -s :1 -t :2' | Out-Null
    P bind -n F7 'rename-session KB' | Out-Null
    P bind -n F8 'move-window -s B:1 -t :9' | Out-Null
    $proc = Start-Process -FilePath $Exe -ArgumentList "-L", $ns, "attach", "-t", "=CC6" -PassThru
    Check (WaitFor { (Att 'CC6') -eq '1' } 10000) "a client is attached to CC6" "CC6=$(Att 'CC6')"
    Start-Sleep -Milliseconds 800
    P select-window -t '=CC6:0' | Out-Null
    P split-window -d -t '=CC6:0' | Out-Null
    & $injector $proc.Id "{F5}" | Out-Null
    Check (WaitFor { (Wins 'S' 'CC6') -match 'kb' }) "a binding's break-pane runs" "$(Wins 'S' 'CC6') msg=$(SM 'CC6')"
    $before = Wins 'S' 'CC6'
    & $injector $proc.Id "{F6}" | Out-Null
    Check (WaitFor { (Wins 'S' 'CC6') -ne $before }) "a binding's swap-window runs" "$before -> $(Wins 'S' 'CC6') msg=$(SM 'CC6')"
    & $injector $proc.Id "^b{SLEEP:400}:{SLEEP:300}join-pane -d -s :kb -t :0{ENTER}" | Out-Null
    Check (WaitFor { (Wins 'S' 'CC6') -notmatch 'kb' }) "the prompt's join-pane runs" "$(Wins 'S' 'CC6') msg=$(SM 'CC6')"
    & $injector $proc.Id "^b{SLEEP:400}:{SLEEP:300}move-window -r{ENTER}" | Out-Null
    Check (WaitFor { (Wins 'S' 'CC6') -notmatch '(^| )8:' }) "the prompt's move-window -r runs" "$(Wins 'S' 'CC6') msg=$(SM 'CC6')"
    $w0 = One display -p -t '=CC6' '#{session_windows}'
    & $injector $proc.Id "^b{SLEEP:400}!" | Out-Null
    Check (WaitFor { (One display -p -t '=CC6' '#{session_windows}') -eq ([int]$w0 + 1) }) "prefix ! (break-pane) runs" "$w0 -> $(One display -p -t '=CC6' '#{session_windows}') msg=$(SM 'CC6')"
    Check ((SM 'CC6') -notmatch 'not supported') "no 'not supported' message" (SM 'CC6')
    $wb = Wins 'S' 'B'; $wc = Wins 'S' 'CC6'
    & $injector $proc.Id "{F8}" | Out-Null
    Check (WaitFor { (Wins 'S' 'CC6') -match '(^| )9:' }) "a binding's move-window -s B:1 -t :9 moves B's window in (round 23)" "CC6 $(Wins 'S' 'CC6') msg=$(SM 'CC6')"
    Check ((Wins 'S' 'B') -ne $wb -and (SM 'CC6') -notmatch 'not supported') "B lost it, and nothing is refused" "B $(Wins 'S' 'B') msg=$(SM 'CC6')"
    & $injector $proc.Id "{F7}" | Out-Null
    Check (WaitFor { (Names) -eq 'B,KB' }) "a binding's rename-session renames CC6 to KB" (Names)
    & $injector $proc.Id "^b{SLEEP:400}:{SLEEP:300}rename-session PR{ENTER}" | Out-Null
    Check (WaitFor { (Names) -eq 'B,PR' }) "the prompt's rename-session renames KB to PR" (Names)
    Check ((Att 'PR') -eq '1') "the client stays attached to the renamed session" "PR=$(Att 'PR')"
    $o = One list-clients -F '#{client_session}'
    Check ($o -eq 'PR') "list-clients shows it in PR" "'$o'"

    Write-Host "`n-- the default mode is unchanged --" -ForegroundColor Yellow
    D new-session -d -s B2 -x 80 -y 20 | Out-Null
    $dpa = DOne display -p -t '=A' '#{pid}'; $dpb = DOne display -p -t '=B2' '#{pid}'
    Check ($dpa -and $dpb -and $dpa -ne $dpb) "default mode keeps one server per session" "A=$dpa B2=$dpb"
    D rename-session -t '=B2' B3 | Out-Null
    Check (WaitFor { ((D ls -F '#{session_name}') -join ',') -eq 'A,B3' }) "a default mode rename-session renames as before" ((D ls -F '#{session_name}') -join ',')
} finally {
    if ($proc -and -not $proc.HasExited) { Stop-Process -Id $proc.Id -Force -EA SilentlyContinue }
    if ($cc -and -not $cc.HasExited) { Stop-Process -Id $cc.Id -Force -EA SilentlyContinue }
    P kill-server | Out-Null
    D kill-server | Out-Null
    Start-Sleep -Milliseconds 500
    foreach ($k in $saved.Keys) {
        if ($null -eq $saved[$k]) { Remove-Item "Env:\$k" -EA SilentlyContinue } else { Set-Item "Env:\$k" $saved[$k] }
    }
    Remove-Item -Recurse -Force $data -EA SilentlyContinue
}

$keepData = $env:PSMUX_DATA_DIR; $keepMode = $env:PSMUX_SERVER_MODE
Remove-Item Env:\PSMUX_DATA_DIR -EA SilentlyContinue
Remove-Item Env:\PSMUX_SERVER_MODE -EA SilentlyContinue
$defaultAfter = (& $Exe ls 2>&1 | Out-String).Trim()
if ($keepData) { $env:PSMUX_DATA_DIR = $keepData }
if ($keepMode) { $env:PSMUX_SERVER_MODE = $keepMode }
Check ($defaultAfter -eq $defaultBefore) "the default namespace is unchanged" "'$defaultBefore' -> '$defaultAfter'"

Write-Host "`n=== Results ===" -ForegroundColor Cyan
Write-Host "  Passed: $($script:Passed)"
Write-Host "  Failed: $($script:Failed)"
exit $script:Failed
