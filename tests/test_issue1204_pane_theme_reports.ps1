# Issue #1204: CSI ? 996 n and mode 2031 follow the pane's background.
#
# tmux decides a pane's light or dark in window_pane_get_theme
# (window.c:2795-2835 at tag 3.8): the light or dark an outer terminal
# reported, then the pane's background (its styles and its program's OSC 11),
# then the outer terminal's background. It answers CSI ? 996 n with it
# (input_report_current_theme, input.c:3723-3745) and, to a pane that wrote
# CSI ? 2031 h, writes CSI ? 997 ; 1 n (dark) or CSI ? 997 ; 2 n (light)
# whenever it moves (window_pane_send_theme_update, window.c:2838-2868).
# psmux answered CSI ? 996 n from the outer terminal alone, sent no reports,
# answered DECRQM 2031 with 0, and left 2031 out of #{pane_private_modes}.
# Every expected value was measured from tmux 3.8, except where a case says
# otherwise.
#
# psmux answers even when nothing is known about the outer terminal, with the
# Campbell colours (issue #473), where tmux stays silent; the cases with no
# style of the pane's own expect that dark answer.
#
# Each case runs once on OpenConsole (PSMUX_CONPTY_DIR_FOR_TEST, skipped
# without it) and once on the inbox console host. The inbox host drops a
# bare OSC 111, so psmux does not take a program's OSC 11 there (see
# docs/compatibility.md, Default Colours), and it answers DECRQM itself
# (build 26300) or passes it on as it draws (19045): those cases run on
# OpenConsole only. Text follows every step, which a console host may hold
# until it next draws (the Windows 10 inbox host, build 19045, does).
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

$TempHome = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_ptr_" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force $TempHome | Out-Null
$env:USERPROFILE = $TempHome
$env:PSMUX_DATA_DIR = $TempHome
$env:PSMUX_NO_WARM = "1"

$Pwsh = (Get-Command pwsh -EA SilentlyContinue).Source
if (-not $Pwsh) { Write-Fail "pwsh not found"; Remove-Item -Recurse -Force $TempHome -EA SilentlyContinue; exit $script:TestsFailed }
$HasOpenConsole = $ConptyDir -and (Test-Path (Join-Path $ConptyDir 'OpenConsole.exe'))

# The pane: reads its input as VT sequences from the start. Once the go file
# exists it writes each step of the payload file (steps split by |, \e
# standing for ESC) 800 ms apart; once the stop file exists it saves what it
# read, ESC written as \e.
$Pane = Join-Path $TempHome 'pane.ps1'
@'
param([string]$In, [string]$Go, [string]$Stop, [string]$Out)
try {
    Add-Type -Namespace P -Name K -MemberDefinition @"
[DllImport("kernel32.dll")] public static extern System.IntPtr GetStdHandle(int n);
[DllImport("kernel32.dll")] public static extern bool SetConsoleMode(System.IntPtr h, uint m);
"@
    [void][P.K]::SetConsoleMode([P.K]::GetStdHandle(-10), 0x0200)
    $read = New-Object System.Text.StringBuilder
    $drain = { while ([Console]::KeyAvailable) { [void]$read.Append([Console]::ReadKey($true).KeyChar) } }
    while (-not (Test-Path -LiteralPath $Go)) { & $drain; Start-Sleep -Milliseconds 50 }
    foreach ($step in ((Get-Content -Raw -LiteralPath $In) -split '\|')) {
        [Console]::Out.Write(($step -replace '\\e', [string][char]27))
        [Console]::Out.Flush()
        $until = (Get-Date).AddMilliseconds(800)
        while ((Get-Date) -lt $until) { & $drain; Start-Sleep -Milliseconds 20 }
    }
    while (-not (Test-Path -LiteralPath $Stop)) { & $drain; Start-Sleep -Milliseconds 20 }
    & $drain
    Set-Content -LiteralPath $Out -Value ($read.ToString() -replace [string][char]27, '\e')
} catch { Set-Content -LiteralPath $Out -Value "ERROR: $_" }
Start-Sleep -Seconds 60
'@ | Set-Content -Path $Pane

$script:NS = ""
$script:run = 0
function P { & $PSMUX -L $script:NS @args 2>&1 }

# A line of psmux's client protocol, as a client sends it.
function Send-Line($line) {
    $portFile = Get-ChildItem $TempHome -Filter "$($script:NS)*.port" -Recurse -EA SilentlyContinue | Select-Object -First 1
    if (-not $portFile) { Write-Info "no port file for $($script:NS)"; return }
    $port = (Get-Content $portFile.FullName -Raw).Trim()
    $key = (Get-Content ($portFile.FullName -replace '\.port$', '.key') -Raw).Trim()
    $tcp = [System.Net.Sockets.TcpClient]::new("127.0.0.1", [int]$port)
    $stream = $tcp.GetStream(); $stream.ReadTimeout = 3000
    $w = [IO.StreamWriter]::new($stream); $r = [IO.StreamReader]::new($stream)
    $w.Write("AUTH $key`n"); $w.Flush(); $null = $r.ReadLine()
    $w.Write("$line`n"); $w.Flush()
    Start-Sleep -Milliseconds 300
    $tcp.Close()
}

# Run one case: a pane on this route writing $payload, with this config,
# while $during runs; returns the theme replies and reports the pane read,
# space separated.
function Run-Case($route, $payload, [string[]]$conf = @(), [scriptblock]$during = $null, [string]$mode = '') {
    $script:run++
    $script:NS = "ptr$($script:run)_" + [guid]::NewGuid().ToString('N').Substring(0, 6)
    $in = Join-Path $TempHome "payload$($script:run).txt"
    $go = Join-Path $TempHome "go$($script:run).txt"
    $stop = Join-Path $TempHome "stop$($script:run).txt"
    $out = Join-Path $TempHome "out$($script:run).txt"
    [IO.File]::WriteAllText($in, $payload)
    $cf = Join-Path $TempHome "conf$($script:run).conf"
    Set-Content -Path $cf -Value ($conf -join "`r`n")
    $env:PSMUX_CONFIG_FILE = $cf
    if ($route -eq 'openconsole') { $env:PSMUX_CONPTY_DIR = $ConptyDir } else { Remove-Item Env:PSMUX_CONPTY_DIR -EA SilentlyContinue }
    $outerMode = $env:PSMUX_SERVER_MODE
    if ($mode) { $env:PSMUX_SERVER_MODE = $mode }
    P new-session -d -s s -x 100 -y 30 "$Pwsh -NoProfile -File $Pane -In $in -Go $go -Stop $stop -Out $out" | Out-Null
    Remove-Item Env:PSMUX_CONPTY_DIR -EA SilentlyContinue
    if ($outerMode) { $env:PSMUX_SERVER_MODE = $outerMode } else { Remove-Item Env:PSMUX_SERVER_MODE -EA SilentlyContinue }
    # Let pwsh start and set its input mode before the payload goes out.
    Start-Sleep -Milliseconds 2500
    Set-Content -LiteralPath $go -Value 'go'
    $steps = ($payload -split '\|').Count
    Start-Sleep -Milliseconds (800 * $steps + 600)
    if ($during) { & $during }
    Start-Sleep -Milliseconds 1200
    Set-Content -LiteralPath $stop -Value 'stop'
    $deadline = (Get-Date).AddSeconds(10)
    while (-not (Test-Path -LiteralPath $out) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 200 }
    $read = Get-Content -Raw -LiteralPath $out -EA SilentlyContinue
    P kill-server | Out-Null
    Start-Sleep -Milliseconds 300
    if ($null -eq $read) { return '(the pane saved nothing)' }
    if ($read -match '^ERROR') { return $read.Trim() }
    (([regex]::Matches($read, '\\e\[\?(997;\dn|2031;\d\$y)')) | ForEach-Object { $_.Value }) -join ' '
}

$Pause = 1200
$routes = @('inbox')
if ($HasOpenConsole) { $routes = @('openconsole') + $routes } else { Write-Info "PSMUX_CONPTY_DIR_FOR_TEST has no OpenConsole.exe: the OpenConsole cases are skipped" }

foreach ($route in $routes) {
    $oc = $route -eq 'openconsole'
    Write-Host "`n=== $route ===" -ForegroundColor Cyan

    Write-Host "[1] CSI ? 996 n with no style: the outer terminal's dark (psmux's Campbell answer)"
    Check "[1] reply" (Run-Case $route '\e[?996n.') '\e[?997;1n'

    Write-Host "[2] CSI ? 996 n with window-style bg=white: light"
    Check "[2] reply" (Run-Case $route '\e[?996n.' @('set -g window-style bg=white')) '\e[?997;2n'

    Write-Host "[3] window-active-style bg=white is the active pane's"
    Check "[3] reply" (Run-Case $route '\e[?996n.' @('set -g window-active-style bg=white')) '\e[?997;2n'

    Write-Host "[4] mode 2031, then window-style white, black, black: told twice"
    $got = Run-Case $route '\e[?2031h.' @() {
        P set -g window-style bg=white | Out-Null; Start-Sleep -Milliseconds $Pause
        P set -g window-style bg=black | Out-Null; Start-Sleep -Milliseconds $Pause
        P set -g window-style bg=black | Out-Null
    }
    Check "[4] reports" $got '\e[?997;2n \e[?997;1n'

    Write-Host "[5] mode 2031 on and off again, then window-style white: told nothing"
    $got = Run-Case $route '\e[?2031h.|\e[?2031l.' @() { P set -g window-style bg=white | Out-Null }
    Check "[5] reports" $got ''

    # psmux's own: tmux marks a pane for select-pane only with -m, -M or -P
    # (cmd-select-pane.c:129-138 and :217) and for split-window only the new
    # pane given -s (cmd-split-window.c:225-236), so it tells nothing here,
    # measured, although its CSI ? 996 n reply changes with the active pane.
    Write-Host "[6] mode 2031 with window-active-style white: a split makes the pane inactive, select-pane active again"
    $got = Run-Case $route '\e[?2031h.' @('set -g window-active-style bg=white') {
        P split-window -t s "$Pwsh -NoProfile -Command Start-Sleep 60" | Out-Null; Start-Sleep -Milliseconds $Pause
        P select-pane -t 's:.0' | Out-Null
    }
    Check "[6] reports" $got '\e[?997;1n \e[?997;2n'

    Write-Host "[7] mode 2031, then the outer terminal reports a white and a black background (psmux's own client line)"
    $got = Run-Case $route '\e[?2031h.' @() {
        Send-Line 'host-colors bg=ffffff'; Start-Sleep -Milliseconds $Pause
        Send-Line 'host-colors bg=000000'
    }
    Check "[7] reports" $got '\e[?997;2n \e[?997;1n'
    # The server keeps the last report for its next start; the next cases
    # start from nothing known again.
    Get-ChildItem $TempHome -Filter 'host_colors' -Recurse -EA SilentlyContinue | Remove-Item -Force

    Write-Host "[8] the shared server mode: mode 2031, then window-style white"
    $got = Run-Case $route '\e[?2031h.' @() { P set -g window-style bg=white | Out-Null } 'shared'
    Check "[8] reports" $got '\e[?997;2n'

    if ($oc) {
        Write-Host "[9] the program's OSC 11 white, then CSI ? 996 n: light"
        Check "[9] reply" (Run-Case $route '\e]11;#ffffff\e\.|\e[?996n.') '\e[?997;2n'

        # tmux 3.8 with no client tells only the first: after OSC 111 it
        # knows no background. psmux has the Campbell one, which is dark.
        Write-Host "[10] mode 2031, then the program's OSC 11 white and OSC 111"
        Check "[10] reports" (Run-Case $route '\e[?2031h.|\e]11;#ffffff\e\.|\e]111\e\.') '\e[?997;2n \e[?997;1n'

        Write-Host "[11] DECRQM 2031 before and after CSI ? 2031 h"
        Check "[11] replies" (Run-Case $route '\e[?2031$p.|\e[?2031h.|\e[?2031$p.') '\e[?2031;2$y \e[?2031;1$y'
    }

    # tmux 3.8 lists 2031 last in #{pane_private_modes} while it is on
    # (format_cb_pane_private_modes, format.c:2175), measured: 7,25,2031,
    # and 7,25 again after CSI ? 2031 l. The other modes this pane has
    # depend on the console host, so only 2031 is checked.
    Write-Host "[12] #{pane_private_modes} with mode 2031 on, and after it is off"
    $script:modes = ''
    $null = Run-Case $route '\e[?2031h.' @() { $script:modes = "$(P display-message -p -t s '#{pane_private_modes}')" }
    Check "[12] 2031 is last while on" (($script:modes -split ',')[-1]) '2031'
    $script:modes = ''
    $null = Run-Case $route '\e[?2031h.|\e[?2031l.' @() { $script:modes = "$(P display-message -p -t s '#{pane_private_modes}')" }
    Check "[12] no 2031 after CSI ? 2031 l" ([bool]($script:modes -and -not (($script:modes -split ',') -contains '2031'))) $true
}

Remove-Item -Recurse -Force $TempHome -EA SilentlyContinue
Write-Host "`nPassed: $script:TestsPassed  Failed: $script:TestsFailed"
exit $script:TestsFailed
