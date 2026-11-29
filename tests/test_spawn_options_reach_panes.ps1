# Spawn options reach the panes that are spawned after them.
#
# A server spawns its first pane before its config runs, with the defaults,
# and decides afterwards whether that pane must be respawned. env-shim and
# claude-code-fix-tty were missing from that decision, so the first pane kept
# the default's `env` function / PSMUX_CLAUDE_TEAMMATE_MODE while new windows
# did not; and a runtime `set -g env-shim off` never reached new windows.
#
# Part 1: each option ALONE in a startup config (another option in the same
#         file can force the respawn and hide a gap): first pane, new window.
# Part 2: the same options set at run time with `set` from the command line,
#         then a new window and a split. Panes that already exist keep their
#         environment, as in tmux.
# Every value is read from the shell's OUTPUT line, never from the echoed
# command. Own -L namespace per case, own PSMUX_DATA_DIR; cleanup with
# `-L <ns> kill-server`.
#
# Run: pwsh -NoProfile -File tests	est_spawn_options_reach_panes.ps1
$ErrorActionPreference = 'Continue'
$script:Passed = 0; $script:Failed = 0
function Check($ok, $m) { if ($ok) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:Passed++ } else { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:Failed++ } }
foreach ($v in 'PSMUX_CONFIG_FILE', 'TMUX', 'PSMUX_SESSION', 'PSMUX_NO_WARM', 'PSMUX_CLAUDE_TEAMMATE_MODE', 'PRB_FOO') { Remove-Item "Env:\$v" -EA SilentlyContinue }
$psmux = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux).Source }
$env:PSMUX_DATA_DIR = Join-Path $env:TEMP "psc_$(Get-Random)"
$cases = @(
    @('set -g env-shim off', 'shim', 'False'),
    @('set -g claude-code-fix-tty off', 'cc', ''),
    @('set -g claude-code-force-interactive off', 'cc', 'tmux'),
    @('set -g default-terminal screen-256color', 'term', 'screen-256color'),
    @('set-environment -g PRB_FOO bar', 'foo', 'bar'),
    @('set -g default-shell powershell.exe', 'shell', 'Desktop')
)
function Ask($ns, $target) {
    $m = "Q$(Get-Random)"
    & $psmux -L $ns send-keys -t $target "Write-Host ('${m}:shim=' + [bool](Get-Command env -EA 0 -Type Function) + ' cc=' + `$env:PSMUX_CLAUDE_TEAMMATE_MODE + ' term=' + `$env:TERM + ' foo=' + `$env:PRB_FOO + ' shell=' + `$PSVersionTable.PSEdition)" Enter 2>&1 | Out-Null
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt 20000) {
        $j = & $psmux -L $ns capture-pane -t $target -p -J 2>&1 | Out-String
        if ($j -match "(?m)^\s*${m}:(.*)$") { return $Matches[1].Trim() }
        Start-Sleep -Milliseconds 100
    }
    '?'
}
function Wait-Prompt($ns, $target) {
    $sw = [Diagnostics.Stopwatch]::StartNew()
    while ($sw.ElapsedMilliseconds -lt 20000) { if ((& $psmux -L $ns capture-pane -t $target -p 2>&1 | Out-String) -match 'PS [^\r\n]*>') { return }; Start-Sleep -Milliseconds 100 }
}
foreach ($c in $cases) {
    $ns = "psc$(Get-Random)"; $cfg = Join-Path $env:TEMP "psc_$(Get-Random).conf"
    Set-Content $cfg $c[0]
    & $psmux -L $ns -f $cfg new-session -d -s s 2>&1 | Out-Null; Wait-Prompt $ns 's'
    $first = Ask $ns 's:0'
    & $psmux -L $ns new-window -t s 2>&1 | Out-Null; Wait-Prompt $ns 's:1'
    $nw = Ask $ns 's:1'
    $get = { param($line, $k) if ($line -match "(^| )$k=(\S*)") { $Matches[2] } else { '' } }
    $f = & $get $first $c[1]; $n = & $get $nw $c[1]
    Check ($f -eq $c[2]) "config '$($c[0])': first pane $($c[1])='$f' (want '$($c[2])')"
    Check ($n -eq $c[2]) "config '$($c[0])': new window $($c[1])='$n' (want '$($c[2])')"
    & $psmux -L $ns kill-server 2>&1 | Out-Null
}

# Part 2: runtime set from the command line
$ns = "psc$(Get-Random)"; $empty = Join-Path $env:TEMP "psc_$(Get-Random).conf"; Set-Content $empty ''
& $psmux -L $ns -f $empty new-session -d -s s 2>&1 | Out-Null; Wait-Prompt $ns 's'; Start-Sleep -Seconds 3
& $psmux -L $ns set -g env-shim off 2>&1 | Out-Null
& $psmux -L $ns set -g claude-code-fix-tty off 2>&1 | Out-Null
& $psmux -L $ns set -g default-terminal screen-256color 2>&1 | Out-Null
& $psmux -L $ns set-environment -g PRB_FOO bar 2>&1 | Out-Null
$v = (& $psmux -L $ns show-options -gv env-shim 2>&1 | Out-String).Trim()
Check ($v -eq 'off') "show-options -gv env-shim after set: '$v'"
& $psmux -L $ns new-window -t s 2>&1 | Out-Null; Wait-Prompt $ns 's:1'
$nw = Ask $ns 's:1'
& $psmux -L $ns split-window -t s:1 2>&1 | Out-Null; Wait-Prompt $ns 's:1'
$sp = Ask $ns 's:1'
foreach ($x in @(@('new window', $nw), @('split', $sp))) {
    Check ($x[1] -match '^shim=False cc= term=screen-256color foo=bar') "runtime set reaches the $($x[0]): $($x[1])"
}
& $psmux -L $ns kill-server 2>&1 | Out-Null
$v = $null
$ns = "psc$(Get-Random)"; $cfg = Join-Path $env:TEMP "psc_$(Get-Random).conf"; Set-Content $cfg 'set -g env-shim off'
& $psmux -L $ns -f $cfg new-session -d -s s 2>&1 | Out-Null; Wait-Prompt $ns 's'
$v = (& $psmux -L $ns show-options -gv env-shim 2>&1 | Out-String).Trim()
Check ($v -eq 'off') "show-options -gv env-shim after a config set: '$v'"
& $psmux -L $ns kill-server 2>&1 | Out-Null
Remove-Item -Recurse -Force $env:PSMUX_DATA_DIR -EA SilentlyContinue
Write-Host "`
=== Results: $($script:Passed) passed, $($script:Failed) failed ===" -ForegroundColor Cyan
exit $script:Failed
