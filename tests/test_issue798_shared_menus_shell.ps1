# #798 round 22: run-shell, if-shell on a listener, wait-for, pipe-pane,
# display-menu, display-popup, choose-buffer and customize-mode on the shared
# server (PSMUX_SERVER_MODE=shared).
#
# Before this, a line on a session's listener (a script, a hook's command
# sent there, a sourced file's job) for any of them answered
# `unknown command: <name>`, and so did the CLI's pipe-pane and display-popup;
# an attached client's binding, prompt or menu put `not supported in shared
# server mode yet: <name>` on the status line.
#
# tmux: run-shell and if-shell run their shell command as the target session
# (formats, environment); wait-for channels are the server's (cmd-wait-for.c
# keeps one static table); pipe-pane pipes the target pane; display-menu,
# display-popup and customize-mode open on the client; choose-buffer lists the
# server's buffers, which every session shares.
#
# Each scenario runs in the default mode too, where a per session server can
# show it, and the answers must be the same.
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

$injector = Join-Path $env:TEMP "psmux_shared_menus_shell_injector.exe"
if (-not (Test-Path $injector)) {
    $csc = "C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe"
    & $csc /nologo /optimize "/out:$injector" (Join-Path $PSScriptRoot "injector.cs") 2>&1 | Out-Null
}

$saved = @{ PSMUX_DATA_DIR = $env:PSMUX_DATA_DIR; PSMUX_SERVER_MODE = $env:PSMUX_SERVER_MODE; PSMUX_CONFIG_FILE = $env:PSMUX_CONFIG_FILE; PSMUX_RUN_NOPAUSE = $env:PSMUX_RUN_NOPAUSE; PATH = $env:PATH }
foreach ($v in 'TMUX', 'TMUX_PANE', 'PSMUX_TARGET_SESSION', 'PSMUX_SESSION_NAME', 'SHELL') { Remove-Item "Env:\$v" -EA SilentlyContinue }
Remove-Item Env:\PSMUX_DATA_DIR -EA SilentlyContinue
Remove-Item Env:\PSMUX_SERVER_MODE -EA SilentlyContinue
$defaultBefore = (& $Exe ls 2>&1 | Out-String).Trim()

$tag = Get-Random
$ns = "mshsh$tag"; $nsd = "mshdf$tag"
$data = Join-Path $env:TEMP "psmux_$ns"
New-Item -ItemType Directory $data -Force | Out-Null
$env:PSMUX_DATA_DIR = $data
$env:PSMUX_RUN_NOPAUSE = "1"
# A job's `psmux` must be this build.
$env:PATH = (Split-Path $Exe) + ";" + $env:PATH
$files = Join-Path $data "files"
New-Item -ItemType Directory $files -Force | Out-Null
$dirA = Join-Path $data "dirA"; $dirB = Join-Path $data "dirB"
New-Item -ItemType Directory $dirA, $dirB -Force | Out-Null
$cfg = Join-Path $data "c.conf"
Set-Content $cfg @('set -g default-shell cmd.exe', 'set -g display-time 15000') -Encoding ASCII
$env:PSMUX_CONFIG_FILE = $cfg

function P { $env:PSMUX_SERVER_MODE = "shared"; & $Exe -L $ns @args 2>&1 }
function D { Remove-Item Env:\PSMUX_SERVER_MODE -EA SilentlyContinue; & $Exe -L $nsd @args 2>&1 }
function One { ((P @args) -join "`n").Trim() }
function DOne { ((D @args) -join "`n").Trim() }
function G($s, $opt) { ((P show -gv -t "=$s" $opt) -join '').Trim() }
function SOpt($s, $opt) { ((P show -v -t "=$s" $opt) -join '').Trim() }
function DG($s, $opt) { ((D show -gv -t "=$s" $opt) -join '').Trim() }
function Has($s) { P has-session -t "=$s" | Out-Null; $LASTEXITCODE -eq 0 }
function Att($s) { ((P display -p -t "=$s" '#{session_attached}') -join '').Trim() }
function Msg($s) { $d = ((P dump-state -t "=$s") -join ''); if ($d -match '"status_message":"([^"]*)"') { $Matches[1] } else { '' } }
function WaitFor([scriptblock]$cond, [int]$ms = 8000) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt $ms) { if (& $cond) { return $true }; Start-Sleep -Milliseconds 150 }
    return $false
}
function Send-Line([string]$n, [string]$session, [string]$line, [int]$readMs = 6000) {
    $base = "$($n)__$session"
    $port = (Get-Content (Join-Path $data "$base.port") -Raw -EA SilentlyContinue)
    $key = (Get-Content (Join-Path $data "$base.key") -Raw -EA SilentlyContinue)
    if (-not $port -or -not $key) { return "<no port file $base>" }
    $c = [Net.Sockets.TcpClient]::new()
    try {
        if (-not $c.ConnectAsync('127.0.0.1', [int]$port.Trim()).Wait(3000)) { return '<no connect>' }
        $s = $c.GetStream(); $s.ReadTimeout = $readMs
        $b = [Text.Encoding]::UTF8.GetBytes("AUTH $($key.Trim())`n$line`n")
        $s.Write($b, 0, $b.Length)
        try { ([IO.StreamReader]::new($s).ReadToEnd()).Trim() } catch { '<read timeout>' }
    } finally { $c.Close() }
}
function L($session, $line) { Send-Line $ns $session $line }
function DL($session, $line) { Send-Line $nsd $session $line }
function Body($reply) { (($reply -replace '^OK\s*', '') -replace "`r", '').Trim() }

Add-Type -TypeDefinition @"
public class R22MenusReader {
    readonly System.Text.StringBuilder buf = new System.Text.StringBuilder();
    public R22MenusReader(System.Diagnostics.Process p) {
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

Write-Host "`n=== #798: run-shell, if-shell, wait-for, pipe-pane, menus, popups, choose-buffer, customize-mode on the shared server ===" -ForegroundColor Cyan
$proc = $null; $cc = $null
try {
    P new-session -d -s A -x 120 -y 30 -c $dirA | Out-Null
    P new-session -d -s B -x 120 -y 30 -c $dirB | Out-Null
    D new-session -d -s A -x 120 -y 30 -c $dirA | Out-Null
    Check (WaitFor { (Has A) -and (Has B) }) "shared sessions A and B exist" ""
    $pa = One display -p -t '=A' '#{pid}'; $pb = One display -p -t '=B' '#{pid}'
    Check ($pa -and $pa -eq $pb) "in one shared server" "A=$pa B=$pb"

    Write-Host "`n-- run-shell as a line on a session's listener --" -ForegroundColor Yellow
    $ra = L A 'run-shell "echo rs-#{session_name}"'
    $rb = L B 'run-shell "echo rs-#{session_name}"'
    $rd = DL A 'run-shell "echo rs-#{session_name}"'
    Check ((Body $ra) -eq 'rs-A') "on A's listener it runs as A" $ra
    Check ((Body $rb) -eq 'rs-B') "on B's listener it runs as B" $rb
    Check ((Body $ra) -eq (Body $rd)) "as in the default mode" "default '$rd'"
    # The job's own psmux reaches the session it ran for (its environment).
    # (Jobs run in PowerShell, where a bare @name is splatting: quote it.)
    $ra = L A "run-shell `"psmux display -p 'job-##S'`""
    $rb = L B "run-shell `"psmux display -p 'job-##S'`""
    Check ((Body $ra) -match 'job-A' -and (Body $rb) -match 'job-B') "a job's psmux talks to its own session" "A='$ra' B='$rb'"
    $ra = L A "run-shell `"psmux set -g '@fromjob' #{session_name}`""
    Check (WaitFor { (G B '@fromjob') -eq 'A' }) "a job's set -g reaches every session" "B=$(G B '@fromjob')"
    $ra = L A 'run-shell -b "exit 0"'
    Check ((Body $ra) -notmatch 'unknown') "run-shell -b is served" $ra

    Write-Host "`n-- if-shell as a line on a session's listener --" -ForegroundColor Yellow
    $r = L A 'if-shell "exit 0" "set @ifline yes" "set @ifline no"'
    $rd = DL A 'if-shell "exit 0" "set @ifline yes" "set @ifline no"'
    Check ((Body $r) -notmatch 'unknown' -and (SOpt A '@ifline') -eq 'yes') "the true branch runs in A" "'$r' @ifline=$(SOpt A '@ifline')"
    Check ((SOpt B '@ifline') -ne 'yes') "and not in B" (SOpt B '@ifline')
    Check ((Body $r) -eq (Body $rd)) "answered as in the default mode" "default '$rd'"
    $r = L B 'if-shell "exit 1" "set @ifl2 yes" "set @ifl2 no"'
    Check ((SOpt B '@ifl2') -eq 'no') "the false branch runs in B" "'$r' $(SOpt B '@ifl2')"
    $r = L A 'if-shell -F "#{==:#{session_name},A}" "set @iff yes"'
    Check ((SOpt A '@iff') -eq 'yes') "-F reads A's formats" "'$r' $(SOpt A '@iff')"
    $before = One list-windows -t '=B' -F '#{window_index}'
    $r = L A 'if-shell "exit 0" "link-window -s A:0 -t B:7"'
    $after = One list-windows -t '=B' -F '#{window_index}'
    Check ((Body $r) -match 'unknown command: link-window') "a branch the shared server does not run refuses the line" $r
    Check ($before -eq $after) "and runs nothing" "before=$before after=$after"
    $r = L A 'if-shell "exit 1" "set @x 1" "unlink-window -t B:0"'
    Check ((Body $r) -match 'unknown command: unlink-window') "the false branch is checked too" $r
    $r = L A 'set -g @gbefore 1 ; if-shell "exit 0" "link-window -s A:0 -t B:7"'
    Check ((Body $r) -match 'unknown command' -and (G B '@gbefore') -ne '1') "a list with such an if-shell is refused as a whole" "'$r' gbefore=$(G B '@gbefore')"

    Write-Host "`n-- wait-for --" -ForegroundColor Yellow
    foreach ($w in 'wait-for -L r22ch', 'wait-for -U r22ch', 'wait-for -S r22ch', 'wait-for r22ch') {
        $r = L A $w; $rd = DL A $w
        Check ((Body $r) -notmatch 'unknown' -and (Body $r) -eq (Body $rd)) "'$w' on a listener is served as in the default mode" "shared '$r' default '$rd'"
    }
    $o = One wait-for -S -t '=B' r22ch; $rc = $LASTEXITCODE
    $od = DOne wait-for -S -t '=A' r22ch; $drc = $LASTEXITCODE
    Check ($rc -eq 0 -and $o -eq '' -and $rc -eq $drc -and $o -eq $od) "CLI wait-for -S as in the default mode" "shared rc=$rc '$o' default rc=$drc '$od'"
    # `wait-for ch` blocks until `-S ch` in both modes (PR #968), and the
    # shared server's channel is the server's: a -S through B wakes A's waiter.
    $env:PSMUX_SERVER_MODE = "shared"
    $ws = Start-Process $Exe -ArgumentList '-L', $ns, 'wait-for', '-t', '=A', 'r22none' -PassThru -WindowStyle Hidden
    Remove-Item Env:\PSMUX_SERVER_MODE -EA SilentlyContinue
    $wd = Start-Process $Exe -ArgumentList '-L', $nsd, 'wait-for', '-t', '=A', 'r22none' -PassThru -WindowStyle Hidden
    $pendS = -not $ws.WaitForExit(1500); $pendD = -not $wd.WaitForExit(100)
    $null = One wait-for -S -t '=B' r22none
    $null = DOne wait-for -S -t '=A' r22none
    $doneS = $ws.WaitForExit(5000); $doneD = $wd.WaitForExit(5000)
    Check ($pendS -and $pendD -and $doneS -and $doneD -and $ws.ExitCode -eq 0 -and $wd.ExitCode -eq 0) "wait-for blocks until -S as in the default mode; a -S through B wakes A's waiter" "pending shared=$pendS default=$pendD released shared=$doneS default=$doneD"
    foreach ($w in $ws, $wd) { if (-not $w.HasExited) { $w.Kill() } }

    Write-Host "`n-- pipe-pane --" -ForegroundColor Yellow
    $logA = Join-Path $files 'pipeA.log'; $logB = Join-Path $files 'pipeB.log'
    $r = L A "pipe-pane -o `"cat > '$logA'`""
    Check ((Body $r) -notmatch 'unknown' -and (Body $r) -eq '') "pipe-pane on A's listener is accepted" $r
    $o = One pipe-pane -t '=B' "cat > '$logB'"; $rc = $LASTEXITCODE
    Check ($rc -eq 0 -and $o -notmatch 'unknown') "pipe-pane -t B from the CLI is accepted" "rc=$rc '$o'"
    P send-keys -t '=A' 'echo PIPE_MARK_A' Enter | Out-Null
    P send-keys -t '=B' 'echo PIPE_MARK_B' Enter | Out-Null
    $txt = { (Get-Content $args[0] -Raw -EA SilentlyContinue) }
    Check (WaitFor { (& $txt $logA) -match 'PIPE_MARK_A' }) "A's output reaches A's pipe" (& $txt $logA)
    Check (WaitFor { (& $txt $logB) -match 'PIPE_MARK_B' }) "B's output reaches B's pipe" (& $txt $logB)
    Check ((& $txt $logA) -notmatch 'PIPE_MARK_B' -and (& $txt $logB) -notmatch 'PIPE_MARK_A') "each pipe has only its own pane" ""
    $r = L A "pipe-pane -o `"cat > '$logA'`""
    Start-Sleep -Milliseconds 300
    $len = (Get-Item $logA).Length
    P send-keys -t '=A' 'echo AFTER_TOGGLE' Enter | Out-Null
    Start-Sleep -Milliseconds 1500
    Check ((& $txt $logA) -notmatch 'AFTER_TOGGLE') "pipe-pane -o again closes A's pipe" "len $len -> $((Get-Item $logA).Length)"
    $o = One pipe-pane -t '=B'
    $bad = One pipe-pane -t '=A' "cat > 'Z:\no\such\dir\x.log'"; $rc = $LASTEXITCODE
    $dbad = DOne pipe-pane -t '=A' "cat > 'Z:\no\such\dir\x.log'"; $drc = $LASTEXITCODE
    Check ($rc -eq $drc -and $bad -eq $dbad) "a sink that cannot open answers as in the default mode" "shared rc=$rc '$bad' default rc=$drc '$dbad'"

    Write-Host "`n-- display-popup, display-menu, choose-buffer, customize-mode on a listener and the CLI --" -ForegroundColor Yellow
    $popA = Join-Path $files 'popA.txt'
    $r = L A "display-popup -E `"echo pop-%PSMUX_TARGET_SESSION%> $popA`""
    Check ((Body $r) -notmatch 'unknown') "display-popup on A's listener is served" $r
    Check (WaitFor { Test-Path $popA }) "its command ran" ""
    $popB = Join-Path $files 'popB.txt'
    $o = One display-popup -t '=B' -E "echo x> $popB"; $rc = $LASTEXITCODE
    Check ($rc -eq 0 -and $o -notmatch 'unknown') "display-popup -t B from the CLI is served" "rc=$rc '$o'"
    Check (WaitFor { Test-Path $popB }) "its command ran" ""
    # On B, which no client shows: the overlay stays open there, as in the
    # default mode, where nobody is attached to close it.
    $dumpB = { ((P dump-state -t '=B') -join '') }
    $dumpD = { ((D dump-state -t '=A') -join '') }
    foreach ($pair in @(@('display-menu -T t item a "set @menu1 yes"', '"menu_active":true'), @('customize-mode', '"customize_active":true'))) {
        $line = $pair[0]
        $r = Send-Line $ns 'B' $line; $rd = DL A $line
        Check ((Body $r) -notmatch 'unknown' -and (Body $r) -eq (Body $rd)) "'$line' on a listener is served as in the default mode" "shared '$r' default '$rd'"
        Check ((& $dumpB).Contains($pair[1]) -and (& $dumpD).Contains($pair[1])) "and it opens ($($pair[1])) in both modes" ""
    }
    P set-buffer -b r22buf -t '=B' 'from-B' | Out-Null
    $r = L A 'choose-buffer'
    Check ((Body $r) -match 'r22buf') "choose-buffer on A lists the buffer B set (one set per server)" $r
    D set-buffer -b r22buf -t '=A' 'from-B' | Out-Null
    $rd = DL A 'choose-buffer'
    Check ((Body $r) -eq (Body $rd)) "listed as in the default mode" "shared '$r' default '$rd'"

    Write-Host "`n-- a hook --" -ForegroundColor Yellow
    P set-hook -t '=A' after-rename-window "run-shell `"psmux set -g '@hookrun' #{session_name}`"" | Out-Null
    P rename-window -t '=A:0' hookren | Out-Null
    Check (WaitFor { (G B '@hookrun') -eq 'A' }) "a hook's run-shell runs as A" "B=$(G B '@hookrun') A=$(G A '@hookrun')"
    P set-hook -u -t '=A' after-rename-window | Out-Null
    P set-hook -t '=B' after-rename-window "if-shell `"exit 0`" `"set @hookif yes`"" | Out-Null
    P rename-window -t '=B:0' hookren2 | Out-Null
    Check (WaitFor { (SOpt B '@hookif') -eq 'yes' }) "a hook's if-shell runs its branch in B" (SOpt B '@hookif')
    P set-hook -u -t '=B' after-rename-window | Out-Null

    Write-Host "`n-- -CC control client --" -ForegroundColor Yellow
    $psi = New-Object System.Diagnostics.ProcessStartInfo $Exe
    $psi.Arguments = "-L $ns -CC attach -t =B"
    $psi.UseShellExecute = $false
    $psi.RedirectStandardInput = $true
    $psi.RedirectStandardOutput = $true
    $psi.CreateNoWindow = $true
    $psi.Environment['PSMUX_SERVER_MODE'] = 'shared'
    $cc = [System.Diagnostics.Process]::Start($psi)
    $ccr = [R22MenusReader]::new($cc)
    [void](WaitFor { $ccr.Text() -match '%session-changed' } 8000)
    $cc.StandardInput.WriteLine('run-shell "echo cc-#{session_name}"'); $cc.StandardInput.Flush()
    Check (WaitFor { $ccr.Text() -match 'cc-B' }) "-CC run-shell runs as B" $ccr.Text()
    $cc.StandardInput.WriteLine('if-shell "exit 0" "set @ccif yes"'); $cc.StandardInput.Flush()
    Check (WaitFor { (SOpt B '@ccif') -eq 'yes' }) "-CC if-shell runs its branch in B" (SOpt B '@ccif')
    # (pipe-pane is not a control mode command in the default mode either.)
    $cc.StandardInput.WriteLine('wait-for -S r22cc'); $cc.StandardInput.Flush()
    Start-Sleep -Milliseconds 500
    Check ($ccr.Text() -notmatch '%error') "with no %error" $ccr.Text()
    try { $cc.StandardInput.Close() } catch { }
    if (-not $cc.WaitForExit(3000)) { Stop-Process -Id $cc.Id -Force -EA SilentlyContinue }

    Write-Host "`n-- an attached client: bindings, menus, popups, the prompt --" -ForegroundColor Yellow
    $popK = Join-Path $files 'popK.txt'
    P bind -n F5 display-menu -T r22menu one a "set -g @menuk yes" two b "link-window -s A:0 -t B:8" | Out-Null
    P bind -n F6 display-popup -E "echo k> $popK" | Out-Null
    P bind -n F7 run-shell "psmux set -g '@bindrun' #{session_name}" | Out-Null
    P bind -n F8 if-shell "exit 0" "set @bindif yes" | Out-Null
    $proc = Start-Process -FilePath $Exe -ArgumentList "-L", $ns, "attach", "-t", "=A" -PassThru
    Check (WaitFor { (Att A) -eq '1' } 10000) "a client is attached to A" "A=$(Att A)"
    Start-Sleep -Milliseconds 800
    & $injector $proc.Id "{ESC}{SLEEP:300}" | Out-Null
    & $injector $proc.Id "{F5}{SLEEP:600}a" | Out-Null
    Check (WaitFor { (G A '@menuk') -eq 'yes' }) "a menu from a binding runs the item picked" "A=$(G A '@menuk') msg=$(Msg A)"
    Check (WaitFor { (G B '@menuk') -eq 'yes' }) "and the item's set -g reaches B" "B=$(G B '@menuk')"
    & $injector $proc.Id "{F5}{SLEEP:600}b" | Out-Null
    Check (WaitFor { (Msg A) -match 'not supported in shared server mode yet: link-window' }) "an item the shared server does not run says so" (Msg A)
    Check ((One list-windows -t '=B' -F '#{window_index}') -notmatch '8') "and runs nothing" ""
    & $injector $proc.Id "{F6}" | Out-Null
    Check (WaitFor { Test-Path $popK }) "a popup from a binding runs its command" "msg=$(Msg A)"
    & $injector $proc.Id "{F7}" | Out-Null
    Check (WaitFor { (G B '@bindrun') -eq 'A' }) "a binding's run-shell runs as A" "B=$(G B '@bindrun') msg=$(Msg A)"
    & $injector $proc.Id "{F8}" | Out-Null
    Check (WaitFor { (SOpt A '@bindif') -eq 'yes' }) "a binding's if-shell runs its branch" (SOpt A '@bindif')
    $logP = Join-Path $files 'pipeP.log'
    & $injector $proc.Id "^b{SLEEP:400}:{SLEEP:300}pipe-pane `"cat > '$logP'`"{ENTER}" | Out-Null
    Start-Sleep -Milliseconds 800
    P send-keys -t '=A' 'echo PROMPT_PIPE' Enter | Out-Null
    Check (WaitFor { (& $txt $logP) -match 'PROMPT_PIPE' }) "the prompt's pipe-pane pipes A's pane" "msg=$(Msg A)"
    P pipe-pane -t '=A' | Out-Null
    foreach ($c in 'wait-for -S r22p', 'choose-buffer', 'customize-mode') {
        P display-message -t '=A' -d 1 ' ' | Out-Null
        & $injector $proc.Id "{ESC}{SLEEP:200}^b{SLEEP:400}:{SLEEP:300}$c{ENTER}" | Out-Null
        Start-Sleep -Milliseconds 1200
        $m = Msg A
        Check ($m -notmatch 'not supported') "the prompt's $c is served" $m
        & $injector $proc.Id "{ESC}{SLEEP:200}q" | Out-Null
        Start-Sleep -Milliseconds 400
    }
    # customize-mode edits the server's options: escape-time is the first
    # option; Enter edits it, 7 is typed after its value, Enter sets it, d
    # puts the default back. Every session sees both.
    & $injector $proc.Id "{ESC}{SLEEP:200}^b{SLEEP:400}:{SLEEP:300}customize-mode{ENTER}{SLEEP:800}g{SLEEP:300}{ENTER}{SLEEP:400}7{SLEEP:400}{ENTER}" | Out-Null
    $et = { ((P show -sv -t "=$($args[0])" escape-time) -join '').Trim() }
    Check (WaitFor { (& $et A) -eq '107' -and (& $et B) -eq '107' }) "a customize-mode edit reaches A and B" "A=$(& $et A) B=$(& $et B) msg=$(Msg A)"
    & $injector $proc.Id "d" | Out-Null
    Check (WaitFor { (& $et A) -eq '10' -and (& $et B) -eq '10' }) "and its reset to the default too" "A=$(& $et A) B=$(& $et B)"
    & $injector $proc.Id "q" | Out-Null
    Start-Sleep -Milliseconds 300
    $dump = One dump-state -t '=A'
    Check ($dump -notmatch 'not supported') "no refusal left on the status line" ""

    Write-Host "`n-- the default mode is unchanged --" -ForegroundColor Yellow
    D new-session -d -s B2 -x 80 -y 20 | Out-Null
    $dpa = DOne display -p -t '=A' '#{pid}'; $dpb = DOne display -p -t '=B2' '#{pid}'
    Check ($dpa -and $dpb -and $dpa -ne $dpb) "default mode keeps one server per session" "A=$dpa B2=$dpb"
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
