# #1160 follow up: two choose-tree parity gaps.
#
# 1. tmux window_tree_init: `choose-tree` without -s or -w is WINDOW_TREE_PANE,
#    and window_tree_build_window adds every window row expanded unless the
#    type is SESSION or WINDOW. So plain choose-tree opens with the panes of
#    every window showing, while prefix w (choose-tree -Zw) opens collapsed.
# 2. tmux mode_tree_draw (3.6+, mode_tree_align on window and pane items):
#    the names of window and pane rows are right aligned to the widest name
#    of their depth among the visible lines, so " 0: pwsh" lines up with
#    "10: pwsh". Session names are not aligned.
#
# The chooser is drawn by the CLIENT, so the rows are read from a real
# attached client's console screen (tests/conread.cs) after real key records
# (tests/injector.cs). Own -L namespace and own PSMUX_DATA_DIR.

param([string]$Bin = "", [switch]$Shared)

$ErrorActionPreference = "Continue"
$script:pass = 0
$script:fail = 0
function Write-Test($msg) { Write-Host "  TEST: $msg" -ForegroundColor Yellow }
function Add-Result($name, $ok, $detail) {
    if ($ok) { Write-Host "  PASS: $name $detail" -ForegroundColor Green; $script:pass++ }
    else     { Write-Host "  FAIL: $name $detail" -ForegroundColor Red;   $script:fail++ }
}

if (-not $Bin) { $Bin = $env:PSMUX_TEST_BIN }
if (-not $Bin) { $c = Get-Command psmux -EA SilentlyContinue; if ($c) { $Bin = $c.Source } }
if (-not $Bin) { Write-Error "psmux binary not found"; exit 1 }

. "$PSScriptRoot\isolated_config.ps1" -Lines @(
    'bind-key T choose-tree',
    'bind-key S choose-tree -s'
)
if ($Shared) { $env:PSMUX_SERVER_MODE = "shared" } else { Remove-Item Env:PSMUX_SERVER_MODE -EA SilentlyContinue }

$env:PSMUX_SESSION = ""
$env:PSMUX_RUN_NOPAUSE = "1"
$NS = "t1160b_" + [guid]::NewGuid().ToString('N').Substring(0, 8)
$dataDir = Join-Path ([IO.Path]::GetTempPath()) ("psmux_1160b_" + [guid]::NewGuid().ToString('N').Substring(0, 10))
New-Item -ItemType Directory -Force $dataDir | Out-Null
$env:PSMUX_DATA_DIR = $dataDir
$S = "demo"

Write-Host "`n=== #1160b choose-tree expansion and index alignment ===" -ForegroundColor Cyan
Write-Host "  Binary:    $Bin"
& $Bin -V
Write-Host "  Namespace: $NS  shared mode: $([bool]$Shared)"

function P { & $Bin -L $NS @args 2>&1 }

$csc = "C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe"
if (-not (Test-Path $csc)) { $csc = Join-Path ([Runtime.InteropServices.RuntimeEnvironment]::GetRuntimeDirectory()) "csc.exe" }
$injectorExe = "$env:TEMP\psmux_injector.exe"
$conreadExe  = "$env:TEMP\psmux_conread.exe"
foreach ($pair in @(@("injector.cs", $injectorExe), @("conread.cs", $conreadExe))) {
    $src = Join-Path $PSScriptRoot $pair[0]
    if (-not (Test-Path $pair[1]) -or ((Get-Item $src).LastWriteTime -gt (Get-Item $pair[1]).LastWriteTime)) {
        & $csc /nologo /optimize /out:$($pair[1]) $src 2>&1 | Out-Null
    }
}
if (-not ((Test-Path $injectorExe) -and (Test-Path $conreadExe))) { Add-Result "tools compiled" $false ""; exit 1 }

# ---- the tree: windows 0, 1, 2 (two panes) and 10 ---------------------------
P new-session -d -s $S -x 150 -y 40 | Out-Null
for ($i = 0; $i -lt 40; $i++) { P has-session -t $S | Out-Null; if ($LASTEXITCODE -eq 0) { break }; Start-Sleep -Milliseconds 250 }
P new-window -t $S | Out-Null
P new-window -t $S | Out-Null
P split-window -t "${S}:2" | Out-Null
P new-window -t "${S}:10" | Out-Null
Start-Sleep -Seconds 3
P select-window -t "${S}:1" | Out-Null
Start-Sleep -Milliseconds 800
if ($Shared) {
    P new-session -d -s side | Out-Null
    Start-Sleep -Milliseconds 800
    $pidA = (P display-message -p -t "${S}:" '#{pid}' | Out-String).Trim()
    $pidB = (P display-message -p -t "side:" '#{pid}' | Out-String).Trim()
    Add-Result "shared mode: demo and side served by one process" (($pidA -ne '') -and ($pidA -eq $pidB)) "pid $pidA / $pidB"
}
$wins = @(P list-windows -t $S -F '#{window_index}:#{window_panes}')
Write-Host "  list-windows: $($wins -join ' ')"
Add-Result "setup: windows 0 1 2 10, window 2 has two panes" (($wins -join ' ') -eq '0:1 1:1 2:2 10:1') ""

function Drive([string]$Keys) {
    $proc = Start-Process -FilePath $Bin -ArgumentList @("-L", $NS, "attach", "-t", $S) -PassThru
    Start-Sleep -Seconds 4
    & $injectorExe $proc.Id $Keys 2>&1 | Out-Null
    Start-Sleep -Seconds 2
    $screen = (& $conreadExe $proc.Id 2>&1 | Out-String)
    try { Stop-Process -Id $proc.Id -Force -EA SilentlyContinue } catch {}
    Start-Sleep -Milliseconds 900
    return $screen
}
function Show-Rows($screen) {
    $screen -split "`r?`n" | Where-Object { $_ -match '\S' } | Select-Object -First 18 | ForEach-Object { Write-Host "    | $($_.TrimEnd())" }
}
# The chooser lines between the top and bottom border.
function Get-Rows($screen) {
    @($screen -split "`r?`n" | Where-Object { $_ -match '\s\d+: pwsh|\d+ windows' })
}
# Column of the ": " after window index $idx on a window row (marker + or -).
function Win-Colon($rows, [string]$idx) {
    foreach ($r in $rows) {
        $m = [regex]::Match($r, "[-+]\s+($idx): pwsh")
        if ($m.Success) { return $m.Groups[1].Index + $m.Groups[1].Length }
    }
    return -1
}
# The pane rows: lines with no +/- marker before "N: pwsh".
function Pane-Rows($rows) {
    @($rows | Where-Object { $_ -notmatch '[-+]\s+\d+: ' -and $_ -match '\s\d+: pwsh' })
}

# ---- A: prefix w, windows collapsed, indexes aligned -----------------------
Write-Test "prefix w (choose-tree -Zw): windows collapsed, window names right aligned"
$scr = Drive "^b{SLEEP:600}w{SLEEP:1500}"
Show-Rows $scr
$rows = Get-Rows $scr
$c0 = Win-Colon $rows '0'; $c1 = Win-Colon $rows '1'; $c2 = Win-Colon $rows '2'; $c10 = Win-Colon $rows '10'
Add-Result "window rows found" (($c0 -ge 0) -and ($c10 -ge 0)) "colon columns 0=$c0 1=$c1 2=$c2 10=$c10"
Add-Result "' 0:' and '10:' end in the same column (right aligned)" (($c0 -ge 0) -and ($c0 -eq $c10) -and ($c1 -eq $c10) -and ($c2 -eq $c10)) "0=$c0 10=$c10"
Add-Result "no pane rows (collapsed)" ((Pane-Rows $rows).Count -eq 0) "pane rows=$((Pane-Rows $rows).Count)"

# ---- B: plain choose-tree, windows expanded --------------------------------
Write-Test "choose-tree (no -s/-w): every window opens expanded"
$scr = Drive "^b{SLEEP:600}T{SLEEP:1500}"
Show-Rows $scr
$rows = Get-Rows $scr
$prows = Pane-Rows $rows
# demo's panes 1+1+2+1, plus side's one pane under -Shared.
$wantPanes = if ($Shared) { 6 } else { 5 }
Add-Result "$wantPanes pane rows visible" ($prows.Count -eq $wantPanes) "pane rows=$($prows.Count)"
$wrow = @($rows | Where-Object { $_ -match '[-+]\s+\d+: pwsh' })
Add-Result "every window row carries the expanded marker '-'" (($wrow.Count -ge 4) -and (@($wrow | Where-Object { $_ -match '\+\s+\d+: pwsh' }).Count -eq 0)) "window rows=$($wrow.Count)"
$c0 = Win-Colon $rows '0'; $c10 = Win-Colon $rows '10'
Add-Result "expanded: ' 0:' and '10:' aligned" (($c0 -ge 0) -and ($c0 -eq $c10)) "0=$c0 10=$c10"

# ---- C: choose-tree -s, sessions collapsed (unchanged, as tmux) ------------
Write-Test "choose-tree -s: session rows only"
$scr = Drive "^b{SLEEP:600}S{SLEEP:1500}"
Show-Rows $scr
Add-Result "-s shows no window rows" (-not ($scr -match '[-+]\s+\d+: pwsh')) ""

P kill-server | Out-Null
Remove-PsmuxIsolatedConfig
Remove-Item -Recurse -Force $dataDir -EA SilentlyContinue
Write-Host "`n  RESULT: $script:pass passed, $script:fail failed"
if ($script:fail -gt 0) { exit 1 } else { exit 0 }
