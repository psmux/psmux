#!/usr/bin/env pwsh
# Issue #102: Alt+key reaches the shell in the pane (PSReadLine), not psmux.
#
# Each check types a line in Emacs mode, sends one Alt key, and reads where the
# line ended up:
#   Home, M-f, X   the word motion went past "echo":  echoX hello world
#   M-b, X         it went back to "world":           echo hello Xworld
#   Home, M-d      the word "echo" is gone:            hello world
#
# Every step waits for the pane to show the one before it. Fixed waits failed on
# a freshly started machine, whose first PowerShell needs longer than 3 seconds
# to draw its prompt. Everything runs in a namespace of its own. PSMUX_BIN or
# PSMUX_TEST_BIN names another binary.

$ErrorActionPreference = 'Continue'
$PSMUX = if ($env:PSMUX_BIN) { $env:PSMUX_BIN } elseif ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }
foreach ($n in 'PSMUX_SESSION_NAME', 'PSMUX_SESSION', 'PSMUX_PANE', 'TMUX', 'TMUX_PANE') { Remove-Item "Env:$n" -EA SilentlyContinue }
$NS = 'altkey-' + [guid]::NewGuid().ToString('N').Substring(0, 6)
$script:pass = 0; $script:fail = 0

function Report([string]$Name, [bool]$Ok, [string]$Detail = '') {
    if ($Ok) { $script:pass++; Write-Host "  [PASS] $Name  $Detail" -ForegroundColor Green }
    else { $script:fail++; Write-Host "  [FAIL] $Name  $Detail" -ForegroundColor Red }
}
function P { & $PSMUX -L $NS @args 2>$null }
function Last-Line([string]$s) {
    # Wrapped in quotes in messages: a leading space matters after M-d.
    [string](@(P capture-pane -t $s -p) | Where-Object { "$_".Trim() } | Select-Object -Last 1)
}
# Waits until the last line of the pane matches, and returns that line.
function Wait-Line([string]$s, [string]$pattern, [int]$seconds) {
    $until = (Get-Date).AddSeconds($seconds)
    do {
        $line = Last-Line $s
        if ($line -cmatch $pattern) { return $line }
        Start-Sleep -Milliseconds 100
    } while ((Get-Date) -lt $until)
    $line
}
# A session with an Emacs mode prompt and nothing typed. False if none came.
function New-Shell([string]$s) {
    P new-session -d -s $s -x 120 -y 30 | Out-Null
    if ((Wait-Line $s '^PS .*>\s*$' 90) -cnotmatch '^PS .*>\s*$') { return $false }
    P send-keys -t $s 'Set-PSReadLineOption -EditMode Emacs; clear' Enter | Out-Null
    # Gone from the pane once it has run.
    $until = (Get-Date).AddSeconds(60)
    while ((Get-Date) -lt $until) {
        $all = @(P capture-pane -t $s -p) -join "`n"
        if ($all -notmatch 'EditMode' -and $all -match '(?m)^PS .*>\s*$') { return $true }
        Start-Sleep -Milliseconds 100
    }
    $false
}
function Check([string]$s, [string]$name, [string[]]$keys, [string]$want) {
    Write-Host "`n--- $name ---" -ForegroundColor Yellow
    if (-not (New-Shell $s)) { Report $name $false "no prompt came: '$(Last-Line $s)'"; return }
    P send-keys -t $s 'echo hello world' | Out-Null
    $typed = Wait-Line $s '> echo hello world\s*$' 20
    if ($typed -cnotmatch '> echo hello world\s*$') { Report $name $false "the text was not typed: '$typed'"; return }
    foreach ($k in $keys) { P send-keys -t $s $k | Out-Null }
    $got = Wait-Line $s $want 15
    Report $name ($got -cmatch $want) "'$got'"
    P kill-session -t $s | Out-Null
}

Write-Host "`nIssue #102: Alt+key delivery to PSReadLine ($PSMUX)" -ForegroundColor Cyan
try {
    Check 'f' 'Alt+f moves forward one word' @('Home', 'M-f', 'X') '> echo ?X ?hello world\s*$'
    Check 'b' 'Alt+b moves back one word' @('M-b', 'X') '> echo hello Xworld\s*$'
    Check 'd' 'Alt+d deletes the next word' @('Home', 'M-d') '>\s+hello world\s*$'

    Write-Host "`n--- a plain f is still text ---" -ForegroundColor Yellow
    if (New-Shell 'p') {
        P send-keys -t 'p' 'echo foo' Enter | Out-Null
        $until = (Get-Date).AddSeconds(20)
        do { $foo = @(P capture-pane -t 'p' -p) -cmatch '^foo\s*$'; if (-not $foo) { Start-Sleep -Milliseconds 100 } } while (-not $foo -and (Get-Date) -lt $until)
        Report 'echo foo prints foo' ([bool]$foo)
    } else { Report 'echo foo prints foo' $false 'no prompt came' }
}
finally { P kill-server | Out-Null }

Write-Host "`nResults: $script:pass passed, $script:fail failed" -ForegroundColor $(if ($script:fail) { 'Red' } else { 'Green' })
exit $script:fail
