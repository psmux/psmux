# Issue #1240: a pane that gets shorter moves the rows that no longer fit to
# its history instead of losing them.
#
# The rows leave from the top of the screen into the history, as in tmux. The
# inbox conhost repaints the pane after a resize, so the suite also checks that
# no row is there twice.
#   1. the inbox conhost.
#   2. OpenConsole, when PSMUX_TEST_CONPTY_DIR or PSMUX_CONPTY_DIR_FOR_TEST
#      names a folder holding conpty.dll, skipped otherwise.
#
# Private USERPROFILE, PSMUX_DATA_DIR and config, a -L namespace per route;
# cleanup is `-L <ns> kill-server`. PSMUX_TEST_BIN or PSMUX_EXE picks the
# binary (defaults to target\release\psmux.exe).

$ErrorActionPreference = "Continue"
$PSMUX = if ($env:PSMUX_TEST_BIN) { $env:PSMUX_TEST_BIN } else { $env:PSMUX_EXE }
$ConptyDir = if ($env:PSMUX_TEST_CONPTY_DIR) { $env:PSMUX_TEST_CONPTY_DIR } elseif ($env:PSMUX_CONPTY_DIR_FOR_TEST) { $env:PSMUX_CONPTY_DIR_FOR_TEST } else { '' }
foreach ($name in @(Get-ChildItem Env: | Where-Object { $_.Name -like 'PSMUX_*' -and $_.Name -ne 'PSMUX_SERVER_MODE' -or $_.Name -like 'TMUX*' } | ForEach-Object Name)) {
    Remove-Item "Env:$name"
}
# The panes run pwsh commands; SHELL would make psmux start them in bash.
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

$TempHome = Join-Path ([System.IO.Path]::GetTempPath()) ("psmux_shr_" + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force $TempHome | Out-Null
$env:USERPROFILE = $TempHome
$env:PSMUX_DATA_DIR = $TempHome
$env:PSMUX_NO_WARM = "1"
$env:PSMUX_CONFIG_FILE = Join-Path $TempHome "psmux.conf"
Set-Content -Path $env:PSMUX_CONFIG_FILE -Value ""

$App = Join-Path $TempHome 'shr_app.ps1'
Set-Content -Path $App -Encoding utf8 -Value @'
param([string]$Mode)
$e = [char]27
$o = [Console]::OpenStandardOutput()
function W([string]$s) { $b = [Text.Encoding]::UTF8.GetBytes($s); $o.Write($b, 0, $b.Length); $o.Flush() }
W ((1..500 | ForEach-Object { "N$_" }) -join "`r`n")
switch ($Mode) {
    'middle' { W "$e[15;1H" }
    'alt' { W "$e[?1049h$e[HALT" }
}
while ($true) {
    $k = [Console]::ReadKey($true)
    if ($k.KeyChar -eq '!') { W "$e[?1049l" }
}
'@

function P { & $PSMUX -L $script:NS @args }

function Lines($t) { @(P capture-pane -p -S - -t $t | Where-Object { $_ -match '^N\d+$' }) }
function WaitFor($t, $pattern) {
    for ($i = 0; $i -lt 100; $i++) {
        if ((P capture-pane -p -t $t) -match $pattern) { return }
        Start-Sleep -Milliseconds 100
    }
    Write-Fail "${t}: '$pattern' never showed"
}
function NewWindow($mode) {
    P new-window -t s: -n $mode -- pwsh -NoProfile -File $App $mode | Out-Null
    WaitFor "s:$mode" $(if ($mode -eq 'alt') { '^ALT' } else { '^N500$' })
    Start-Sleep -Milliseconds 300
    "s:$mode"
}
function CheckLines($name, $t) {
    Start-Sleep -Milliseconds 800
    $got = Lines $t
    $want = @(1..500 | ForEach-Object { "N$_" })
    $missing = @($want | Where-Object { $_ -notin $got })
    Check "$name, rows missing" ($missing -join ' ') ''
    Check "$name, rows in order and once" (($got -join ' ') -ceq ($want -join ' ')) 'True'
}
function HistorySize($t) { [int](P display-message -p -t $t '#{history_size}') }

function Run-Route($route) {
    Write-Host "`n--- $route ---" -ForegroundColor Cyan

    $t = NewWindow 'split'
    CheckLines "${route}: before the split" $t
    $before = HistorySize $t
    P split-window -d -v -t $t -- pwsh -NoProfile -Command 'Start-Sleep 600' | Out-Null
    CheckLines "${route}: after the split" "$t.0"
    $rows = [int](P display-message -p -t "$t.0" '#{pane_height}')
    Check "${route}: history_size grew by the rows that left" ((HistorySize "$t.0") - $before) (30 - $rows)
    P kill-pane -t "$t.1" | Out-Null
    CheckLines "${route}: after the split closed" $t

    $t = NewWindow 'resize'
    foreach ($y in 20, 30, 12, 25) {
        P resize-window -t $t -y $y | Out-Null
        CheckLines "${route}: resized to $y rows" $t
    }

    # The cursor on row 15 of 30, with text under it.
    $t = NewWindow 'middle'
    P resize-window -t $t -y 20 | Out-Null
    CheckLines "${route}: cursor in the middle" $t

    $t = NewWindow 'alt'
    P resize-window -t $t -y 20 | Out-Null
    Start-Sleep -Milliseconds 800
    P send-keys -t $t '!' | Out-Null
    CheckLines "${route}: shrunk under the alternate screen" $t
}

$routes = @('inbox')
if ($ConptyDir -and (Test-Path (Join-Path $ConptyDir 'conpty.dll'))) { $routes += 'OpenConsole' } else { Write-Info "OpenConsole route skipped (set PSMUX_TEST_CONPTY_DIR)" }
foreach ($route in $routes) {
    $script:NS = "shr_$($route.ToLower())_$PID"
    if ($route -eq 'OpenConsole') { $env:PSMUX_CONPTY_DIR = $ConptyDir } else { Remove-Item Env:PSMUX_CONPTY_DIR -EA SilentlyContinue }
    P new-session -d -s s -x 120 -y 30 | Out-Null
    P set-option -g status off | Out-Null
    Start-Sleep -Milliseconds 2500
    try { Run-Route $route } finally {
        P kill-server | Out-Null
        Start-Sleep -Milliseconds 800
    }
}
Remove-Item Env:PSMUX_CONPTY_DIR -EA SilentlyContinue
Remove-Item -Recurse -Force $TempHome -EA SilentlyContinue

Write-Host "`nResults: $($script:TestsPassed) passed, $($script:TestsFailed) failed"
exit $script:TestsFailed
