# Issue #1182: `show-options -w pane-base-index` on a window that holds its own value.
#
# tmux 3.8 (7f2a35ad), after `set -w -t s:1 pane-base-index 1`:
#   show -wv  -t s:1 pane-base-index   1
#   show -wA  -t s:1 pane-base-index   pane-base-index 1   (no `*`)
#   show -w   -t s:1                   lists pane-base-index 1
# psmux numbered the panes of that window from 1 but answered all three with
# the global value, or left the line out.
#
# A window that holds none keeps the answer libtmux and tmuxp read (#321): the
# inherited value, without -A too.
#
# Every check runs in the default mode and in PSMUX_SERVER_MODE=shared.
#
# Isolation: private USERPROFILE, PSMUX_DATA_DIR and config, a unique -L
# namespace per mode, cleanup by `-L <ns> kill-server` only. Set
# PSMUX_TEST_BIN to test another binary.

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
$root = Join-Path $env:TEMP ("psmux_wpbi_" + [guid]::NewGuid().ToString('N').Substring(0, 8))

try {
    foreach ($mode in '', 'shared') {
        $label = if ($mode) { $mode } else { 'default' }
        $ns = "wpbi_" + [guid]::NewGuid().ToString('N').Substring(0, 6)
        $home1 = Join-Path $root $label
        New-Item -ItemType Directory -Force "$home1\.psmux" | Out-Null
        Set-Content "$home1\empty.conf" '' -Encoding ascii
        $env:USERPROFILE = $home1
        $env:PSMUX_DATA_DIR = "$home1\.psmux"
        $env:PSMUX_CONFIG_FILE = "$home1\empty.conf"
        if ($mode) { $env:PSMUX_SERVER_MODE = $mode } else { Remove-Item env:PSMUX_SERVER_MODE -EA SilentlyContinue }
        function P { ((& $PSMUX -L $ns @args 2>&1 | ForEach-Object { "$_" }) -join "`n").TrimEnd() }
        function Listed { @((P @args) -split "`n" | Where-Object { $_ -like 'pane-base-index*' }) -join '|' }

        Write-Host "`n--- $label mode ---" -ForegroundColor Yellow
        P new-session -d -s s -x 100 -y 30 | Out-Null
        for ($i = 0; $i -lt 50; $i++) { P has-session -t s | Out-Null; if ($LASTEXITCODE -eq 0) { break }; Start-Sleep -Milliseconds 200 }
        P new-window -d -t 's:' | Out-Null
        P set -g pane-base-index 3 | Out-Null
        P set -w -t s:1 pane-base-index 1 | Out-Null

        Is "the panes of window 1" (P list-panes -t s:1 -F '#{pane_index}') '1'

        # The window that holds a value.
        Is "show -wv" (P show -wv -t s:1 pane-base-index) '1'
        Is "show -w" (P show -w -t s:1 pane-base-index) 'pane-base-index 1'
        Is "show -wA has no marker" (P show -wA -t s:1 pane-base-index) 'pane-base-index 1'
        Is "show -wvA" (P show -wvA -t s:1 pane-base-index) '1'
        Is "showw -v" (P showw -v -t s:1 pane-base-index) '1'
        Is "show -w -F" (P show -w -F '#{option_name}=#{option_value}' -t s:1 pane-base-index) 'pane-base-index=1'

        # The listing, plain, with -A and with -F.
        Is "show -w lists it" (Listed show -w -t s:1) 'pane-base-index 1'
        Is "show -wA lists it without a marker" (Listed show -wA -t s:1) 'pane-base-index 1'
        Is "show -w -F lists it" (Listed show -w -F '#{option_name}=#{option_value}' -t s:1) 'pane-base-index=1'

        # The window that holds none (#321).
        Is "show -wv, window 0" (P show -wv -t s:0 pane-base-index) '3'
        Is "show -wA, window 0" (P show -wA -t s:0 pane-base-index) 'pane-base-index* 3'
        Is "show -w does not list it, window 0" (Listed show -w -t s:0) ''

        # The global value.
        Is "show -gv" (P show -gv pane-base-index) '3'
        Is "show -wgv" (P show -wgv -t s:1 pane-base-index) '3'
        Is "show -wg lists the window options alone" (Listed show -wg -t s:1) ''

        # Control mode has a route of its own.
        $control = @('show -wv -t s:1 pane-base-index', 'show -wA -t s:1 pane-base-index',
            'show -wv -t s:0 pane-base-index', 'detach-client') |
            & $PSMUX -L $ns -C attach -t s 2>&1 | ForEach-Object { "$_" } | Where-Object { $_ -notlike '%*' }
        Is "control mode" ($control -join '|') '1|pane-base-index 1|3'

        P set -wu -t s:1 pane-base-index | Out-Null
        Is "show -wv after -u" (P show -wv -t s:1 pane-base-index) '3'
        Is "show -w does not list it after -u" (Listed show -w -t s:1) ''

        P kill-server | Out-Null
    }
} finally {
    foreach ($n in $names) {
        if ($null -eq $saved[$n]) { Remove-Item "env:$n" -EA SilentlyContinue } else { Set-Item "env:$n" $saved[$n] }
    }
    Start-Sleep -Milliseconds 500
    Remove-Item -Recurse -Force $root -ErrorAction SilentlyContinue
}

Write-Host "`nResults: $($script:TestsPassed) passed, $($script:TestsFailed) failed" -ForegroundColor Cyan
exit $script:TestsFailed
