#requires -Version 7
# Ctrl key case as tmux 3.8 reads it (owner decision, round 27).
#
# tmux 3.5 and later keep the case of the key after C-: `C-A` is 'A'|CTRL and
# `C-a` is 'a'|CTRL, two keys (key-string.c key_string_lookup_string). Only the
# two character caret form folds: `^A` is C-a (key-string.c:283). Config, CLI
# and prompt all use that one function, so list-keys prints C-A. A terminal's
# Ctrl+a (0x01) is C-a (tty-keys.c), so `bind C-A` never fires on Ctrl+a.
# send-keys C-A and C-a both write 0x01 to a pane (input-keys.c vt10x).
#
# psmux on Windows: Ctrl+a is C-a, Ctrl+Shift+a is C-A, and Caps Lock does not
# change either (the console reports Caps Lock Ctrl+a as `A` with Ctrl only).
#
# Layers
#   1  config file (-f) at server start: C-A / C-a distinct, ^E is C-e
#   2  source-file at run time: the same
#   3  bind-key / unbind-key from the CLI: same names, ^T, C-S-y is C-Y
#   4  set -g prefix / prefix2 (CLI and config): case kept, ^A is C-a
#   5  send-keys C-A and C-a both reach the pane as 0x01
#   6  TUI: real Ctrl+a, Ctrl+Shift+a and Caps Lock Ctrl+a (WriteConsoleInputW)
#      fire the right binding and the right prefix
#   7  TUI: bind-key typed at the command prompt keeps the case
#   8  layers 1 to 4 again with PSMUX_SERVER_MODE=shared
#
# Every server runs in its own -L namespace and is removed with
# `-L <ns> kill-server`; the attached client is stopped by its own PID only.
# Run: pwsh -NoProfile -File tests\test_ctrl_key_case_tmux38.ps1 [-Exe <psmux.exe>]
param([string]$Exe = '')

$ErrorActionPreference = 'Continue'
# Every comparison is case sensitive (-ceq / -cne): -eq calls C-A and C-a equal.
$script:Pass = 0; $script:Fail = 0
function P($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:Pass++ }
function F($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:Fail++ }
function I($m) { Write-Host "  [INFO] $m" -ForegroundColor Cyan }

$PSMUX = if ($Exe) { (Resolve-Path $Exe).Path } else { (Get-Command psmux -ErrorAction Stop).Source }
I "psmux: $PSMUX"
& $PSMUX -V 2>&1 | ForEach-Object { I "version: $_" }

$rand = Get-Random -Maximum 99999
$work = Join-Path $env:TEMP "psmux_ctrlcase_$rand"
New-Item -ItemType Directory -Force $work | Out-Null
$emptyConf = Join-Path $work 'empty.conf'
Set-Content -Path $emptyConf -Value '' -NoNewline
$env:PSMUX_CONFIG_FILE = $emptyConf

$namespaces = New-Object System.Collections.Generic.List[string]
$clientPids = New-Object System.Collections.Generic.List[int]

# No named parameter: a bare `-n` (bind-key -n) would bind to it as a prefix.
function Psm { $rest = @($args | Select-Object -Skip 1); & $PSMUX -L $args[0] @rest 2>&1 }

function Stop-All {
    foreach ($id in $clientPids) { Stop-Process -Id $id -Force -ErrorAction SilentlyContinue }
    foreach ($ns in $namespaces) { & $PSMUX -L $ns kill-server 2>&1 | Out-Null }
}

function Wait-Session($ns, $name, $timeout = 15) {
    $deadline = (Get-Date).AddSeconds($timeout)
    while ((Get-Date) -lt $deadline) {
        & $PSMUX -L $ns has-session -t $name 2>$null | Out-Null
        if ($LASTEXITCODE -ceq 0) { return $true }
        Start-Sleep -Milliseconds 300
    }
    return $false
}

# key name -> @kc value of the bindings in a table.
function Get-Bindings($ns, $table = 'root') {
    $map = [hashtable]::new([StringComparer]::Ordinal)
    foreach ($l in (Psm $ns list-keys -T $table)) {
        $s = "$l"
        if ($s -match "^\s*bind-key\s+(?:-r\s+)?-T\s+$table\s+(\S+)\s+(.*)$") {
            $k = $Matches[1]; $cmd = $Matches[2]
            if ($cmd -match '@kc\s+(\S+)') { $map[$k] = $Matches[1] }
        }
    }
    return $map
}

$conf = @'
bind-key -n C-A set -g @kc upperA
bind-key -n C-a set -g @kc lowera
bind-key -n ^E set -g @kc caretE
bind-key -n C-S-y set -g @kc csy
bind-key -n C-M-X set -g @kc cmX
bind-key -n C-M-x set -g @kc cmx
bind-key -T prefix C-O set -g @kc upperO
bind-key -T prefix C-o set -g @kc lowero
set -g prefix2 C-G
'@
$confPath = Join-Path $work 'ctrlcase.conf'
Set-Content -Path $confPath -Value $conf -Encoding utf8

$expectRoot = [System.Collections.Specialized.OrderedDictionary]::new([StringComparer]::Ordinal)
$pairs = @('C-A','upperA', 'C-a','lowera', 'C-e','caretE', 'C-Y','csy', 'C-M-X','cmX', 'C-M-x','cmx')
for ($i = 0; $i -lt $pairs.Count; $i += 2) { $expectRoot.Add($pairs[$i], $pairs[$i + 1]) }

function Check-Config($label, $ns) {
    $m = Get-Bindings $ns 'root'
    I "$label root @kc bindings: $(($m.Keys | Sort-Object | ForEach-Object { "$_=$($m[$_])" }) -join ' ')"
    $bad = @()
    foreach ($k in $expectRoot.Keys) { if ($m[$k] -cne $expectRoot[$k]) { $bad += "$k=$($m[$k]) (want $($expectRoot[$k]))" } }
    if ($bad.Count -ceq 0) { P "$label config: C-A, C-a, ^E (C-e), C-S-y (C-Y), C-M-X, C-M-x all bound as written" }
    else { F "$label config bindings wrong: $($bad -join '; ')" }
    if ($m.ContainsKey('C-E')) { F "$label ^E was bound as C-E" } else { P "$label ^E folded to C-e, no C-E" }
    $pm = Get-Bindings $ns 'prefix'
    if ($pm['C-O'] -ceq 'upperO' -and $pm['C-o'] -ceq 'lowero') { P "$label prefix table C-O and C-o distinct (C-o rotate-window replaced only by C-o)" }
    else { F "$label prefix table C-O=$($pm['C-O']) C-o=$($pm['C-o'])" }
    $p2 = ((Psm $ns show -gv prefix2) | Out-String).Trim()
    if ($p2 -ceq 'C-G') { P "$label config set -g prefix2 C-G shows C-G" } else { F "$label prefix2 shows '$p2', want C-G" }
    $msgs = (Psm $ns show-messages) | Out-String
    if ($msgs -match 'unknown key|bad key') { F "$label messages: $msgs" } else { P "$label no unknown key / bad key messages" }
}

function Check-Source($label, $ns) {
    $src = Join-Path $work "src_$label.conf"
    Set-Content -Path $src -Value "bind-key -n C-W set -g @kc upperW`nbind-key -n C-w set -g @kc lowerw`nbind-key -n '^R' set -g @kc caretR" -Encoding utf8
    Psm $ns source-file $src | Out-Null
    $m = Get-Bindings $ns 'root'
    if ($m['C-W'] -ceq 'upperW' -and $m['C-w'] -ceq 'lowerw') { P "$label source-file C-W and C-w distinct" } else { F "$label source-file C-W=$($m['C-W']) C-w=$($m['C-w'])" }
    if ($m['C-r'] -ceq 'caretR' -and -not $m.ContainsKey('C-R')) { P "$label source-file '^R' bound as C-r" } else { F "$label source-file ^R: C-r=$($m['C-r']) C-R=$($m['C-R'])" }
}

function Check-Cli($label, $ns) {
    Psm $ns bind-key -n C-Q set -g '@kc' upperQ | Out-Null
    Psm $ns bind-key -n C-q set -g '@kc' lowerq | Out-Null
    Psm $ns bind-key -n '^T' set -g '@kc' caretT | Out-Null
    Psm $ns bind-key -n C-S-u set -g '@kc' csu | Out-Null
    $m = Get-Bindings $ns 'root'
    if ($m['C-Q'] -ceq 'upperQ' -and $m['C-q'] -ceq 'lowerq') { P "$label CLI C-Q and C-q distinct" } else { F "$label CLI C-Q=$($m['C-Q']) C-q=$($m['C-q'])" }
    if ($m['C-t'] -ceq 'caretT') { P "$label CLI bind ^T bound as C-t" } else { F "$label CLI bind ^T: C-t=$($m['C-t']) (keys: $(($m.Keys | Sort-Object) -join ' '))" }
    if ($m['C-U'] -ceq 'csu' -and -not $m.ContainsKey('C-u')) { P "$label CLI bind C-S-u is C-U, as the config route reads it" } else { F "$label CLI C-S-u: C-U=$($m['C-U']) C-u=$($m['C-u'])" }
    Psm $ns unbind-key -n C-A | Out-Null
    $m = Get-Bindings $ns 'root'
    if (-not $m.ContainsKey('C-A') -and $m['C-a'] -ceq 'lowera') { P "$label CLI unbind C-A removed C-A and kept C-a" } else { F "$label after unbind C-A: C-A=$($m['C-A']) C-a=$($m['C-a'])" }
    Psm $ns bind-key -n C-A set -g '@kc' upperA | Out-Null
    $only = (Psm $ns list-keys -T root C-A | Out-String)
    if ($only -cmatch '\sC-A\s' -and $only -cnotmatch '\sC-a\s') { P "$label list-keys -T root C-A lists only C-A" } else { F "$label list-keys -T root C-A gave: $($only.Trim())" }
}

function Check-Options($label, $ns) {
    $cases = @(
        @{ Opt = 'prefix'; Val = 'C-A'; Want = 'C-A' },
        @{ Opt = 'prefix'; Val = '^A'; Want = 'C-a' },
        @{ Opt = 'prefix'; Val = 'C-a'; Want = 'C-a' },
        @{ Opt = 'prefix2'; Val = 'C-S-z'; Want = 'C-Z' },
        @{ Opt = 'prefix2'; Val = '^Z'; Want = 'C-z' }
    )
    foreach ($c in $cases) {
        Psm $ns set -g $c.Opt $c.Val | Out-Null
        $got = ((Psm $ns show -gv $c.Opt) | Out-String).Trim()
        if ($got -ceq $c.Want) { P "$label set -g $($c.Opt) $($c.Val) shows $got" } else { F "$label set -g $($c.Opt) $($c.Val) shows '$got', want $($c.Want)" }
    }
    Psm $ns set -g prefix C-b | Out-Null
    Psm $ns set -gu prefix2 | Out-Null
}

function Check-SendKeys($label, $ns) {
    $codes = Join-Path $work "codes_$label.txt"
    $reader = Join-Path $work "reader_$label.ps1"
    $ready = Join-Path $work "ready_$label.txt"
    Set-Content -Path $reader -Encoding utf8 -Value @"
Set-Content -Path '$ready' -Value ready
`$o = @()
for (`$i = 0; `$i -lt 5; `$i++) { `$k = [Console]::ReadKey(`$true); `$o += [int]`$k.KeyChar }
Set-Content -Path '$codes' -Value (`$o -join ' ')
"@
    Psm $ns new-window -d -n rd "pwsh -NoProfile -File `"$reader`"" | Out-Null
    # A cold pwsh in a fresh VM takes longer than a fixed sleep: wait for
    # the reader to say it is reading, then a moment for ReadKey to start.
    $deadline = (Get-Date).AddSeconds(30)
    while (-not (Test-Path $ready) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 200 }
    Start-Sleep -Milliseconds 700
    Psm $ns send-keys -t ':rd' C-A C-a '^A' | Out-Null
    Psm $ns send-keys -t ':rd' -l '^A' | Out-Null
    $deadline = (Get-Date).AddSeconds(15)
    while (-not (Test-Path $codes) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 200 }
    $c5 = if (Test-Path $codes) { (Get-Content $codes -Raw).Trim() } else { '(no output)' }
    if ($c5 -ceq '1 1 1 94 65') { P "$label send-keys C-A, C-a and ^A each reached the pane as 0x01, -l ^A as the text ^A" } else { F "$label send-keys C-A C-a ^A then -l ^A codes: $c5 (want 1 1 1 94 65)" }
}

try {
    # ---------------------------------------------------------------- 1-4
    Write-Host "`n--- Layers 1 to 4: config, source-file, CLI, options ---" -ForegroundColor Yellow
    $ns1 = "r27ctrlcasea$rand"; $namespaces.Add($ns1)
    $o = & $PSMUX -L $ns1 -f $confPath new-session -d -s s1 -x 120 -y 30 2>&1 | Out-String
    if ($o.Trim()) { I "new-session: $($o.Trim())" }
    if (-not (Wait-Session $ns1 's1')) { F "L1 session did not start"; throw "no session" }
    Check-Config 'L1' $ns1
    Check-Source 'L2' $ns1
    Check-Cli 'L3' $ns1
    Check-Options 'L4' $ns1
    $cfgPrefix = Join-Path $work 'prefix.conf'
    Set-Content -Path $cfgPrefix -Value "set -g prefix C-A" -Encoding utf8
    Psm $ns1 source-file $cfgPrefix | Out-Null
    $got = ((Psm $ns1 show -gv prefix) | Out-String).Trim()
    if ($got -ceq 'C-A') { P "L4 config set -g prefix C-A shows C-A" } else { F "L4 config set -g prefix C-A shows '$got'" }
    Psm $ns1 set -g prefix C-b | Out-Null

    # ---------------------------------------------------------------- 5
    Write-Host "`n--- Layer 5: send-keys C-A and C-a write 0x01 ---" -ForegroundColor Yellow
    Check-SendKeys 'L5' $ns1

    # ---------------------------------------------------------------- 6
    Write-Host "`n--- Layer 6: TUI, real Ctrl, Ctrl+Shift and Caps Lock chords ---" -ForegroundColor Yellow
    $inj = Join-Path $work 'chord.exe'
    $csc = "C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe"
    & $csc /nologo /optimize /out:$inj (Join-Path $PSScriptRoot 'issue1178_alt_chord_injector.cs') 2>&1 | Out-Null
    if (-not (Test-Path $inj)) { F "L6 injector compile failed"; throw "no injector" }
    $client = Start-Process -FilePath $PSMUX -ArgumentList '-L', $ns1, 'attach', '-t', 's1' -PassThru
    $clientPids.Add($client.Id)
    Start-Sleep -Seconds 3
    if ($client.HasExited) { F "L6 attached client exited"; throw "no client" }

    $script:Layer = 'L6'
    function Fire($chords, $want, $name) {
        Psm $ns1 set -g '@kc' none | Out-Null
        $log = & $inj $client.Id @chords 2>&1 | Out-String
        $got = ''
        $deadline = (Get-Date).AddSeconds(3)
        while ((Get-Date) -lt $deadline) {
            $got = ((Psm $ns1 show -gv '@kc') | Out-String).Trim()
            if ($got -cne 'none') { break }
            Start-Sleep -Milliseconds 150
        }
        if ($want -ceq 'none') { Start-Sleep -Milliseconds 400; $got = ((Psm $ns1 show -gv '@kc') | Out-String).Trim() }
        if ($got -ceq $want) { P "$script:Layer $name -> @kc=$got" }
        else { F "$script:Layer $name gave @kc=$got, want $want (injector: $(($log -split "`r?`n" | Where-Object { $_ }) -join ' | '))" }
    }

    Fire @('^a') 'lowera' 'Ctrl+a fires bind C-a'
    Fire @('^Sa') 'upperA' 'Ctrl+Shift+a fires bind C-A'
    Fire @('^La') 'lowera' 'Ctrl+a with Caps Lock on fires bind C-a (not C-A)'
    Fire @('^e') 'caretE' 'Ctrl+e fires bind ^E'
    Fire @('^Sy') 'csy' 'Ctrl+Shift+y fires bind C-S-y'
    Fire @('^y') 'none' 'Ctrl+y does not fire bind C-S-y'
    Fire @('^b', 'S:200', '^Lo') 'lowero' 'prefix then Caps Lock Ctrl+o fires prefix C-o'
    Fire @('^b', 'S:200', '^So') 'upperO' 'prefix then Ctrl+Shift+o fires prefix C-O'
    Fire @('^Lb', 'S:200', '^o') 'lowero' 'Caps Lock Ctrl+b is the C-b prefix'

    # The prefix: C-A fires on Ctrl+Shift+a only, C-a on Ctrl+a only.
    Psm $ns1 unbind-key -n C-A | Out-Null
    Psm $ns1 unbind-key -n C-a | Out-Null
    Psm $ns1 bind-key x set -g '@kc' px | Out-Null
    Psm $ns1 set -g prefix C-A | Out-Null
    Start-Sleep -Milliseconds 600
    Fire @('^a', 'S:200', 'P:x') 'none' 'prefix C-A: Ctrl+a then x is not the prefix'
    Psm $ns1 send-keys -t s1 C-u | Out-Null
    Fire @('^Sa', 'S:200', 'P:x') 'px' 'prefix C-A: Ctrl+Shift+a then x runs the prefix binding'
    Psm $ns1 set -g prefix C-a | Out-Null
    Start-Sleep -Milliseconds 600
    Fire @('^Sa', 'S:200', 'P:x') 'none' 'prefix C-a: Ctrl+Shift+a then x is not the prefix'
    Psm $ns1 send-keys -t s1 C-u | Out-Null
    Fire @('^La', 'S:200', 'P:x') 'px' 'prefix C-a: Caps Lock Ctrl+a then x runs the prefix binding'
    Psm $ns1 set -g prefix C-b | Out-Null
    Start-Sleep -Milliseconds 600

    # ---------------------------------------------------------------- 7
    Write-Host "`n--- Layer 7: TUI, bind-key typed at the command prompt ---" -ForegroundColor Yellow
    $script:Layer = 'L7'
    $line = "bind-key -n C-K set -g @kc upperK"
    $chords = @('^b', 'S:300', 'P::', 'S:300') + ($line.ToCharArray() | ForEach-Object { "P:$_" }) + @('ENTER', 'S:500')
    & $inj $client.Id @chords | Out-Null
    $m7 = Get-Bindings $ns1 'root'
    if ($m7['C-K'] -ceq 'upperK' -and -not $m7.ContainsKey('C-k')) { P "L7 prompt bind-key C-K registered C-K" }
    else { F "L7 prompt bind-key C-K: C-K=$($m7['C-K']) C-k=$($m7['C-k'])" }
    Fire @('^Sk') 'upperK' 'Ctrl+Shift+k fires the prompt C-K binding'

    Stop-Process -Id $client.Id -Force -ErrorAction SilentlyContinue
    & $PSMUX -L $ns1 kill-server 2>&1 | Out-Null

    # ---------------------------------------------------------------- 8
    Write-Host "`n--- Layer 8: layers 1 to 4 with PSMUX_SERVER_MODE=shared ---" -ForegroundColor Yellow
    $ns8 = "r27ctrlcases$rand"; $namespaces.Add($ns8)
    $env:PSMUX_SERVER_MODE = 'shared'
    & $PSMUX -L $ns8 -f $confPath new-session -d -s s8 -x 120 -y 30 2>&1 | Out-Null
    if (Wait-Session $ns8 's8') {
        Check-Config 'L8' $ns8
        Check-Source 'L8' $ns8
        Check-Cli 'L8' $ns8
        Check-Options 'L8' $ns8
        Check-SendKeys 'L8' $ns8
    } else { F "L8 shared session did not start" }
    $env:PSMUX_SERVER_MODE = $null
}
catch { I "aborted: $_" }
finally {
    $env:PSMUX_SERVER_MODE = $null
    Stop-All
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}

Write-Host ""
$total = $script:Pass + $script:Fail
Write-Host "RESULTS: $($script:Pass) passed, $($script:Fail) failed (of $total)" -ForegroundColor $(if ($script:Fail -ceq 0) { 'Green' } else { 'Red' })
exit $script:Fail
