# Issue #1196: #{keypad_flag}, #{keypad_cursor_flag}, #{insert_flag}, #{wrap_flag} and #{pane_private_modes}.
#
# tmux reads each from the pane's own modes: MODE_KKEYPAD, MODE_KCURSOR,
# MODE_INSERT and MODE_WRAP (format.c:1960-1995, :3440-3450 at tag 3.8), and
# #{pane_private_modes} lists the DEC private modes that are on
# (format_cb_pane_private_modes, format.c:2156). psmux returned the constants
# 0, 0, 0 and 1, and had no #{pane_private_modes}. Every expected value below
# was measured from tmux 3.8 with the same output, except mode 9 (X10 mouse
# tracking), which tmux does not implement.
#
# Two routes:
#   1. OpenConsole, with PSMUX_CONPTY_DIR_FOR_TEST (a directory with conpty.dll
#      and OpenConsole.exe; skipped without it). It passes every one of these
#      sequences on.
#   2. The inbox console host. On build 26300 it keeps ESC =, ESC [ ? 1 h,
#      ESC [ 4 h, ESC [ ? 7 l, ESC [ ? 6 h, 1002 and 1005 to itself, so only a
#      fresh pane and the cursor (which it shows and hides itself) are checked.
#      On Windows 10 (build 19045) psmux sees the cursor shown even after a
#      program hides it, so there the cursor is only reported.
#
# Each pane runs a pwsh script that writes its sequences in one write.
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

$TempHome = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_pmf_" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force $TempHome | Out-Null
$env:USERPROFILE = $TempHome
$env:PSMUX_DATA_DIR = $TempHome
$env:PSMUX_NO_WARM = "1"
$env:PSMUX_CONFIG_FILE = Join-Path $TempHome "psmux.conf"
Set-Content -Path $env:PSMUX_CONFIG_FILE -Value ""

$Pwsh = (Get-Command pwsh -EA SilentlyContinue).Source
if (-not $Pwsh) { Write-Fail "pwsh not found"; Remove-Item -Recurse -Force $TempHome -EA SilentlyContinue; exit $script:TestsFailed }

# The pane: writes the payload file's text, with \e standing for ESC, in one
# write, then marks it done and waits.
$Writer = Join-Path $TempHome 'writer.ps1'
@'
param([string]$In, [string]$Done)
$text = (Get-Content -Raw -LiteralPath $In) -replace '\\e', [string][char]27
[Console]::Out.Write($text)
[Console]::Out.Flush()
Set-Content -LiteralPath $Done -Value 'done'
Start-Sleep -Seconds 120
'@ | Set-Content -Path $Writer

$script:NS = ""
$script:run = 0
function P { & $PSMUX -L $script:NS @args 2>&1 }
$Flags = '#{keypad_flag} #{keypad_cursor_flag} #{insert_flag} #{wrap_flag} #{cursor_flag}'
function Q($format) { "$(P display-message -p -t s $format)" }

# A session whose pane wrote $payload, on this route.
function Start-Case($route, $payload) {
    $script:run++
    $script:NS = "pmf$($script:run)_" + [guid]::NewGuid().ToString('N').Substring(0, 6)
    $in = Join-Path $TempHome "payload$($script:run).txt"
    $done = Join-Path $TempHome "done$($script:run).txt"
    [IO.File]::WriteAllText($in, $payload)
    if ($route -eq 'openconsole') { $env:PSMUX_CONPTY_DIR = $ConptyDir } else { Remove-Item Env:PSMUX_CONPTY_DIR -EA SilentlyContinue }
    P new-session -d -s s -x 100 -y 30 "$Pwsh -NoProfile -File $Writer -In $in -Done $done" | Out-Null
    $deadline = (Get-Date).AddSeconds(20)
    while (-not (Test-Path $done) -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 100 }
    if (-not (Test-Path $done)) { Write-Fail "${route}: the pane never wrote its payload" }
    # The reader thread parses the write after the pane has made it.
    Start-Sleep -Milliseconds 800
}
function Stop-Case { P kill-server | Out-Null; Start-Sleep -Milliseconds 300 }

$Build = [Environment]::OSVersion.Version.Build
$routes = @()
if ($ConptyDir -and (Test-Path (Join-Path $ConptyDir 'OpenConsole.exe'))) { $routes += 'openconsole' }
else { Write-Info "PSMUX_CONPTY_DIR_FOR_TEST is not set: the OpenConsole route is skipped" }
$routes += 'inbox'

foreach ($route in $routes) {
    Write-Host "`n=== $route ===" -ForegroundColor Cyan

    Write-Host "[1] A fresh pane" -ForegroundColor Yellow
    Start-Case $route ''
    Check "${route}: keypad keypad_cursor insert wrap cursor" (Q $Flags) '0 0 0 1 1'
    Check "${route}: pane_private_modes" (Q '#{pane_private_modes}') '7,25'
    Check "${route}: display -a lists pane_private_modes" (@(P display-message -p -a) -match '^pane_private_modes=' | Select-Object -First 1) 'pane_private_modes=7,25'
    Stop-Case

    if ($route -eq 'inbox') {
        Write-Host "[2] The cursor hidden (the inbox host shows and hides it itself)" -ForegroundColor Yellow
        Start-Case $route '\e[?25l'
        if ($Build -ge 22000) {
            Check "${route}: cursor_flag" (Q '#{cursor_flag}') '0'
            Check "${route}: pane_private_modes" (Q '#{pane_private_modes}') '7'
        } else {
            # The Windows 10 inbox host (build 19045) leaves psmux with the
            # cursor shown after a program hides it.
            Write-Info "${route}: Windows 10 build $Build, cursor_flag $(Q '#{cursor_flag}') [$(Q '#{pane_private_modes}')]"
        }
        Stop-Case

        Write-Host "[3] What this host does with the keypad (information only)" -ForegroundColor Yellow
        Start-Case $route '\e=\e[?1h\e[4h'
        Write-Info "${route}: after ESC = ESC[?1h ESC[4h: $(Q $Flags) [$(Q '#{pane_private_modes}')]"
        Stop-Case
        continue
    }

    Write-Host "[2] Keypad, cursor keys, insert mode and autowrap" -ForegroundColor Yellow
    Start-Case $route '\e=\e[?1h\e[4h\e[?7l'
    Check "${route}: keypad keypad_cursor insert wrap cursor" (Q $Flags) '1 1 1 0 1'
    Check "${route}: pane_private_modes" (Q '#{pane_private_modes}') '1,25'
    # tmux reads the pane's own modes in copy mode too (wp->base).
    P copy-mode -t s | Out-Null
    Start-Sleep -Milliseconds 300
    Check "${route}: in copy mode, keypad keypad_cursor insert wrap" (Q '#{pane_in_mode} #{keypad_flag} #{keypad_cursor_flag} #{insert_flag} #{wrap_flag}') '1 1 1 1 0'
    Stop-Case

    Write-Host "[3] And off again" -ForegroundColor Yellow
    Start-Case $route '\e=\e[?1h\e[4h\e[?7l\e>\e[?1l\e[4l\e[?7h'
    Check "${route}: keypad keypad_cursor insert wrap cursor" (Q $Flags) '0 0 0 1 1'
    Check "${route}: pane_private_modes" (Q '#{pane_private_modes}') '7,25'
    Stop-Case

    Write-Host "[4] Mouse and paste modes, in tmux's order" -ForegroundColor Yellow
    Start-Case $route '\e[?1000h\e[?1006h\e[?2004h'
    Check "${route}: pane_private_modes" (Q '#{pane_private_modes}') '7,25,1000,1006,2004'
    Stop-Case
    Start-Case $route '\e[?1h\e[?6h\e[?12h\e[?1002h\e[?1004h\e[?1005h\e[?2004h'
    Check "${route}: pane_private_modes" (Q '#{pane_private_modes}') '1,6,7,12,25,1002,1004,1005,2004'
    Stop-Case

    Write-Host "[5] One mouse tracking mode at a time, and X10 as 9" -ForegroundColor Yellow
    Start-Case $route '\e[?1000h\e[?1003h'
    Check "${route}: pane_private_modes" (Q '#{pane_private_modes}') '7,25,1003'
    Stop-Case
    Start-Case $route '\e[?9h'
    Check "${route}: pane_private_modes" (Q '#{pane_private_modes}') '7,9,25'
    Stop-Case

    Write-Host "[6] The blink counts only when mode 12 set it" -ForegroundColor Yellow
    Start-Case $route '\e[?12h\e[1 q'
    Check "${route}: after ESC[?12h ESC[1 q" (Q '#{pane_private_modes}') '7,12,25'
    Stop-Case
    Start-Case $route '\e[?12h\e[2 q'
    Check "${route}: after ESC[?12h ESC[2 q" (Q '#{pane_private_modes}') '7,25'
    Stop-Case
    Start-Case $route '\e[1 q'
    Check "${route}: after ESC[1 q alone" (Q '#{pane_private_modes}') '7,25'
    Stop-Case

    Write-Host "[7] Autowrap and the cursor off" -ForegroundColor Yellow
    Start-Case $route '\e[?7l\e[?25l'
    Check "${route}: pane_private_modes" (Q '#{pane_private_modes}') ''
    Check "${route}: wrap cursor" (Q '#{wrap_flag} #{cursor_flag}') '0 0'
    Stop-Case
}

Remove-Item -Recurse -Force $TempHome -EA SilentlyContinue
Write-Host "`n=== Results ===" -ForegroundColor Cyan
Write-Host "  Passed: $script:TestsPassed"
Write-Host "  Failed: $script:TestsFailed"
exit $script:TestsFailed
