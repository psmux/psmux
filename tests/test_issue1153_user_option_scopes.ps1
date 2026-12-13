# Issue #1153: `set -s @a`, `set -g @a` and `set @a` shared one table, so the
# last write replaced the other two and `set -u` cleared all of them.
#
# tmux 3.8 (7f2a35ad), one session, the same steps:
#   set -s @a V; set -g @a G; set @a S
#       show -sv -> V    show -gv -> G    show -v -> S    #{@a} -> V
#   set -u @a       clears the session's value only
#   set -a @c +S    appends to the session's own (empty) value: +S
#   set -o @o X     succeeds while only the global table holds @o
# format_find reads server, pane, window, global window, session, global
# session (format.c:4624-4634). Each session has its own table whose parent is
# the global one (cmd-new-session.c:273).
#
# Every route runs in the default mode and in PSMUX_SERVER_MODE=shared; the
# last part drives three sessions of one shared server.
#
# Isolation: private USERPROFILE, PSMUX_DATA_DIR and config, a unique -L
# namespace per case, cleanup by `-L <ns> kill-server` only. Set
# PSMUX_TEST_BIN to test another binary.

$ErrorActionPreference = "Continue"
$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }
$script:TestsPassed = 0; $script:TestsFailed = 0

function Write-Pass($msg) { Write-Host "  [PASS] $msg" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($msg) { Write-Host "  [FAIL] $msg" -ForegroundColor Red; $script:TestsFailed++ }
function Write-Head($msg) { Write-Host "`n--- $msg ---" -ForegroundColor Yellow }
function Is($name, $got, $want) {
    if ("$got" -ceq "$want") { Write-Pass "$name -> [$want]" } else { Write-Fail "$name gave [$got], expected [$want]" }
}

Write-Host "binary: $PSMUX ($(& $PSMUX -V))" -ForegroundColor Cyan
Get-ChildItem Env: | Where-Object Name -match '^(PSMUX_|TMUX)|^NO_COLOR$|^SHELL$' | ForEach-Object { Remove-Item "Env:$($_.Name)" }
$savedProfile = $env:USERPROFILE
$TAG  = [guid]::NewGuid().ToString('N').Substring(0, 6)
$root = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_uopt_" + $TAG)
New-Item -ItemType Directory -Force (Join-Path $root 'data') | Out-Null
$env:USERPROFILE = $root
$env:PSMUX_DATA_DIR = Join-Path $root 'data'
$emptyConf = Join-Path $root 'empty.conf'
$startConf = Join-Path $root 'start.conf'
$runConf = Join-Path $root 'run.conf'
'' | Set-Content $emptyConf
"set @cfg N`nset -s @cs V`nset -g @cg G" | Set-Content $startConf
"set -s @r V`nset -g @r G`nset @r S" | Set-Content $runConf
$env:PSMUX_CONFIG_FILE = $emptyConf

$namespaces = New-Object System.Collections.Generic.List[string]
$processes = New-Object System.Collections.Generic.List[object]
$script:ns = ''
function New-Ns($name) { $script:ns = "uop$name$TAG"; $namespaces.Add($script:ns) }
# Run psmux in the current namespace and return its trimmed output.
function P { (& $PSMUX -L $script:ns @args 2>&1 | Out-String).Trim() }
function Wait-Until([scriptblock]$cond, [int]$ms = 10000) {
    $deadline = (Get-Date).AddMilliseconds($ms)
    while ((Get-Date) -lt $deadline) { if (& $cond) { return $true }; Start-Sleep -Milliseconds 100 }
    [bool](& $cond)
}
function Start-Session($name) {
    P new-session -d -s $name | Out-Null
    $up = Wait-Until { & $PSMUX -L $script:ns has-session -t $name 2>$null; $LASTEXITCODE -eq 0 }
    if (-not $up) { Write-Fail "session $name never appeared" }
    $up
}
# The server, global session and session tables and the format, in one string.
# -A lets the session's own column show what it inherits, marked by `*`.
function Tables($session, $name) {
    $own = P show -qA -t $session $name
    $own = if ($own -match '^\S+\* (.*)$') { "($($Matches[1]))" } elseif ($own -match '^\S+ (.*)$') { $Matches[1] } else { '' }
    "s=$(P show -sqv -t $session $name) g=$(P show -gqv -t $session $name) own=$own fmt=$(P display -p -t $session "#{$name}")"
}
# Writes can arrive on another connection (a hook, a shared peer): poll.
function Is-Tables($what, $session, $name, $want) {
    $script:got = ''
    Wait-Until { $script:got = Tables $session $name; $script:got -ceq $want } 5000 | Out-Null
    Is "$what, $name in $session" $script:got $want
}
# One raw line on a one-shot connection, as a script talking TCP sends it.
function Tcp($session, $line) {
    $pf = Get-ChildItem -Recurse -Force $root -Filter "$($script:ns)__$session.port" | Select-Object -First 1
    $c = New-Object System.Net.Sockets.TcpClient
    $c.Connect('127.0.0.1', [int](Get-Content $pf.FullName -Raw).Trim())
    $st = $c.GetStream(); $st.ReadTimeout = 5000
    $sw = New-Object System.IO.StreamWriter($st, (New-Object System.Text.UTF8Encoding($false))); $sw.AutoFlush = $true
    $sr = New-Object System.IO.StreamReader($st)
    $sw.WriteLine("AUTH " + (Get-Content (Join-Path $pf.DirectoryName "$($script:ns)__$session.key") -Raw).Trim()); $null = $sr.ReadLine()
    $sw.WriteLine($line)
    $text = try { $sr.ReadToEnd() } catch { '' }
    $c.Close()
    $text.Trim()
}
# A control mode client attached to $session. The attach itself answers with
# a block, which is read here so that each line's own block comes next.
function Start-Control($session) {
    $psi = [System.Diagnostics.ProcessStartInfo]::new($PSMUX, "-L $($script:ns) -C attach-session -t $session")
    $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true
    $psi.RedirectStandardInput = $true; $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true
    $p = [System.Diagnostics.Process]::Start($psi)
    $processes.Add($p)
    $null = Read-Block $p
    $p
}
# Send one line and return the block it makes.
function Control($p, $line) {
    $p.StandardInput.Write("$line`n"); $p.StandardInput.Flush()
    Read-Block $p
}
# The next block as "end: body" or "error: body".
function Read-Block($p) {
    $body = @(); $in = $false
    $deadline = (Get-Date).AddSeconds(10)
    while ((Get-Date) -lt $deadline) {
        $read = $p.StandardOutput.ReadLineAsync()
        if (-not $read.Wait(10000) -or $null -eq $read.Result) { break }
        $l = $read.Result.TrimEnd("`r")
        if ($l -match '^%begin ') { $in = $true; $body = @(); continue }
        if ($in -and $l -match '^%(end|error) ') { return "$($Matches[1]): $($body -join '|')" }
        if ($in) { $body += $l }
    }
    'no reply'
}

function Test-Routes($mode) {
    Write-Head "$mode 1. CLI: each scope keeps its own value, in any order"
    New-Ns "a$mode"
    if (-not (Start-Session s)) { return }
    P set -s '@a' V | Out-Null; P set -g '@a' G | Out-Null; P set -t s '@a' S | Out-Null
    Is-Tables 'set -s, -g, session' s '@a' 's=V g=G own=S fmt=V'
    P set -t s '@b' S | Out-Null; P set -g '@b' G | Out-Null; P set -s '@b' V | Out-Null
    Is-Tables 'set session, -g, -s' s '@b' 's=V g=G own=S fmt=V'

    Write-Head "$mode 2. CLI: -u clears one table, the value under it shows again"
    P set -su '@a' | Out-Null
    Is-Tables 'set -su' s '@a' 's= g=G own=S fmt=S'
    P set -u -t s '@a' | Out-Null
    Is-Tables 'set -u' s '@a' 's= g=G own=(G) fmt=G'
    P set -gu '@a' | Out-Null
    Is-Tables 'set -gu' s '@a' 's= g= own= fmt='

    Write-Head "$mode 3. CLI: -a and -o look at the table they write"
    P set -g '@c' G | Out-Null; P set -a -t s '@c' '+S' | Out-Null; P set -sa '@c' V | Out-Null; P set -ga '@c' 2 | Out-Null
    Is-Tables 'set -a in each scope' s '@c' 's=V g=G2 own=+S fmt=V'
    P set -g '@o' G | Out-Null
    $out = P set -o -t s '@o' X; Is 'set -o with a global value only' "$out rc=$LASTEXITCODE" ' rc=0'
    $out = P set -so '@o' Z; Is 'set -so with no server value' "$out rc=$LASTEXITCODE" ' rc=0'
    foreach ($f in @('-o', '-t', 's'), @(, '-go'), @(, '-so')) {
        $out = P set @f '@o' no; Is "set $($f -join ' ') again" "$out rc=$LASTEXITCODE" 'already set: @o rc=1'
    }
    Is-Tables 'set -o in each scope' s '@o' 's=Z g=G own=X fmt=Z'

    Write-Head "$mode 4. CLI: show-options reads the table the flags pick"
    P set -s '@only-s' V | Out-Null; P set -g '@only-g' G | Out-Null
    foreach ($t in @('-gv', '@only-s'), @('-v', '@only-s'), @('-sv', '@only-g')) {
        $out = P show @t; Is "show $($t -join ' ')" "$out rc=$LASTEXITCODE" "psmux: invalid option: $($t[1]) rc=1"
    }
    # Only -A looks past the session's own table (cmd-show-options.c).
    foreach ($f in @('-t', 's'), @('-v', '-t', 's')) {
        $out = P show @f '@only-g'; Is "show $($f -join ' ') @only-g" "$out rc=$LASTEXITCODE" 'psmux: invalid option: @only-g rc=1'
    }
    $out = P show -qv -t s '@only-g'; Is 'show -qv @only-g' "$out rc=$LASTEXITCODE" ' rc=0'
    Is 'show -A @only-g' (P show -A -t s '@only-g') '@only-g* G'
    Is 'show -Av @only-g' (P show -Av -t s '@only-g') 'G'
    P set -t s '@only-own' S | Out-Null
    $names = { param($flag) ((P show $flag) -split "`r?`n" | Where-Object { $_ -match '^@only' } | ForEach-Object { ($_ -split ' ')[0] }) -join ',' }
    Is 'show -s lists the server names' (& $names '-s') '@only-s'
    Is 'show -g lists the global names' (& $names '-g') '@only-g'
    Is "show -t s lists the session's own names" (& $names '-ts') '@only-own'

    Write-Head "$mode 5. CLI: the six tables in tmux's order"
    $steps = @(@('-g', 'G'), @('-t', 's', 'S'), @('-gw', 'GW'), @('-w', '-t', 's:', 'W'), @('-p', '-t', 's:', 'P'), @('-s', 'V'))
    foreach ($step in $steps) {
        $flags = @($step[0..($step.Count - 2)]); $value = $step[-1]
        P set @flags '@order' $value | Out-Null
        Is "#{@order} after set $($flags -join ' ')" (P display -p -t 's:' '#{@order}') $value
    }

    Write-Head "$mode 6. one-shot TCP lines"
    $null = Tcp s 'set-option -s @t V'; $null = Tcp s 'set-option -g @t G'; $null = Tcp s 'set-option @t S'
    Is-Tables 'TCP' s '@t' 's=V g=G own=S fmt=V'
    Is 'TCP show -gv' (Tcp s 'show-options -gv @t') 'G'
    Is 'TCP show -sv' (Tcp s 'show-options -sv @t') 'V'
    Is 'TCP set -o again' (Tcp s 'set-option -o @t no') 'ERROR: already set: @t'

    Write-Head "$mode 7. control mode"
    $cc = Start-Control s
    $null = Control $cc 'set-option -s @m V'; $null = Control $cc 'set-option -g @m G'; $null = Control $cc 'set-option @m S'
    Is-Tables 'control mode' s '@m' 's=V g=G own=S fmt=V'
    Is 'control mode show -gv' (Control $cc 'show-options -gv @m') 'end: G'
    Is 'control mode show -sv' (Control $cc 'show-options -sv @m') 'end: V'
    Is 'control mode show -A' (Control $cc 'show-options -A @only-g') 'end: @only-g* G'
    Is 'control mode show -v of a global name' (Control $cc 'show-options -v @only-g') 'error: invalid option: @only-g'
    Is 'control mode show -gv of a server name' (Control $cc 'show-options -gv @only-s') 'error: invalid option: @only-s'
    $null = Control $cc 'set-option -u @m'
    Is-Tables 'control mode set -u' s '@m' 's=V g=G own=(G) fmt=V'
    $cc.StandardInput.Close(); $null = $cc.WaitForExit(5000)

    Write-Head "$mode 8. commands the server runs: source-file, a hook, if-shell, run-shell"
    P source-file -t s $runConf | Out-Null
    Is-Tables 'source-file' s '@r' 's=V g=G own=S fmt=V'
    P set-hook -t s after-new-window 'set -s @h V ; set -g @h G ; set @h S' | Out-Null
    P new-window -d -t 's:' | Out-Null
    Is-Tables 'a hook' s '@h' 's=V g=G own=S fmt=V'
    P if-shell -t s -F 1 'set -s @i V ; set -g @i G ; set @i S' | Out-Null
    Is-Tables 'if-shell' s '@i' 's=V g=G own=S fmt=V'
    # A plugin's script calls psmux from a job of the server.
    $exe = $PSMUX -replace "'", "''"
    P run-shell -t s "& '$exe' set -s '@j' V; & '$exe' set -g '@j' G; & '$exe' set '@j' S" | Out-Null
    Is-Tables 'run-shell' s '@j' 's=V g=G own=S fmt=V'

    Write-Head "$mode 9. status line, window list and pane border formats"
    P set -g '@f' G | Out-Null; P set -t s '@f' S | Out-Null
    foreach ($name in 'status-left', 'window-status-current-format', 'pane-border-format') {
        P set -g $name '[#{@f}]' | Out-Null
        Is "$name reads the session's value" (P display -p -t 's:' "#{E:$name}") '[S]'
    }
    P set -u -t s '@f' | Out-Null
    Is 'status-left after set -u' (P display -p -t 's:' '#{E:status-left}') '[G]'
    P set -s '@f' V | Out-Null
    Is 'status-left after set -s' (P display -p -t 's:' '#{E:status-left}') '[V]'

    Write-Head "$mode 10. a startup config"
    $env:PSMUX_CONFIG_FILE = $startConf
    New-Ns "b$mode"
    if (Start-Session s) {
        Is-Tables 'config set without -g (global, as #803)' s '@cfg' 's= g=N own=(N) fmt=N'
        Is-Tables 'config set -s' s '@cs' 's=V g= own= fmt=V'
        Is-Tables 'config set -g' s '@cg' 's= g=G own=(G) fmt=G'
    }
    $env:PSMUX_CONFIG_FILE = $emptyConf
}

try {
    Test-Routes 'default'
    $env:PSMUX_SERVER_MODE = 'shared'
    Test-Routes 'shared'

    Write-Head "shared 11. three sessions of one server"
    New-Ns 'multi'
    if ((Start-Session A) -and (Start-Session B)) {
        P set -g -t A '@a' G1 | Out-Null
        Is-Tables 'set -g from A' B '@a' 's= g=G1 own=(G1) fmt=G1'
        P set -t B '@a' SB | Out-Null
        Is-Tables "B's own value" B '@a' 's= g=G1 own=SB fmt=SB'
        Is-Tables "B's value stays out of A" A '@a' 's= g=G1 own=(G1) fmt=G1'
        P set -g -t A '@a' G2 | Out-Null
        Is-Tables 'a later set -g from A keeps the value of B' B '@a' 's= g=G2 own=SB fmt=SB'
        P set -u -t B '@a' | Out-Null
        Is-Tables 'set -u shows the newest global' B '@a' 's= g=G2 own=(G2) fmt=G2'
        P set -t B '@a' SB | Out-Null
        P set -s -t A '@a' V | Out-Null
        Is-Tables 'set -s from A' B '@a' 's=V g=G2 own=SB fmt=V'
        if (Start-Session C) {
            Is-Tables 'a session made later' C '@a' 's=V g=G2 own=(G2) fmt=V'
        }
        P set -su -t C '@a' | Out-Null
        Is-Tables 'set -su from C' A '@a' 's= g=G2 own=(G2) fmt=G2'
        Is-Tables 'set -su from C' B '@a' 's= g=G2 own=SB fmt=SB'
        P set-hook -t A after-new-window 'set -s @h V ; set -g @h G ; set @h S' | Out-Null
        P new-window -d -t 'A:' | Out-Null
        Is-Tables 'a hook of A' A '@h' 's=V g=G own=S fmt=V'
        Is-Tables 'a hook of A' B '@h' 's=V g=G own=(G) fmt=V'
        P set-hook -t A after-new-window 'set -t B: @x XB' | Out-Null
        P new-window -d -t 'A:' | Out-Null
        Is-Tables "a hook of A writing B's own value" B '@x' 's= g= own=XB fmt=XB'
        Is-Tables "a hook of A writing B's own value" A '@x' 's= g= own= fmt='
    }
}
finally {
    foreach ($p in $processes) { try { if (-not $p.HasExited) { $p.Kill() } } catch {} }
    foreach ($mode in 'shared', $null) {
        if ($mode) { $env:PSMUX_SERVER_MODE = $mode } else { Remove-Item Env:PSMUX_SERVER_MODE -EA SilentlyContinue }
        foreach ($n in $namespaces) { & $PSMUX -L $n kill-server 2>$null | Out-Null }
    }
    Start-Sleep -Milliseconds 500
    Remove-Item Env:PSMUX_DATA_DIR, Env:PSMUX_CONFIG_FILE -ErrorAction SilentlyContinue
    $env:USERPROFILE = $savedProfile
    Remove-Item -Recurse -Force $root -ErrorAction SilentlyContinue
}

Write-Host "`nResults: $script:TestsPassed passed, $script:TestsFailed failed"
exit $script:TestsFailed
