# #798 stage 2 (round 23): moves BETWEEN two sessions of one shared server
# (PSMUX_SERVER_MODE=shared): move-window, swap-window, join-pane,
# move-pane, swap-pane and break-pane whose -s and -t name two sessions.
#
# Before this, on master 064498ec, every one of them was refused in shared
# mode: `ERROR: unknown command: move-window` (CLI and lines),
# `psmux: cross-session join-pane failed: extract failed: ERROR: unknown
# command: pane-forward-extract`, `psmux: swap-pane: source is in session A
# (cross-session swap-pane is not supported ...)`, and a binding put
# `not supported in shared server mode yet: move-window` on the status line.
#
# tmux (cmd-move-window.c, cmd-swap-window.c, cmd-join-pane.c,
# cmd-swap-pane.c, cmd-break-pane.c, server-fn.c server_link_window): a window
# and its panes keep their ids and processes when they change session; the
# source session loses the window and ends when it was its last
# (server_destroy_session_group); the destination takes the index -t names,
# or the first free one; "index in use: N" without -k; move-window and
# swap-window between two sessions of one group are refused ("sessions are
# grouped"); window-linked fires in the destination, window-unlinked in the
# source. tmux cannot reach another server, so a session of another -L
# namespace is "can't find session".
#
# Isolation: unique -L names, a private PSMUX_DATA_DIR, attached clients by
# PID, cleanup only with -L <ns> kill-server.
param([string]$Exe = $(if ($env:PSMUX_TEST_EXE) { $env:PSMUX_TEST_EXE } elseif ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }))

$ErrorActionPreference = "Continue"
$script:Passed = 0
$script:Failed = 0
function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:Passed++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:Failed++ }
function Check($ok, $m, $detail) { if ($ok) { Write-Pass $m } else { Write-Fail "$m ($detail)" } }
$Exe = (Resolve-Path $Exe).Path

$injector = Join-Path $env:TEMP "psmux_cross_moves_injector.exe"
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
$ns = "r23xs$tag"; $ns2 = "r23xt$tag"; $nsd = "r23xd$tag"
$data = Join-Path $env:TEMP "psmux_$ns"
New-Item -ItemType Directory $data -Force | Out-Null
$env:PSMUX_DATA_DIR = $data
$env:PSMUX_RUN_NOPAUSE = "1"
$cfg = Join-Path $data 'startup.conf'
Set-Content -Path $cfg -Value @('set -g default-shell cmd.exe', 'set -g display-time 60000') -Encoding ASCII
$env:PSMUX_CONFIG_FILE = $cfg

function P { $env:PSMUX_SERVER_MODE = "shared"; & $Exe -L $ns @args 2>&1 }
function P2 { $env:PSMUX_SERVER_MODE = "shared"; & $Exe -L $ns2 @args 2>&1 }
function D { Remove-Item Env:\PSMUX_SERVER_MODE -EA SilentlyContinue; & $Exe -L $nsd @args 2>&1 }
function Run { $r = P @args; @{ Out = ((@($r) -join "`n").Trim()); Rc = $LASTEXITCODE } }
function One { ((P @args) -join "`n").Trim() }
# idx:@id:panes for every window of a session, in index order
function Wins($s) { ((P list-windows -t "=$s" -F '#{window_index}:#{window_id}:#{window_panes}') -join ' ').Trim() }
function Panes($t) { ((P list-panes -t $t -F '#{pane_id}') -join ' ').Trim() }
function Has($s) { P has-session -t "=$s" | Out-Null; $LASTEXITCODE -eq 0 }
function Cur($s) { One display -p -t "=$s" '#{window_index}' }
function Att($s) { One display -p -t "=$s" '#{session_attached}' }
function SM($s) { $d = (P dump-state -t "=$s") -join ''; if ($d -match '"status_message":"([^"]*)"') { $Matches[1] } else { '' } }
function ServerPids { @(Get-CimInstance Win32_Process -Filter "Name='psmux.exe'" | Where-Object { $_.CommandLine -match "--shared-server" -and $_.CommandLine -match "-L $ns( |$)" } | ForEach-Object { $_.ProcessId }) }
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
# The pane answers: a marker typed into it comes back in its capture.
function Alive($target, $mark) {
    P send-keys -t $target "echo $mark" Enter | Out-Null
    WaitFor { ((P capture-pane -p -t $target) -join "`n") -match "(?m)^$mark" } 6000
}
# Session S with window 0 split in two, and windows 1 and 2.
function Two($s) {
    P new-session -d -s $s -x 120 -y 30 | Out-Null
    [void](WaitFor { Has $s })
    P split-window -d -t "=${s}:0" | Out-Null
    P new-window -d -t "=${s}:1" | Out-Null
    P new-window -d -t "=${s}:2" | Out-Null
}
function One-Window($s) {
    P new-session -d -s $s -x 120 -y 30 | Out-Null
    [void](WaitFor { Has $s })
}
function WinId($t) { One display -p -t $t '#{window_id}' }
function PanePid($t) { One display -p -t $t '#{pane_pid}' }

Add-Type -TypeDefinition @"
public class R23CrossReader {
    readonly System.Text.StringBuilder buf = new System.Text.StringBuilder();
    public R23CrossReader(System.Diagnostics.Process p) {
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
function Start-CC($s) {
    $psi = New-Object System.Diagnostics.ProcessStartInfo $Exe
    $psi.Arguments = "-L $ns -CC attach -t =$s"
    $psi.UseShellExecute = $false; $psi.RedirectStandardInput = $true; $psi.RedirectStandardOutput = $true; $psi.CreateNoWindow = $true
    $psi.Environment['PSMUX_SERVER_MODE'] = 'shared'
    $pr = [System.Diagnostics.Process]::Start($psi)
    $rd = [R23CrossReader]::new($pr)
    [void](WaitFor { $rd.Text() -match '%session-changed' } 8000)
    @{ Proc = $pr; Reader = $rd }
}
function Stop-CC($c) {
    if (-not $c) { return }
    try { $c.Proc.StandardInput.Close() } catch { }
    if (-not $c.Proc.WaitForExit(3000)) { Stop-Process -Id $c.Proc.Id -Force -EA SilentlyContinue }
}

Write-Host "`n=== #798 stage 2: moves between two sessions of one shared server ===" -ForegroundColor Cyan
$procs = @(); $ccA = $null; $ccB = $null
try {
    Write-Host "`n-- move-window --" -ForegroundColor Yellow
    Two 'A'; Two 'B'
    $pids = ServerPids
    Check ($pids.Count -eq 1) "one shared server holds A and B" "pids=$($pids -join ',')"
    $wid = WinId '=A:1'; $pane = Panes '=A:1'; $ppid = PanePid '=A:1'
    $r = Run move-window -s '=A:1' -t '=B:5'
    Check ($r.Rc -eq 0 -and $r.Out -eq '') "CLI move-window -s A:1 -t B:5 exits 0, silent" "rc=$($r.Rc) '$($r.Out)'"
    Check ((Wins 'A') -notmatch [regex]::Escape($wid)) "A no longer has $wid" (Wins 'A')
    Check ((WinId '=B:5') -eq $wid) "B:5 is the same window $wid" "B:5=$(WinId '=B:5') $(Wins 'B')"
    Check ((Panes '=B:5') -eq $pane -and (PanePid '=B:5') -eq $ppid) "its pane keeps its id $pane and process $ppid" "$(Panes '=B:5') pid $(PanePid '=B:5')"
    Check (Alive '=B:5' "moved-$tag") "the moved pane still runs and answers in B" (P capture-pane -p -t '=B:5' | Select-Object -Last 3)
    Check ((Cur 'B') -eq '5') "without -d B selects the moved window" "B current=$(Cur 'B')"
    Check ((Cur 'A') -eq '0') "A keeps its current window" "A current=$(Cur 'A')"
    Check (((ServerPids) -join ',') -eq ($pids -join ',')) "still the same one server process" "$((ServerPids) -join ',')"

    $wid2 = WinId '=A:2'
    $r = Run move-window -d -s '=A:2' -t '=B:'
    Check ($r.Rc -eq 0 -and (WinId '=B:3') -eq $wid2) "move-window -d -t B: takes B's first free index (3: B has 0 1 2 5)" "rc=$($r.Rc) '$($r.Out)' $(Wins 'B')"
    Check ((Cur 'B') -eq '5') "-d leaves B's current window alone" "B current=$(Cur 'B')"

    $wa = Wins 'A'; $wb = Wins 'B'
    $r = Run move-window -s '=A:0' -t '=B:0'
    Check ($r.Rc -eq 1 -and $r.Out -match 'index in use: 0') "an occupied index without -k: index in use: 0" "rc=$($r.Rc) '$($r.Out)'"
    Check ((Wins 'A') -eq $wa -and (Wins 'B') -eq $wb) "and nothing moved" "A $(Wins 'A') B $(Wins 'B')"
    $r = Run move-window -s '=A:9' -t '=B:7'
    Check ($r.Rc -eq 1 -and $r.Out -match "can't find window: 9") "a source that names no window: can't find window: 9" "rc=$($r.Rc) '$($r.Out)'"
    Check ((Wins 'A') -eq $wa -and (Wins 'B') -eq $wb) "and nothing moved" "A $(Wins 'A') B $(Wins 'B')"
    $old = WinId '=B:2'; $mv = WinId '=A:0'
    $r = Run move-window -k -s '=A:0' -t '=B:2'
    Check ($r.Rc -eq 0 -and (WinId '=B:2') -eq $mv -and (Wins 'B') -notmatch [regex]::Escape("$old`:")) "-k kills B:2 and puts A's window there" "rc=$($r.Rc) '$($r.Out)' $(Wins 'B')"
    Check (-not (Has 'A')) "A's last window moved away, so A ended (tmux)" "ls=$((P ls -F '#{session_name}') -join ',')"
    Check (Has 'B') "B is still there" ""

    Write-Host "`n-- move-window, aliases, lines, hooks --" -ForegroundColor Yellow
    Two 'C'
    P set-hook -t '=B' window-linked 'set @wlinked yes' | Out-Null
    P set-hook -t '=C' window-unlinked 'set @wunlinked yes' | Out-Null
    $wid = WinId '=C:1'
    $o = Send-Line 'C' 'movew -s C:1 -t B:8'
    Check ($o -notmatch 'ERROR|unknown') "a line on C's listener (alias movew) is served" ($o -replace "`n", '\n')
    Check (WaitFor { (WinId '=B:8') -eq $wid }) "and C:1 moved to B:8" (Wins 'B')
    Check (WaitFor { (One show -v -t '=B' '@wlinked') -eq 'yes' }) "window-linked fires in B" "'$(One show -v -t '=B' '@wlinked')'"
    Check (WaitFor { (One show -v -t '=C' '@wunlinked') -eq 'yes' }) "window-unlinked fires in C" "'$(One show -v -t '=C' '@wunlinked')'"
    $wid = WinId '=C:2'
    $o = Send-Line 'B' 'move-window -s C:2 -t :9'
    Check ((WinId '=B:9') -eq $wid) "a line on B's listener with -s C:2 -t :9 pulls C's window in" "'$($o -replace "`n", '\n')' $(Wins 'B')"

    Write-Host "`n-- swap-window --" -ForegroundColor Yellow
    Two 'D'
    $wd1 = WinId '=D:1'; $wb1 = WinId '=B:1'; $curB = Cur 'B'
    $r = Run swap-window -s '=D:1' -t '=B:1'
    Check ($r.Rc -eq 0 -and (WinId '=B:1') -eq $wd1 -and (WinId '=D:1') -eq $wb1) "swap-window -s D:1 -t B:1 trades $wd1 and $wb1" "rc=$($r.Rc) '$($r.Out)' D $(Wins 'D') B $(Wins 'B')"
    Check ((Cur 'D') -eq '0' -and (Cur 'B') -eq $curB) "without -d neither current window moves (tmux)" "D=$(Cur 'D') B=$(Cur 'B')"
    $r = Run swap-window -d -s '=D:2' -t '=B:1'
    Check ($r.Rc -eq 0 -and (Cur 'D') -eq '2' -and (Cur 'B') -eq '1') "-d selects the source index in D and the target in B (tmux)" "rc=$($r.Rc) D=$(Cur 'D') B=$(Cur 'B')"
    Check (Alive '=D:2' "swapped-$tag") "the pane swapped into D still runs" ""

    Write-Host "`n-- join-pane, move-pane, swap-pane, break-pane --" -ForegroundColor Yellow
    Two 'E'; One-Window 'F'
    $p = ((Panes '=E:0') -split ' ')[1]; $ppid = PanePid $p
    $r = Run join-pane -s '=E:0.1' -t '=F:0'
    Check ($r.Rc -eq 0 -and $r.Out -eq '') "CLI join-pane -s E:0.1 -t F:0 exits 0, silent" "rc=$($r.Rc) '$($r.Out)'"
    Check ((Panes '=F:0') -match [regex]::Escape($p) -and (Panes '=E:0') -notmatch [regex]::Escape($p)) "$p is in F:0 now, not in E:0" "F:0 $(Panes '=F:0') E:0 $(Panes '=E:0')"
    Check ((PanePid $p) -eq $ppid) "it keeps its process $ppid" "$(PanePid $p)"
    Check (Alive '=F:0.1' "joined-$tag") "and answers in F" ""
    $last = Panes '=E:1'; $wE1 = WinId '=E:1'
    $r = Run move-pane -s '=E:1' -t '=F:0'
    Check ($r.Rc -eq 0 -and (Panes '=F:0') -match [regex]::Escape($last)) "move-pane -s E:1 -t F:0 moves E:1's only pane" "rc=$($r.Rc) '$($r.Out)' F $(Panes '=F:0')"
    Check ((Wins 'E') -notmatch [regex]::Escape($wE1)) "E:1 had no pane left, so it went" (Wins 'E')
    $o = Send-Line 'E' "join-pane -d -s E:2 -t F:0"
    Check ((Wins 'E') -notmatch '(^| )2:' -and (One display -p -t '=F:0' '#{window_panes}') -eq '4') "a join-pane line on E's listener whose -t is F runs in F" "'$($o -replace "`n", '\n')' E $(Wins 'E') F $(Wins 'F')"
    $pE = ((Panes '=E:0') -split ' ')[0]; $pF = ((Panes '=F:0') -split ' ')[0]
    $r = Run swap-pane -s '=E:0.0' -t "=F:0.0"
    Check ($r.Rc -eq 0 -and ((Panes '=E:0') -split ' ')[0] -eq $pF -and (Panes '=F:0') -match "^$([regex]::Escape($pE)) ") "swap-pane -s E:0.0 -t F:0.0 trades $pE and $pF" "rc=$($r.Rc) '$($r.Out)' E $(Panes '=E:0') F $(Panes '=F:0')"
    $bp = ((Panes '=F:0') -split ' ')[1]
    $r = Run break-pane -d -P -F '#{session_name}:#{window_index}:#{window_name}' -n broke -s "=F:0.1" -t '=E:7'
    Check ($r.Rc -eq 0 -and $r.Out -eq 'E:7:broke' -and (Panes '=E:7') -eq $bp) "break-pane -s F:0.1 -t E:7 -n broke -P prints E:7:broke" "rc=$($r.Rc) '$($r.Out)' E:7 $(Panes '=E:7')"
    Check (Alive '=E:7' "broke-$tag") "the broken out pane answers in E" ""
    $r = Run join-pane -s '=E:9.0' -t '=F:0'
    Check ($r.Rc -eq 1 -and $r.Out -match "can't find") "join-pane from a window that is not there: an error" "rc=$($r.Rc) '$($r.Out)'"

    Write-Host "`n-- control clients of both sessions --" -ForegroundColor Yellow
    Two 'G'; Two 'H'
    $ccA = Start-CC 'G'; $ccB = Start-CC 'H'
    $mA = $ccA.Reader.Text().Length; $mB = $ccB.Reader.Text().Length
    $wid = WinId '=G:2'; $n = $wid.TrimStart('@')
    P move-window -s '=G:2' -t '=H:6' | Out-Null
    Check (WaitFor { $ccB.Reader.Text().Substring($mB) -match "%window-add @$n\b" }) "H's -CC client hears %window-add $wid" ($ccB.Reader.Text().Substring($mB) -replace "`r?`n", ' | ')
    Check (WaitFor { $ccA.Reader.Text().Substring($mA) -match "%window-close @$n\b" }) "G's -CC client hears %window-close $wid" ($ccA.Reader.Text().Substring($mA) -replace "`r?`n", ' | ')
    $mA = $ccA.Reader.Text().Length; $mB = $ccB.Reader.Text().Length
    P swap-pane -s '=G:0.0' -t '=H:0.0' | Out-Null
    Start-Sleep -Milliseconds 600
    Check ($ccB.Reader.Text().Substring($mB) -notmatch '%window-(add|close)' -and $ccA.Reader.Text().Substring($mA) -notmatch '%window-(add|close)') "a swap-pane announces no window coming or going" "G: $($ccA.Reader.Text().Substring($mA) -replace "`r?`n", ' | ') H: $($ccB.Reader.Text().Substring($mB) -replace "`r?`n", ' | ')"
    Stop-CC $ccA; Stop-CC $ccB; $ccA = $null; $ccB = $null

    Write-Host "`n-- attached clients: a binding, the prompt, a session that ends --" -ForegroundColor Yellow
    Two 'I'; Two 'J'
    P bind -n F8 'move-window -t J:9' | Out-Null
    P bind -n F9 'join-pane -s J:1 -t :0' | Out-Null
    $proc = Start-Process -FilePath $Exe -ArgumentList "-L", $ns, "attach", "-t", "=I" -PassThru; $procs += $proc
    Check (WaitFor { (Att 'I') -eq '1' } 10000) "a client is attached to I" "I=$(Att 'I')"
    Start-Sleep -Milliseconds 800
    P select-window -t '=I:2' | Out-Null
    $wid = WinId '=I:2'
    & $injector $proc.Id "{F8}" | Out-Null
    Check (WaitFor { (WinId '=J:9') -eq $wid }) "a binding's move-window -t J:9 moves I's CURRENT window (tmux), not J's" "J $(Wins 'J') I $(Wins 'I') msg=$(SM 'I')"
    Check ((SM 'I') -notmatch 'not supported') "no 'not supported' message" (SM 'I')
    $pj = Panes '=J:1'
    & $injector $proc.Id "{F9}" | Out-Null
    Check (WaitFor { (Panes '=I:0') -match [regex]::Escape($pj) }) "a binding's join-pane -s J:1 pulls J's pane into I:0" "I:0 $(Panes '=I:0') msg=$(SM 'I')"
    $wid = WinId '=I:1'
    & $injector $proc.Id "^b{SLEEP:400}:{SLEEP:300}move-window -s :1 -t J:7{ENTER}" | Out-Null
    Check (WaitFor { (WinId '=J:7') -eq $wid }) "the prompt's move-window -s :1 -t J:7 runs" "J $(Wins 'J') msg=$(SM 'I')"
    Check ((Att 'I') -eq '1') "the client stays attached to I" "I=$(Att 'I')"
    P move-window -s '=I:0' -t '=J:3' | Out-Null
    Check (WaitFor { -not (Has 'I') }) "moving I's last window ends I" "ls=$((P ls -F '#{session_name}') -join ',')"
    Check (WaitFor { $proc.HasExited } 8000) "and I's attached client leaves, as for any session that ends" "exited=$($proc.HasExited)"
    Check (Alive '=J:3' "fromI-$tag") "the window I lost still runs in J" ""
    # Known gap, recorded, not checked: a command run INSIDE a moved pane with
    # no -t still goes to the session the pane started in, because the CLI
    # picks its session from the pane's $TMUX (the port of that session) and
    # psmux does not read TMUX_PANE for routing (tmux finds the pane's current
    # session through TMUX_PANE). When that session is gone the CLI falls back
    # to the most recent session, as outside psmux.
    $out2 = Join-Path $data "inpane2-$tag.txt"
    Two 'I2'
    P move-window -s '=I2:1' -t '=J:8' | Out-Null
    P send-keys -t '=J:8' "`"$Exe`" display -p `"#{session_name}`" > `"$out2`" 2>&1" Enter | Out-Null
    [void](WaitFor { (Test-Path $out2) -and ((Get-Content $out2 -Raw -EA SilentlyContinue) -match '\S') } 8000)
    $txt = "$(Get-Content $out2 -Raw -EA SilentlyContinue)".Trim()
    Write-Host "  [INFO] display -p inside a pane moved from I2 to J answers '$txt' (tmux: J; known gap)" -ForegroundColor DarkGray

    Write-Host "`n-- session groups --" -ForegroundColor Yellow
    Two 'K'
    P new-session -d -t '=K' -s 'K2' | Out-Null
    [void](WaitFor { Has 'K2' })
    # A group's windows are one list with one set of numbers (master gave K
    # 0 1 2 and K2 0 5 8 after these two).
    P new-window -d -t '=K2:6' | Out-Null
    P move-window -s '=K2:2' -t '=K2:4' | Out-Null
    Check ((Wins 'K') -eq (Wins 'K2') -and (Wins 'K') -match '(^| )4:.* 6:') "new-window and move-window in K2 number K's windows the same" "K $(Wins 'K') K2 $(Wins 'K2')"
    $r = Run move-window -s '=K:1' -t '=K2:8'
    Check ($r.Rc -eq 1 -and $r.Out -match 'sessions are grouped') "move-window between two sessions of one group: sessions are grouped" "rc=$($r.Rc) '$($r.Out)'"
    $r = Run swap-window -s '=K:1' -t '=K2:2'
    Check ($r.Rc -eq 1 -and $r.Out -match "can't move window, sessions are grouped") "swap-window between them: can't move window, sessions are grouped" "rc=$($r.Rc) '$($r.Out)'"
    $wid = WinId '=B:9'
    $r = Run move-window -s '=B:9' -t '=K2:8'
    Check ($r.Rc -eq 0 -and (WinId '=K2:8') -eq $wid -and (WinId '=K:8') -eq $wid) "move-window from B into the group: both K and K2 show it" "rc=$($r.Rc) '$($r.Out)' K $(Wins 'K') K2 $(Wins 'K2')"
    $p = Panes '=K:8'
    $r = Run join-pane -s '=K2:8' -t '=B:0'
    Check ($r.Rc -eq 0 -and (Panes '=B:0') -match [regex]::Escape($p) -and (Wins 'K') -notmatch ([regex]::Escape($wid) + ':')) "join-pane out of the group: the window leaves K and K2" "rc=$($r.Rc) '$($r.Out)' K $(Wins 'K') K2 $(Wins 'K2')"
    Check ((Wins 'K') -eq (Wins 'K2')) "K and K2 still show the same windows" "K $(Wins 'K') K2 $(Wins 'K2')"

    Write-Host "`n-- two shared servers (two -L namespaces) --" -ForegroundColor Yellow
    P2 new-session -d -s X -x 120 -y 30 | Out-Null
    [void](WaitFor { P2 has-session -t '=X' | Out-Null; $LASTEXITCODE -eq 0 })
    $xw = ((P2 list-windows -t '=X' -F '#{window_id}') -join ' ').Trim()
    $wb = Wins 'B'
    $r = Run move-window -s '=B:1' -t '=X:4'
    Check ($r.Rc -eq 1 -and $r.Out -match "can't find session|no server running") "a session of another namespace is not reachable (tmux cannot cross servers either)" "rc=$($r.Rc) '$($r.Out)'"
    $r = Run join-pane -s '=B:0' -t '=X:0'
    Check ($r.Rc -eq 1) "join-pane into another namespace's session fails" "rc=$($r.Rc) '$($r.Out)'"
    Check ((Wins 'B') -eq $wb) "B is unchanged" "$wb -> $(Wins 'B')"
    Check ((((P2 list-windows -t '=X' -F '#{window_id}') -join ' ').Trim()) -eq $xw) "X in the other namespace is unchanged" ""
    P2 new-session -d -s Y -x 120 -y 30 | Out-Null
    [void](WaitFor { P2 has-session -t '=Y' | Out-Null; $LASTEXITCODE -eq 0 })
    P2 new-window -d -t '=Y:1' | Out-Null
    $yw = ((P2 display -p -t '=Y:1' '#{window_id}') -join '').Trim()
    $o = ((P2 move-window -s '=Y:1' -t '=X:5') -join "`n").Trim()
    Check (((P2 display -p -t '=X:5' '#{window_id}') -join '').Trim() -eq $yw) "inside the second namespace a move between its sessions works too" "'$o'"

    Write-Host "`n-- the default mode is unchanged --" -ForegroundColor Yellow
    D new-session -d -s A -x 120 -y 30 | Out-Null
    D new-window -d -t '=A:1' | Out-Null
    D new-session -d -s B -x 120 -y 30 | Out-Null
    [void](WaitFor { D has-session -t '=B' | Out-Null; $LASTEXITCODE -eq 0 })
    $o = ((D move-window -s '=A:1' -t '=B:5') -join "`n").Trim(); $rc = $LASTEXITCODE
    Check ($rc -eq 1 -and $o -match 'cross-session move-window is not supported') "per session servers keep their refusal" "rc=$rc '$o'"
} finally {
    foreach ($pr in $procs) { if ($pr -and -not $pr.HasExited) { Stop-Process -Id $pr.Id -Force -EA SilentlyContinue } }
    Stop-CC $ccA; Stop-CC $ccB
    P kill-server | Out-Null
    P2 kill-server | Out-Null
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
