# Issue #798, shared server mode: what a shell mark (OSC 133) starts runs with
# the server's paste buffers and id counters, as any request of a session does.
#
# The shared server has one set of paste buffers and one pair of window and pane
# id counters, and lends them to a session for the span of one request. The
# hooks of a shell's OSC 133 marks and the reply to a pane's OSC 52 query ran
# outside such a span, so a query got no reply and a hook saw no buffers. The ids
# never clashed (a hook's new-window comes back as a request), which is checked
# too. tmux has one of each per server. The OSC 52 half is in test_issue1066_clipboard_read (OpenConsole).
#
# Both modes run, and must agree on everything but ids, which are per session
# server in the default mode. Private PSMUX_DATA_DIR, an -L namespace per mode.
# PSMUX_TEST_BIN or PSMUX_EXE picks the binary.
$ErrorActionPreference = 'Continue'
$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } elseif ($env:PSMUX_EXE) { $env:PSMUX_EXE } else { (Get-Command psmux -EA Stop).Source }
Get-ChildItem Env: | Where-Object Name -match '^(PSMUX_|TMUX)|^SHELL$' | ForEach-Object { Remove-Item "Env:$($_.Name)" }
$script:Passed = 0; $script:Failed = 0
function Check($name, $got, $want) {
    if ("$got" -ceq "$want") { Write-Host "  [PASS] $name = '$got'" -ForegroundColor Green; $script:Passed++ }
    else { Write-Host "  [FAIL] $name expected '$want', got '$got'" -ForegroundColor Red; $script:Failed++ }
}
$root = Join-Path ([IO.Path]::GetTempPath()) ("psmux_798hk_" + [guid]::NewGuid().ToString('N').Substring(0, 6))
New-Item -ItemType Directory -Force $root | Out-Null
$env:PSMUX_DATA_DIR = $root
function P { & $PSMUX -L $script:ns @args 2>&1 }
function Wait-For([scriptblock]$ok, [int]$ms = 15000) {
    $t = [Diagnostics.Stopwatch]::StartNew()
    while ($t.ElapsedMilliseconds -lt $ms) { if (& $ok) { return $true }; Start-Sleep -Milliseconds 150 }
    $false
}
# A command start mark from pane a:0, as a shell with OSC 133 set up prints it.
function Send-Mark { P send-keys -t a:0 '[Console]::Write([char]27 + "]133;C" + [char]7)' Enter | Out-Null }

Write-Host "binary: $PSMUX ($((& $PSMUX -V) -join ' '))"
$namespaces = @()
try {
    foreach ($mode in 'default', 'shared') {
        Write-Host "`n[$mode]" -ForegroundColor Cyan
        if ($mode -eq 'shared') { $env:PSMUX_SERVER_MODE = 'shared' } else { Remove-Item Env:PSMUX_SERVER_MODE -EA SilentlyContinue }
        $script:ns = "hk$($mode[0])" + [guid]::NewGuid().ToString('N').Substring(0, 5); $namespaces += $script:ns
        P new-session -d -s a -x 120 -y 30 | Out-Null
        P new-session -d -s b -x 120 -y 30 | Out-Null
        if (-not (Wait-For { (P capture-pane -p -t a:0 | Out-String) -match 'PS [A-Z]:\\' })) { Check "$mode the pane has a prompt" $false $true; continue }

        P set-buffer -t a fromserver | Out-Null
        P set-hook -t a pane-command-started "set -gF @seen '#{buffer_sample}'" | Out-Null
        Send-Mark
        Wait-For { "$(P show -t a -gqv '@seen')" } 5000 | Out-Null
        Check "$mode a mark's hook sees the newest buffer" "$(P show -t a -gqv '@seen')" 'fromserver'

        # b makes windows, so the counter moves on while a does nothing.
        1..3 | ForEach-Object { P new-window -d -t b | Out-Null }
        P set-hook -t a pane-command-started 'new-window -d -n fromhook' | Out-Null
        Send-Mark
        Check "$mode a mark's hook opens a window" (Wait-For { "$(P list-windows -t a -F '#{window_name}')" -match 'fromhook' }) $true
        # One more in b afterwards: the counter must have gone past the hook's.
        P new-window -d -t b | Out-Null
        if ($mode -eq 'shared') {
            foreach ($f in '#{window_id}', '#{pane_id}') {
                $ids = @(P list-panes -a -F $f | ForEach-Object { "$_".Trim() } | Where-Object { $_ })
                $dup = @($ids | Group-Object | Where-Object Count -gt 1 | ForEach-Object Name) -join ' '
                Check "$mode every $f is used once ($($ids.Count) listed)" $dup ''
            }
        }
        P kill-server | Out-Null
    }
} finally {
    foreach ($n in $namespaces) { & $PSMUX -L $n kill-server 2>$null | Out-Null }
    Start-Sleep -Milliseconds 700
    Remove-Item -Recurse -Force $root -EA SilentlyContinue
}
Write-Host "`nResults: $($script:Passed) passed, $($script:Failed) failed"
exit $script:Failed
