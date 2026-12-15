#!/usr/bin/env pwsh
# test_issue1175_claude_compat.ps1
#
# Issue #1175: Claude Code 2.1.346+ runs `tmux show-options -gv default-shell`
# before it splits a teammate pane and runs every teammate in process unless
# the answer looks POSIX ("Teammates are running in this session, not in
# panes ... as under psmux."). psmux runs the `/bin/sh -c` launch line Claude
# Code sends next (#1077), so that one query, asked by Claude Code itself,
# answers /bin/sh. Nothing else may change:
#
#   A. an ordinary client (this script, a user, a plugin) sees the real shell,
#      even with Claude Code's variables in its environment;
#   B. a client whose parent is claude.exe and whose environment carries a
#      Claude Code marker sees /bin/sh, for every marker and spelling;
#   C. PSMUX_CLAUDE_COMPAT=0 restores the real value;
#   D. other queries from Claude Code (listing, display-message, other
#      options) are untouched;
#   E. the server's default-shell is unchanged and new windows still start
#      the real shell; an explicit default-shell is reported as is to
#      ordinary clients and as /bin/sh to Claude Code.
#
# "Parent is claude.exe" is staged with a tiny launcher compiled as
# claude.exe (a renamed cmd.exe loses its MUI resources and fails), the same
# parent image name Claude Code's own tmux.exe child sees.
#
# Everything runs on its own -L namespace; only that namespace is killed.

$ErrorActionPreference = 'Continue'
. "$PSScriptRoot\isolated_config.ps1"
$PSMUX = (Get-Command psmux -EA Stop).Source
$TMUX_EXE = Join-Path (Split-Path $PSMUX) 'tmux.exe'
if (-not (Test-Path $TMUX_EXE)) { $TMUX_EXE = $PSMUX }
$NS = "t1175cc$(Get-Random -Maximum 99999)"
$S = "cc"
$script:TestsPassed = 0
$script:TestsFailed = 0
function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:TestsFailed++ }
function P { & $PSMUX -L $NS @args 2>&1 | Out-String }

# A fake Claude Code: a launcher named claude.exe that runs its arguments as
# one child process (inheriting stdio), so the tmux.exe it starts has a
# parent image named claude.
$FAKE = Join-Path ([IO.Path]::GetTempPath()) "t1175cc_$PID"
New-Item -ItemType Directory -Force $FAKE | Out-Null
$CLAUDE = Join-Path $FAKE 'claude.exe'
$CSC = "$env:SystemRoot\Microsoft.NET\Framework64\v4.0.30319\csc.exe"
Set-Content (Join-Path $FAKE 'launch.cs') @'
using System; using System.Diagnostics;
class L { static int Main(string[] a) {
  var psi = new ProcessStartInfo(a[0], a.Length > 1 ? a[1] : "") { UseShellExecute = false };
  var p = Process.Start(psi); p.WaitForExit(); return p.ExitCode; } }
'@
& $CSC /nologo /out:$CLAUDE (Join-Path $FAKE 'launch.cs') | Out-Null
if (-not (Test-Path $CLAUDE)) { Write-Host "  [FAIL] could not build the fake claude.exe with $CSC" -ForegroundColor Red; exit 1 }

$MARKERS = @('AI_AGENT', 'CLAUDECODE', 'CLAUDE_CODE_ENTRYPOINT', 'PSMUX_CLAUDE_COMPAT')
function Clear-Markers { foreach ($m in $MARKERS) { Remove-Item "env:$m" -EA SilentlyContinue } }
# Run `tmux <query>` as a child of the fake claude.exe with the given env.
function Via-Claude([hashtable]$Env, [string]$Query) {
    Clear-Markers
    foreach ($k in $Env.Keys) { Set-Item "env:$k" $Env[$k] }
    $out = & $CLAUDE $TMUX_EXE "-L $NS $Query" 2>&1 | Out-String
    Clear-Markers
    return $out.TrimEnd("`r", "`n")
}
function Via-Shell([hashtable]$Env, [string]$Query) {
    Clear-Markers
    foreach ($k in $Env.Keys) { Set-Item "env:$k" $Env[$k] }
    $out = Invoke-Expression "& `"$TMUX_EXE`" -L $NS $Query" 2>&1 | Out-String
    Clear-Markers
    return $out.TrimEnd("`r", "`n")
}

$CLAUDE_ENV = @{ AI_AGENT = 'claude-code_2-1-346_harness'; CLAUDE_CODE_ENTRYPOINT = 'cli' }

Write-Host "psmux: $PSMUX ($(& $PSMUX -V | Select-Object -Last 1)) namespace $NS"
& $PSMUX -L $NS kill-server 2>&1 | Out-Null
& $PSMUX -L $NS new-session -d -s $S -x 120 -y 30
Start-Sleep -Milliseconds 1200
$REAL = (P show -gv default-shell).Trim()
Write-Host "real default-shell: $REAL"
if (-not $REAL -or $REAL -eq '/bin/sh') { Write-Fail "real default-shell unreadable: '$REAL'" }

Write-Host "`n=== A. ordinary clients see the real shell ===" -ForegroundColor Cyan
$a = Via-Shell @{} 'show -gv default-shell'
if ($a -eq $REAL) { Write-Pass "plain client -> '$a'" } else { Write-Fail "plain client -> '$a' want '$REAL'" }
$a = Via-Shell $CLAUDE_ENV 'show-options -gv default-shell'
if ($a -eq $REAL) { Write-Pass "client with Claude markers but a shell parent (Claude's shell tool) -> real" } else { Write-Fail "shell parent with markers -> '$a' want '$REAL'" }
$a = Via-Claude @{} 'show -gv default-shell'
if ($a -eq $REAL) { Write-Pass "claude.exe parent without markers -> real" } else { Write-Fail "claude parent no markers -> '$a' want '$REAL'" }

Write-Host "`n=== B. Claude Code itself sees /bin/sh ===" -ForegroundColor Cyan
foreach ($case in @(
        @{ n = 'AI_AGENT + ENTRYPOINT (2.1.346 env)'; e = $CLAUDE_ENV; q = 'show-options -gv default-shell' },
        @{ n = 'CLAUDECODE=1'; e = @{ CLAUDECODE = '1' }; q = 'show -gv default-shell' },
        @{ n = 'AI_AGENT only'; e = @{ AI_AGENT = 'claude-code_2-1-400_harness' }; q = 'show-options -g -v default-shell' },
        @{ n = 'ENTRYPOINT only'; e = @{ CLAUDE_CODE_ENTRYPOINT = 'cli' }; q = 'show -gqv default-shell' })) {
    $q = $case.q
    $a = Via-Claude $case.e $q
    if ($a -ceq '/bin/sh') { Write-Pass "$($case.n): $q -> /bin/sh" } else { Write-Fail "$($case.n): $q -> '$a' want /bin/sh" }
}

Write-Host "`n=== C. PSMUX_CLAUDE_COMPAT=0 restores the real value ===" -ForegroundColor Cyan
foreach ($v in @('0', 'off', 'false')) {
    $e = $CLAUDE_ENV.Clone(); $e['PSMUX_CLAUDE_COMPAT'] = $v
    $a = Via-Claude $e 'show-options -gv default-shell'
    if ($a -eq $REAL) { Write-Pass "PSMUX_CLAUDE_COMPAT=$v -> real" } else { Write-Fail "PSMUX_CLAUDE_COMPAT=$v -> '$a' want '$REAL'" }
}
# Through the server's global environment, the documented config route.
& $PSMUX -L $NS set-environment -g PSMUX_CLAUDE_COMPAT 0
& $PSMUX -L $NS new-window -t $S -n optout
Start-Sleep -Milliseconds 1500
$probe = Join-Path $FAKE 'paneenv.txt'
& $PSMUX -L $NS send-keys -t "${S}:optout" "`"`$env:PSMUX_CLAUDE_COMPAT`" | Set-Content '$probe'" Enter
$deadline = (Get-Date).AddSeconds(10)
while (-not (Test-Path $probe) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 200 }
$paneEnv = if (Test-Path $probe) { (Get-Content $probe -Raw).Trim() } else { '<no probe>' }
if ($paneEnv -eq '0') { Write-Pass "set-environment -g PSMUX_CLAUDE_COMPAT 0 reaches a new pane (value '$paneEnv')" } else { Write-Fail "pane PSMUX_CLAUDE_COMPAT -> '$paneEnv'" }
& $PSMUX -L $NS set-environment -gu PSMUX_CLAUDE_COMPAT

Write-Host "`n=== D. other queries from Claude Code are untouched ===" -ForegroundColor Cyan
$list = Via-Claude $CLAUDE_ENV 'show -g default-shell'
if ($list -notmatch '/bin/sh' -and $list -match [regex]::Escape($REAL)) { Write-Pass "show -g default-shell (no -v) -> '$list'" } else { Write-Fail "show -g default-shell -> '$list'" }
$dm = Via-Claude $CLAUDE_ENV "display-message -p #{default-shell}"
$dmReal = (P display-message -p '#{default-shell}').Trim()
if ($dm -eq $dmReal) { Write-Pass "display-message #{default-shell} -> '$dm' (same as an ordinary client)" } else { Write-Fail "display-message -> '$dm' want '$dmReal'" }
$fe = Via-Claude $CLAUDE_ENV 'show -gv focus-events'
$feReal = (P show -gv focus-events).Trim()
if ($fe -eq $feReal) { Write-Pass "show -gv focus-events -> '$fe'" } else { Write-Fail "focus-events -> '$fe' want '$feReal'" }
$dc = Via-Claude $CLAUDE_ENV 'show -gv default-command'
$dcReal = (P show -gv default-command).Trim()
if ($dc -eq $dcReal) { Write-Pass "show -gv default-command -> '$dc'" } else { Write-Fail "default-command -> '$dc' want '$dcReal'" }

Write-Host "`n=== E. the server value and new windows keep the real shell ===" -ForegroundColor Cyan
$a = (P show -gv default-shell).Trim()
if ($a -eq $REAL) { Write-Pass "server default-shell unchanged after Claude queries -> '$a'" } else { Write-Fail "server default-shell -> '$a'" }
& $PSMUX -L $NS new-window -t $S -n after
Start-Sleep -Milliseconds 2500
$cmd = (P display-message -p -t "${S}:after" '#{pane_current_command}').Trim()
# The default value is a bare path that may hold spaces (C:\Program Files\...).
$realStem = [IO.Path]::GetFileNameWithoutExtension($REAL.Trim('"'))
if ($cmd -and $cmd -ine 'sh' -and $cmd -match [regex]::Escape($realStem)) { Write-Pass "new window runs the real shell ($cmd)" } else { Write-Fail "new window runs '$cmd', want $realStem" }
$cmdExe = "$env:SystemRoot\System32\cmd.exe"
& $PSMUX -L $NS set -g default-shell $cmdExe
$a = Via-Shell @{} 'show -gv default-shell'
if ($a -eq $cmdExe) { Write-Pass "explicit default-shell to ordinary client -> '$a'" } else { Write-Fail "explicit default-shell -> '$a'" }
$a = Via-Claude $CLAUDE_ENV 'show -gv default-shell'
if ($a -ceq '/bin/sh') { Write-Pass "explicit default-shell to Claude Code -> /bin/sh" } else { Write-Fail "explicit default-shell to Claude -> '$a'" }
& $PSMUX -L $NS new-window -t $S -n cmdwin
Start-Sleep -Milliseconds 2000
$cmd = (P display-message -p -t "${S}:cmdwin" '#{pane_current_command}').Trim()
if ($cmd -match '^cmd') { Write-Pass "new window with explicit default-shell runs cmd ($cmd)" } else { Write-Fail "new window with cmd default-shell runs '$cmd'" }

& $PSMUX -L $NS kill-server 2>&1 | Out-Null
Remove-Item $FAKE -Recurse -Force -EA SilentlyContinue
Remove-PsmuxIsolatedConfig

Write-Host "`nResults: $($script:TestsPassed) passed, $($script:TestsFailed) failed"
if ($script:TestsFailed -gt 0) { exit 1 } else { exit 0 }
