# Issue #1223: the rename overlay (prefix , and prefix $) and the session list's
# filter (prefix s, then f) take their keys through the one prompt the other
# prompts share (src/prompt.rs), so they have its history, `status-keys vi`,
# Tab completion and paste rule, as every prompt does in tmux.
#
# THE ORACLE: tmux 3.8a (f07aba2f9), measured with the same keys in a nested
# client. tmux renames through `command-prompt -I'#W'`, a prompt of the
# `command` type, which walks the command history and completes with Tab
# (prompt.c:1311, :1413 and :1695 at tag 3.8a). The tree mode's `f` opens a
# `(filter) ` prompt on the filter there is, sets it on Enter and keeps it on
# Escape, and `c` clears it (mode-tree.c:1322 and :1798 to :1806). Both
# prompts of the tree mode are of the `search` type, so they walk the search
# history. A paste is the keys it is made of: its line end is Enter.
#
#   tmux 3.8a, measured                                 expected here
#   `:display-message hist1`, then `prefix ,` C-u Up      name: display-message hist1
#   `status-keys vi`, `prefix ,` C-u `abc` Escape `x`     name: ab
#   `prefix s`, `f` `ab` Left `X`, Home `Y`, C-a `Z`      (filter) aXb, YaXb, ZYaXb
#   `status-keys vi`, `prefix s`, `f` `abc` Escape `x`    (filter) ab
#   `prefix s`, `f`, paste `ab<newline>cd`                the filter prompt closes, the list stays
#   VT route: `prefix ,` C-u `abcd` Left Left, paste XY   name: abXYcd
#   VT route: `prefix ,` C-u, paste `ab<newline>cd`       window `ab`, `cd` at the shell
#
# A chooser and the rename overlay live in the client, so the checks read the
# console of the attached client (tests\conread.cs). Keys go in through
# tests\injector.cs. A paste goes in through tests\paste_host_injector.cs:
# on the console route as the records Windows Terminal writes, and on the VT
# route (PSMUX_VT_INPUT=1, as WezTerm and ssh reach psmux) as a bracketed
# paste.
#
# Every check runs in the default server mode and with PSMUX_SERVER_MODE=shared.
# Set PSMUX_TEST_BIN to test a binary that is not on PATH.

[Console]::OutputEncoding = [System.Text.Encoding]::UTF8
$OutputEncoding = [System.Text.Encoding]::UTF8
$ErrorActionPreference = "Continue"
$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }
$script:TestsPassed = 0; $script:TestsFailed = 0; $script:TestsSkipped = 0

function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:TestsFailed++ }
function Write-Head($m) { Write-Host "`n--- $m ---" -ForegroundColor Yellow }
function Is($label, $got, $want) {
    if ([string]$got -ceq [string]$want) { Write-Pass "$label -> [$want]" } else { Write-Fail "$label gave [$got], expected [$want]" }
}

Write-Host "binary: $PSMUX ($((& $PSMUX -V) -join ' '))" -ForegroundColor Cyan
Get-ChildItem Env: | Where-Object Name -match '^(PSMUX_|TMUX)|^NO_COLOR$|^SHELL$' | ForEach-Object { Remove-Item "Env:$($_.Name)" }
$savedProfile = $env:USERPROFILE
$TAG  = [guid]::NewGuid().ToString('N').Substring(0, 6)
$root = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_prf_" + $TAG)
New-Item -ItemType Directory -Force (Join-Path $root 'data') | Out-Null
$env:USERPROFILE = $root
$env:PSMUX_DATA_DIR = Join-Path $root 'data'
$conf = Join-Path $root 'prf.conf'
$shell = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
"set -g default-shell $shell`nset -g status-interval 0" | Set-Content $conf -Encoding ascii
$env:PSMUX_CONFIG_FILE = $conf
$env:PSMUX_NO_WARM = '1'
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

$S = 'm'
$script:ns = ''; $script:client = $null
$namespaces = New-Object System.Collections.Generic.List[string]
$clients = New-Object System.Collections.Generic.List[object]

function P { (& $PSMUX -L $script:ns @args 2>&1 | Out-String).TrimEnd("`r", "`n") }
function Wait-Until([scriptblock]$cond, [int]$ms = 10000) {
    $deadline = (Get-Date).AddMilliseconds($ms)
    while ((Get-Date) -lt $deadline) { if (& $cond) { return $true }; Start-Sleep -Milliseconds 80 }
    [bool](& $cond)
}
function Keys([string]$spec, [int]$settle = 300) {
    & "$root\injector.exe" $script:client.Id $spec | Out-Null
    Start-Sleep -Milliseconds $settle
}
function Screen {
    $o = Join-Path $root 'screen.txt'
    Start-Process -FilePath "$root\conread.exe" -ArgumentList "$($script:client.Id)", '-u' -Wait -WindowStyle Hidden -RedirectStandardOutput $o | Out-Null
    Get-Content $o -Encoding UTF8
}
# The first match of `$pattern`'s group on the client's screen, or <none>, so
# that an empty prompt and no prompt read differently.
function Find([string]$pattern) {
    foreach ($l in Screen) { if ($l -match $pattern) { return $Matches[1] } }
    '<none>'
}
function RenameBox { Find 'name: (.*?)\s*(?:\u2502|$)' }
function FilterPrompt { Find '\(filter\) (.*?)\s*(?:\u2502|$)' }
function SearchPrompt { Find '\(search\) (.*?)\s*(?:\u2502|$)' }
function FilterShown { Find '\(filter: (.*?)\)' }
function Chooser { Find '(choose-session)' }
# The session rows the list shows, by name, in order.
# The attached session's row has a `*` after its number.
function Rows { @(foreach ($l in Screen) { if ($l -match '^\W*\d+\.\s+(?:\*\s+)?(\w+):') { $Matches[1] } }) -join ',' }
function WinName { P display-message -p -t "${S}:0" '#{window_name}' }
function ClientSession { P list-clients -F '#{client_session}' }
function Close-Chooser { for ($i = 0; $i -lt 4 -and (Chooser) -ne '<none>'; $i++) { Keys '^g' 300 } }
function Open-Sessions {
    Close-Chooser
    Keys '^b{SLEEP:150}s' 0
    if (-not (Wait-Until { (Chooser) -eq 'choose-session' } 5000)) { Write-Fail 'choose-session did not open' }
    Start-Sleep -Milliseconds 300
}
function Open-Rename {
    Keys '^b{SLEEP:150},' 0
    if (-not (Wait-Until { (RenameBox) -ne '<none>' } 5000)) { Write-Fail 'the rename overlay did not open' }
    Start-Sleep -Milliseconds 200
}
function Close-Rename { for ($i = 0; $i -lt 3 -and (RenameBox) -ne '<none>'; $i++) { Keys '^c' 300 } }
# A bracketed paste, as a terminal sends one to a client on the VT route.
function BPaste([string]$text) {
    $f = Join-Path $root 'bp.txt'; $e = [char]27
    [IO.File]::WriteAllText($f, "$e[200~$text$e[201~", (New-Object Text.UTF8Encoding($false)))
    & "$root\paste_host_injector.exe" $script:client.Id host 60 "@$f" | Out-Null
    Start-Sleep -Milliseconds 1000
}
# A paste on the console route, written as Windows Terminal writes it.
function WtPaste([string]$text) {
    & "$root\paste_host_injector.exe" $script:client.Id wttr 60 $text | Out-Null
    Start-Sleep -Milliseconds 1000
}
function Start-Client([switch]$Vt) {
    if ($script:client -and -not $script:client.HasExited) { $script:client.Kill(); Start-Sleep -Milliseconds 800 }
    if ($Vt) { $env:PSMUX_VT_INPUT = '1' }
    $script:client = Start-Process -FilePath $PSMUX -ArgumentList '-L', $script:ns, 'attach-session', '-t', $S -PassThru
    Remove-Item Env:PSMUX_VT_INPUT -ErrorAction SilentlyContinue
    $clients.Add($script:client)
    if (-not (Wait-Until { (P display-message -p -t $S '#{session_attached}') -eq '1' } 20000)) { Write-Fail 'the client never attached'; return $false }
    Start-Sleep -Milliseconds 800
    $true
}
$TAB = '{RAW:09:09:0000}'

function Test-Mode([string]$mode) {
    Write-Host "`n========== $mode ==========" -ForegroundColor Cyan
    $script:ns = "prf$mode$TAG"; $namespaces.Add($script:ns)
    P new-session -d -s $S -n first -x 110 -y 30 | Out-Null
    foreach ($n in 'abc', 'abd', 'xyz') { P new-session -d -s $n -x 110 -y 30 | Out-Null }
    $script:client = $null
    if (-not (Start-Client)) { return }
    Wait-Until { (P capture-pane -p -t $S) -match 'PS [A-Z]:\\' } 20000 | Out-Null

    Write-Head 'the rename overlay walks the command history (tmux: command-prompt -I''#W'')'
    Keys '^b{SLEEP:150}:{SLEEP:200}display-message hist1{ENTER}' 600
    Open-Rename
    Keys '^u{UP}'
    Is 'prefix , C-u Up' (RenameBox) 'display-message hist1'
    Keys '^urenamed1{ENTER}' 600
    Is 'Enter renames' (WinName) 'renamed1'
    Open-Rename
    Keys '^u{UP}'
    Is 'and adds the name to the command history' (RenameBox) 'renamed1'
    Keys '{UP}'
    Is 'Up again goes one older' (RenameBox) 'display-message hist1'
    Keys '{DOWN}{DOWN}'
    Is 'Down past the newest is an empty line' (RenameBox) ''
    Close-Rename
    Is 'C-c closes the overlay without renaming' (WinName) 'renamed1'

    Write-Head 'the rename overlay completes with Tab'
    Open-Rename
    Keys "^unew-w$TAB"
    Is 'C-u new-w Tab' (RenameBox) 'new-window'
    Close-Rename

    Write-Head 'the rename overlay has status-keys vi'
    P set -g status-keys vi | Out-Null
    Start-Sleep -Milliseconds 400
    Open-Rename
    Keys '^uabc{ESC}x'
    Is 'C-u abc Escape x (Escape is command mode, x deletes)' (RenameBox) 'ab'
    Keys '{ENTER}' 600
    Is 'Enter in command mode renames' (WinName) 'ab'
    P set -g status-keys emacs | Out-Null
    Start-Sleep -Milliseconds 400

    Write-Head 'the session filter is the shared prompt'
    Open-Sessions
    Keys 'f'
    Is 'f opens (filter)' (FilterPrompt) ''
    Keys 'ab{LEFT}X'
    Is 'ab Left X' (FilterPrompt) 'aXb'
    Keys '{HOME}Y'
    Is 'Home Y' (FilterPrompt) 'YaXb'
    Keys '^aZ'
    Is 'C-a Z (C-a is an editing key, not text)' (FilterPrompt) 'ZYaXb'
    Keys '^u'
    Is 'C-u clears the text' (FilterPrompt) ''

    Write-Head 'the filter is set on Enter, as tmux sets it'
    Keys 'xy'
    Is 'the list does not change while the filter is typed' (Rows) 'abc,abd,m,xyz'
    Keys '{ENTER}'
    Is 'Enter sets it' "$(Rows) / $(FilterShown) / $(FilterPrompt)" 'xyz / xy / <none>'
    Keys 'f'
    Is 'f opens on the filter there is' (FilterPrompt) 'xy'
    Keys '{ESC}'
    Is 'Escape closes the prompt and keeps the filter' "$(Rows) / $(FilterPrompt) / $(Chooser)" 'xyz / <none> / choose-session'
    Keys 'f^uab{ESC}'
    Is 'even after editing it' (Rows) 'xyz'
    Keys 'c'
    Is 'c clears the filter' "$(Rows) / $(FilterShown)" 'abc,abd,m,xyz / <none>'

    Write-Head 'the filter and the search walk the search history'
    Keys 'f{UP}'
    Is 'f Up' (FilterPrompt) 'xy'
    Keys '^g'
    Keys '/{UP}'
    Is '/ Up' (SearchPrompt) 'xy'
    Keys '^g'

    Write-Head 'the session filter has status-keys vi'
    P set -g status-keys vi | Out-Null
    Start-Sleep -Milliseconds 400
    Keys 'fabc{ESC}x'
    Is 'f abc Escape x' "$(FilterPrompt) / $(Chooser)" 'ab / choose-session'
    Keys 'q'
    Is 'q closes the prompt in command mode' "$(FilterPrompt) / $(Chooser)" '<none> / choose-session'
    P set -g status-keys emacs | Out-Null
    Start-Sleep -Milliseconds 400

    Write-Head 'a line end in a paste ends the filter prompt, and does not switch sessions'
    Open-Sessions
    Keys 'f'
    WtPaste "ab`rcd"
    Is 'console route, f then paste ab<CR>cd' "$(FilterPrompt) / $(Chooser) / $(ClientSession)" '<none> / choose-session / m'
    Close-Chooser

    Write-Head 'a bracketed paste on the VT route'
    if (-not (Start-Client -Vt)) { return }
    Open-Rename
    Keys '^uabcd{LEFT}{LEFT}'
    BPaste 'XY'
    Is 'rename: the paste goes in at the cursor' (RenameBox) 'abXYcd'
    Keys '^u'
    BPaste "ab`rcd"
    Is 'rename: its line end is Enter' "$(WinName) / $(RenameBox)" 'ab / <none>'
    Is 'and what follows goes to the shell' ([bool](Wait-Until { (P capture-pane -p -t $S) -match 'PS [A-Z]:\\[^\r\n]*>\s*cd\s*$' } 3000)) 'True'
    P send-keys -t $S Escape | Out-Null
    Open-Sessions
    Keys 'f'
    BPaste "ab`rcd"
    Is 'filter: its line end sets the filter, and the list stays' "$(FilterShown) / $(FilterPrompt) / $(Chooser) / $(ClientSession)" 'ab / <none> / choose-session / m'
    Keys 'c'
    Keys '^s'
    BPaste "abd`rq"
    Is 'search: its line end runs the search, and the list stays' "$(SearchPrompt) / $(Chooser) / $(ClientSession)" '<none> / choose-session / m'
    Close-Chooser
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
    Remove-Item Env:PSMUX_DATA_DIR, Env:PSMUX_CONFIG_FILE, Env:PSMUX_NO_WARM, Env:PSMUX_VT_INPUT -ErrorAction SilentlyContinue
    $env:USERPROFILE = $savedProfile
    Pop-Location
    Remove-Item -Recurse -Force $root -ErrorAction SilentlyContinue
}

Write-Host "`nResults: $script:TestsPassed passed, $script:TestsFailed failed, 0 skipped"
exit $script:TestsFailed
