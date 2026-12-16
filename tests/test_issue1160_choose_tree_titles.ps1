# Issue #1160: choose-tree rows must use tmux's default tree format, and
# choose-tree -F must set the row text.
#
# tmux window-tree.c WINDOW_TREE_DEFAULT_FORMAT (3.4) draws, after the
# "<name>: " lead mode-tree puts on every row:
#   session row: #{session_windows} windows[ (group ...)][ (attached)]
#   window row:  #{window_name}#{window_flags}
#                plus `: "#{pane_title}"` when the window has ONE pane and the
#                title is set and is not #{host_short}
#   pane row:    #{pane_current_command}#{pane_flags}
#                plus `: "#{pane_title}"` when the title is set and is not
#                #{host_short}
# and `choose-tree -F fmt` replaces that format for every row.
#
# psmux drew a fixed "0: pwsh (1 panes)" for every window, so windows running
# the same program looked identical, and ignored -F.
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
    'bind-key F choose-tree -w -F "ROW<#{pane_title}>"',
    'bind-key T choose-tree'
)
# -Shared: the same checks against the #798 shared server (server/shared).
if ($Shared) { $env:PSMUX_SERVER_MODE = "shared" } else { Remove-Item Env:PSMUX_SERVER_MODE -EA SilentlyContinue }

$env:PSMUX_SESSION = ""
$env:PSMUX_RUN_NOPAUSE = "1"
$NS = "t1160_" + [guid]::NewGuid().ToString('N').Substring(0, 8)
$dataDir = Join-Path ([IO.Path]::GetTempPath()) ("psmux_1160_" + [guid]::NewGuid().ToString('N').Substring(0, 10))
New-Item -ItemType Directory -Force $dataDir | Out-Null
$env:PSMUX_DATA_DIR = $dataDir
$S = "demo"

Write-Host "`n=== #1160 choose-tree row text ===" -ForegroundColor Cyan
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
# The screen is read as UTF-8 on both sides, so the right border is U+2502 on
# every machine. Without -u conread writes in the ANSI code page, and 932 has two
# bytes for the border (0x84 0xA0): in a console set to UTF-8 they came back as
# two characters, and no row matched.
[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)

# ---- the tree ------------------------------------------------------------
# window 0: one pane, title "first task"
# window 1: one pane, title "second task"
# window 2: two panes, titles "pane a" / "pane b"   (no title on the window row)
# window 3: one pane, title = host_short           (tmux hides it)
P new-session -d -s $S -x 150 -y 40 | Out-Null
for ($i = 0; $i -lt 40; $i++) { P has-session -t $S | Out-Null; if ($LASTEXITCODE -eq 0) { break }; Start-Sleep -Milliseconds 250 }
P new-window -t $S | Out-Null
P new-window -t $S | Out-Null
P split-window -t "${S}:2" | Out-Null
P new-window -t $S | Out-Null
Start-Sleep -Seconds 3
$host_short = (P display-message -p -t "${S}:0" '#{host_short}' | Out-String).Trim()
P select-pane -t "${S}:0.0" -T "first task" | Out-Null
P select-pane -t "${S}:1.0" -T "second task" | Out-Null
P select-pane -t "${S}:2.0" -T "pane a" | Out-Null
P select-pane -t "${S}:2.1" -T "pane b" | Out-Null
P select-pane -t "${S}:3.0" -T $host_short | Out-Null
P select-window -t "${S}:0" | Out-Null
P select-window -t "${S}:1" | Out-Null
Start-Sleep -Milliseconds 800

if ($Shared) {
    # A second session: under the shared server both answer from ONE process.
    P new-session -d -s side | Out-Null
    Start-Sleep -Milliseconds 800
    $pidA = (P display-message -p -t "${S}:" '#{pid}' | Out-String).Trim()
    $pidB = (P display-message -p -t "side:" '#{pid}' | Out-String).Trim()
    Add-Result "shared mode: demo and side served by one process" (($pidA -ne '') -and ($pidA -eq $pidB)) "pid $pidA / $pidB"
}
Write-Host "  host_short: [$host_short]"
$wins = @(P list-windows -t $S -F '#{window_index}|#{window_name}#{window_flags}|#{window_panes}|#{pane_title}')
$wins | ForEach-Object { Write-Host "  list-windows: $_" }
$panes = @(P list-panes -t "${S}:2" -F '#{pane_index}|#{pane_current_command}#{?pane_active,*,}|#{pane_title}')
$panes | ForEach-Object { Write-Host "  list-panes :2: $_" }

$w = @{}
foreach ($l in $wins) { $f = "$l" -split '\|', 4; if ($f.Count -eq 4) { $w[$f[0]] = $f } }
$p = @{}
foreach ($l in $panes) { $f = "$l" -split '\|', 3; if ($f.Count -eq 3) { $p[$f[0]] = $f } }
Add-Result "setup: four windows, titles set" (($w.Count -eq 4) -and ($w['0'][3] -eq 'first task') -and ($w['1'][3] -eq 'second task')) ""

# Expected rows under tmux's default format.
$exp0 = "0: $($w['0'][1]): `"first task`""
$exp1 = "1: $($w['1'][1]): `"second task`""
$exp2 = "2: $($w['2'][1])"
$exp3 = "3: $($w['3'][1])"
$expP0 = "0: $($p['0'][1]): `"pane a`""
$expP1 = "1: $($p['1'][1]): `"pane b`""
$expS  = "${S}: 4 windows (attached)"

function Drive([string]$Keys) {
    $proc = Start-Process -FilePath $Bin -ArgumentList @("-L", $NS, "attach", "-t", $S) -PassThru
    Start-Sleep -Seconds 4
    & $injectorExe $proc.Id $Keys 2>&1 | Out-Null
    Start-Sleep -Seconds 2
    $screen = (& $conreadExe $proc.Id -u 2>&1 | Out-String)
    try { Stop-Process -Id $proc.Id -Force -EA SilentlyContinue } catch {}
    Start-Sleep -Milliseconds 900
    return $screen
}
function Show-Rows($screen) {
    $screen -split "`r?`n" | Where-Object { $_ -match '\S' } | Select-Object -First 14 | ForEach-Object { Write-Host "    | $($_.TrimEnd())" }
}
# Does the screen hold a line whose row text ENDS with $text (the row may
# have tree glyphs and a (key) lead before it)?
function Has-Row($screen, $text) {
    foreach ($line in ($screen -split "`r?`n")) {
        # Drop the chooser's right border and the padding.
        $t = ($line.TrimEnd() -replace '\u2502$', '').TrimEnd()
        if ($t.EndsWith($text)) { return $true }
    }
    return $false
}

# ---- A: prefix w, default format ------------------------------------------
Write-Test "prefix w: window rows carry the single pane title"
$scr = Drive "^b{SLEEP:600}w{SLEEP:1500}"
Show-Rows $scr
Add-Result "session row  [$expS]" (Has-Row $scr $expS) ""
Add-Result "window 0 row [$exp0]" (Has-Row $scr $exp0) ""
Add-Result "window 1 row [$exp1]" (Has-Row $scr $exp1) ""
Add-Result "window 2 row (two panes, no title) [$exp2]" (Has-Row $scr $exp2) ""
Add-Result "window 3 row (title = host_short, hidden) [$exp3]" (Has-Row $scr $exp3) ""
Add-Result "no '(N panes)' text left" (-not ($scr -match '\(\d+ panes\)')) ""

# ---- B: choose-tree -F --------------------------------------------------
Write-Test "choose-tree -w -F 'ROW<#{pane_title}>' sets the row text"
$scr = Drive "^b{SLEEP:600}F{SLEEP:1500}"
Show-Rows $scr
Add-Result "-F window 0 row [0: ROW<first task>]" (Has-Row $scr "0: ROW<first task>") ""
Add-Result "-F window 1 row [1: ROW<second task>]" (Has-Row $scr "1: ROW<second task>") ""
# A window row is expanded with its ACTIVE pane, which split-window made 2.1.
Add-Result "-F window 2 row [2: ROW<$($w['2'][3])>]" (Has-Row $scr "2: ROW<$($w['2'][3])>") ""
Add-Result "-F session row [${S}: ROW<second task>]" (Has-Row $scr "${S}: ROW<second task>") ""

# ---- C: plain choose-tree, pane rows ------------------------------------
Write-Test "choose-tree (no -w, so every window opens expanded): pane rows carry command, flags and title"
$scr = Drive "^b{SLEEP:600}T{SLEEP:1500}"
Show-Rows $scr
Add-Result "pane 2.0 row [$expP0]" (Has-Row $scr $expP0) ""
Add-Result "pane 2.1 row [$expP1]" (Has-Row $scr $expP1) ""

P kill-server | Out-Null
Remove-PsmuxIsolatedConfig
Remove-Item -Recurse -Force $dataDir -EA SilentlyContinue
Write-Host "`n  RESULT: $script:pass passed, $script:fail failed"
if ($script:fail -gt 0) { exit 1 } else { exit 0 }
