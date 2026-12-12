# Issue #1161: `copy-mode -e` was accepted but ignored. In tmux, copy mode
# entered with -e is left when page-down, halfpage-down or scroll-down
# reaches the bottom of the history with no selection (window-copy.c:
# window_copy_pagedown1 and window_copy_cmd_scroll_down return CANCEL when
# scroll_exit && oy == 0 && sel == NULL). cursor-down never exits. psmux
# stayed in copy mode at scroll_position 0.
#
# Cases:
#   A  copy-mode -eu, NPage            -> leaves copy mode
#   B  copy-mode -eu, NPage twice      -> leaves copy mode (reporter's steps)
#   C  copy-mode -eu, halfpage-down x3 -> leaves copy mode on reaching bottom
#   D  copy-mode -e, cursor-up x3, cursor-down x3 -> stays (tmux: cursor-down never exits)
#   E  copy-mode -e, scroll-up x3, scroll-down x3 -> leaves on reaching bottom
#   F  copy-mode -eu, halfpage-down once (not yet bottom) -> still in mode
#   G  copy-mode -e alone (at bottom, no scroll) -> still in mode
#   H  copy-mode -u (no -e), NPage x2  -> stays in mode at 0 (unchanged)
#   I  bind -n PPage copy-mode -eu, PPage then NPage -> leaves copy mode
#   J  copy-mode -eu, C-Down key (scroll-down via key table) -> leaves at bottom
#   L  copy-mode -eu with a selection, NPage x3 -> stays (tmux needs sel == NULL)
#   N  copy-mode -u, send -X scroll-exit-on, NPage -> leaves (tmux 3.6+ command)
#   K  mouse wheel up then down on an attached client -> leaves copy mode
#
# Isolation: own -L namespace and PSMUX_DATA_DIR; honours PSMUX_TEST_BIN.
$ErrorActionPreference = 'Continue'
$env:PSMUX_RUN_NOPAUSE = '1'
$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { (Get-Command psmux -EA Stop).Source }
$script:Passed = 0; $script:Failed = 0
function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:Passed++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:Failed++ }
function Write-Info($m) { Write-Host "  [INFO] $m" -ForegroundColor DarkCyan }
foreach ($v in 'PSMUX_SESSION','PSMUX_SESSION_NAME','PSMUX_PANE','TMUX','TMUX_PANE','PSMUX','SHELL') { Remove-Item "env:$v" -EA SilentlyContinue }

$tag = [Guid]::NewGuid().ToString('N').Substring(0, 8)
$work = Join-Path $env:TEMP "psmux-i1161-$tag"
New-Item -ItemType Directory -Force $work | Out-Null
$env:PSMUX_DATA_DIR = Join-Path $work 'data'
New-Item -ItemType Directory -Force $env:PSMUX_DATA_DIR | Out-Null
$NS = "i1161$tag"
$S = 's'

function P { & $PSMUX -L $NS @args 2>&1 }
function State { ((P display -p -t $S '#{pane_in_mode} #{scroll_position}') | Out-String).Trim() }
function Reset-Mode {
    if ((State) -like '1*') { P send -X -t $S cancel | Out-Null }
    Start-Sleep -Milliseconds 200
}
function Expect([string]$label, [string]$want) {
    Start-Sleep -Milliseconds 300
    $got = State
    if ($got -like $want) { Write-Pass "${label}: '$got'" } else { Write-Fail "${label}: '$got', want '$want'" }
}

$client = $null
try {
    P new-session -d -s $S -x 100 -y 30 | Out-Null
    for ($i = 0; $i -lt 60; $i++) { P has-session -t $S | Out-Null; if ($LASTEXITCODE -eq 0) { break }; Start-Sleep -Milliseconds 250 }
    Start-Sleep -Seconds 2
    P send-keys -t $S '1..300 | % { "line $_" }' Enter | Out-Null
    Start-Sleep -Seconds 3

    Write-Host "`n=== #1161 copy-mode -e leaves copy mode when a scroll reaches the bottom ===" -ForegroundColor Cyan

    Reset-Mode; P copy-mode -eu -t $S | Out-Null; Start-Sleep -Milliseconds 300
    Write-Info "after copy-mode -eu: $(State)"
    P send-keys -t $S NPage | Out-Null
    Expect 'A copy-mode -eu then NPage' '0 *'

    Reset-Mode; P copy-mode -eu -t $S | Out-Null; Start-Sleep -Milliseconds 300
    P send-keys -t $S NPage | Out-Null; Start-Sleep -Milliseconds 200
    P send-keys -t $S NPage | Out-Null
    Expect 'B reporter steps: copy-mode -eu, NPage, NPage' '0 *'

    Reset-Mode; P copy-mode -eu -t $S | Out-Null; Start-Sleep -Milliseconds 300
    P send -X -t $S halfpage-down | Out-Null
    Expect 'F copy-mode -eu, one halfpage-down (not bottom yet) stays' '1 *'
    P send -X -t $S halfpage-down | Out-Null
    Expect 'C second halfpage-down reaches bottom and leaves' '0 *'

    Reset-Mode; P copy-mode -e -t $S | Out-Null
    Expect 'G copy-mode -e alone at bottom stays in mode' '1 0'
    # Move the cursor to the top row then scroll up by cursor-up.
    P send -X -t $S top-line | Out-Null
    P send -X -N 3 -t $S cursor-up | Out-Null
    Expect 'D setup: cursor-up from top scrolled into history' '1 3'
    P send -X -N 2 -t $S cursor-down | Out-Null
    Expect 'D cursor-down x2 at top row stays (cursor moves, view does not)' '1 *'
    P send -X -t $S bottom-line | Out-Null
    P send -X -N 3 -t $S cursor-down | Out-Null
    Expect 'D cursor-down back to the bottom stays in mode (tmux parity)' '1 0'

    Reset-Mode; P copy-mode -e -t $S | Out-Null
    P send -X -N 3 -t $S scroll-up | Out-Null
    Expect 'E setup: scroll-up x3' '1 3'
    P send -X -N 2 -t $S scroll-down | Out-Null
    Expect 'E scroll-down x2 (not bottom yet) stays' '1 1'
    P send -X -t $S scroll-down | Out-Null
    Expect 'E scroll-down reaching bottom leaves' '0 *'

    Reset-Mode; P copy-mode -u -t $S | Out-Null; Start-Sleep -Milliseconds 300
    P send-keys -t $S NPage | Out-Null; Start-Sleep -Milliseconds 200
    P send-keys -t $S NPage | Out-Null
    Expect 'H no -e: copy-mode -u, NPage x2 stays in mode at 0' '1 0'

    Reset-Mode
    P bind -n PPage copy-mode -eu | Out-Null
    P send-keys -t $S PPage | Out-Null
    Expect 'I setup: bind -n PPage copy-mode -eu, PPage' '1 *'
    P send-keys -t $S NPage | Out-Null
    Expect 'I PageDown after the bound PPage leaves' '0 *'
    P unbind -n PPage | Out-Null

    Reset-Mode; P copy-mode -e -t $S | Out-Null
    P send -X -N 2 -t $S scroll-up | Out-Null
    P send-keys -t $S C-Down | Out-Null
    Expect 'J setup: C-Down (scroll-down) one line, not bottom yet' '1 1'
    P send-keys -t $S C-Down | Out-Null
    Expect 'J C-Down reaching bottom leaves' '0 *'

    Reset-Mode; P copy-mode -eu -t $S | Out-Null; Start-Sleep -Milliseconds 300
    P send -X -t $S begin-selection | Out-Null
    P send-keys -t $S NPage | Out-Null; Start-Sleep -Milliseconds 200
    P send-keys -t $S NPage | Out-Null; Start-Sleep -Milliseconds 200
    P send-keys -t $S NPage | Out-Null
    Expect 'L with a selection, NPage to the bottom stays in mode' '1 0'

    Reset-Mode; P copy-mode -u -t $S | Out-Null
    P send -X -t $S scroll-exit-on | Out-Null
    P send-keys -t $S NPage | Out-Null
    Expect 'N copy-mode -u then send -X scroll-exit-on, NPage leaves' '0 *'

    # K: mouse wheel on an attached client (wheel down already left copy mode before #1161).
    Reset-Mode
    $repoTests = Split-Path -Parent $MyInvocation.MyCommand.Path
    $csc = "C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe"
    $inj = Join-Path $work 'inj.exe'
    $src = Join-Path $repoTests 'mouse_injector.cs'
    if ((Test-Path $csc) -and (Test-Path $src)) { & $csc /nologo /optimize /out:$inj $src 2>&1 | Out-Null }
    if (-not (Test-Path $inj)) {
        Write-Info 'K skipped: mouse_injector.cs could not be compiled'
    } else {
        P set -g mouse on | Out-Null
        $client = Start-Process -FilePath $PSMUX -ArgumentList '-L', $NS, 'attach', '-t', $S -PassThru
        Start-Sleep -Seconds 4
        $f = ((P display -p -t $S '#{pane_left}|#{pane_top}|#{pane_width}|#{pane_height}') | Out-String).Trim() -split '\|'
        $px = [int]$f[0] + [int]([int]$f[2] / 2); $py = [int]$f[1] + [int]([int]$f[3] / 2)
        & $inj $client.Id up 2 $px $py 2>&1 | Out-Null
        Start-Sleep -Milliseconds 1200
        $st = State
        if ($st -like '1 *' -and $st -ne '1 0') {
            Write-Pass "K setup: wheel up entered copy mode: '$st'"
            & $inj $client.Id down 20 $px $py 2>&1 | Out-Null
            Expect 'K wheel down to the bottom leaves copy mode' '0 *'
        } else {
            Write-Info "K skipped: wheel up did not enter copy mode ('$st'); no attached desktop?"
        }
    }
}
finally {
    if ($client -and -not $client.HasExited) { try { $client.Kill() } catch {} }
    P kill-server | Out-Null
    Remove-Item -Recurse -Force $work -EA SilentlyContinue
}
Write-Host "`nResult: $script:Passed passed, $script:Failed failed"
if ($script:Failed -gt 0) { exit 1 } else { exit 0 }
