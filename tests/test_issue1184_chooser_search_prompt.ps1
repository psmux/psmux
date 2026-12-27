# Issue #1184: the `(search) ` prompt of the choosers (choose-tree,
# choose-session and choose-buffer) takes the editing keys of every other
# prompt, as in tmux, and a paste goes to it, not to the pane behind.
#
# THE ORACLE: tmux 3.8 (7f2a35ad). mode_tree_key gives the prompt every key
# (mode-tree.c:1515-1560), and prompt.c has the editing keys. The texts expected
# in parts 1 and 4 are what tmux 3.8 showed for the same keys, the same ones in
# choose-tree -w, choose-tree -s and choose-buffer.
#
# A chooser lives in the client, so every check reads the console of the
# attached client (tests\conread.cs). Keys go in through tests\injector.cs,
# pastes through tests\paste_host_injector.cs.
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
$root = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_chs_" + $TAG)
New-Item -ItemType Directory -Force (Join-Path $root 'data') | Out-Null
$env:USERPROFILE = $root
$env:PSMUX_DATA_DIR = Join-Path $root 'data'
$conf = Join-Path $root 'chs.conf'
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

$S = 'alpha'
$script:ns = ''; $script:client = $null
$namespaces = New-Object System.Collections.Generic.List[string]
$clients = New-Object System.Collections.Generic.List[object]

function P { (& $PSMUX -L $script:ns @args 2>&1 | Out-String).TrimEnd("`r", "`n") }
function Wait-Until([scriptblock]$cond, [int]$ms = 10000) {
    $deadline = (Get-Date).AddMilliseconds($ms)
    while ((Get-Date) -lt $deadline) { if (& $cond) { return $true }; Start-Sleep -Milliseconds 80 }
    [bool](& $cond)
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
function Pane { (P capture-pane -p -t $S) -replace '\s+', ' ' }
# The text of the prompt on the screen, or $null without one.
function Prompt {
    foreach ($l in Screen) { if ($l -match '\(search\) (.*?)\s*(?:\u2502|$)') { return $Matches[1] } }
}
# The same, with `|` at the terminal's cursor. The prompt line is the last row
# of the box, so a cursor anywhere else leaves the text without one.
function Cursor {
    $scr = @(Screen -Cursor)
    if ($scr[0] -notmatch 'x=(\d+) y=(\d+) visible=(\d)') { return 'no cursor' }
    $x = [int]$Matches[1]; $line = ([string]$scr[[int]$Matches[2] + 1]).PadRight(200); $visible = $Matches[3]
    $at = $line.IndexOf('(search) ')
    if ($visible -ne '1' -or $at -lt 0) { return "$(Prompt) without a cursor" }
    $at += 9
    ($line.Substring($at, $x - $at) + '|' + ($line.Substring($x) -replace '\s*\u2502.*$', '')).TrimEnd()
}
$titles = @{ w = 'choose-tree'; s = 'choose-session'; '=' = 'choose-buffer' }
function Chooser { foreach ($l in Screen) { if ($l -match '(choose-tree|choose-session|choose-buffer)') { return $Matches[1] } } }
function Close-Chooser {
    for ($i = 0; $i -lt 4 -and (Chooser); $i++) { Keys '^g' 300 }
}
function Open-Chooser([string]$key) {
    Close-Chooser
    Keys "^b{SLEEP:150}$key" 0
    if (-not (Wait-Until { (Chooser) -eq $titles[$key] } 5000)) { Write-Fail "$($titles[$key]) did not open" }
    Start-Sleep -Milliseconds 300
}
# Open the prompt afresh over the open chooser, type the text, press the keys.
function Edit([string]$text, [string]$keys) {
    if ($null -ne (Prompt)) { Keys '^g' }
    Keys "/$text" 120
    Keys $keys 250
    Prompt
}
function Where-Client { P list-clients -F '#{client_session}:#{window_index}' }

$CLEFT  = '{RAW:25:00:0108}'
$CRIGHT = '{RAW:27:00:0108}'
$DEL    = '{RAW:2E:00:0100}'
$BS     = '{RAW:08:08:0000}'

function Test-Mode([string]$mode) {
    Write-Host "`n========== $mode ==========" -ForegroundColor Cyan
    $script:ns = "chs$mode$TAG"; $namespaces.Add($script:ns)
    P new-session -d -s alpha -n first -x 110 -y 30 | Out-Null
    P new-session -d -s beta -n editor -x 110 -y 30 | Out-Null
    P new-window -d -t beta -n logs | Out-Null
    P set-buffer -t $S -b ba 'plain' | Out-Null
    P set-buffer -t $S -b bb 'has needle inside' | Out-Null
    P set-buffer -t $S -b bc 'plain too' | Out-Null
    $script:client = Start-Process -FilePath $PSMUX -ArgumentList '-L', $script:ns, 'attach-session', '-t', $S -PassThru
    $clients.Add($script:client)
    if (-not (Wait-Until { (P display-message -p -t $S '#{session_attached}') -eq '1' } 20000)) { Write-Fail "$mode`: the client never attached"; return }
    Wait-Until { (P capture-pane -p -t $S) -match 'PS [A-Z]:\\' } 20000 | Out-Null
    Start-Sleep -Milliseconds 800
    $paneBefore = Pane

    $path = 'ls /usr/local'
    foreach ($key in 'w', 's', '=') {
        $n = $titles[$key]
        Write-Head "$mode 1. the editing keys in $n"
        Open-Chooser $key
        Is "$n`: typing at the end"       (Edit 'abc' 'X')                'abcX'
        Is "$n`: Left, then typing"       (Edit 'abc' '{LEFT}X')          'abXc'
        Is "$n`: C-a, then typing"        (Edit 'abc' '^aX')              'Xabc'
        Is "$n`: M-b, then typing"        (Edit $path '{ALT:b}X')         'ls /usr/Xlocal'
        Is "$n`: C-w, C-a, C-y"           (Edit $path '^w^a^y')           'localls /usr/'
        Edit 'abc' '{LEFT}' | Out-Null
        Is "$n`: the cursor is where typing goes" (Cursor)                 'ab|c'
        if ($key -ne 'w') { continue }
        Is 'Home, then typing'            (Edit 'abc' '{HOME}X')          'Xabc'
        Is 'Home, End, then typing'       (Edit 'abc' '{HOME}{END}X')     'abcX'
        Is 'Home, Right, then typing'     (Edit 'abc' '{HOME}{RIGHT}X')   'aXbc'
        Is 'Home, Delete'                 (Edit 'abc' "{HOME}$DEL")       'bc'
        Is 'Left, Backspace'              (Edit 'abc' "{LEFT}$BS")        'ac'
        Is 'C-a, C-e, then typing'        (Edit 'abc' '^a^eX')            'abcX'
        Is 'C-b C-b, then typing'         (Edit 'abc' '^b^bX')            'aXbc'
        Is 'C-a C-f, then typing'         (Edit 'abc' '^a^fX')            'aXbc'
        Is 'C-a C-d'                      (Edit 'abc' '^a^d')             'bc'
        Is 'C-h'                          (Edit 'abc' '^h')               'ab'
        Is 'C-b C-k'                      (Edit 'abc' '^b^k')             'ab'
        Is 'C-u, then typing'             (Edit 'abc' '^uX')              'X'
        Is 'C-t'                          (Edit 'abc' '^t')               'acb'
        Is 'C-a M-f, then typing'         (Edit $path '^a{ALT:f}X')       'lsX /usr/local'
        Is 'C-Left, then typing'          (Edit $path "${CLEFT}X")        'ls /usr/Xlocal'
        Is 'C-a C-Right, then typing'     (Edit $path "^a${CRIGHT}X")     'lsX /usr/local'
        Is 'M-x types nothing'            (Edit 'abc' '{ALT:x}Y')         'abcY'
        P set-buffer -t $S 'BUF' | Out-Null
        Is 'C-y inserts the top buffer'   (Edit 'abc' '^b^y')             'abBUFc'
        P delete-buffer -t $S | Out-Null
    }

    Write-Head "$mode 2. leaving the prompt"
    foreach ($k in '{ESC}', '^c', '^g') {
        Open-Chooser 'w'
        Keys '/abc'
        Keys $k
        Is "$k closes the prompt, not the chooser" "[$(Prompt)] $(Chooser)" '[] choose-tree'
    }
    Open-Chooser 'w'
    Keys '/xlogs^a^d^e{ENTER}' 600
    Keys '{ENTER}' 700
    Is 'choose-tree goes to the edited search' (Where-Client) 'beta:1'
    P switch-client -t alpha | Out-Null; Start-Sleep -Milliseconds 400
    Open-Chooser 's'
    Keys '/bta{LEFT}{LEFT}e{ENTER}' 400
    Keys '{ENTER}' 700
    Is 'choose-session goes to the edited search' ((Where-Client) -replace ':.*') 'beta'
    P switch-client -t alpha | Out-Null; Start-Sleep -Milliseconds 400
    Open-Chooser '='
    Keys '/eedle^an{ENTER}' 700
    Keys 'd' 500
    Is 'choose-buffer goes to the edited search' ((@(P list-buffers -t $S -F '#{buffer_name}') -split '\s+' | Sort-Object) -join ' ') 'ba bc'

    Write-Head "$mode 3. a long text"
    Open-Chooser 'w'
    $long = ('abcdefghi ' * 10) + 'END'
    Edit $long '{RIGHT}' | Out-Null
    Is 'the end of a long text is on the screen' ((Cursor) -replace '^.*(?=.{8}$)') 'ghi END|'
    Keys '{HOME}'
    Is 'Home shows its start' ((Cursor) -replace '(?<=^.{10}).*$') '|abcdefghi'

    Write-Head "$mode 4. status-keys vi"
    P set-option -g status-keys vi | Out-Null
    Start-Sleep -Milliseconds 400
    Open-Chooser 's'
    Is 'Escape, 0, i, then typing'    (Edit 'abc' '{ESC}{SLEEP:200}0iX')   'Xabc'
    Is 'Escape, b, x'                 (Edit 'ab cd' '{ESC}{SLEEP:200}bx')  'ab d'
    Keys 'q'
    Is 'q in command mode closes the prompt' "[$(Prompt)] $(Chooser)" '[] choose-session'
    P set-option -g status-keys emacs | Out-Null
    Start-Sleep -Milliseconds 400

    Write-Head "$mode 5. paste"
    if ($noClipboard) { Write-Skip 'PSMUX_TEST_NO_CLIPBOARD is set' }
    else {
        $saved = try { Get-Clipboard -Raw -EA Stop } catch { $null }
        foreach ($shape in 'host', 'release') {
            $text = "PASTE $shape  end"
            $ok = Wait-Until { try { Set-Clipboard -Value $text -EA Stop; (Get-Clipboard -Raw -EA Stop).TrimEnd("`r", "`n") -eq $text } catch { $false } } 5000
            if (-not $ok) { Write-Skip "$shape`: the clipboard is not available"; continue }
            foreach ($key in 'w', 's', '=') {
                Open-Chooser $key
                Keys '/[]{LEFT}'
                $before = Pane
                & "$root\paste_host_injector.exe" $script:client.Id $shape 150 $text | Out-Null
                Start-Sleep -Milliseconds 1200
                Is "$shape, $($titles[$key]): the paste goes to the cursor, once" (Prompt) "[$text]"
                Is "$shape, $($titles[$key]): and not to the pane" ((Pane) -eq $before) 'True'
                Close-Chooser
            }
            Open-Chooser 's'
            Keys 'f'
            & "$root\paste_host_injector.exe" $script:client.Id $shape 150 $text | Out-Null
            Start-Sleep -Milliseconds 1200
            $filter = foreach ($l in Screen) { if ($l -match '\(filter\) (.*?)\s*(?:\u2502|$)') { $Matches[1] } }
            Is "$shape`: the session filter takes the paste, once" $filter $text
            Keys '{ESC}'
            if ($shape -ne 'release') { continue }
            foreach ($key in 'w', 's', '=') {
                Open-Chooser $key
                $before = Pane
                & "$root\paste_host_injector.exe" $script:client.Id $shape 150 $text | Out-Null
                Start-Sleep -Milliseconds 1200
                Is "$($titles[$key]) without a prompt keeps a paste from the pane" "$(Chooser), $((Pane) -eq $before)" "$($titles[$key]), True"
            }
        }
        if ($null -ne $saved) { try { Set-Clipboard -Value $saved } catch {} }
    }

    Close-Chooser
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
