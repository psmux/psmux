#requires -Version 7
# Issues #1178 and #1179: key names in bind-key.
#
# #1178: `bind-key -n M-C ...` must bind Alt+Shift+C, a key distinct from
#        M-c (Alt+c). tmux keeps the case of the key after the modifiers
#        (key-string.c key_string_lookup_string), so M-C and M-c, M-H and M-h
#        are four different bindings and a later M-h must not replace M-H.
# #1179: tmux's config lexer (cmd-parse.y yylex_token) removes quotes anywhere
#        in a word, so `bind-key -n M-'!' ...` binds M-!. The same holds for a
#        line typed at the command prompt and a file read by source-file.
#
# Layers
#   1  config file (-f) loaded at server start: list-keys shows every key
#   2  source-file at run time: the same parse
#   3  bind-key from the CLI (argv, so no lexer): case kept
#   4  TUI: real Alt and Alt+Shift chords written with WriteConsoleInputW into
#      an attached client fire the right binding
#   5  TUI: a bind-key typed at the command prompt with M-'?' then fired
#   6  layer 1 again with PSMUX_SERVER_MODE=shared
#
# Every server runs in its own -L namespace and is removed with
# `-L <ns> kill-server`; the attached client is stopped by its own PID only.
# Run: pwsh -NoProfile -File tests\test_issue1178_1179_config_key_names.ps1

$ErrorActionPreference = 'Continue'
# Every value comparison is case sensitive (-ceq / -cne): PowerShell's -eq
# calls MC and mc equal, which is the very difference under test.
$script:Pass = 0; $script:Fail = 0
function P($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:Pass++ }
function F($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:Fail++ }
function I($m) { Write-Host "  [INFO] $m" -ForegroundColor Cyan }

$PSMUX = (Get-Command psmux -ErrorAction Stop).Source
I "psmux: $PSMUX"
& $PSMUX -V 2>&1 | ForEach-Object { I "version: $_" }

$rand = Get-Random -Maximum 99999
$work = Join-Path $env:TEMP "psmux1178_$rand"
New-Item -ItemType Directory -Force $work | Out-Null
$env:PSMUX_DATA_DIR = $null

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

# The config: the issue's own lines plus the regressions around them.
$conf = @'
bind-key -n M-C set -g @k1178 MC
bind-key -n M-c set -g @k1178 mc
bind-key -n M-H set -g @k1178 MH
bind-key -n M-J set -g @k1178 MJ
bind-key -n M-h set -g @k1178 mh
bind-key -n M-j set -g @k1178 mj
bind-key -n M-L set -g @k1178 ML
bind-key -n M-l set -g @k1178 ml
bind-key -n M-'!' set -g @k1178 bang
bind-key -n M-'@' set -g @k1178 at
bind-key -n M-'#' set -g @k1178 hash
bind-key -n M-'$' set -g @k1178 dollar
bind-key -n M-'%' set -g @k1178 percent
bind-key -n M-'^' set -g @k1178 caret
bind-key -n M-'&' set -g @k1178 amp
bind-key -n M-'*' set -g @k1178 star
bind-key -n M-'(' set -g @k1178 lparen
bind-key -n M-')' set -g @k1178 rparen
bind-key -n 'M-;' set -g @k1178 semi
bind-key -n "M-'" set -g @k1178 squote
bind-key -n M-"=" set -g @k1178 equals
bind-key -n M-\: set -g @k1178 colon
bind-key -n C-M-x set -g @k1178 cmx
bind-key -n M-S-z set -g @k1178 msz
bind-key -T copy-mode-vi M-V send -X select-line
'@
$confPath = Join-Path $work 'k1178.conf'
Set-Content -Path $confPath -Value $conf -Encoding utf8

# Expected list-keys names per binding value.
$expectRoot = [System.Collections.Specialized.OrderedDictionary]::new([StringComparer]::Ordinal)
$expectPairs = @(
    'M-C','MC', 'M-c','mc', 'M-H','MH', 'M-J','MJ', 'M-h','mh', 'M-j','mj', 'M-L','ML', 'M-l','ml',
    'M-!','bang', 'M-@','at', 'M-#','hash', 'M-$','dollar', 'M-%','percent',
    'M-^','caret', 'M-&','amp', 'M-*','star', 'M-(','lparen', 'M-)','rparen',
    'M-;','semi', "M-'",'squote', 'M-=','equals', 'M-:','colon',
    'C-M-x','cmx', 'M-Z','msz'
)
for ($i = 0; $i -lt $expectPairs.Count; $i += 2) { $expectRoot.Add($expectPairs[$i], $expectPairs[$i + 1]) }

# list-keys may quote a key that needs it (M-; as "M-;" or M-\;); unquote and
# unescape before comparing.
function Get-RootBindings($ns) {
    $map = [hashtable]::new([StringComparer]::Ordinal)
    $lines = Psm $ns list-keys -T root
    foreach ($l in $lines) {
        $s = "$l"
        if ($s -match '^\s*bind-key\s+(?:-r\s+)?-T\s+root\s+(\S+)\s+(.*)$') {
            $k = $Matches[1]; $cmd = $Matches[2]
            if ($k.Length -ge 2 -and (($k[0] -ceq '"' -and $k[-1] -ceq '"') -or ($k[0] -ceq "'" -and $k[-1] -ceq "'"))) { $k = $k.Substring(1, $k.Length - 2) }
            $k = $k -replace '\\(.)', '$1'
            if ($cmd -match '@k1178\s+(\S+)') { $map[$k] = $Matches[1] }
        }
    }
    return @{ Map = $map; Raw = $lines }
}

function Check-Config-Layer($label, $ns, $sess) {
    $r = Get-RootBindings $ns
    I "$label list-keys -T root lines with @k1178:"
    $r.Raw | Where-Object { "$_" -match '@k1178' } | ForEach-Object { I "    $_" }
    $missing = @(); $wrong = @()
    foreach ($k in $expectRoot.Keys) {
        if (-not $r.Map.ContainsKey($k)) { $missing += $k }
        elseif ($r.Map[$k] -cne $expectRoot[$k]) { $wrong += "$k=>$($r.Map[$k]) (want $($expectRoot[$k]))" }
    }
    if ($missing.Count -ceq 0 -and $wrong.Count -ceq 0) { P "$label all $($expectRoot.Count) root bindings registered with the right key" }
    else {
        if ($missing.Count) { F "$label missing bindings: $($missing -join ' ')" }
        if ($wrong.Count) { F "$label bound to the wrong command: $($wrong -join '; ')" }
    }
    if ($r.Map.ContainsKey('M-C') -and $r.Map.ContainsKey('M-c') -and $r.Map['M-C'] -cne $r.Map['M-c']) { P "$label M-C and M-c are distinct (#1178)" }
    else { F "$label M-C / M-c not distinct: M-C=$($r.Map['M-C']) M-c=$($r.Map['M-c'])" }
    if ($r.Map['M-H'] -ceq 'MH' -and $r.Map['M-h'] -ceq 'mh') { P "$label later M-h did not replace earlier M-H (#1178)" }
    else { F "$label M-H=$($r.Map['M-H']) M-h=$($r.Map['M-h'])" }
    $cm = Psm $ns list-keys -T copy-mode-vi | Where-Object { "$_" -match 'select-line' }
    if (($cm | Out-String) -match '\sM-V\s') { P "$label copy-mode-vi M-V kept its case" } else { F "$label copy-mode-vi M-V: $($cm | Out-String)" }
    $msgs = (Psm $ns show-messages) | Out-String
    if ($msgs -match 'unknown key') { F "$label show-messages has unknown key errors:`n$msgs" } else { P "$label no 'unknown key' messages" }
}

try {
    # ---------------------------------------------------------------- 1
    Write-Host "`n--- Layer 1: config file at server start ---" -ForegroundColor Yellow
    $ns1 = "r27keysa$rand"; $namespaces.Add($ns1)
    $startOut = & $PSMUX -L $ns1 -f $confPath new-session -d -s s1 -x 120 -y 30 2>&1 | Out-String
    if ($startOut.Trim()) { I "new-session output:"; ($startOut -split "`r?`n") | ForEach-Object { I "    $_" } }
    if ($startOut -match 'unknown key') { F "L1 startup printed unknown key errors" } else { P "L1 startup printed no unknown key error" }
    if (-not (Wait-Session $ns1 's1')) { F "L1 session did not start"; throw "no session" }
    Check-Config-Layer 'L1' $ns1 's1'

    # ---------------------------------------------------------------- 2
    Write-Host "`n--- Layer 2: source-file at run time ---" -ForegroundColor Yellow
    $src = @'
bind-key -n M-K set -g @k1178 MK
bind-key -n M-k set -g @k1178 mk
bind-key -n M-'+' set -g @k1178 plus
bind-key -n M-"<" set -g @k1178 lt
'@
    $srcPath = Join-Path $work 'k1178_src.conf'
    Set-Content -Path $srcPath -Value $src -Encoding utf8
    $so = Psm $ns1 source-file $srcPath | Out-String
    if ($so -match 'unknown key') { F "L2 source-file: $so" } else { P "L2 source-file printed no unknown key error" }
    $m2 = (Get-RootBindings $ns1).Map
    if ($m2['M-K'] -ceq 'MK' -and $m2['M-k'] -ceq 'mk') { P "L2 M-K and M-k distinct after source-file" } else { F "L2 M-K=$($m2['M-K']) M-k=$($m2['M-k'])" }
    if ($m2['M-+'] -ceq 'plus' -and $m2['M-<'] -ceq 'lt') { P "L2 M-'+' and M-`"<`" bound as M-+ and M-<" } else { F "L2 M-+=$($m2['M-+']) M-<=$($m2['M-<'])" }

    # ---------------------------------------------------------------- 3
    Write-Host "`n--- Layer 3: bind-key from the CLI ---" -ForegroundColor Yellow
    Psm $ns1 bind-key -n M-Q set -g '@k1178' MQ | Out-Null
    Psm $ns1 bind-key -n M-q set -g '@k1178' mq | Out-Null
    Psm $ns1 bind-key -n 'M-;' set -g '@k1178' semi2 | Out-Null
    $m3 = (Get-RootBindings $ns1).Map
    if ($m3['M-Q'] -ceq 'MQ' -and $m3['M-q'] -ceq 'mq') { P "L3 CLI M-Q and M-q distinct" } else { F "L3 CLI M-Q=$($m3['M-Q']) M-q=$($m3['M-q'])" }
    if ($m3['M-;'] -ceq 'semi2') { P "L3 CLI 'M-;' bound" } else { F "L3 CLI M-;=$($m3['M-;'])" }

    # ---------------------------------------------------------------- 4
    Write-Host "`n--- Layer 4: TUI, real Alt and Alt+Shift chords ---" -ForegroundColor Yellow
    $inj = Join-Path $work 'altchord.exe'
    $csc = "C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe"
    & $csc /nologo /optimize /out:$inj (Join-Path $PSScriptRoot 'issue1178_alt_chord_injector.cs') 2>&1 | Out-Null
    if (-not (Test-Path $inj)) { F "L4 injector compile failed"; throw "no injector" }
    $client = Start-Process -FilePath $PSMUX -ArgumentList '-L', $ns1, 'attach', '-t', 's1' -PassThru
    $clientPids.Add($client.Id)
    Start-Sleep -Seconds 3
    $cl = Psm $ns1 list-clients | Out-String
    I "list-clients: $($cl.Trim())"
    if ($client.HasExited) { F "L4 attached client exited"; throw "no client" }

    $cases = @(
        @{ Chord = 'A:C'; Want = 'MC'; Name = 'Alt+Shift+C' },
        @{ Chord = 'A:c'; Want = 'mc'; Name = 'Alt+c' },
        @{ Chord = 'A:H'; Want = 'MH'; Name = 'Alt+Shift+H' },
        @{ Chord = 'A:h'; Want = 'mh'; Name = 'Alt+h' },
        @{ Chord = 'A:J'; Want = 'MJ'; Name = 'Alt+Shift+J' },
        @{ Chord = 'A:L'; Want = 'ML'; Name = 'Alt+Shift+L' },
        @{ Chord = 'A:l'; Want = 'ml'; Name = 'Alt+l' },
        @{ Chord = 'A:K'; Want = 'MK'; Name = 'Alt+Shift+K (source-file)' },
        @{ Chord = 'A:!'; Want = 'bang'; Name = 'Alt+Shift+1 (!)' },
        @{ Chord = 'A:#'; Want = 'hash'; Name = 'Alt+Shift+3 (#)' },
        @{ Chord = 'A:$'; Want = 'dollar'; Name = 'Alt+Shift+4 ($)' },
        @{ Chord = 'A:('; Want = 'lparen'; Name = 'Alt+Shift+9 (()' },
        @{ Chord = 'A:;'; Want = 'semi2'; Name = 'Alt+;' },
        @{ Chord = 'A:Z'; Want = 'msz'; Name = 'Alt+Shift+Z (M-S-z)' }
    )
    foreach ($c in $cases) {
        Psm $ns1 set -g '@k1178' none | Out-Null
        $log = & $inj $client.Id $c.Chord 2>&1 | Out-String
        $got = ''
        $deadline = (Get-Date).AddSeconds(4)
        while ((Get-Date) -lt $deadline) {
            $got = ((Psm $ns1 show -gv '@k1178') | Out-String).Trim()
            if ($got -cne 'none') { break }
            Start-Sleep -Milliseconds 150
        }
        if ($got -ceq $c.Want) { P "L4 $($c.Name) fired @k1178=$got" }
        else { F "L4 $($c.Name) gave @k1178=$got, want $($c.Want) (injector: $($log.Trim()))" }
    }

    # ---------------------------------------------------------------- 5
    Write-Host "`n--- Layer 5: TUI, bind-key typed at the command prompt ---" -ForegroundColor Yellow
    Psm $ns1 set -g '@k1178' none | Out-Null
    $line = "bind-key -n M-'?' set -g @k1178 qmark"
    $chords = @('^b', 'S:300', 'P::', 'S:300') + ($line.ToCharArray() | ForEach-Object { "P:$_" }) + @('ENTER', 'S:500')
    $log5 = & $inj $client.Id @chords 2>&1 | Out-String
    $m5 = (Get-RootBindings $ns1).Map
    if ($m5['M-?'] -ceq 'qmark') { P "L5 prompt bind-key M-'?' registered M-?" }
    else {
        F "L5 prompt bind-key M-'?' not registered as M-? (map has: $((($m5.Keys | Where-Object { $_ -like 'M-*' }) | Sort-Object) -join ' '))"
        I "messages: $((Psm $ns1 show-messages | Out-String).Trim())"
    }
    & $inj $client.Id 'A:?' | Out-Null
    Start-Sleep -Milliseconds 600
    $got5 = ((Psm $ns1 show -gv '@k1178') | Out-String).Trim()
    if ($got5 -ceq 'qmark') { P "L5 Alt+Shift+/ (?) fired the prompt binding" } else { F "L5 Alt+? gave @k1178=$got5" }

    Stop-Process -Id $client.Id -Force -ErrorAction SilentlyContinue
    & $PSMUX -L $ns1 kill-server 2>&1 | Out-Null

    # ---------------------------------------------------------------- 6
    Write-Host "`n--- Layer 6: config file, PSMUX_SERVER_MODE=shared ---" -ForegroundColor Yellow
    $ns6 = "r27keyss$rand"; $namespaces.Add($ns6)
    $env:PSMUX_SERVER_MODE = 'shared'
    $o6 = & $PSMUX -L $ns6 -f $confPath new-session -d -s s6 -x 120 -y 30 2>&1 | Out-String
    if ($o6 -match 'unknown key') { F "L6 startup printed unknown key errors" } else { P "L6 startup printed no unknown key error" }
    if (Wait-Session $ns6 's6') {
        Check-Config-Layer 'L6' $ns6 's6'
        Psm $ns6 source-file $srcPath | Out-Null
        $m6 = (Get-RootBindings $ns6).Map
        if ($m6['M-K'] -ceq 'MK' -and $m6['M-k'] -ceq 'mk' -and $m6['M-+'] -ceq 'plus') { P "L6 shared source-file M-K/M-k/M-+ right" } else { F "L6 shared source-file M-K=$($m6['M-K']) M-k=$($m6['M-k']) M-+=$($m6['M-+'])" }
    } else { F "L6 shared session did not start" }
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
