# Issue #1225: the command prompt (prefix :, and every command-prompt) takes its
# keys and pastes through the one prompt the other prompts share
# (src/prompt.rs), so its history, `status-keys vi` and paste rule are the
# ones every prompt has, as in tmux.
#
# THE ORACLE: tmux 3.8a (f07aba2f9), measured with the same keys in a nested
# client. Enter adds the line to the history unless it is empty or repeats
# the newest entry (prompt.c:1446 to :1452, prompt_add_history at
# prompt-history.c:173, tag 3.8a), and adds it as typed. The next prompt of
# `-p a,b` keeps what C-w cut (prompt_update, prompt.c:278). A paste is the
# keys it is made of: its line end is Enter, and what follows goes to the pane
# once the prompt has closed.
#
#   tmux 3.8a, measured                                    expected here
#   `:set -g @t x`, `a`, `a` again, `b`; then `:` Up Up Up   :set -g @t x
#   `:  set -g @t c`, then `:` Up                           :  set -g @t c
#   `status-keys vi`, `:` `abc` Escape `x`                  :ab
#   `-p one:,two:`, `abc` C-w Enter, then C-y               two: abc
#   `:` then paste `set -g @p one<newline>echo PASTEREST`   @p is one, the shell line reads echo PASTEREST
#
# The command prompt lives in the client, so the checks read the console of
# the attached client (tests\conread.cs). Keys go in through
# tests\injector.cs. A paste goes in through tests\paste_host_injector.cs: on
# the console route as the records Windows Terminal writes, and on the VT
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
$root = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_pcm_" + $TAG)
New-Item -ItemType Directory -Force (Join-Path $root 'data') | Out-Null
$env:USERPROFILE = $root
$env:PSMUX_DATA_DIR = Join-Path $root 'data'
$conf = Join-Path $root 'pcm.conf'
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
# What the command prompt holds: its box draws the text after `: `.
function CmdBox { Find '\u2502: (.*?)\s*\u2502' }
function Opt([string]$name) { P show -gv $name }
function ShellLine([string]$text) {
    [bool](Wait-Until { (P capture-pane -p -t $S) -match ('PS [A-Z]:\\[^\r\n]*>\s*' + [regex]::Escape($text) + '\s*$') } 3000)
}
function Open-Prompt {
    Keys '^b{SLEEP:150}:' 0
    if (-not (Wait-Until { (CmdBox) -ne '<none>' } 5000)) { Write-Fail 'the command prompt did not open' }
    Start-Sleep -Milliseconds 200
}
function Close-Prompt { for ($i = 0; $i -lt 3 -and (CmdBox) -ne '<none>'; $i++) { Keys '^c' 300 } }
function Run-Line([string]$line) {
    Open-Prompt
    Keys "$line{ENTER}" 500
}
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

function Test-Mode([string]$mode) {
    Write-Host "`n========== $mode ==========" -ForegroundColor Cyan
    $script:ns = "pcm$mode$TAG"; $namespaces.Add($script:ns)
    P new-session -d -s $S -n first -x 110 -y 30 | Out-Null
    P bind -n F9 command-prompt -p 'one:,two:' "set -g @q '%1%2'" | Out-Null
    $script:client = $null
    if (-not (Start-Client)) { return }
    Wait-Until { (P capture-pane -p -t $S) -match 'PS [A-Z]:\\' } 20000 | Out-Null

    Write-Head 'Enter adds a line to the history unless it repeats the newest'
    Run-Line 'set -g @t x'
    Run-Line 'set -g @t a'
    Run-Line 'set -g @t a'
    Run-Line 'set -g @t b'
    Is 'the lines ran' (Opt '@t') 'b'
    Open-Prompt
    Keys '{UP}'
    Is ': Up' (CmdBox) 'set -g @t b'
    Keys '{UP}'
    Is ': Up Up' (CmdBox) 'set -g @t a'
    Keys '{UP}'
    Is ': Up Up Up (the repeated line is there once)' (CmdBox) 'set -g @t x'
    Close-Prompt

    Write-Head 'the history keeps the line as it was typed'
    Run-Line '  set -g @t c'
    Is 'a line with leading spaces runs' (Opt '@t') 'c'
    Open-Prompt
    Keys '{UP}'
    Is ': Up' (CmdBox) '  set -g @t c'
    Close-Prompt

    Write-Head 'status-keys vi'
    P set -g status-keys vi | Out-Null
    Start-Sleep -Milliseconds 400
    Open-Prompt
    Keys 'abc{ESC}x'
    Is ': abc Escape x (Escape is command mode, x deletes)' (CmdBox) 'ab'
    Keys '^u'
    Close-Prompt
    Open-Prompt
    Keys 'set -g @v 1x{ESC}x{ENTER}' 600
    Is 'Enter in command mode runs the line' "$(Opt '@v') / $(CmdBox)" '1 / <none>'
    P set -g status-keys emacs | Out-Null
    Start-Sleep -Milliseconds 400

    Write-Head 'the next prompt of -p keeps what C-w cut'
    Keys '{F9}'
    if (-not (Wait-Until { (CmdBox) -ne '<none>' } 5000)) { Write-Fail 'the -p prompt did not open' }
    Keys 'abc^w{ENTER}^y'
    Is 'abc C-w Enter, then C-y' "$(Find '(two:)') / $(CmdBox)" 'two: / abc'
    Close-Prompt

    Write-Head 'a line end in a paste is Enter, on the console route'
    Open-Prompt
    # The Windows Terminal records are measured for letters, space, CR, `:`
    # and `@` alone (tests\paste_host_injector.cs), so the line sets a
    # session option rather than a `-g` one.
    WtPaste "set @r two`recho RAWREST"
    Is 'the line ran and the prompt closed' "$(P show -v -t $S '@r') / $(CmdBox)" 'two / <none>'
    Is 'and what follows reached the shell, not run' (ShellLine 'echo RAWREST') 'True'
    P send-keys -t $S Escape | Out-Null

    Write-Head 'a bracketed paste on the VT route'
    if (-not (Start-Client -Vt)) { return }
    Open-Prompt
    Keys 'abcd{LEFT}{LEFT}'
    BPaste 'XY'
    Is 'the paste goes in at the cursor' (CmdBox) 'abXYcd'
    Keys '^u'
    BPaste "set -g @p one`recho PASTEREST"
    Is 'its line end runs the line and closes the prompt' "$(Opt '@p') / $(CmdBox)" 'one / <none>'
    Is 'and what follows reached the shell, not run' (ShellLine 'echo PASTEREST') 'True'
    P send-keys -t $S Escape | Out-Null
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
