# Command name lookup parity with tmux (cmd.c cmd_find, tmux 3.8).
#
# tmux resolves a command name in one pass over its sorted command table: an
# exact alias wins at once, an exact name wins, otherwise a name the word is a
# prefix of; two or more prefix matches (and no alias) is the error
# "ambiguous command: W, could be: a, b, c" and no match at all is
# "unknown command: W". Matching is case sensitive. list-commands W uses the
# same lookup, so it is an oracle for what a name resolves to.
#
# This suite computes the tmux answer for every alias, every full name, the
# shortest unique prefix of every name and a set of ambiguous and unknown words
# from the tmux table below, then checks psmux through every entry point:
#   [1] list-commands -F '#{command_list_name}' W (the lookup itself)
#   [2] the CLI (psmux -L ns W <harmless args>), every alias and prefix, and
#       the exact error text for ambiguous and unknown words
#   [3] effects: prefixes and the aliases nextl, prevl, showphist, clearphist
#       really run the command, from the CLI
#   [4] a config file read by source-file
#   [5] key bindings (bind from the CLI, list-keys, keys pressed on an
#       attached client through tests\injector.cs) and the command prompt
# in the default server mode and in PSMUX_SERVER_MODE=shared.
#
# Private USERPROFILE and PSMUX_DATA_DIR, a -L namespace per mode; cleanup is
# `-L <ns> kill-server` plus the client PID. PSMUX_EXE picks the binary
# (defaults to target\release\psmux.exe, then psmux on PATH).

$ErrorActionPreference = "Continue"
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)
foreach ($name in @(Get-ChildItem Env: | Where-Object { $_.Name -like 'PSMUX_*' -and $_.Name -ne 'PSMUX_EXE' -or $_.Name -like 'TMUX*' } | ForEach-Object Name)) {
    Remove-Item "Env:$name"
}
$PSMUX = $env:PSMUX_EXE
if (-not $PSMUX) { $PSMUX = (Resolve-Path "$PSScriptRoot\..\target\release\psmux.exe" -EA SilentlyContinue).Path }
if (-not $PSMUX) { $PSMUX = (Get-Command psmux -EA SilentlyContinue).Source }
if (-not $PSMUX) { Write-Error "psmux binary not found"; exit 1 }

$script:TestsPassed = 0
$script:TestsFailed = 0
$script:FailLines = New-Object System.Collections.Generic.List[string]
function Write-Pass($msg) { Write-Host "  [PASS] $msg" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($msg) { Write-Host "  [FAIL] $msg" -ForegroundColor Red; $script:TestsFailed++; $script:FailLines.Add("[$script:Mode] $msg") }
function Check($name, $got, $want) {
    if ("$got" -ceq "$want") { Write-Pass "$name = '$got'" } else { Write-Fail "$name expected '$want', got '$got'" }
}

# tmux 3.8 cmd_table, in table order: name, alias ('' for none).
$TmuxTable = @(
    @('attach-session', 'attach'), @('bind-key', 'bind'), @('break-pane', 'breakp'), @('capture-pane', 'capturep'),
    @('choose-buffer', ''), @('choose-client', ''), @('choose-tree', ''), @('clear-history', 'clearhist'),
    @('clear-prompt-history', 'clearphist'), @('clock-mode', ''), @('command-prompt', ''), @('confirm-before', 'confirm'),
    @('copy-mode', ''), @('customize-mode', ''), @('delete-buffer', 'deleteb'), @('detach-client', 'detach'),
    @('display-menu', 'menu'), @('display-message', 'display'), @('display-popup', 'popup'), @('display-panes', 'displayp'),
    @('find-window', 'findw'), @('has-session', 'has'), @('if-shell', 'if'), @('join-pane', 'joinp'),
    @('kill-pane', 'killp'), @('kill-server', ''), @('kill-session', ''), @('kill-window', 'killw'),
    @('last-pane', 'lastp'), @('last-window', 'last'), @('link-window', 'linkw'), @('list-buffers', 'lsb'),
    @('list-clients', 'lsc'), @('list-commands', 'lscm'), @('list-keys', 'lsk'), @('list-panes', 'lsp'),
    @('list-sessions', 'ls'), @('list-windows', 'lsw'), @('load-buffer', 'loadb'), @('lock-client', 'lockc'),
    @('lock-server', 'lock'), @('lock-session', 'locks'), @('move-pane', 'movep'), @('move-window', 'movew'),
    @('new-pane', 'newp'), @('new-session', 'new'), @('new-window', 'neww'), @('next-layout', 'nextl'),
    @('next-window', 'next'), @('paste-buffer', 'pasteb'), @('pipe-pane', 'pipep'), @('previous-layout', 'prevl'),
    @('previous-window', 'prev'), @('refresh-client', 'refresh'), @('rename-session', 'rename'), @('rename-window', 'renamew'),
    @('resize-pane', 'resizep'), @('resize-window', 'resizew'), @('respawn-pane', 'respawnp'), @('respawn-window', 'respawnw'),
    @('rotate-window', 'rotatew'), @('run-shell', 'run'), @('save-buffer', 'saveb'), @('select-layout', 'selectl'),
    @('select-pane', 'selectp'), @('select-window', 'selectw'), @('send-keys', 'send'), @('send-prefix', ''),
    @('server-access', ''), @('set-buffer', 'setb'), @('set-environment', 'setenv'), @('set-hook', ''),
    @('set-option', 'set'), @('set-window-option', 'setw'), @('show-buffer', 'showb'), @('show-environment', 'showenv'),
    @('show-hooks', ''), @('show-messages', 'showmsgs'), @('show-options', 'show'), @('show-prompt-history', 'showphist'),
    @('show-window-options', 'showw'), @('source-file', 'source'), @('split-window', 'splitw'), @('start-server', 'start'),
    @('suspend-client', 'suspendc'), @('swap-pane', 'swapp'), @('swap-window', 'swapw'), @('switch-client', 'switchc'),
    @('switch-mode', ''), @('unbind-key', 'unbind'), @('unlink-window', 'unlinkw'), @('wait-for', 'wait')
)

# tmux cmd_find, line for line.
function Find-Tmux([string]$word) {
    $found = $null; $amb = $false
    foreach ($e in $TmuxTable) {
        if ($e[1] -ne '' -and $e[1] -ceq $word) { $amb = $false; $found = $e[0]; break }
        if (-not $e[0].StartsWith($word, [StringComparison]::Ordinal)) { continue }
        if ($found) { $amb = $true }
        $found = $e[0]
        if ($e[0] -ceq $word) { break }
    }
    if ($amb) {
        $all = @($TmuxTable | Where-Object { $_[0].StartsWith($word, [StringComparison]::Ordinal) } | ForEach-Object { $_[0] })
        return @{ Ok = $false; Text = "ambiguous command: $word, could be: $($all -join ', ')" }
    }
    if (-not $found) { return @{ Ok = $false; Text = "unknown command: $word" } }
    return @{ Ok = $true; Name = $found }
}

# The probe words.
$Words = New-Object System.Collections.Generic.List[string]
foreach ($e in $TmuxTable) { if ($e[1]) { $Words.Add($e[1]) } }
foreach ($e in $TmuxTable) { $Words.Add($e[0]) }
foreach ($e in $TmuxTable) {
    # shortest prefix that tmux resolves to this name by prefix alone
    for ($n = 1; $n -lt $e[0].Length; $n++) {
        $p = $e[0].Substring(0, $n)
        if ($TmuxTable | Where-Object { $_[1] -ceq $p }) { continue }
        $r = Find-Tmux $p
        if ($r.Ok -and $r.Name -eq $e[0]) { $Words.Add($p); break }
    }
}
foreach ($w in @('list-session', 'list-w', 'set-op', 'set-window-o', 'rename-w', 'display-mes', 'if-s', 'select-w',
                 'list', 'lis', 'l', 'display-m', 'kill-s', 'pre', 'swap', 'res', 'set-', 's', 'show-', 'new-', 'choose',
                 'zzz', 'nextlx', 'LS', 'List-sessions', 'NEXTL', 'list-sessionsx')) { $Words.Add($w) }
$Words = @($Words | Select-Object -Unique)

# Harmless arguments per resolved command for the CLI dispatch probe.
$SafeArgs = @{
    'attach-session' = @('-t', 'nosuch_zz'); 'bind-key' = @('-n', 'F20', 'display-message', 'zz'); 'break-pane' = @('-s', 'nosuch_zz:9')
    'capture-pane' = @('-p', '-t', 'base'); 'choose-buffer' = @('-t', 'nosuch_zz:9'); 'choose-client' = @('-t', 'nosuch_zz:9')
    'choose-tree' = @('-t', 'nosuch_zz:9'); 'clear-history' = @('-t', 'base'); 'clear-prompt-history' = @()
    'clock-mode' = @('-t', 'nosuch_zz:9'); 'command-prompt' = @('-t', 'nosuchclient'); 'confirm-before' = @('-t', 'nosuchclient', 'display x')
    'copy-mode' = @('-t', 'nosuch_zz:9'); 'customize-mode' = @('-t', 'nosuch_zz:9'); 'delete-buffer' = @('-b', 'nosuchbuf')
    'detach-client' = @('-s', 'nosuch_zz'); 'display-menu' = @('-c', 'nosuchclient', 'a', 'a', 'display x'); 'display-message' = @('-p', 'zz')
    'display-popup' = @('-c', 'nosuchclient'); 'display-panes' = @('-t', 'nosuchclient'); 'find-window' = @('-t', 'nosuch_zz', 'zz')
    'has-session' = @('-t', 'base'); 'if-shell' = @('-F', '1', 'set -g @ifprobe 1'); 'join-pane' = @('-s', 'nosuch_zz:9')
    'kill-pane' = @('-t', 'nosuch_zz:9.9'); 'kill-session' = @('-t', 'nosuch_zz'); 'kill-window' = @('-t', 'nosuch_zz:9')
    'last-pane' = @('-t', 'nosuch_zz'); 'last-window' = @('-t', 'nosuch_zz'); 'link-window' = @('-s', 'nosuch_zz:9')
    'list-buffers' = @(); 'list-clients' = @(); 'list-commands' = @('list-keys'); 'list-keys' = @('-T', 'root')
    'list-panes' = @('-t', 'base'); 'list-sessions' = @(); 'list-windows' = @('-t', 'base'); 'load-buffer' = @('nosuchfile_zz')
    'lock-client' = @('-t', 'nosuchclient'); 'lock-session' = @('-t', 'nosuch_zz'); 'move-pane' = @('-s', 'nosuch_zz:9')
    'move-window' = @('-s', 'nosuch_zz:9'); 'new-pane' = @('-t', 'nosuch_zz'); 'new-window' = @('-t', 'nosuch_zz:')
    'next-layout' = @('-t', 'nosuch_zz'); 'next-window' = @('-t', 'nosuch_zz'); 'paste-buffer' = @('-b', 'nosuchbuf')
    'pipe-pane' = @('-t', 'nosuch_zz'); 'previous-layout' = @('-t', 'nosuch_zz'); 'previous-window' = @('-t', 'nosuch_zz')
    'refresh-client' = @('-t', 'nosuchclient'); 'rename-session' = @('-t', 'nosuch_zz', 'x'); 'rename-window' = @('-t', 'nosuch_zz:9', 'x')
    'resize-pane' = @('-t', 'nosuch_zz'); 'resize-window' = @('-t', 'nosuch_zz'); 'respawn-pane' = @('-t', 'nosuch_zz:9')
    'respawn-window' = @('-t', 'nosuch_zz:9'); 'rotate-window' = @('-t', 'nosuch_zz'); 'run-shell' = @('-C', 'set -g @runprobe 1')
    'save-buffer' = @('-b', 'nosuchbuf', 'nosuchout.txt'); 'select-layout' = @('-t', 'nosuch_zz'); 'select-pane' = @('-t', 'nosuch_zz:9.9')
    'select-window' = @('-t', 'nosuch_zz:9'); 'send-keys' = @('-t', 'nosuch_zz', 'x'); 'send-prefix' = @('-t', 'nosuch_zz')
    'server-access' = @('-l'); 'set-buffer' = @('-b', 'probebuf', 'v'); 'set-environment' = @('-g', 'PROBE_ZZ', '1')
    'set-hook' = @('-gu', 'after-new-window'); 'set-option' = @('-g', '@probe', '1'); 'set-window-option' = @('-g', '@probew', '1')
    'show-buffer' = @('-b', 'nosuchbuf'); 'show-environment' = @('-g', 'PROBE_ZZ'); 'show-hooks' = @('-g')
    'show-messages' = @(); 'show-options' = @('-g', '@probe'); 'show-prompt-history' = @(); 'show-window-options' = @('-g')
    'source-file' = @('nosuch_zz.conf'); 'split-window' = @('-t', 'nosuch_zz'); 'start-server' = @()
    'suspend-client' = @('-t', 'nosuchclient'); 'swap-pane' = @('-s', 'nosuch_zz:9'); 'swap-window' = @('-s', 'nosuch_zz:9')
    'switch-client' = @('-t', 'nosuch_zz'); 'switch-mode' = @('-t', 'nosuch_zz'); 'unbind-key' = @('-n', 'F20')
    'unlink-window' = @('-t', 'nosuch_zz:9'); 'wait-for' = @('-S', 'probechan')
}
# Never dispatched from the CLI here: they end the server or lock the console.
$NoDispatch = @('kill-server', 'lock-server', 'new-session')

$TempHome = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_cnp_" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force $TempHome | Out-Null
$env:USERPROFILE = $TempHome
$env:PSMUX_DATA_DIR = $TempHome
$env:PSMUX_NO_WARM = "1"
$env:PSMUX_CONFIG_FILE = Join-Path $TempHome "empty.conf"
Set-Content -Path $env:PSMUX_CONFIG_FILE -Value ""

$toolDir = Join-Path $TempHome "tools"
New-Item -ItemType Directory -Force $toolDir | Out-Null
$csc = "C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe"
if (-not (Test-Path $csc)) { $csc = Join-Path ([Runtime.InteropServices.RuntimeEnvironment]::GetRuntimeDirectory()) "csc.exe" }
$INJ = Join-Path $toolDir "injector.exe"
& $csc /nologo /optimize "/out:$INJ" (Join-Path $PSScriptRoot "injector.cs") 2>&1 | Out-Null

# Run psmux with a timeout; returns @{ Code; Out } (stdout and stderr joined).
function Invoke-P([string[]]$argv, [int]$timeoutMs = 8000) {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $PSMUX
    foreach ($a in @('-L', $script:NS) + $argv) { $psi.ArgumentList.Add($a) }
    $psi.RedirectStandardOutput = $true; $psi.RedirectStandardError = $true; $psi.RedirectStandardInput = $true
    $psi.UseShellExecute = $false; $psi.CreateNoWindow = $true
    $psi.WorkingDirectory = $TempHome
    $p = [System.Diagnostics.Process]::Start($psi)
    $p.StandardInput.Close()
    $o = $p.StandardOutput.ReadToEndAsync(); $e = $p.StandardError.ReadToEndAsync()
    if (-not $p.WaitForExit($timeoutMs)) { try { $p.Kill() } catch {}; return @{ Code = -999; Out = "(timeout) $($o.Result)$($e.Result)".Trim() } }
    $p.WaitForExit()
    return @{ Code = $p.ExitCode; Out = (($o.Result + $e.Result) -replace "`r", '').Trim() }
}
function P { (Invoke-P $args).Out }
function V($name) { (P show -gqv $name).Trim() }
function WV($name) { (P show -gwqv $name).Trim() }
function Ensure-Base {
    if ((Invoke-P @('has-session', '-t', 'base')).Code -ne 0) {
        Invoke-P @('new-session', '-d', '-s', 'base', '-x', '120', '-y', '30') | Out-Null
        Start-Sleep -Milliseconds 800
        Invoke-P @('split-window', '-t', 'base') | Out-Null
        Start-Sleep -Milliseconds 500
    }
}
$ErrRe = 'unknown command|ambiguous command'
# Commands the shared server does not run yet (#798, shared\refused.rs and
# tests\test_issue798_shared_command_sweep.ps1 KnownGaps). In shared mode a
# word that resolves to one of these is refused under its FULL name, which
# still shows the lookup worked; that is reported, not counted.
$SharedGaps = @('link-window', 'unlink-window', 'new-pane', 'show-prompt-history', 'clear-prompt-history', 'server-access')
# The refusal names the full name, or the word as typed when a CLI arm took
# the tmux alias itself (`linkw`).
function Is-SharedGap($name, $out, $word) { $script:Mode -eq 'shared' -and $SharedGaps -contains $name -and $out -match "unknown command: ($([regex]::Escape($name))|$([regex]::Escape($word)))`$" }

Write-Host "`n=== command name lookup parity with tmux ===" -ForegroundColor Cyan
Write-Host "  Binary: $PSMUX"
Write-Host "  $((& $PSMUX -V) -join ' ')"
Write-Host "  $($Words.Count) probe words"

foreach ($script:Mode in @('per-session', 'shared')) {
    if ($script:Mode -eq 'shared') { $env:PSMUX_SERVER_MODE = 'shared' } else { Remove-Item Env:PSMUX_SERVER_MODE -EA SilentlyContinue }
    $script:NS = "cnp" + $script:Mode.Substring(0, 2) + [guid]::NewGuid().ToString('N').Substring(0, 6)
    Write-Host "`n##### mode $($script:Mode), namespace $($script:NS)" -ForegroundColor Magenta
    $client = $null
    try {
        Ensure-Base

        Write-Host "`n[1] list-commands -F '#{command_list_name}' WORD" -ForegroundColor Yellow
        foreach ($w in $Words) {
            $want = Find-Tmux $w
            $r = Invoke-P @('list-commands', '-F', '#{command_list_name}', $w)
            if ($want.Ok) {
                Check "lscm $w" $r.Out $want.Name
            } else {
                if ($r.Code -ne 0 -and $r.Out.Contains($want.Text)) { Write-Pass "lscm $w -> $($want.Text)" }
                else { Write-Fail "lscm $w expected error '$($want.Text)', got ($($r.Code)) '$($r.Out)'" }
            }
        }

        Write-Host "`n[2] CLI dispatch: psmux WORD <harmless args>" -ForegroundColor Yellow
        foreach ($w in $Words) {
            $want = Find-Tmux $w
            if ($want.Ok) {
                if ($NoDispatch -contains $want.Name) { continue }
                Ensure-Base
                $r = Invoke-P (@($w) + $SafeArgs[$want.Name])
                if (Is-SharedGap $want.Name $r.Out.Trim() $w) { Write-Host "  [INFO] CLI $w resolved to $($want.Name), a shared mode gap" -ForegroundColor DarkGray }
                elseif ($r.Out -match $ErrRe) { Write-Fail "CLI $w ($($want.Name)) refused: ($($r.Code)) $($r.Out -replace "`n", ' | ')" }
                else { Write-Pass "CLI $w accepted as $($want.Name) (rc $($r.Code))" }
            } else {
                $r = Invoke-P @($w)
                if ($r.Code -eq 1 -and $r.Out.Contains($want.Text)) { Write-Pass "CLI $w -> rc 1, '$($want.Text)'" }
                else { Write-Fail "CLI $w expected rc 1 and '$($want.Text)', got ($($r.Code)) '$($r.Out -replace "`n", ' | ')'" }
            }
        }
        Ensure-Base

        Write-Host "`n[3] CLI effects" -ForegroundColor Yellow
        Invoke-P @('select-layout', '-t', 'base', 'even-horizontal') | Out-Null
        $l0 = P display -p -t base '#{window_layout}'
        $r = Invoke-P @('nextl', '-t', 'base'); $l1 = P display -p -t base '#{window_layout}'
        if ($r.Code -eq 0 -and $l1 -ne $l0) { Write-Pass "nextl changed the layout" } else { Write-Fail "nextl: ($($r.Code)) '$($r.Out)', layout '$l0' -> '$l1'" }
        $r = Invoke-P @('prevl', '-t', 'base'); $l2 = P display -p -t base '#{window_layout}'
        if ($r.Code -eq 0 -and $l2 -eq $l0) { Write-Pass "prevl restored the layout" } else { Write-Fail "prevl: ($($r.Code)) '$($r.Out)', layout '$l1' -> '$l2' (want '$l0')" }
        if ($script:Mode -eq 'shared') { Write-Host "  [INFO] showphist/clearphist: shared mode gap" -ForegroundColor DarkGray } else {
        $r = Invoke-P @('showphist'); if ($r.Code -eq 0 -and $r.Out -notmatch $ErrRe) { Write-Pass "showphist rc 0" } else { Write-Fail "showphist: ($($r.Code)) $($r.Out)" }
        $r = Invoke-P @('clearphist'); if ($r.Code -eq 0 -and $r.Out -notmatch $ErrRe) { Write-Pass "clearphist rc 0" } else { Write-Fail "clearphist: ($($r.Code)) $($r.Out)" }
        }
        $r = Invoke-P @('list-session', '-F', '#{session_name}'); if ($r.Code -eq 0 -and ($r.Out -split "`n") -contains 'base') { Write-Pass "list-session lists base" } else { Write-Fail "list-session: ($($r.Code)) $($r.Out)" }
        $r = Invoke-P @('list-w', '-t', 'base', '-F', '#{window_panes}'); Check "list-w -t base window_panes" "$($r.Code) $($r.Out)" "0 2"
        Invoke-P @('set-op', '-g', '@c1', 'cli') | Out-Null; Check "set-op -g @c1" (V '@c1') 'cli'
        Invoke-P @('set-window-o', '-g', '@c2', 'cli') | Out-Null; Check "set-window-o -g @c2" (WV '@c2') 'cli'
        Invoke-P @('rename-w', '-t', 'base', 'cliname') | Out-Null; Check "rename-w" (P display -p -t base '#{window_name}') 'cliname'
        Check "display-mes -p" (P display-mes -p 'x#{session_name}') 'xbase'
        Invoke-P @('if-s', '-F', '1', 'set -g @c3 cli') | Out-Null; Check "if-s -F 1" (V '@c3') 'cli'
        $r = Invoke-P @('last', '-t', 'base'); if ($r.Out -notmatch $ErrRe) { Write-Pass "last (alias beats the prefixes last-pane, last-window): $($r.Out)" } else { Write-Fail "last: $($r.Out)" }

        Write-Host "`n[4] config file through source-file" -ForegroundColor Yellow
        $good = Join-Path $TempHome "good-$($script:Mode).conf"
        Set-Content -Path $good -Value (@(
            "set-op -g @f1 conf", "set-window-o -g @f2 conf", "nextl -t base", "prevl -t base", "nextl -t base",
            "rename-w -t base confname", "if-s -F 1 'set -g @f3 conf'"
        ) + @(if ($script:Mode -ne 'shared') { "showphist", "clearphist" }))
        Invoke-P @('select-layout', '-t', 'base', 'even-horizontal') | Out-Null
        $l0 = P display -p -t base '#{window_layout}'
        $r = Invoke-P @('source-file', $good)
        if ($r.Out -notmatch $ErrRe) { Write-Pass "source-file good.conf no lookup error ($($r.Code)) $($r.Out)" } else { Write-Fail "source-file good.conf: ($($r.Code)) $($r.Out -replace "`n", ' | ')" }
        Check "conf set-op @f1" (V '@f1') 'conf'
        Check "conf set-window-o @f2" (WV '@f2') 'conf'
        Check "conf if-s @f3" (V '@f3') 'conf'
        Check "conf rename-w" (P display -p -t base '#{window_name}') 'confname'
        $l1 = P display -p -t base '#{window_layout}'
        if ($l1 -ne $l0) { Write-Pass "conf nextl/prevl/nextl changed the layout" } else { Write-Fail "conf nextl/prevl/nextl left the layout '$l0'" }
        foreach ($bad in @('display-m x', 'zzz', 'list', 'NEXTL')) {
            $f = Join-Path $TempHome ("bad-" + [guid]::NewGuid().ToString('N').Substring(0, 6) + ".conf")
            Set-Content -Path $f -Value @($bad)
            $word = ($bad -split ' ')[0]
            $want = (Find-Tmux $word).Text
            $r = Invoke-P @('source-file', $f)
            if ($r.Out.Contains("${f}:1: $want")) { Write-Pass "source-file '$bad' -> '${f}:1: $want'" }
            elseif ($r.Out.Contains($want)) { Write-Pass "source-file '$bad' -> '$want' (text: $($r.Out -replace "`n", ' | '))" }
            else { Write-Fail "source-file '$bad' expected '$want', got ($($r.Code)) '$($r.Out -replace "`n", ' | ')'" }
        }

        Write-Host "`n[5] key bindings and the command prompt" -ForegroundColor Yellow
        # A session of its own, made before the bindings: the CLI probes above
        # leave state on base, and in the default mode every session is its own
        # server with its own bindings and options, so base goes.
        Invoke-P @('new-session', '-d', '-s', 'keys', '-x', '120', '-y', '30') | Out-Null; Start-Sleep -Milliseconds 800
        Invoke-P @('split-window', '-t', 'keys') | Out-Null; Start-Sleep -Milliseconds 500
        Invoke-P @('kill-session', '-t', 'base') | Out-Null; Start-Sleep -Milliseconds 500
        foreach ($b in @(@('F5', 'set-op', '-g', '@k1', 'key'), @('F6', 'set-window-o', '-g', '@k2', 'key'),
                         @('F7', 'nextl'), @('F8', 'rename-w', 'keyname'), @('F9', 'showphist'))) {
            $r = Invoke-P (@('bind', '-n') + $b)
            if ($r.Out -notmatch $ErrRe -and $r.Code -eq 0) { Write-Pass "bind -n $($b -join ' ')" } else { Write-Fail "bind -n $($b -join ' '): ($($r.Code)) $($r.Out)" }
        }
        foreach ($kv in @(@('F5', 'set-option -g @k1 key'), @('F6', 'set-window-option -g @k2 key'), @('F7', 'next-layout'), @('F8', 'rename-window keyname'))) {
            # tmux prints the full name (cmd_print uses entry->name); psmux
            # keeps a binding's command as written, aliases included, which
            # older suites rely on. Shown, not counted.
            $line = ((P list-keys -T root $kv[0]) -join ' ').Trim()
            Write-Host "  [INFO] list-keys -T root $($kv[0]): '$line' (tmux: 'bind-key -T root $($kv[0]) $($kv[1])')" -ForegroundColor DarkGray
            if ($line -notmatch [regex]::Escape($kv[0])) { Write-Fail "list-keys -T root $($kv[0]) has no binding: '$line'" }
        }
        foreach ($bad in @('kill-s')) {
            $want = (Find-Tmux $bad).Text
            $r = Invoke-P @('bind', '-n', 'F10', $bad)
            if ($r.Code -eq 1 -and $r.Out.Contains($want)) { Write-Pass "bind -n F10 $bad -> '$want'" } else { Write-Fail "bind -n F10 $bad expected rc 1 '$want', got ($($r.Code)) '$($r.Out)'" }
        }
        if (-not (Test-Path $INJ)) { Write-Fail "injector did not compile" }
        else {
            $client = Start-Process -FilePath $PSMUX -ArgumentList "-L", $script:NS, "attach", "-t", "keys" -PassThru
            Start-Sleep -Seconds 4
            # Taken with the client attached: attaching resizes the window.
            Invoke-P @('select-layout', '-t', 'keys', 'even-horizontal') | Out-Null
            $l0 = P display -p -t keys '#{window_layout}'
            & $INJ $client.Id "{F5}{SLEEP:500}{F6}{SLEEP:500}{F7}{SLEEP:500}{F8}{SLEEP:800}" | Out-Null
            Start-Sleep -Milliseconds 800
            Check "key F5 set-op" (V '@k1') 'key'
            Check "key F6 set-window-o" (WV '@k2') 'key'
            $l1 = P display -p -t keys '#{window_layout}'
            if ($l1 -ne $l0) { Write-Pass "key F7 nextl changed the layout" } else { Write-Fail "key F7 nextl left the layout '$l0'" }
            Check "key F8 rename-w" (P display -p -t keys '#{window_name}') 'keyname'
            & $INJ $client.Id "^b{SLEEP:500}:{SLEEP:600}set-op -g @p1 prompt{ENTER}{SLEEP:800}^b{SLEEP:500}:{SLEEP:600}prevl{ENTER}{SLEEP:800}^b{SLEEP:500}:{SLEEP:600}clearphist{ENTER}{SLEEP:800}" | Out-Null
            Start-Sleep -Milliseconds 800
            Check "prompt set-op" (V '@p1') 'prompt'
            $l2 = P display -p -t keys '#{window_layout}'
            if ($l2 -eq $l0) { Write-Pass "prompt prevl restored the layout" } else { Write-Fail "prompt prevl: layout '$l2' (want '$l0')" }
            & $INJ $client.Id "^b{SLEEP:500}:{SLEEP:600}pre{ENTER}{SLEEP:1000}" | Out-Null
            Start-Sleep -Milliseconds 800
            $msgs = P show-messages
            $want = (Find-Tmux 'pre').Text
            # tmux logs a status line error in the message log (status.c
            # server_add_message); psmux shows it on the status line only, a
            # message log gap of its own. Shown, not counted.
            if ($msgs.Contains($want)) { Write-Pass "prompt 'pre' -> show-messages has '$want'" } else { Write-Host "  [INFO] prompt 'pre': '$want' is not in show-messages (status line only)" -ForegroundColor DarkGray }
            if ($msgs -match 'unknown command: (set-op|prevl|clearphist)') { Write-Fail "prompt refused a name: $($Matches[0])" }
        }

        Write-Host "`n[6] a command-alias wins over a tmux prefix or alias of the same word" -ForegroundColor Yellow
        # tmux expands aliases before cmd_find (cmd-parse.y cmd_parse_expand_alias).
        Invoke-P @('set', '-s', 'command-alias[100]', 'sp=set -g @spalias hit') | Out-Null
        Invoke-P @('set', '-s', 'command-alias[101]', 'li=set -g @lialias hit') | Out-Null
        $panes0 = P display -p '#{window_panes}'
        $r = Invoke-P @('sp')
        Check "CLI sp (alias; split-window by prefix otherwise) rc" "$($r.Code) $($r.Out)" "0 "
        Check "CLI sp ran the alias" (V '@spalias') 'hit'
        Check "CLI sp did not split" (P display -p '#{window_panes}') $panes0
        $r = Invoke-P @('li')
        Check "CLI li (alias; ambiguous otherwise) rc" "$($r.Code) $($r.Out)" "0 "
        Check "CLI li ran the alias" (V '@lialias') 'hit'
        $f = Join-Path $TempHome "alias-$($script:Mode).conf"
        Set-Content -Path $f -Value @(
            "set -s command-alias[102] 'spl=set -g @splconf hit'",
            "set -s command-alias[103] 'sel=set -g @selconf hit'",
            "spl", "sel", "bind -n F11 sel"
        )
        $r = Invoke-P @('source-file', $f)
        if ($r.Out -notmatch $ErrRe) { Write-Pass "source-file of alias lines: no lookup error ($($r.Code))" } else { Write-Fail "source-file of alias lines: ($($r.Code)) $($r.Out -replace "`n", ' | ')" }
        Check "config spl ran the alias" (V '@splconf') 'hit'
        Check "config sel ran the alias" (V '@selconf') 'hit'
        $r = Invoke-P @('bind', '-n', 'F12', 'li')
        Check "CLI bind -n F12 li (alias) rc" "$($r.Code) $($r.Out)" "0 "
        Check "CLI sp still splits once the alias is gone" "$((Invoke-P @('set', '-su', 'command-alias[100]')).Code)" "0"
        Invoke-P @('sp') | Out-Null; Start-Sleep -Milliseconds 600
        Check "CLI sp without the alias is split-window" (P display -p '#{window_panes}') "$([int]$panes0 + 1)"
    }
    catch { Write-Fail "exception: $_" }
    finally {
        if ($client -and -not $client.HasExited) { Stop-Process -Id $client.Id -Force -EA SilentlyContinue }
        Invoke-P @('kill-server') | Out-Null
        Start-Sleep -Milliseconds 500
    }
}
Remove-Item Env:PSMUX_SERVER_MODE -EA SilentlyContinue
Remove-Item -Recurse -Force $TempHome -EA SilentlyContinue

if ($script:FailLines.Count) {
    Write-Host "`n=== Failures ===" -ForegroundColor Red
    $script:FailLines | ForEach-Object { Write-Host "  $_" }
}
Write-Host "`n=== Results: $($script:TestsPassed) passed, $($script:TestsFailed) failed ===" -ForegroundColor Cyan
exit $script:TestsFailed
