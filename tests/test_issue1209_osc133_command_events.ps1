# Issue #1209: OSC 133 command formats and hooks: #{pane_command_*}, #{pane_last_prompt_time}
# and the pane-shell-prompt, pane-command-started and pane-command-finished hooks.
#
# tmux 3.8 keeps the shell's last prompt and command on the pane and fires the
# hooks in input_osc_133 (input.c:3266-3337 at tag 3.8): A and N set the prompt
# time and fire pane-shell-prompt, C starts a command (start time, running,
# status cleared) and fires pane-command-started, D ends it with the exit status
# input_osc_133_exit_status reads (input.c:3195-3222) and fires
# pane-command-finished. The formats are in format.c:2342-2425. A hook runs with
# the pane the mark came from as its target (cmd_find_from_pane), so its
# #{pane_id} and #{pane_command_status} are that pane's. psmux accepted the hook
# names and never ran them, and had none of the formats.
#
# Every expected value was measured from tmux 3.8 in WSL: a pane that is not the
# active one writes the marks, and the hooks append what they see.
#
# Each case runs once on OpenConsole (PSMUX_CONPTY_DIR_FOR_TEST, skipped without
# it) and once on the inbox console host. Text follows every mark, as the
# Windows 10 inbox conhost passes output on when it next draws. Run the suite
# with PSMUX_SERVER_MODE=shared for the shared server mode, which it keeps.
#
# Private USERPROFILE, PSMUX_DATA_DIR and config, a -L namespace per case;
# cleanup is `-L <ns> kill-server`. PSMUX_TEST_BIN or PSMUX_EXE picks the binary
# (defaults to target\release\psmux.exe).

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

$TempHome = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_cev_" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force $TempHome | Out-Null
$env:USERPROFILE = $TempHome
$env:PSMUX_DATA_DIR = $TempHome
$env:PSMUX_NO_WARM = "1"

$Pwsh = (Get-Command pwsh -EA SilentlyContinue).Source
if (-not $Pwsh) { Write-Fail "pwsh not found"; Remove-Item -Recurse -Force $TempHome -EA SilentlyContinue; exit $script:TestsFailed }
$HasOpenConsole = $ConptyDir -and (Test-Path (Join-Path $ConptyDir 'OpenConsole.exe'))
$Mode = if ($env:PSMUX_SERVER_MODE -eq 'shared') { 'shared' } else { 'default' }

# The pane writes one group of marks per go file, each mark followed by text.
$Pane = Join-Path $TempHome 'pane.ps1'
@'
param([string]$Dir)
$e = [char]27
function W($s) { [Console]::Out.Write($s); [Console]::Out.Flush() }
function Mark($k) { if ($k -eq 'RIS') { "${e}c" } elseif ($k -like '633;*') { "$e]$k$e\" } else { "$e]133;$k$e\" } }
$groups = @(@('A'), @('C'), @('D;3'), @('D;abc'), @('D'), @('D;7;aid=1'), @('P', 'B', 'I'), @('N'), @('C', 'RIS'), @('633;D;1'))
for ($i = 0; $i -lt $groups.Count; $i++) {
    while (-not (Test-Path -LiteralPath (Join-Path $Dir "go$i"))) { Start-Sleep -Milliseconds 50 }
    foreach ($k in $groups[$i]) { W ((Mark $k) + "s$i $k`r`n") }
    Start-Sleep -Milliseconds 300
    Set-Content -LiteralPath (Join-Path $Dir "done$i") -Value done
}
Start-Sleep -Seconds 120
'@ | Set-Content -Path $Pane

$script:NS = ""
$script:run = 0
$script:Dir = ""
function P { & $PSMUX -L $script:NS @args 2>&1 }
$Fmt = 'st=[#{pane_command_status}] run=[#{pane_command_running}] start=[#{?pane_command_start_time,set,}] end=[#{?pane_command_end_time,set,}] prompt=[#{?pane_last_prompt_time,set,}]'

function Start-Case($route) {
    $script:run++
    $script:NS = "cev$($script:run)_" + [guid]::NewGuid().ToString('N').Substring(0, 6)
    $script:Dir = Join-Path $TempHome "case$($script:run)"
    New-Item -ItemType Directory -Force $script:Dir | Out-Null
    $cf = Join-Path $TempHome "conf$($script:run).conf"
    Set-Content -Path $cf -Value 'set -g status off'
    $env:PSMUX_CONFIG_FILE = $cf
    if ($route -eq 'OpenConsole') { $env:PSMUX_CONPTY_DIR = $ConptyDir } else { Remove-Item Env:PSMUX_CONPTY_DIR -EA SilentlyContinue }
    & $PSMUX -L $script:NS new-session -d -s s -x 80 -y 24 "`"$Pwsh`" -NoProfile -File `"$Pane`" -Dir `"$($script:Dir)`"" 2>&1 | Out-Null
    Start-Sleep -Milliseconds 800
    $script:MarkPane = (P display -p -t s '#{pane_id}') -join ''
    # A second pane takes the focus, so the marks come from a pane that is
    # not the active one.
    P split-window -t s -- $Pwsh -NoProfile -Command 'Start-Sleep 120' | Out-Null
    Start-Sleep -Milliseconds 800
    Remove-Item Env:PSMUX_CONPTY_DIR -EA SilentlyContinue
    $script:ActivePane = (P display -p -t s '#{pane_id}') -join ''
    P set -g '@log' '' | Out-Null
    P set-hook -g pane-shell-prompt 'set -gaF @log "p#{pane_id}/#{pane_command_status}/#{pane_command_running},"' | Out-Null
    P set-hook -g pane-command-started 'set -gaF @log "c#{pane_id}/#{pane_command_status}/#{pane_command_running},"' | Out-Null
    P set-hook -g pane-command-finished 'set -gaF @log "d#{pane_id}/#{pane_command_status}/#{pane_command_running},"' | Out-Null
}
function Stop-Case { P kill-server | Out-Null; Start-Sleep -Milliseconds 400 }
function Step($i) {
    New-Item -ItemType File -Force (Join-Path $script:Dir "go$i") | Out-Null
    $done = Join-Path $script:Dir "done$i"
    $deadline = (Get-Date).AddSeconds(15)
    while (-not (Test-Path -LiteralPath $done) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 100 }
    if (-not (Test-Path -LiteralPath $done)) { Write-Info "the pane did not finish step $i" }
    Start-Sleep -Milliseconds 500
}
# What the hooks appended since the last call.
$script:seen = 0
function New-Log {
    $log = (P show -gv '@log') -join ''
    $new = $log.Substring([Math]::Min($script:seen, $log.Length))
    $script:seen = $log.Length
    $new
}
function State { (P display -p -t $script:MarkPane $Fmt) -join '' }

Write-Host "=== OSC 133 command formats and hooks ($Mode server mode) ===" -ForegroundColor Cyan
Write-Info "binary: $PSMUX"
if (-not $HasOpenConsole) { Write-Info "PSMUX_CONPTY_DIR_FOR_TEST has no OpenConsole.exe: the OpenConsole route is skipped" }

foreach ($route in @('OpenConsole', 'inbox')) {
    if ($route -eq 'OpenConsole' -and -not $HasOpenConsole) { continue }
    Start-Case $route
    $script:seen = 0
    $m = $script:MarkPane

    Write-Host "`n[1] A fresh pane has nothing ($route)" -ForegroundColor Yellow
    Check "[$route] formats" (State) 'st=[] run=[0] start=[] end=[] prompt=[]'
    Check "[$route] duration" ((P display -p -t $m '[#{pane_command_duration}]') -join '') '[]'

    Write-Host "`n[2] A: the prompt time and pane-shell-prompt for the marking pane ($route)" -ForegroundColor Yellow
    Step 0
    Check "[$route] hooks" (New-Log) "p$m//0,"
    Check "[$route] formats" (State) 'st=[] run=[0] start=[] end=[] prompt=[set]'
    Check "[$route] the active pane stays" ((P display -p -t s '#{pane_id}') -join '') $script:ActivePane
    Check "[$route] the active pane's own formats" ((P display -p -t $script:ActivePane $Fmt) -join '') 'st=[] run=[0] start=[] end=[] prompt=[]'

    Write-Host "`n[3] C: a command runs ($route)" -ForegroundColor Yellow
    Step 1
    Check "[$route] hooks" (New-Log) "c$m//1,"
    Check "[$route] formats" (State) 'st=[] run=[1] start=[set] end=[] prompt=[set]'
    $dur = (P display -p -t $m '#{pane_command_duration}') -join ''
    if ($dur -match '^\d+$') { Write-Pass "[$route] duration is a number of seconds: $dur" } else { Write-Fail "[$route] duration expected seconds, got '$dur'" }
    $start = (P display -p -t $m '#{pane_command_start_time}') -join ''
    $now = [DateTimeOffset]::UtcNow.ToUnixTimeSeconds()
    if ($start -match '^\d+$' -and [long]$start -ge $now - 10 -and [long]$start -le $now) { Write-Pass "[$route] start time is seconds since the epoch: $start" } else { Write-Fail "[$route] start time expected near $now, got '$start'" }

    Write-Host "`n[4] D;3: the command ends with status 3 ($route)" -ForegroundColor Yellow
    Step 2
    Check "[$route] hooks" (New-Log) "d$m/3/0,"
    Check "[$route] formats" (State) 'st=[3] run=[0] start=[set] end=[set] prompt=[set]'

    Write-Host "`n[5] The exit status as tmux reads it ($route)" -ForegroundColor Yellow
    Step 3
    Check "[$route] D;abc" (New-Log) "d$m/255/0,"
    Step 4
    Check "[$route] D" (New-Log) "d$m/0/0,"
    Step 5
    Check "[$route] D;7;aid=1" (New-Log) "d$m/7/0,"

    Write-Host "`n[6] P, B and I run no hook; N runs pane-shell-prompt ($route)" -ForegroundColor Yellow
    Step 6
    Check "[$route] P B I" (New-Log) ''
    Step 7
    Check "[$route] N" (New-Log) "p$m/7/0,"

    Write-Host "`n[7] RIS keeps the running command ($route)" -ForegroundColor Yellow
    Step 8
    Check "[$route] hooks" (New-Log) "c$m//1,"
    Check "[$route] formats" (State) 'st=[] run=[1] start=[set] end=[] prompt=[set]'

    Write-Host "`n[8] OSC 633 is not OSC 133 ($route)" -ForegroundColor Yellow
    Step 9
    Check "[$route] hooks" (New-Log) ''
    Check "[$route] formats" (State) 'st=[] run=[1] start=[set] end=[] prompt=[set]'
    Stop-Case
}

Write-Host ""
Write-Host "Passed: $($script:TestsPassed)  Failed: $($script:TestsFailed)"
Remove-Item -Recurse -Force $TempHome -EA SilentlyContinue
exit $script:TestsFailed
