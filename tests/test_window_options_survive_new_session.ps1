# Window options of one session and a second session in the same namespace.
#
# Round 27 sweep: tests\test_v335_release_e2e.ps1 saw `show-options -wt rc2`
# go empty as soon as a second session rc3 existed, and `set -w -t rc2`
# values never showed again. The options were never lost: the CLI routed the
# clustered `-wt rc2` to the namespace's LATEST session (rc3), because its
# routing looked for a `-t` word and the normalizer left `-wt` whole. `show
# -w -t rc2` (separate flags) answered correctly all along. tmux's getopt
# reads `-wt rc2` as `-w -t rc2`. `display -pt rc2` and `list-panes -st rc2`
# went to rc3 the same way.
#
# Second finding, same scenario: `display -p '#{monitor-silence}'` printed
# the global value. tmux's format_find reads an option through the pane's
# chain (pane, window, global window), so it prints the window's own value.
#
# tmux 3.8 reference (two sessions a, b, `set -w -t a monitor-silence 5`):
#   show -wt a                              monitor-silence 5
#   show -wt b                              (nothing)
#   display -pt a '#S'                      a
#   display -p -t a '#{monitor-silence}'    5
#   display -p -t b '#{monitor-silence}'    0
#
# Every check runs in the default mode and in PSMUX_SERVER_MODE=shared, each
# in a unique -L namespace. With -DefaultNamespace (VM only) the default mode
# runs once more without -L.
#
# Isolation: private USERPROFILE, PSMUX_DATA_DIR and config; cleanup by
# `kill-server` on the suite's own namespace only. Set PSMUX_TEST_BIN to test
# another binary.
param([switch]$DefaultNamespace)

$ErrorActionPreference = "Continue"
$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }
$script:TestsPassed = 0; $script:TestsFailed = 0

function Is($name, $got, $want) {
    if ("$got" -ceq "$want") { Write-Host "  [PASS] $name -> [$want]" -ForegroundColor Green; $script:TestsPassed++ }
    else { Write-Host "  [FAIL] $name gave [$got], expected [$want]" -ForegroundColor Red; $script:TestsFailed++ }
}

Write-Host "binary: $PSMUX ($((& $PSMUX -V) | Select-Object -Last 1))" -ForegroundColor Cyan

$names = @((Get-ChildItem env: | Where-Object { $_.Name -like 'PSMUX_*' -or $_.Name -like 'TMUX*' }).Name) +
    'USERPROFILE', 'PSMUX_DATA_DIR', 'PSMUX_CONFIG_FILE', 'PSMUX_SERVER_MODE' | Select-Object -Unique
$saved = @{}
foreach ($n in $names) { $saved[$n] = [Environment]::GetEnvironmentVariable($n); Remove-Item "env:$n" -EA SilentlyContinue }
$root = Join-Path $env:TEMP ("psmux_wons_" + [guid]::NewGuid().ToString('N').Substring(0, 8))

$runs = @(@{ Mode = ''; L = $true }, @{ Mode = 'shared'; L = $true })
if ($DefaultNamespace) { $runs += @{ Mode = ''; L = $false } }

try {
    foreach ($run in $runs) {
        $mode = $run.Mode
        $label = if ($mode) { $mode } else { 'default' }
        if (-not $run.L) { $label += ' (no -L)' }
        $ns = if ($run.L) { "wons_" + [guid]::NewGuid().ToString('N').Substring(0, 6) } else { $null }
        $home1 = Join-Path $root ([guid]::NewGuid().ToString('N').Substring(0, 6))
        New-Item -ItemType Directory -Force "$home1\.psmux" | Out-Null
        Set-Content "$home1\empty.conf" '' -Encoding ascii
        $env:USERPROFILE = $home1
        $env:PSMUX_DATA_DIR = "$home1\.psmux"
        $env:PSMUX_CONFIG_FILE = "$home1\empty.conf"
        if ($mode) { $env:PSMUX_SERVER_MODE = $mode } else { Remove-Item env:PSMUX_SERVER_MODE -EA SilentlyContinue }
        $pre = if ($ns) { @('-L', $ns) } else { @() }
        function P { ((& $PSMUX @pre @args 2>&1 | ForEach-Object { "$_" }) -join "`n").TrimEnd() }
        function Up($s) { for ($i = 0; $i -lt 50; $i++) { P has-session -t $s | Out-Null; if ($LASTEXITCODE -eq 0) { return }; Start-Sleep -Milliseconds 200 } }

        Write-Host "`n--- $label mode ---" -ForegroundColor Yellow
        P new-session -d -s rc2 -x 100 -y 30 | Out-Null; Up rc2
        P set -w -t rc2 monitor-silence 5 | Out-Null
        Is "one session: show -wt rc2" (P show -wt rc2) 'monitor-silence 5'

        P new-session -d -s rc3 -x 100 -y 30 | Out-Null; Up rc3
        Is "two sessions: show -wt rc2" (P show -wt rc2) 'monitor-silence 5'
        Is "two sessions: show -w -t rc2" (P show -w -t rc2) 'monitor-silence 5'
        Is "two sessions: show -wtrc2" (P show -wtrc2) 'monitor-silence 5'
        Is "two sessions: show -wvt rc2 monitor-silence" (P show -wvt rc2 monitor-silence) '5'
        Is "two sessions: show -wt rc3 holds nothing" (P show -wt rc3) ''

        P set -w -t rc2 monitor-silence 7 | Out-Null
        Is "after set -w 7: show -wt rc2" (P show -wt rc2) 'monitor-silence 7'
        Is "after set -w 7: rc3 untouched" (P show -wt rc3) ''

        Is "display -pt rc2 '#S'" (P display -pt rc2 '#S') 'rc2'
        Is "display -pt rc3 '#S'" (P display -pt rc3 '#S') 'rc3'
        Is "list-panes -st rc2" (P list-panes -st rc2 -F '#S') 'rc2'
        Is "display -p -t rc2 '#{monitor-silence}'" (P display -p -t rc2 '#{monitor-silence}') '7'
        Is "display -p -t rc3 '#{monitor-silence}'" (P display -p -t rc3 '#{monitor-silence}') '0'
        Is "display -p -t rc2 conditional" (P display -p -t rc2 '#{?#{==:#{monitor-silence},7},own,global}') 'own'

        # rename-window turns automatic-rename off on that window (tmux
        # cmd-rename-window.c), and show -w lists it there only.
        P rename-window -t rc2 IFTRUE | Out-Null
        Is "after rename: list-windows -t rc2" (P list-windows -t rc2 -F '#W') 'IFTRUE'
        Is "after rename: display -p -t rc2 '#{automatic-rename}'" (P display -p -t rc2 '#{automatic-rename}') 'off'
        Is "after rename: display -p -t rc3 '#{automatic-rename}'" (P display -p -t rc3 '#{automatic-rename}') 'on'

        P kill-server | Out-Null
        Start-Sleep -Milliseconds 500
    }
} finally {
    foreach ($n in $saved.Keys) {
        if ($null -eq $saved[$n]) { Remove-Item "env:$n" -EA SilentlyContinue } else { Set-Item "env:$n" $saved[$n] }
    }
    Remove-Item $root -Recurse -Force -EA SilentlyContinue
}

Write-Host "`n=== Results: $($script:TestsPassed) passed, $($script:TestsFailed) failed ===" -ForegroundColor $(if ($script:TestsFailed) { 'Red' } else { 'Green' })
exit $(if ($script:TestsFailed) { 1 } else { 0 })
