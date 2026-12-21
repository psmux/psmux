# Issue #1209 / PR #1210: OSC 133 marks in a pane of a window that is not the
# current one run pane-shell-prompt / pane-command-started /
# pane-command-finished with that pane as the target, and change no focus: the
# window keeps its own active pane, as in tmux 3.8. The marks also set
# pane_command_status and pane_command_running as tmux does.
# Runs in its own -L namespace; works in the default and the shared mode.
$ErrorActionPreference = 'Continue'
. "$PSScriptRoot\isolated_config.ps1"
$P = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }
$S = "t1209ap_$PID"
$D = Join-Path $env:TEMP "t1209ap_$PID"; New-Item -ItemType Directory -Force $D | Out-Null
$script:pass = 0; $script:fail = 0
function Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:pass++ }
function Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:fail++ }
function t { & $P -L $S @args 2>&1 }
Set-Content "$D\pane.ps1" @'
param($dir)
$esc = [char]27; $st = "$esc\"
$marks = @('A', 'C', 'D;3', 'N', 'C', 'D;abc')
for ($i = 0; $i -lt $marks.Count; $i++) {
  while (-not (Test-Path "$dir\go$i")) { Start-Sleep -Milliseconds 50 }
  [Console]::Out.Write("$esc]133;$($marks[$i])${st}step$i`r`n"); [Console]::Out.Flush()
  Start-Sleep -Milliseconds 300; New-Item "$dir\done$i" | Out-Null
}
Start-Sleep 600
'@
function Step($n) { New-Item "$D\go$n" | Out-Null; $w = 0; while (-not (Test-Path "$D\done$n") -and $w -lt 200) { Start-Sleep -Milliseconds 50; $w++ }; Start-Sleep -Milliseconds 700 }
function Flags { ((t list-panes -t s:1 -F '#{pane_id}=#{pane_active}') -join ' ').Trim() }
$F = 'st=[#{pane_command_status}] run=[#{pane_command_running}]'
try {
  Write-Host "=== #1209 hooks keep the active pane (mode: $(if ($env:PSMUX_SERVER_MODE) { $env:PSMUX_SERVER_MODE } else { 'default' })) ==="
  t new-session -d -s s -x 80 -y 24 | Out-Null
  Start-Sleep 2
  t new-window -d -t s:1 "pwsh -NoProfile -File $D\pane.ps1 $D" | Out-Null
  Start-Sleep 3
  $mark = ((t display -p -t s:1 '#{pane_id}') | Out-String).Trim()
  t split-window -d -t s:1 | Out-Null
  $other = ((t list-panes -t s:1 -F '#{pane_id}') | Where-Object { $_ -ne $mark } | Select-Object -First 1)
  t select-pane -t $other | Out-Null
  t select-window -t s:0 | Out-Null
  t set -g '@log' '' | Out-Null
  t set-hook -g pane-shell-prompt 'set -gaF @log "p#{pane_id}/#{pane_command_status},"' | Out-Null
  t set-hook -g pane-command-started 'set -gaF @log "c#{pane_id}/#{pane_command_running},"' | Out-Null
  t set-hook -g pane-command-finished 'set -gaF @log "d#{pane_id}/#{pane_command_status},"' | Out-Null
  $before = Flags
  if ($before -eq "$mark=0 $other=1") { Pass "setup: window 1 active pane is $other ($before)" } else { Fail "setup: expected '$mark=0 $other=1', got '$before'" }
  $expect = @(
    @{ log = "p$mark/,"; st = 'st=[] run=[0]' },
    @{ log = "c$mark/1,"; st = 'st=[] run=[1]' },
    @{ log = "d$mark/3,"; st = 'st=[3] run=[0]' },
    @{ log = "p$mark/3,"; st = 'st=[3] run=[0]' },
    @{ log = "c$mark/1,"; st = 'st=[] run=[1]' },
    @{ log = "d$mark/255,"; st = 'st=[255] run=[0]' })
  $names = @('A', 'C', 'D;3', 'N', 'C', 'D;abc')
  $seen = 0
  for ($i = 0; $i -lt $expect.Count; $i++) {
    Step $i
    $log = ((t show -gv '@log') | Out-String).Trim(); $new = $log.Substring([Math]::Min($seen, $log.Length)); $seen = $log.Length
    $state = ((t display -p -t $mark $F) | Out-String).Trim()
    $fl = Flags
    if ($new -eq $expect[$i].log) { Pass "133;$($names[$i]) ran its hook with the marking pane as target ($new)" } else { Fail "133;$($names[$i]) hook log expected '$($expect[$i].log)', got '$new'" }
    if ($state -eq $expect[$i].st) { Pass "133;$($names[$i]) $state" } else { Fail "133;$($names[$i]) expected '$($expect[$i].st)', got '$state'" }
    if ($fl -eq $before) { Pass "133;$($names[$i]) left window 1's active pane alone ($fl)" } else { Fail "133;$($names[$i]) changed window 1's active pane: '$before' -> '$fl'" }
  }
  $cur = ((t display -p '#{window_index}') | Out-String).Trim()
  if ($cur -eq '0') { Pass "the current window is still 0" } else { Fail "the current window moved to $cur" }
} finally {
  t kill-server | Out-Null
  Remove-Item $D -Recurse -Force -EA SilentlyContinue
  Remove-PsmuxIsolatedConfig
}
Write-Host "Passed: $script:pass  Failed: $script:fail"
exit $script:fail
