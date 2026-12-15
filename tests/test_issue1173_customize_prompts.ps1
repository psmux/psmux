# Issue #1173: customize-mode: the value editor, the search and the filter are prompts with
# the keys of every other prompt, as in tmux.
#
# tmux opens its prompt for each of them (mode_tree_set_prompt) and hands it
# every key (mode-tree.c:1515 to :1560 at 3.8): the value starts as the one the
# option has with the cursor at its end (window-customize.c,
# window_customize_set_option), `/`, `?` and `C-s` open `(search) `, `n` and
# `N` repeat the search, `f` opens `(filter) ` and `c` clears the filter
# (mode-tree.c:1773 to :1800). A search matches a part of the name, ignores
# case when it is all lower case, and wraps around.
#
# GROUND TRUTH: `show-options -gv` for what an edit wrote, the `customize_*`
# fields of `dump-state` for the row that is selected and the text a prompt
# holds, and the console of the attached client (tests\conread.cs) for what is
# on the screen. Keys go in through tests\injector.cs, pastes through
# tests\paste_host_injector.cs.
#
# Every check runs in the default server mode and with PSMUX_SERVER_MODE=shared.
#
# Set PSMUX_TEST_BIN to test a binary that is not on PATH. The paste checks
# write the clipboard; set PSMUX_TEST_NO_CLIPBOARD=1 to leave them out.

[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$OutputEncoding = [System.Text.Encoding]::UTF8
$ErrorActionPreference = "Continue"
$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }
$noClipboard = [bool]$env:PSMUX_TEST_NO_CLIPBOARD
$script:TestsPassed = 0; $script:TestsFailed = 0; $script:TestsSkipped = 0

function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:TestsFailed++ }
function Write-Skip($m) { Write-Host "  [SKIP] $m" -ForegroundColor Yellow; $script:TestsSkipped++ }
function Write-Head($m) { Write-Host "`n--- $m ---" -ForegroundColor Yellow }
function Is($label, $got, $want) {
    if ([string]$got -ceq [string]$want) { Write-Pass "$label -> [$want]" } else { Write-Fail "$label gave [$got], expected [$want]" }
}

Write-Host "binary: $PSMUX ($((& $PSMUX -V) -join ' '))" -ForegroundColor Cyan
Get-ChildItem Env: | Where-Object Name -match '^(PSMUX_|TMUX)|^NO_COLOR$|^SHELL$' | ForEach-Object { Remove-Item "Env:$($_.Name)" }
$savedProfile = $env:USERPROFILE
$TAG  = [guid]::NewGuid().ToString('N').Substring(0, 6)
$root = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_cust_" + $TAG)
New-Item -ItemType Directory -Force (Join-Path $root 'data') | Out-Null
$env:USERPROFILE = $root
$env:PSMUX_DATA_DIR = Join-Path $root 'data'
$conf = Join-Path $root 'cust.conf'
$shell = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
"set -g default-shell $shell`nset -g word-separators '-./'`nset -g status-interval 0" | Set-Content $conf -Encoding ascii
$env:PSMUX_CONFIG_FILE = $conf
$env:PSMUX_NO_WARM = '1'
# The panes start here, so what their shell writes under the private profile
# stays in it.
Push-Location $root

$csc = Join-Path ([Runtime.InteropServices.RuntimeEnvironment]::GetRuntimeDirectory()) 'csc.exe'
if (-not (Test-Path $csc)) { $csc = "$env:SystemRoot\Microsoft.NET\Framework64\v4.0.30319\csc.exe" }
foreach ($tool in 'conread', 'injector', 'paste_host_injector') {
    & $csc /nologo /optimize "/out:$root\$tool.exe" (Join-Path $PSScriptRoot "$tool.cs") 2>&1 | Out-Null
    if (-not (Test-Path "$root\$tool.exe")) {
        Write-Fail "could not build tests\$tool.cs"
        $env:USERPROFILE = $savedProfile
        exit 1
    }
}

$S = 'cust'
$script:ns = ''; $script:client = $null
$namespaces = New-Object System.Collections.Generic.List[string]
$clients = New-Object System.Collections.Generic.List[object]

function P { (& $PSMUX -L $script:ns @args 2>&1 | Out-String).TrimEnd("`r", "`n") }
function Wait-Until([scriptblock]$cond, [int]$ms = 10000) {
    $deadline = (Get-Date).AddMilliseconds($ms)
    while ((Get-Date) -lt $deadline) { if (& $cond) { return $true }; Start-Sleep -Milliseconds 80 }
    [bool](& $cond)
}

# One command over a connection of its own; the reply as text.
function Tcp([string]$line) {
    $port = (Get-Content (Join-Path $env:PSMUX_DATA_DIR "$($script:ns)__$S.port") -Raw).Trim()
    $key  = (Get-Content (Join-Path $env:PSMUX_DATA_DIR "$($script:ns)__$S.key") -Raw).Trim()
    $t = [System.Net.Sockets.TcpClient]::new('127.0.0.1', [int]$port)
    $t.ReceiveTimeout = 5000
    $st = $t.GetStream()
    $bytes = [Text.Encoding]::UTF8.GetBytes("AUTH $key`n$line`n")
    $st.Write($bytes, 0, $bytes.Length); $st.Flush()
    $t.Client.Shutdown([System.Net.Sockets.SocketShutdown]::Send)
    $r = [IO.StreamReader]::new($st, [Text.Encoding]::UTF8)
    $text = try { $r.ReadToEnd() } catch { '' }
    $t.Close()
    $text
}
function State {
    foreach ($l in ((Tcp 'dump-state') -split "`n")) {
        if ($l.StartsWith('{')) { return $l | ConvertFrom-Json }
    }
}
function Keys([string]$spec, [int]$settle = 250) {
    & "$root\injector.exe" $script:client.Id $spec | Out-Null
    Start-Sleep -Milliseconds $settle
}
# The client's screen, and with -Cursor its cursor as x, y and visible.
function Screen([switch]$Cursor) {
    $o = Join-Path $root 'screen.txt'
    $a = @("$($script:client.Id)", '-u'); if ($Cursor) { $a += '-c' }
    Start-Process -FilePath "$root\conread.exe" -ArgumentList $a -Wait -WindowStyle Hidden -RedirectStandardOutput $o | Out-Null
    Get-Content $o -Encoding UTF8
}
function Opt($name) { P show-options -gv $name }
function Pane { (P capture-pane -p -t $S) -replace '\s+', ' ' }
function Active { [bool](State).customize_active }
function Editing { [bool](State).customize_editing }
function Selected { $s = State; ($s.customize_options | Where-Object { $_.i -eq $s.customize_selected }).n }
function Buf { [string](State).customize_edit_buf }

# Close the list as a user does: C-g for a prompt that is still open, then q.
# C-g closes the list itself when no prompt is open, so it is sent only to one.
function Close-Customize {
    if (-not (Active)) { return }
    $st = State
    Keys $(if ($st.customize_prompt -or $st.customize_editing) { '^g{SLEEP:120}q' } else { 'q' }) 0
    if (-not (Wait-Until { -not (Active) } 3000)) { Keys '{ESC}{SLEEP:120}{ESC}' 0; Wait-Until { -not (Active) } 3000 | Out-Null }
}
function Open-Customize {
    Close-Customize
    Tcp 'customize-mode' | Out-Null
    if (-not (Wait-Until { Active })) { Write-Fail 'customize-mode did not open' }
    Start-Sleep -Milliseconds 250
}
# Open the list on the row of `name`: its number and Enter (digit jump).
function Select-Row([string]$name) {
    Open-Customize
    $names = @((State).customize_options | ForEach-Object n)
    $row = [array]::IndexOf($names, $name) + 1
    if ($row -gt 1) { Keys "$row{ENTER}" 0 | Out-Null }
    Wait-Until { (Selected) -eq $name } 3000 | Out-Null
}
# Give the option a value, edit it with the keys, press Enter: the new value.
function Edit([string]$name, [string]$value, [string]$keys) {
    P set-option -g $name $value | Out-Null
    Select-Row $name
    Keys '{ENTER}' 0
    Wait-Until { Editing } 3000 | Out-Null
    Keys "$keys{ENTER}" 0
    Wait-Until { -not (Editing) } 2000 | Out-Null
    Opt $name
}

$CLEFT  = '{RAW:25:00:0108}'
$CRIGHT = '{RAW:27:00:0108}'
$DEL    = '{RAW:2E:00:0100}'
$BS     = '{RAW:08:08:0000}'

function Test-Mode([string]$mode) {
    Write-Host "`n========== $mode ==========" -ForegroundColor Cyan
    $script:ns = "cust$mode$TAG"; $namespaces.Add($script:ns)
    P new-session -d -s $S -x 110 -y 30 | Out-Null
    $script:client = Start-Process -FilePath $PSMUX -ArgumentList '-L', $script:ns, 'attach-session', '-t', $S -PassThru
    $clients.Add($script:client)
    if (-not (Wait-Until { (P display-message -p -t $S '#{session_attached}') -eq '1' } 20000)) { Write-Fail "$mode`: the client never attached"; return }
    Wait-Until { (P capture-pane -p -t $S) -match 'PS [A-Z]:\\' } 20000 | Out-Null
    Start-Sleep -Milliseconds 800
    $paneBefore = Pane

    Write-Head "$mode 1. the editing keys"
    $v = 'ls /usr/local'
    Is 'typing at the end'              (Edit 'status-left' 'abc' 'X')               'abcX'
    Is 'Backspace'                      (Edit 'status-left' 'abc' $BS)            'ab'
    Is 'Left, then typing'              (Edit 'status-left' 'abc' '{LEFT}X')         'abXc'
    Is 'Home, then typing'              (Edit 'status-left' 'abc' '{HOME}X')         'Xabc'
    Is 'Home, End, then typing'         (Edit 'status-left' 'abc' '{HOME}{END}X')    'abcX'
    Is 'Home, Right, then typing'       (Edit 'status-left' 'abc' '{HOME}{RIGHT}X')  'aXbc'
    Is 'Home, Delete'                   (Edit 'status-left' 'abc' "{HOME}$DEL")      'bc'
    Is 'C-a, then typing'               (Edit 'status-left' 'abc' '^aX')             'Xabc'
    Is 'C-a, C-e, then typing'          (Edit 'status-left' 'abc' '^a^eX')           'abcX'
    Is 'C-b C-b, then typing'           (Edit 'status-left' 'abc' '^b^bX')           'aXbc'
    Is 'C-a C-f, then typing'           (Edit 'status-left' 'abc' '^a^fX')           'aXbc'
    Is 'C-a C-d'                        (Edit 'status-left' 'abc' '^a^d')            'bc'
    Is 'C-h'                            (Edit 'status-left' 'abc' '^h')              'ab'
    Is 'C-b C-k'                        (Edit 'status-left' 'abc' '^b^k')            'ab'
    Is 'C-u, then typing'               (Edit 'status-left' 'abc' '^uX')             'X'
    Is 'C-t'                            (Edit 'status-left' 'abc' '^t')              'acb'
    Is 'M-b, then typing'               (Edit 'status-left' $v '{ALT:b}X')           'ls /usr/Xlocal'
    Is 'C-a M-f, then typing'           (Edit 'status-left' $v '^a{ALT:f}X')         'lsX /usr/local'
    Is 'C-Left, then typing'            (Edit 'status-left' $v "${CLEFT}X")          'ls /usr/Xlocal'
    Is 'C-a C-Right, then typing'       (Edit 'status-left' $v "^a${CRIGHT}X")       'lsX /usr/local'
    Is 'C-w'                            (Edit 'status-left' $v '^w')                 'ls /usr/'
    Is 'C-w, C-a, C-y'                  (Edit 'status-left' $v '^w^a^y')             'localls /usr/'
    P set-buffer 'BUF' | Out-Null
    Is 'C-y inserts the top buffer'     (Edit 'status-left' 'abc' '^b^y')            'abBUFc'
    Is 'M-x types nothing'              (Edit 'status-left' 'abc' '{ALT:x}Y')        'abcY'

    Write-Head "$mode 2. what is not edited stays as it is"
    P set-option -gu '@ran' | Out-Null
    Is 'a value with quotes'            (Edit 'status-left' 'a "b c" d' 'X')         'a "b c" dX'
    Is 'a value with single quotes'     (Edit 'status-left' "a 'b c' d" 'X')         "a 'b c' dX"
    Is 'a value with double spaces'     (Edit 'status-left' 'a  b   c' 'X')          'a  b   cX'
    Is 'a value with a trailing space'  (Edit 'status-left' 'abc ' '{HOME}X')        'Xabc '
    Is 'a value with a backslash'       (Edit 'status-left' 'C:\a\b' 'X')            'C:\a\bX'
    Is 'a value with a semicolon'       (Edit 'status-left' 'a ; set -g @ran yes' 'X') 'a ; set -g @ran yesX'
    Is 'nothing of the value ran'       (Opt '@ran')                                 'psmux: invalid option: @ran'
    Is 'typed quotes and spaces'        (Edit 'status-left' 'a' ' "b  c"')           'a "b  c"'
    $ja = [string][char]0x65E5 + [char]0x672C + 'x'
    $got = Edit 'status-left' "$ja" '{HOME}{RIGHT}X'
    Is 'the cursor moves by characters' (($got.ToCharArray() | ForEach-Object { '{0:X}' -f [int]$_ }) -join ' ') '65E5 58 672C 78'

    Write-Head "$mode 3. keys faster than the screen"
    # One write of 20 keys, as a fast typist's reach a client that was busy.
    $burst = '{UTF16:' + (([int][char]'a'..[int][char]'t' | ForEach-Object { '{0:X4}' -f $_ }) -join ',') + '}'
    Is 'twenty keys at once'            (Edit 'status-left' 'x' $burst)              'xabcdefghijklmnopqrst'
    P set-option -g status-left 'abc' | Out-Null
    Select-Row 'status-left'
    Keys '{ENTER}d{ENTER}'
    Is 'd right after Enter is text'    (Opt 'status-left')                          'abcd'

    Write-Head "$mode 4. leaving the prompt"
    foreach ($k in '{ESC}', '^c', '^g') {
        P set-option -g status-left 'keep' | Out-Null
        Select-Row 'status-left'
        Keys '{ENTER}'
        Keys "X$k"
        Is "$k keeps the value" "$(Opt 'status-left'), editing $(Editing), open $(Active)" 'keep, editing False, open True'
    }
    P set-option -g escape-time 500 | Out-Null
    Select-Row 'escape-time'
    Keys '{ENTER}'
    Keys 'x{ENTER}'
    Is 'a refused value stays in the prompt' "$(Opt 'escape-time'), editing $(Editing), $(Buf)" '500, editing True, 500x'

    Write-Head "$mode 5. search"
    Open-Customize
    $first = Selected
    Keys '/'
    Keys 'word-sep'
    Is 'the search prompt holds the text' (Buf) 'word-sep'
    $shown = [bool]((Screen) -match '\(search\) word-sep')
    Is 'the search prompt is on the screen' $shown 'True'
    Is 'the row stays until Enter' (Selected) $first
    Keys '{ENTER}'
    Is '/ finds the next match' (Selected) 'word-separators'
    Open-Customize
    Keys '/STATUS-LEFT{ENTER}'
    Is 'a capital letter matches case' (Selected) $first
    Open-Customize
    Keys '/xstatus-lef^a^d^e{LEFT}{RIGHT}t{ENTER}'
    Is 'the editing keys work in the search prompt' (Selected) 'status-left'
    Open-Customize
    Keys '/status-left{ENTER}'
    $seen = @(Selected)
    Keys 'n'; $seen += Selected
    Keys 'n'; $seen += Selected
    Keys 'n'; $seen += Selected
    Keys 'N'; $seen += Selected
    $hits = @((State).customize_options | Where-Object { $_.n -like '*status-left*' } | ForEach-Object n)
    $want = @(0, 1, 2, 3, 2 | ForEach-Object { $hits[$_ % $hits.Count] })
    Is 'n and N repeat and wrap' ($seen -join ' ') ($want -join ' ')
    foreach ($k in '?', '^s') {
        Open-Customize
        Keys "$k{SLEEP:150}word-sep{ENTER}"
        Is "$k opens the search too" (Selected) 'word-separators'
    }
    Open-Customize
    Keys '/word{ESC}'
    Is 'Escape leaves the search, not the list' "$(Selected), open $(Active)" "$first, open True"

    Write-Head "$mode 6. filter"
    Open-Customize
    $all = @((State).customize_options).Count
    Keys 'f'
    Keys 'Xstatus-left^a^d'
    Is 'the filter prompt holds the text' (Buf) 'status-left'
    $shown = [bool]((Screen) -match '\(filter\) status-left')
    Is 'the filter prompt is on the screen' $shown 'True'
    Keys '{ENTER}'
    Is 'the list holds the matches' ((@((State).customize_options | ForEach-Object n)) -join ' ') ($hits -join ' ')
    Is 'the first match is selected' (Selected) $hits[0]
    Keys 'f'
    Is 'the prompt starts as the filter' (Buf) 'status-left'
    Keys '-length{ENTER}'
    Is 'the filter was extended' ((@((State).customize_options | ForEach-Object n)) -join ' ') 'status-left-length'
    Keys 'c'
    Is 'c clears the filter' (@((State).customize_options).Count) $all

    Write-Head "$mode 7. Ctrl and Alt over the list"
    P set-option -g status-left 'keep' | Out-Null
    foreach ($k in '^d', '{ALT:d}') {
        Select-Row 'status-left'
        Keys $k
        Is "$k resets nothing" "$(Opt 'status-left'), open $(Active)" 'keep, open True'
        P set-option -g status-left 'keep' | Out-Null
    }
    Open-Customize
    $rows = @((State).customize_options | ForEach-Object n)
    foreach ($step in @('^n', 1), @('^n', 2), @('^p', 1), @('^f', 21), @('^b', 1), @('^k', 1), @('{ALT:j}', 1)) {
        Keys $step[0]
        Is "$($step[0]) is on row $($step[1])" (Selected) $rows[$step[1]]
    }
    Keys '^g'
    Is 'C-g closes the list' (Active) 'False'

    Write-Head "$mode 8. the screen"
    $long = ('abcdefghi ' * 12) + 'END'
    P set-option -g status-left $long | Out-Null
    Select-Row 'status-left'
    Keys '{ENTER}'
    $scr = Screen -Cursor
    $cur = if ($scr[0] -match 'x=(\d+) y=(\d+) visible=(\d)') { [int]$Matches[1], [int]$Matches[2], $Matches[3] }
    $line = [string]$scr[$cur[1] + 1]
    $before = if ($cur[0] -ge 3 -and $line.Length -ge $cur[0]) { $line.Substring($cur[0] - 3, 3) } else { '' }
    Is 'the cursor is after the end of a long value' "$before, visible $($cur[2])" 'END, visible 1'
    Keys '{HOME}'
    $scr = Screen -Cursor
    $cur = if ($scr[0] -match 'x=(\d+) y=(\d+) visible=(\d)') { [int]$Matches[1], [int]$Matches[2], $Matches[3] }
    $line = ([string]$scr[$cur[1] + 1]).PadRight(200)
    Is 'Home shows its start' $line.Substring($cur[0], 9) 'abcdefghi'

    Write-Head "$mode 9. status-keys vi"
    P set-option -g status-keys vi | Out-Null
    Start-Sleep -Milliseconds 400
    Is 'Escape, 0, i, then typing'      (Edit 'status-left' 'abc' '{ESC}{SLEEP:200}0iX')  'Xabc'
    Is 'Escape, b, x'                   (Edit 'status-left' 'ab cd' '{ESC}{SLEEP:200}bx') 'ab d'
    P set-option -g status-keys emacs | Out-Null

    Write-Head "$mode 10. paste"
    if ($noClipboard) { Write-Skip 'PSMUX_TEST_NO_CLIPBOARD is set' }
    else {
        $saved = try { Get-Clipboard -Raw -EA Stop } catch { $null }
        foreach ($shape in 'host', 'release') {
            $text = "PASTE $shape  end"
            $ok = Wait-Until { try { Set-Clipboard -Value $text -EA Stop; (Get-Clipboard -Raw -EA Stop).TrimEnd("`r", "`n") -eq $text } catch { $false } } 5000
            if (-not $ok) { Write-Skip "$shape`: the clipboard is not available"; continue }
            P set-option -g status-left '[]' | Out-Null
            Select-Row 'status-left'
            Keys '{ENTER}'
            Keys '{LEFT}'
            & "$root\paste_host_injector.exe" $script:client.Id $shape 150 $text | Out-Null
            Start-Sleep -Milliseconds 1200
            Is "$shape`: the paste goes to the cursor, once" (Buf) "[$text]"
            Keys '{ENTER}'
            Is "$shape`: the value" (Opt 'status-left') "[$text]"
        }
        if ($null -ne $saved) { try { Set-Clipboard -Value $saved } catch {} }
    }

    Close-Customize
    Is 'no key reached the pane' (Pane) $paneBefore
}

try {
    Test-Mode 'default'
    $env:PSMUX_SERVER_MODE = 'shared'
    Test-Mode 'shared'
}
finally {
    foreach ($c in $clients) { try { if (-not $c.HasExited) { $c.Kill() } } catch {} }
    foreach ($mode in 'shared', $null) {
        if ($mode) { $env:PSMUX_SERVER_MODE = $mode } else { Remove-Item Env:PSMUX_SERVER_MODE -EA SilentlyContinue }
        foreach ($n in $namespaces) { & $PSMUX -L $n kill-server 2>$null | Out-Null }
    }
    Start-Sleep -Milliseconds 500
    Remove-Item Env:PSMUX_DATA_DIR, Env:PSMUX_CONFIG_FILE, Env:PSMUX_NO_WARM -ErrorAction SilentlyContinue
    $env:USERPROFILE = $savedProfile
    Pop-Location
    Remove-Item -Recurse -Force $root -ErrorAction SilentlyContinue
}

Write-Host "`nResults: $script:TestsPassed passed, $script:TestsFailed failed, $script:TestsSkipped skipped"
exit $script:TestsFailed
