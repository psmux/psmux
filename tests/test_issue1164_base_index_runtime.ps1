# Issue #1164 follow up (owner ruling: behave exactly as tmux): what happens to
# the windows that already exist when base-index changes at runtime.
#
# tmux reads base-index only when it gives a window an index (spawn.c and
# session_attach pass `-1 - base-index`; winlink_next_index in window.c takes
# the first free index from there up) and when it renumbers
# (session_renumber_windows: renumber-windows on, move-window -r). A
# `set base-index N` renumbers nothing. Every expected value below is what
# tmux 3.4 printed for the same command sequence:
#
#   windows 0 1 2, set -g base-index 1     -> 0 1 2
#   new-window                             -> 0 1 2 3
#   kill :1, new-window                    -> 0 1 2 3  (the gap is filled)
#   kill :0                                -> 1 2 3
#   set -g base-index 5, new-window        -> 1 2 3 5
#   move-window -r                         -> 5 6 7 8
#   renumber-windows on, base-index 3, windows 0 1 2 3, kill :1 -> 3 4 5
#   then base-index 0, new-window          -> 0 3 4 5
#   kill :5                                -> 0 1 2
#   set -t d base-index 4 (session), new-window in d -> 0 4; e unaffected 0 1
#   set -u -t d base-index, new-window     -> 0 1 4
#   pane-base-index 1 on panes 0 1 2       -> 1 2 3 (panes are numbered live)
#   pane-base-index 65536                  -> value is too large: 65536
#
# psmux used to shift every window by the difference on `set base-index` and
# to append a window with no index past the highest one, so most rows above
# failed. A config that sets base-index (a plugin's run-shell included) still
# numbers the first window, as tmux, where the config runs before it.
#
# Sections: [CLI] the sequences through the psmux CLI, [TCP] the same through
# raw TCP command lines, [START] base-index from a config's run-shell, [TUI]
# an attached client driven by real keystrokes (prefix : and prefix c) with
# the status line read back from its console.
#
# Isolation: own -L namespace per server, own PSMUX_DATA_DIR, cleanup only
# with `-L <ns> kill-server` and by the PID of the clients this script starts.
# -ServerMode shared runs everything under PSMUX_SERVER_MODE=shared.
# PSMUX_TEST_BIN picks the binary (default: psmux on PATH).
#
# Run: pwsh -NoProfile -ExecutionPolicy Bypass -File tests\test_issue1164_base_index_runtime.ps1 [-ServerMode shared] [-SkipTui]
param([ValidateSet('default', 'shared')][string]$ServerMode = 'default', [switch]$SkipTui)

$ErrorActionPreference = "Continue"
$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } elseif ($env:PSMUX_BIN) { $env:PSMUX_BIN } else { (Get-Command psmux -EA Stop).Source }
$script:TestsPassed = 0
$script:TestsFailed = 0
function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:TestsFailed++ }
function Expect($name, $got, $want) {
    if ("$got" -ceq "$want") { Write-Pass "$name = [$got]" } else { Write-Fail "$name : got [$got], tmux gives [$want]" }
}

foreach ($v in 'PSMUX_SESSION_NAME', 'PSMUX_SESSION', 'PSMUX_PANE', 'TMUX', 'TMUX_PANE', 'PSMUX_CONFIG_FILE') { Remove-Item "Env:\$v" -EA SilentlyContinue }
$root = Join-Path $env:TEMP "psmux_i1164rt_$(Get-Random)"
New-Item -ItemType Directory -Force $root | Out-Null
$saved = @{}
foreach ($v in 'PSMUX_DATA_DIR', 'PSMUX_NO_WARM', 'PSMUX_RUN_NOPAUSE', 'PSMUX_SERVER_MODE', 'PATH') { $saved[$v] = [Environment]::GetEnvironmentVariable($v, 'Process') }
$env:PSMUX_DATA_DIR = $root
$env:PSMUX_NO_WARM = '1'
$env:PSMUX_RUN_NOPAUSE = '1'
if ($ServerMode -eq 'shared') { $env:PSMUX_SERVER_MODE = 'shared' } else { Remove-Item Env:\PSMUX_SERVER_MODE -EA SilentlyContinue }
# A run-shell `psmux ...` in a config must reach this binary.
$env:PATH = "$(Split-Path -Parent $PSMUX);$env:PATH"

$script:Namespaces = @()
$script:Opened = @()
$empty = Join-Path $root 'empty.conf'
[IO.File]::WriteAllText($empty, "`n")

function New-Ns {
    $ns = "r27x1164rt$(Get-Random)"
    $script:Namespaces += $ns
    $script:ns = $ns
    $ns
}
function P { & $PSMUX -L $script:ns @args 2>&1 | ForEach-Object { "$_" } }
function LW($s) { (& $PSMUX -L $script:ns list-windows -t "${s}:" -F '#{window_index}' 2>&1 | ForEach-Object { "$_" }) -join ' ' }
function Get-PaneIndexList($t) { (& $PSMUX -L $script:ns list-panes -t $t -F '#{pane_index}' 2>&1 | ForEach-Object { "$_" }) -join ' ' }
function New-Sess($s) {
    & $PSMUX -L $script:ns -f $empty new-session -d -s $s -x 120 -y 40 2>&1 | Out-Null
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt 15000) {
        & $PSMUX -L $script:ns has-session -t $s 2>$null
        if ($LASTEXITCODE -eq 0) { return }
        Start-Sleep -Milliseconds 100
    }
}
function Stop-Ns {
    if ($script:ns) { & $PSMUX -L $script:ns kill-server 2>&1 | Out-Null; Start-Sleep -Milliseconds 300 }
}
# One raw command line on a one-shot TCP connection, as a script sends it.
function Tcp($session, $line) {
    $pf = Get-ChildItem -Recurse -Force $root -Filter "$($script:ns)__$session.port" | Select-Object -First 1
    if (-not $pf) { return "NO PORT FILE" }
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

try {
    Write-Host "`n=== #1164 base-index at runtime, as tmux ($ServerMode mode) ===" -ForegroundColor Cyan
    Write-Host "  Binary: $PSMUX"
    & $PSMUX -V

    # ---------------------------------------------------------------- CLI
    Write-Host "`n[CLI] set -g base-index renumbers nothing; new windows take the first free index" -ForegroundColor Yellow
    New-Ns | Out-Null
    New-Sess a
    P new-window -d -t a: | Out-Null; P new-window -d -t a: | Out-Null
    Expect 'start' (LW a) '0 1 2'
    P set -g base-index 1 | Out-Null
    Expect 'after set -g base-index 1' (LW a) '0 1 2'
    Expect '#{window_index} of window :2' ((P display -p -t a:2 '#{window_index}') -join '') '2'
    P new-window -d -t a: | Out-Null
    Expect 'new-window' (LW a) '0 1 2 3'
    P kill-window -t a:1 | Out-Null
    P new-window -d -t a: | Out-Null
    Expect 'kill :1 then new-window fills the gap' (LW a) '0 1 2 3'
    P kill-window -t a:0 | Out-Null
    Expect 'kill :0' (LW a) '1 2 3'
    P move-window -r -t a: | Out-Null
    Expect 'move-window -r at base 1' (LW a) '1 2 3'
    P set -g base-index 5 | Out-Null
    P new-window -d -t a: | Out-Null
    Expect 'base-index 5 then new-window' (LW a) '1 2 3 5'
    P move-window -r -t a: | Out-Null
    Expect 'move-window -r at base 5' (LW a) '5 6 7 8'
    $r = (P new-window -d -t a:7) -join ' '
    if ($r -like '*create window failed: index 7 in use*') { Write-Pass "new-window -t a:7 refused [$r]" } else { Write-Fail "new-window -t a:7 : got [$r], tmux gives [create window failed: index 7 in use]" }
    Stop-Ns

    Write-Host "`n[CLI] renumber-windows uses the base-index in effect now" -ForegroundColor Yellow
    New-Ns | Out-Null
    New-Sess c
    1..3 | ForEach-Object { P new-window -d -t c: | Out-Null }
    P set -g renumber-windows on | Out-Null
    P set -g base-index 3 | Out-Null
    Expect 'renumber on, base 3, before any kill' (LW c) '0 1 2 3'
    P kill-window -t c:1 | Out-Null
    Expect 'kill :1 renumbers from 3' (LW c) '3 4 5'
    P set -g base-index 0 | Out-Null
    Expect 'base 0, nothing else' (LW c) '3 4 5'
    P new-window -d -t c: | Out-Null
    Expect 'base 0 then new-window' (LW c) '0 3 4 5'
    P kill-window -t c:5 | Out-Null
    Expect 'kill :5 renumbers from 0' (LW c) '0 1 2'
    Stop-Ns

    Write-Host "`n[CLI] session base-index and set -u" -ForegroundColor Yellow
    New-Ns | Out-Null
    New-Sess d; New-Sess e
    P set -t d: base-index 4 | Out-Null
    P new-window -d -t d: | Out-Null; P new-window -d -t e: | Out-Null
    Expect 'd (session base 4) new-window' (LW d) '0 4'
    Expect 'e (global base 0) new-window' (LW e) '0 1'
    P set -u -t d: base-index | Out-Null
    P new-window -d -t d: | Out-Null
    Expect 'd after set -u then new-window' (LW d) '0 1 4'
    Stop-Ns

    Write-Host "`n[CLI] break-pane and pane-base-index" -ForegroundColor Yellow
    New-Ns | Out-Null
    New-Sess h
    P new-window -d -t h: | Out-Null; P new-window -d -t h: | Out-Null
    P kill-window -t h:1 | Out-Null
    P set -g base-index 1 | Out-Null
    P split-window -d -t h:0 | Out-Null
    P break-pane -d -s h:0.1 -t h: | Out-Null
    Expect 'break-pane lands on the first free index from base 1' (LW h) '0 1 2'
    P split-window -d -t h:2 | Out-Null; P split-window -d -t h:2 | Out-Null
    Expect 'panes at pane-base-index 0' (Get-PaneIndexList h:2) '0 1 2'
    P set -g pane-base-index 1 | Out-Null
    Expect 'panes after set -g pane-base-index 1' (Get-PaneIndexList h:2) '1 2 3'
    $r = (P select-pane -t h:2.0) -join ' '
    if ($r -like "*can't find pane: 0*") { Write-Pass "select-pane -t h:2.0 below the base refused [$r]" } else { Write-Fail "select-pane -t h:2.0 : got [$r], tmux gives [can't find pane: 0]" }
    Expect 'pane-base-index 65535 accepted' ((P set -g pane-base-index 65535) -join ' ') ''
    $r = (P set -g pane-base-index 65536) -join ' '
    if ($r -like '*value is too large: 65536*') { Write-Pass "pane-base-index 65536 refused [$r]" } else { Write-Fail "pane-base-index 65536 : got [$r], tmux gives [value is too large: 65536]" }
    Expect 'pane-base-index kept' ((P show -gv pane-base-index) -join '') '65535'
    $r = (P set -g base-index 2147483648) -join ' '
    if ($r -like '*value is too large: 2147483648*') { Write-Pass "base-index 2147483648 refused [$r]" } else { Write-Fail "base-index 2147483648 : got [$r], tmux gives [value is too large: 2147483648]" }
    Stop-Ns

    # ---------------------------------------------------------------- TCP
    Write-Host "`n[TCP] the same through raw command lines" -ForegroundColor Yellow
    New-Ns | Out-Null
    New-Sess t
    Tcp t 'new-window -d' | Out-Null; Tcp t 'new-window -d' | Out-Null
    Tcp t 'set-option -g base-index 1' | Out-Null
    Expect 'TCP after set base-index 1' (LW t) '0 1 2'
    Expect 'TCP show -gv base-index' (Tcp t 'show-options -gv base-index') '1'
    Tcp t 'kill-window -t :1' | Out-Null
    Tcp t 'new-window -d' | Out-Null
    Expect 'TCP kill :1 then new-window' (LW t) '0 1 2'
    Tcp t 'set-option -g base-index 4' | Out-Null
    Tcp t 'new-window -d' | Out-Null
    Expect 'TCP base 4 then new-window' (LW t) '0 1 2 4'
    Expect 'TCP list-windows' ((Tcp t "list-windows -F '#{window_index}'") -replace '\s+', ' ') '0 1 2 4'
    Tcp t 'move-window -r' | Out-Null
    Expect 'TCP move-window -r' (LW t) '4 5 6 7'
    Stop-Ns

    # ---------------------------------------------------------------- START
    Write-Host "`n[START] a config's base-index still numbers the first window" -ForegroundColor Yellow
    $conf = Join-Path $root 'runshell.conf'
    [IO.File]::WriteAllText($conf, "run-shell `"psmux set -g base-index 1`"`nset -g @after yes`n")
    New-Ns | Out-Null
    & $PSMUX -L $script:ns -f $conf new-session -d -s s -x 120 -y 40 2>&1 | Out-Null
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt 15000 -and ((P show -gv '@after') -join '') -ne 'yes') { Start-Sleep -Milliseconds 200 }
    Expect 'first window after run-shell sets base-index 1' (LW s) '1'
    P set -g base-index 3 | Out-Null
    Expect 'a later set -g base-index 3 renumbers nothing' (LW s) '1'
    P new-window -d -t s: | Out-Null
    Expect 'new-window after that' (LW s) '1 3'
    Stop-Ns
    $conf2 = Join-Path $root 'plain.conf'
    [IO.File]::WriteAllText($conf2, "set -g base-index 1`nset -g pane-base-index 1`n")
    New-Ns | Out-Null
    & $PSMUX -L $script:ns -f $conf2 new-session -d -s s -x 120 -y 40 2>&1 | Out-Null
    Start-Sleep -Milliseconds 800
    Expect 'config base-index 1, pane-base-index 1' ((& $PSMUX -L $script:ns list-panes -t s: -F '#{window_index}.#{pane_index}' 2>&1) -join ' ') '1.1'
    Stop-Ns

    # ---------------------------------------------------------------- TUI
    if ($SkipTui) {
        Write-Host "`n[TUI] skipped (-SkipTui)" -ForegroundColor Yellow
    } else {
        Write-Host "`n[TUI] real keystrokes into an attached client" -ForegroundColor Yellow
        $csc = "C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe"
        if (-not (Test-Path $csc)) { $csc = Join-Path ([Runtime.InteropServices.RuntimeEnvironment]::GetRuntimeDirectory()) "csc.exe" }
        $injector = Join-Path $root 'injector.exe'
        $conread = Join-Path $root 'conread.exe'
        & $csc /nologo /platform:x64 /out:$injector "$PSScriptRoot\injector.cs" 2>&1 | Out-Null
        & $csc /nologo /platform:x64 /out:$conread "$PSScriptRoot\conread.cs" 2>&1 | Out-Null
        if (-not (Test-Path $injector) -or -not (Test-Path $conread)) {
            Write-Fail "could not build the C# harnesses with $csc"
        } else {
            New-Ns | Out-Null
            $p = Start-Process -FilePath $PSMUX -PassThru -ArgumentList @('-L', $script:ns, '-f', $empty, 'new-session', '-s', 'u', '-x', '100', '-y', '30')
            $script:Opened += $p
            $sw = [Diagnostics.Stopwatch]::StartNew()
            while ($sw.ElapsedMilliseconds -lt 15000 -and -not (& $PSMUX -L $script:ns list-clients 2>$null)) { Start-Sleep -Milliseconds 150 }
            $sw.Restart()
            while ($sw.ElapsedMilliseconds -lt 15000 -and -not ((& $PSMUX -L $script:ns capture-pane -p -t u 2>$null | Out-String).Trim())) { Start-Sleep -Milliseconds 150 }
            Start-Sleep -Milliseconds 500
            P new-window -d -t u: | Out-Null; P new-window -d -t u: | Out-Null
            P kill-window -t u:1 | Out-Null
            Expect 'TUI start' (LW u) '0 2'
            & $injector $p.Id "^b{SLEEP:300}:{SLEEP:300}set -g base-index 1{ENTER}" 2>&1 | Out-Null
            $sw.Restart()
            while ($sw.ElapsedMilliseconds -lt 5000 -and ((P show -gv base-index) -join '') -ne '1') { Start-Sleep -Milliseconds 100 }
            Expect 'TUI prompt set base-index 1' ((P show -gv base-index) -join '') '1'
            Expect 'TUI windows after the prompt' (LW u) '0 2'
            & $injector $p.Id "^b{SLEEP:300}c" 2>&1 | Out-Null
            $sw.Restart()
            while ($sw.ElapsedMilliseconds -lt 5000 -and (LW u) -eq '0 2') { Start-Sleep -Milliseconds 100 }
            Expect 'TUI prefix c takes index 1' (LW u) '0 1 2'
            Expect 'TUI the new window is current' ((P display -p -t u: '#{window_index}') -join '') '1'
            Start-Sleep -Milliseconds 800
            $screen = & $conread $p.Id 2>&1 | Out-String
            $status = ($screen -split "`r?`n" | Where-Object { $_ -match '\b0:' -and $_ -match '\b2:' } | Select-Object -Last 1)
            if ($status -and $status -match '\b0:\S*\s+1:\S*\*?\s+2:') { Write-Pass "TUI status line shows 0 1 2 [$($status.Trim())]" }
            else { Write-Fail "TUI status line should show windows 0 1 2: [$status]" }
            Stop-Ns
        }
    }
} finally {
    foreach ($ns in $script:Namespaces) { & $PSMUX -L $ns kill-server 2>&1 | Out-Null }
    foreach ($p in $script:Opened) { if ($p -and -not $p.HasExited) { Stop-Process -Id $p.Id -Force -EA SilentlyContinue } }
    foreach ($k in $saved.Keys) { [Environment]::SetEnvironmentVariable($k, $saved[$k], 'Process') }
    Remove-Item -Recurse -Force $root -EA SilentlyContinue
}

Write-Host "`n=== Results: $($script:TestsPassed) passed, $($script:TestsFailed) failed ===" -ForegroundColor $(if ($script:TestsFailed) { 'Red' } else { 'Green' })
exit $(if ($script:TestsFailed) { 1 } else { 0 })
