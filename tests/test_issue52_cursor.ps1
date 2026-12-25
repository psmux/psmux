# Issue #52: the cursor was in the wrong place in a Claude session, because
# CSI s / CSI u (save and restore, which Ink uses on Windows) was dropped.
#
# Each case is a program in a pane of its own that writes one sequence and then
# stays, and psmux says where the cursor is and whether it shows. (Until round 30
# this suite wrote a Rust example into the repo and compiled it, so it could not
# run where cargo is not, and it ended every psmux of the user first.)
#
# Private PSMUX_DATA_DIR and an -L namespace. PSMUX_TEST_BIN or PSMUX_EXE picks
# the binary.
$ErrorActionPreference = 'Continue'
$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } elseif ($env:PSMUX_EXE) { $env:PSMUX_EXE } else { (Get-Command psmux -EA Stop).Source }
Get-ChildItem Env: | Where-Object { $_.Name -match '^(PSMUX_|TMUX)|^SHELL$' -and $_.Name -ne 'PSMUX_SERVER_MODE' } | ForEach-Object { Remove-Item "Env:$($_.Name)" }
$script:Passed = 0; $script:Failed = 0
$root = Join-Path ([IO.Path]::GetTempPath()) ("psmux_52_" + [guid]::NewGuid().ToString('N').Substring(0, 6))
New-Item -ItemType Directory -Force $root | Out-Null
$env:PSMUX_DATA_DIR = $root
$ns = 'cur' + [guid]::NewGuid().ToString('N').Substring(0, 6)
function P { & $PSMUX -L $ns @args 2>&1 }
$shell = (Get-Process -Id $PID).Path

# Sequence ({e} is ESC), then "column,row,shown", counted from 0.
$tui = '{e}[?25l{e}[1;1H{e}[2J{e}[1;1HClaude Code CLI{e}[5;1HSome text{e}[20;3H{e}[?25h'
$cases = @(
    @{ n = 'CSI s and CSI u bring the cursor back'; q = '{e}[6;11H{e}[s{e}[1;1H{e}[u'; want = '10,5,1' }
    @{ n = 'without them it stays where it went'; q = '{e}[6;11H{e}[1;1H'; want = '0,0,1' }
    @{ n = 'CSI f moves as CSI H does'; q = '{e}[10;20f'; want = '19,9,1' }
    # The X: the inbox conhost passes on where a hidden cursor is only once
    # something is drawn there (0,0 without it; OpenConsole says 3,2 at once).
    @{ n = 'CSI ?25l hides it'; q = '{e}[3;4H{e}[?25lX'; want = '4,2,0' }
    @{ n = 'CSI ?25h shows it again'; q = '{e}[3;4H{e}[?25l{e}[?25h'; want = '3,2,1' }
    @{ n = 'a full redraw ends at the input box'; q = $tui; want = '2,19,1' }
    @{ n = 'a status update between CSI s and CSI u leaves it at the input box'; q = $tui + '{e}[?25l{e}[s{e}[1;1H[Updated status]{e}[u{e}[?25h'; want = '2,19,1'; text = '[Updated status]' }
)
Write-Host "binary: $PSMUX ($((& $PSMUX -V) -join ' '))"
try {
    P new-session -d -s s -x 100 -y 30 | Out-Null
    for ($i = 0; $i -lt $cases.Count; $i++) {
        $c = $cases[$i]; $f = Join-Path $root "case$i.ps1"; $ready = Join-Path $root "ready$i"
        "[Console]::Write('$($c.q)'.Replace('{e}', [string][char]27)); Set-Content '$ready' 1; Start-Sleep 60" | Set-Content $f
        P new-window -t s -n "c$i" $shell -NoProfile -File $f | Out-Null
        for ($k = 0; $k -lt 100 -and -not (Test-Path $ready); $k++) { Start-Sleep -Milliseconds 150 }
        $got = ''
        for ($k = 0; $k -lt 15; $k++) {   # the last bytes may still be on their way
            $got = "$(P display-message -p -t "s:c$i" '#{cursor_x},#{cursor_y},#{cursor_flag}')".Trim()
            if ($got -eq $c.want) { break }; Start-Sleep -Milliseconds 200
        }
        $first = "$(@(P capture-pane -p -t "s:c$i")[0])".Trim()
        $ok = $got -eq $c.want -and (-not $c.text -or $first.StartsWith($c.text))
        if ($ok) { Write-Host "  [PASS] $($c.n) ($got)" -ForegroundColor Green; $script:Passed++ }
        else { Write-Host "  [FAIL] $($c.n): expected $($c.want), got $got, first line [$first]" -ForegroundColor Red; $script:Failed++ }
    }
} finally {
    P kill-server | Out-Null
    Start-Sleep -Milliseconds 700
    Remove-Item -Recurse -Force $root -EA SilentlyContinue
}
Write-Host "`nResults: $($script:Passed) passed, $($script:Failed) failed"
exit $script:Failed
