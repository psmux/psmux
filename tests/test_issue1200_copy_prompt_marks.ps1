# Issue #1200: copy mode next-prompt and previous-prompt [-o]: moving between the lines a
# shell marked with OSC 133.
#
# tmux marks its grid lines in input_osc_133 (input.c:3266-3337 at tag 3.8):
# OSC 133 A where a prompt starts, OSC 133 C where a command's output starts.
# next-prompt and previous-prompt walk those lines (window_copy_cursor_prompt,
# window-copy.c:6861-6907), -o the output lines; a line on the screen is
# reached without scrolling, one in the history comes to the top row. The
# emacs copy-mode table binds them to C-M-Up and C-M-Down
# (key-bindings.c:643-644); the vi table binds neither. psmux knew neither
# command and did nothing for both.
#
# Every expected value was measured from tmux 3.8 in WSL on an 80x24 pane with
# the status line off, running the same output as the pane here: two plain
# lines, eight commands of five output lines and a ninth prompt (27 lines of
# history).
#
# Each case runs once on OpenConsole (PSMUX_CONPTY_DIR_FOR_TEST, skipped
# without it) and once on the inbox console host. OpenConsole and the inbox
# conhost of Windows 11 pass OSC 133 on in order with the text. The inbox
# conhost of Windows 10 passes a mark on at once but the text written before
# it only when it next draws, so a mark written in the same write as that text
# reaches psmux ahead of it. The pane therefore pauses before each mark, as a
# shell does around a user typing, and [4], where pwsh decides how it writes,
# is skipped on that host.
#
# Private USERPROFILE, PSMUX_DATA_DIR and config, a -L namespace per case;
# cleanup is `-L <ns> kill-server`. PSMUX_TEST_BIN or PSMUX_EXE picks the
# binary (defaults to target\release\psmux.exe).

$ErrorActionPreference = "Continue"
$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { $env:PSMUX_EXE }
$ConptyDir = $env:PSMUX_CONPTY_DIR_FOR_TEST
foreach ($name in @(Get-ChildItem Env: | Where-Object { $_.Name -like 'PSMUX_*' -and $_.Name -ne 'PSMUX_SERVER_MODE' -or $_.Name -like 'TMUX*' } | ForEach-Object Name)) {
    Remove-Item "Env:$name"
}
# The panes run pwsh; SHELL would make psmux start them in bash.
Remove-Item Env:SHELL -EA SilentlyContinue
if (-not $PSMUX) { $PSMUX = (Resolve-Path "$PSScriptRoot\..\target\release\psmux.exe" -EA SilentlyContinue).Path }
if (-not $PSMUX) { Write-Error "psmux binary not found"; exit 1 }

$script:TestsPassed = 0
$script:TestsFailed = 0
function Write-Pass($msg) { Write-Host "  [PASS] $msg" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($msg) { Write-Host "  [FAIL] $msg" -ForegroundColor Red; $script:TestsFailed++ }
function Write-Info($msg) { Write-Host "  [INFO] $msg" -ForegroundColor DarkGray }
function Check($name, $got, $want) {
    if ("$got" -ceq "$want") { Write-Pass "$name = '$got'" } else { Write-Fail "$name expected '$want', got '$got'" }
}

$TempHome = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_cpm_" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force $TempHome | Out-Null
$env:USERPROFILE = $TempHome
$env:PSMUX_DATA_DIR = $TempHome
$env:PSMUX_NO_WARM = "1"

$Pwsh = (Get-Command pwsh -EA SilentlyContinue).Source
if (-not $Pwsh) { Write-Fail "pwsh not found"; Remove-Item -Recurse -Force $TempHome -EA SilentlyContinue; exit $script:TestsFailed }
$HasOpenConsole = $ConptyDir -and (Test-Path (Join-Path $ConptyDir 'OpenConsole.exe'))
$Windows10 = [Environment]::OSVersion.Version.Build -lt 22000

# The pane: what a shell with OSC 133 marks prints, with a pause before each
# mark, then the done file.
$Pane = Join-Path $TempHome 'pane.ps1'
@'
param([string]$Done)
$e = [char]27
function W($s) { [Console]::Out.Write($s); [Console]::Out.Flush() }
W "pre1`r`npre2`r`n"
for ($i = 1; $i -le 8; $i++) {
    W "$e]133;A$e\PS$i> $e]133;B$e\"
    Start-Sleep -Milliseconds 120
    W "cmd$i`r`n"
    Start-Sleep -Milliseconds 60
    W "$e]133;C$e\"
    W ((1..5 | ForEach-Object { "out$i-$_`r`n" }) -join '')
    W "$e]133;D;0$e\"
    Start-Sleep -Milliseconds 60
}
W "$e]133;A$e\PS9> $e]133;B$e\"
Start-Sleep -Milliseconds 500
Set-Content -LiteralPath $Done -Value done
Start-Sleep -Seconds 120
'@ | Set-Content -Path $Pane

# A pwsh prompt that marks where it starts, as the docs suggest.
$Prompt = Join-Path $TempHome 'prompt.ps1'
@'
function global:prompt { "$([char]27)]133;A$([char]27)\PS> " }
'@ | Set-Content -Path $Prompt

$script:NS = ""
$script:run = 0
function P { & $PSMUX -L $script:NS @args 2>&1 }
function Here { (P display -p '#{copy_cursor_y},#{copy_cursor_x},#{scroll_position},#{copy_cursor_line}') -join '' }
# One copy mode command, written as one string: a bare -o would be taken by
# PowerShell as a parameter of this function.
function X([string]$cmd) { P send-keys -X @($cmd -split ' ') | Out-Null; Start-Sleep -Milliseconds 150 }

# Start a session on this route whose pane runs `$cmd`, wait for the done
# file (or $wait seconds), and enter copy mode.
function Start-Case($route, [string]$cmd, $done, [string[]]$conf = @(), [double]$wait = 20) {
    $script:run++
    $script:NS = "cpm$($script:run)_" + [guid]::NewGuid().ToString('N').Substring(0, 6)
    $cf = Join-Path $TempHome "conf$($script:run).conf"
    Set-Content -Path $cf -Value (@('set -g status off') + $conf -join "`r`n")
    $env:PSMUX_CONFIG_FILE = $cf
    if ($route -eq 'OpenConsole') { $env:PSMUX_CONPTY_DIR = $ConptyDir } else { Remove-Item Env:PSMUX_CONPTY_DIR -EA SilentlyContinue }
    & $PSMUX -L $script:NS new-session -d -s s -x 80 -y 24 $cmd 2>&1 | Out-Null
    Remove-Item Env:PSMUX_CONPTY_DIR -EA SilentlyContinue
    if ($done) {
        $deadline = (Get-Date).AddSeconds($wait)
        while (-not (Test-Path -LiteralPath $done) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 200 }
        if (-not (Test-Path -LiteralPath $done)) { Write-Info "the pane did not finish" }
        Start-Sleep -Milliseconds 700
    }
}
function Stop-Case { P kill-server | Out-Null; Start-Sleep -Milliseconds 400 }

function Start-Shell($route, [string[]]$conf = @()) {
    $done = Join-Path $TempHome "done$($script:run + 1).txt"
    Start-Case $route "`"$Pwsh`" -NoProfile -File `"$Pane`" -Done `"$done`"" $done $conf
    P copy-mode | Out-Null
    Start-Sleep -Milliseconds 300
}

Write-Host "=== Copy mode next-prompt and previous-prompt ===" -ForegroundColor Cyan
Write-Info "binary: $PSMUX"
if (-not $HasOpenConsole) { Write-Info "PSMUX_CONPTY_DIR_FOR_TEST has no OpenConsole.exe: the OpenConsole route is skipped" }

foreach ($route in @('OpenConsole', 'inbox')) {
    if ($route -eq 'OpenConsole' -and -not $HasOpenConsole) { continue }

    Write-Host "`n[1] previous-prompt walks up the prompts ($route)" -ForegroundColor Yellow
    # tmux 3.8 measured with mode-keys emacs, its default without a vi EDITOR.
    Start-Shell $route @('set -g mode-keys emacs')
    Check "[$route] entry" (Here) '23,5,0,PS9>'
    # On the screen: the view stays and the cursor goes to the first column.
    foreach ($want in '17,0,0,PS8> cmd8', '11,0,0,PS7> cmd7', '5,0,0,PS6> cmd6') {
        X previous-prompt
        Check "[$route] previous-prompt on the screen" (Here) $want
    }
    # In the history: the line comes to the top row.
    foreach ($want in '0,0,1,PS5> cmd5', '0,0,7,PS4> cmd4', '0,0,13,PS3> cmd3', '0,0,19,PS2> cmd2', '0,0,25,PS1> cmd1') {
        X previous-prompt
        Check "[$route] previous-prompt in the history" (Here) $want
    }
    X previous-prompt
    Check "[$route] nothing above the first prompt" (Here) '0,0,25,PS1> cmd1'
    X next-prompt
    Check "[$route] next-prompt" (Here) '0,0,19,PS2> cmd2'

    Write-Host "`n[2] -o goes to the output lines ($route)" -ForegroundColor Yellow
    X 'next-prompt -o'
    Check "[$route] next-prompt -o" (Here) '0,0,18,out2-1'
    X 'previous-prompt -o'
    Check "[$route] previous-prompt -o" (Here) '0,0,24,out1-1'
    X history-bottom
    X next-prompt
    Check "[$route] next-prompt at the last prompt does nothing" (Here) '23,4,0,PS9>'
    X 'previous-prompt -o'
    Check "[$route] previous-prompt -o from the bottom" (Here) '18,0,0,out8-1'
    Stop-Case

    Write-Host "`n[3] C-M-Up and C-M-Down in the emacs table, nothing in vi ($route)" -ForegroundColor Yellow
    Start-Shell $route @('set -g mode-keys emacs')
    P send-keys C-M-Up | Out-Null; Start-Sleep -Milliseconds 200
    Check "[$route] emacs C-M-Up" (Here) '17,0,0,PS8> cmd8'
    P send-keys C-M-Up | Out-Null; Start-Sleep -Milliseconds 200
    P send-keys C-M-Down | Out-Null; Start-Sleep -Milliseconds 200
    Check "[$route] emacs C-M-Up then C-M-Down" (Here) '17,0,0,PS8> cmd8'
    Stop-Case
    Start-Shell $route @('set -g mode-keys vi')
    P send-keys C-M-Up | Out-Null; Start-Sleep -Milliseconds 200
    Check "[$route] vi C-M-Up does nothing" (Here) '23,5,0,PS9>'
    Stop-Case

    Write-Host "`n[4] a pwsh prompt function with the A mark ($route)" -ForegroundColor Yellow
    if ($route -eq 'inbox' -and $Windows10) {
        Write-Info "skipped on the Windows 10 inbox conhost, which can pass the mark ahead of the output before it"
        continue
    }
    Start-Case $route "`"$Pwsh`" -NoLogo -NoProfile -NoExit -File `"$Prompt`"" $null
    Start-Sleep -Seconds 3
    foreach ($word in 'one', 'two') {
        P send-keys "echo $word" Enter | Out-Null
        Start-Sleep -Milliseconds 1200
    }
    P copy-mode | Out-Null
    Start-Sleep -Milliseconds 300
    $start = (Here) -split ',', 4
    Check "[$route] the cursor starts on the newest prompt" $start[3] 'PS>'
    X previous-prompt
    Check "[$route] previous-prompt" ((Here) -split ',', 4)[3] 'PS> echo two'
    X previous-prompt
    Check "[$route] previous-prompt again" ((Here) -split ',', 4)[3] 'PS> echo one'
    Check "[$route] the cursor is on the first column" ((Here) -split ',', 4)[1] '0'
    Stop-Case
}

Write-Host "`n[5] list-keys shows the emacs bindings only" -ForegroundColor Yellow
Start-Case 'inbox' "`"$Pwsh`" -NoProfile -Command Start-Sleep 60" $null
Start-Sleep -Seconds 1
$emacs = @(P list-keys -T copy-mode) -join "`n"
$vi = @(P list-keys -T copy-mode-vi) -join "`n"
Check "copy-mode C-M-Up" ([regex]::IsMatch($emacs, '-T copy-mode +C-M-Up +send-keys -X previous-prompt')) 'True'
Check "copy-mode C-M-Down" ([regex]::IsMatch($emacs, '-T copy-mode +C-M-Down +send-keys -X next-prompt')) 'True'
Check "copy-mode-vi has no C-M-Up" ([regex]::IsMatch($vi, 'C-M-Up')) 'False'
Check "copy-mode-vi has no C-M-Down" ([regex]::IsMatch($vi, 'C-M-Down')) 'False'
Stop-Case

Remove-Item Env:PSMUX_CONFIG_FILE -EA SilentlyContinue
Remove-Item -Recurse -Force $TempHome -EA SilentlyContinue

Write-Host "`n=== Results: $($script:TestsPassed) passed, $($script:TestsFailed) failed ===" -ForegroundColor $(if ($script:TestsFailed -eq 0) { 'Green' } else { 'Red' })
exit $script:TestsFailed
