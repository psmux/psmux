#!/usr/bin/env pwsh
###############################################################################
# test_issue1189_mouse_status_top.ps1
#
# Issue #1189: with `set -g status-position top` and `mouse on`, a drag over
# one line selected the line BELOW it (ismail-momsoft). Sibling of #1012 (mouse
# forwarded to apps) and #669 (pane-border-status top).
#
# Ground truth is the client's own screen: every target row is found by
# reading the attached console (pr678_mouse_probe rows), never computed from
# status-position. Real MOUSE_EVENT records go into that console, so the
# client's own mouse path runs.
#
# For each status layout (bottom, top, top with status 2, bottom with status
# 2, top with status off) it checks:
#   A  drag over one visible line in normal mode (mouse-selection) yanks it
#   B  the same drag inside copy mode yanks it
#   C  click on the last row of the upper pane focuses the upper pane, click
#      on the first row of the lower pane focuses the lower pane
#   D  wheel up over the last row of the upper pane scrolls the upper pane
#   E  dragging the border between the panes moves it to the release row
#   F  a click on a window tab in the status line selects that window
#
# Run in both server modes:  -Modes default,shared  (default both).
# PSMUX_EXE or -Binary selects the binary; otherwise psmux on PATH.
###############################################################################
param(
    [string]$Binary = "",
    [string[]]$Modes = @("default", "shared"),
    [string[]]$Only = @()
)

$ErrorActionPreference = "Continue"
# pwsh -File hands "-Modes default,shared" over as one string.
$Modes = @($Modes | ForEach-Object { $_ -split "," } | Where-Object { $_ })
$Only = @($Only | ForEach-Object { $_ -split "," } | Where-Object { $_ })
$PSMUX = if ($Binary) { (Resolve-Path $Binary).Path } elseif ($env:PSMUX_EXE) { $env:PSMUX_EXE } else { (Get-Command psmux -EA Stop).Source }
$run = "i1189" + (Get-Random -Maximum 99999)
$ROOT = Join-Path $env:TEMP $run
New-Item -ItemType Directory -Force $ROOT | Out-Null
$env:PSMUX_DATA_DIR = Join-Path $ROOT "data"
New-Item -ItemType Directory -Force $env:PSMUX_DATA_DIR | Out-Null
$env:PSMUX_NO_WARM = "1"

$script:Pass = 0; $script:Fail = 0; $script:Skip = 0
$script:Opened = @()
function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:Pass++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:Fail++ }
function Write-Skip($m) { Write-Host "  [SKIP] $m" -ForegroundColor Yellow; $script:Skip++ }
function Write-Info($m) { Write-Host "  [info] $m" -ForegroundColor DarkGray }

Write-Host "binary: $PSMUX" -ForegroundColor Cyan
Write-Host ("version: " + (& $PSMUX -V)) -ForegroundColor Cyan

$csc = "C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe"
if (-not (Test-Path $csc)) { $csc = Join-Path ([Runtime.InteropServices.RuntimeEnvironment]::GetRuntimeDirectory()) "csc.exe" }
$probe = Join-Path $ROOT "probe.exe"
$wheel = Join-Path $ROOT "wheel.exe"
foreach ($pair in @(@($probe, "pr678_mouse_probe.cs"), @($wheel, "pr688_wheel_probe.cs"))) {
    & $csc /nologo /optimize /out:$($pair[0]) (Join-Path $PSScriptRoot $pair[1]) 2>&1 | Out-Null
    if (-not (Test-Path $pair[0])) { Write-Host "FATAL: could not compile $($pair[1])" -ForegroundColor Red; exit 1 }
}

$cases = @(
    @{ Pos = "bottom"; Lines = "on" },
    @{ Pos = "top";    Lines = "on" },
    @{ Pos = "top";    Lines = "2" },
    @{ Pos = "bottom"; Lines = "2" },
    @{ Pos = "top";    Lines = "off" },
    @{ Pos = "top";    Lines = "on"; Border = "top" }
)

function P { & $PSMUX -L $script:NS @args 2>&1 }

function Screen {
    # Returns hashtable row -> text of the attached client's visible window.
    $h = $script:H
    $out = & $probe $script:Cpid rows 0 ($h - 1) 2>&1
    $rows = @{}
    foreach ($l in $out) {
        if ($l -match '^ROW (\d+) TEXT (.*)$') { $rows[[int]$Matches[1]] = $Matches[2] }
    }
    return $rows
}
function Find-Row([string]$needle) {
    $s = Screen
    foreach ($k in ($s.Keys | Sort-Object)) { if ($s[$k].Contains($needle)) { return $k } }
    return -1
}
function Wait-Row([string]$needle, [int]$secs = 10) {
    for ($i = 0; $i -lt ($secs * 4); $i++) {
        $r = Find-Row $needle
        if ($r -ge 0) { return $r }
        Start-Sleep -Milliseconds 250
    }
    return -1
}
function Clear-Buffers {
    for ($i = 0; $i -lt 6; $i++) { $null = P delete-buffer }
}
function Get-Buf { ((P show-buffer) | Out-String).TrimEnd() }
function Cancel-Mode([string]$t) {
    $m = ((P display-message -t $t -p '#{pane_in_mode}') | Out-String).Trim()
    if ($m -ne "0") { $null = P send-keys -t $t -X cancel; Start-Sleep -Milliseconds 300 }
}
function Drag([int]$x1, [int]$y1, [int]$x2, [int]$y2) {
    $null = & $probe $script:Cpid press $x1 $y1
    Start-Sleep -Milliseconds 150
    $steps = 3
    for ($i = 1; $i -le $steps; $i++) {
        $x = [int]($x1 + ($x2 - $x1) * $i / $steps); $y = [int]($y1 + ($y2 - $y1) * $i / $steps)
        $null = & $probe $script:Cpid move $x $y
        Start-Sleep -Milliseconds 150
    }
    $null = & $probe $script:Cpid up $x2 $y2
    Start-Sleep -Milliseconds 900
}
function Click([int]$x, [int]$y) {
    $null = & $probe $script:Cpid press $x $y
    Start-Sleep -Milliseconds 100
    $null = & $probe $script:Cpid up $x $y
    Start-Sleep -Milliseconds 700
}
# A format query that retries when a busy host makes one CLI call come back empty.
function Q([string]$t, [string]$fmt) {
    for ($i = 0; $i -lt 4; $i++) {
        $v = ((P display-message -t $t -p $fmt) | Out-String).Trim()
        if ($v -ne "") { return $v }
        Start-Sleep -Milliseconds 250
    }
    return ""
}
function Active-Pane { ((P display-message -t $script:S -p '#{pane_index}') | Out-String).Trim() }
function Want([string]$c) { return ($script:OnlyCases.Count -eq 0 -or $script:OnlyCases -contains $c) }
$script:OnlyCases = $Only
$savedClip = Get-Clipboard -Raw

foreach ($mode in $Modes) {
    Write-Host "`n################ server mode: $mode ################" -ForegroundColor Cyan
    if ($mode -eq "shared") { $env:PSMUX_SERVER_MODE = "shared" } else { Remove-Item Env:PSMUX_SERVER_MODE -EA SilentlyContinue }
    $script:NS = "$run$mode"
    $script:S = "s1189"
    $conf = Join-Path $ROOT "$mode.conf"
    @("set -g mouse on", "set -g history-limit 5000") | Set-Content -Path $conf -Encoding ASCII

    $client = Start-Process -FilePath $PSMUX -ArgumentList '-L', $script:NS, '-f', $conf, 'new-session', '-s', $script:S, '-n', 'walpha' -PassThru
    $script:Opened += $client.Id
    $script:Cpid = $client.Id
    $up = $false
    for ($i = 0; $i -lt 80; $i++) {
        if (((P has-session -t $script:S) | Out-String) -notmatch "no server|can't find|error" -and $LASTEXITCODE -eq 0) { $up = $true; break }
        Start-Sleep -Milliseconds 250
    }
    if (-not $up) { Write-Fail "[$mode] session did not start"; continue }
    Start-Sleep -Seconds 3
    $size = (& $probe $script:Cpid size) | Out-String
    Write-Info "[$mode] client pid $($script:Cpid) console $($size.Trim())"
    if ($size -match 'h=(\d+)') { $script:H = [int]$Matches[1] } else { $script:H = 30 }
    if ($size -match 'top=(\d+)' -and [int]$Matches[1] -ne 0) { Write-Info "console window top is not 0, injected rows may be off" }

    # A second window for the status tab click, and two panes in window 0.
    $null = P new-window -d -t "$($script:S):1" -n wbeta
    $null = P split-window -v -t "$($script:S):0"
    $null = P select-pane -t "$($script:S):0.0"
    Start-Sleep -Seconds 2

    foreach ($case in $cases) {
        $tag = "[$mode] status $($case.Lines) $($case.Pos)"
        Write-Host "`n--- $tag ---" -ForegroundColor Yellow
        $null = P set -g status $case.Lines
        $null = P set -g status-position $case.Pos
        $bs = if ($case.Border) { $case.Border } else { "off" }
        $null = P set -g pane-border-status $bs
        if ($case.Border) { $tag += " pane-border-status $($case.Border)" }
        $null = P select-window -t "$($script:S):0"
        $null = P select-pane -t "$($script:S):0.0"
        Cancel-Mode "$($script:S):0.0"; Cancel-Mode "$($script:S):0.1"
        # Even split so the border is in a known region.
        $null = P select-layout -t "$($script:S):0" even-vertical
        # send-keys splits on ';', so the clear goes on its own line.
        $null = P send-keys -t "$($script:S):0.0" "clear" Enter
        Start-Sleep -Milliseconds 600
        $null = P send-keys -t "$($script:S):0.0" "1..3|%{'M1189-L'+`$_+'-ABCDEFGHIJKLMNOP'}" Enter
        Start-Sleep -Milliseconds 1500
        Write-Info ("panes: " + ((P list-panes -t "$($script:S):0" -F '#{pane_index} top=#{pane_top} h=#{pane_height}') -join '; '))

        $r2 = Wait-Row "M1189-L2-"
        if ($r2 -lt 0) {
            Write-Fail "$tag : marker line L2 not visible on the client screen"
            $sc = Screen; foreach ($k in ($sc.Keys | Sort-Object)) { Write-Info ("row $k : " + $sc[$k]) }
            continue
        }
        $col = (Screen)[$r2].IndexOf("M1189-L2-")
        Write-Info "L2 visible on screen row $r2 col $col"

        # A: normal mode drag (mouse-selection) over L2, columns col..col+12.
        # mouse-selection copies to the system clipboard on release (no paste
        # buffer), so the clipboard is the yank; it is saved and restored
        # around the whole suite.
        if (Want "A") {
            Set-Clipboard -Value "i1189-sentinel"
            Drag $col $r2 ($col + 12) $r2
            $clip = ((Get-Clipboard) -join "\n")
            Cancel-Mode "$($script:S):0.0"
            if ($clip -ceq "M1189-L2-ABCD") { Write-Pass "$tag A: normal mode drag on screen row $r2 copied '$clip'" }
            else { Write-Fail "$tag A: normal mode drag on screen row $r2 copied '$clip', expected 'M1189-L2-ABCD' (#1189)" }
        }

        # G: double click on a word of L2 copies that word (word bounds are
        # looked up in the drawn pane rect, below a top status line).
        if (Want "G") {
            # Four probe launches must fit the 400 ms double click window; on
            # a busy machine one launch can be slow, so one retry.
            for ($try = 0; $try -lt 2; $try++) {
                Set-Clipboard -Value "i1189-sentinel"
                $null = & $probe $script:Cpid press ($col + 6) $r2
                $null = & $probe $script:Cpid up ($col + 6) $r2
                $null = & $probe $script:Cpid press ($col + 6) $r2
                $null = & $probe $script:Cpid up ($col + 6) $r2; Start-Sleep -Milliseconds 900
                $clip = ((Get-Clipboard) -join "\n")
                if ($clip -ne "i1189-sentinel") { break }
                Start-Sleep -Milliseconds 600
            }
            Cancel-Mode "$($script:S):0.0"
            # Column col+6 is the word "L2" of "M1189-L2-ABCD...".
            if ($clip -ceq 'L2') { Write-Pass "$tag G: double click on screen row $r2 copied '$clip'" }
            else { Write-Fail "$tag G: double click on screen row $r2 copied '$clip', expected 'L2' (#1189)" }
            Start-Sleep -Milliseconds 500
        }

        # H: the reporter's other setup: mouse-selection off with
        # mouse-drag-enter-copy-mode on. A drag enters copy mode; in tmux the
        # release (MouseDragEnd1Pane copy-pipe-and-cancel) copies L2 and leaves
        # copy mode.
        if (Want "H") {
            Clear-Buffers
            $null = P set -g mouse-selection off
            $null = P set -g mouse-drag-enter-copy-mode on
            Start-Sleep -Milliseconds 400
            Drag $col $r2 ($col + 12) $r2
            $buf = Get-Buf
            $im = Q "$($script:S):0.0" '#{pane_in_mode}'
            Cancel-Mode "$($script:S):0.0"
            $null = P set -g mouse-selection on
            $null = P set -g mouse-drag-enter-copy-mode off
            if ($buf.StartsWith("M1189-L2-AB") -and $buf -notmatch "`n") { Write-Pass "$tag H: drag-enter-copy-mode drag on screen row $r2 yanked '$buf'" }
            else { Write-Fail "$tag H: drag-enter-copy-mode drag on screen row $r2 yanked '$($buf -replace "`r?`n",'\n')', expected L2 only (#1189)" }
            if ($im -eq "0") { Write-Pass "$tag H: release left copy mode" }
            else { Write-Fail "$tag H: release left the pane in copy mode (pane_in_mode=$im) (#1189)" }
        }

        # B: copy mode drag. The yank stops before the release cell in emacs
        # mode, so only the row is checked: it must be L2 and only L2.
        if (Want "B") {
            Clear-Buffers
            $null = P copy-mode -t "$($script:S):0.0"
            Start-Sleep -Milliseconds 500
            Drag $col $r2 ($col + 12) $r2
            $buf = Get-Buf
            Cancel-Mode "$($script:S):0.0"
            if ($buf.StartsWith("M1189-L2-AB") -and $buf -notmatch "`n") { Write-Pass "$tag B: copy mode drag on screen row $r2 yanked '$buf'" }
            else { Write-Fail "$tag B: copy mode drag on screen row $r2 yanked '$($buf -replace "`r?`n",'\n')', expected L2 only (#1189)" }
        }

        # With pane-border-status top the border rows carry titles; the
        # selection cases above are what that layout adds (#669 covers the rest).
        if ($case.Border) { continue }

        # Locate the border on screen: the row of horizontal line characters
        # between the panes (the first row whose text, from col 0, is all box
        # drawing), searching between the L2 row and the bottom.
        $sc = Screen
        $border = -1
        foreach ($k in ($sc.Keys | Sort-Object)) {
            if ($k -le $r2) { continue }
            $t = $sc[$k].Substring(0, [Math]::Min(20, $sc[$k].Length))
            # The probe's stdout may turn box drawing into '?', so accept any
            # run of one repeated non alphanumeric, non space character.
            if ($t.Length -eq 20 -and $t -match '^([^\sA-Za-z0-9])\1{19}$') { $border = $k; break }
        }
        if ($border -lt 0) { Write-Fail "$tag : border row not found"; continue }
        Write-Info "border on screen row $border"

        # C: click focus. Lower pane first row = border+1, upper pane last row = border-1.
        if (Want "C") {
            Click 5 ($border + 1)
            $a = Active-Pane
            if ($a -eq "1") { Write-Pass "$tag C: click on screen row $($border+1) (first row of lower pane) focused pane 1" }
            else { Write-Fail "$tag C: click on screen row $($border+1) (first row of lower pane) left pane $a active (#1189)" }
            Click 5 ($border - 1)
            $a = Active-Pane
            if ($a -eq "0") { Write-Pass "$tag C: click on screen row $($border-1) (last row of upper pane) focused pane 0" }
            else { Write-Fail "$tag C: click on screen row $($border-1) (last row of upper pane) left pane $a active (#1189)" }
        }

        # D: wheel up over the last row of the upper pane, with the lower pane active.
        if (Want "D") {
            $null = P select-pane -t "$($script:S):0.1"
            Start-Sleep -Milliseconds 300
            $null = & $wheel $script:Cpid up 5 ($border - 1) 3
            Start-Sleep -Milliseconds 900
            $m0 = ((P display-message -t "$($script:S):0.0" -p '#{pane_in_mode}') | Out-String).Trim()
            $m1 = ((P display-message -t "$($script:S):0.1" -p '#{pane_in_mode}') | Out-String).Trim()
            if ($m0 -eq "1" -and $m1 -eq "0") { Write-Pass "$tag D: wheel on screen row $($border-1) scrolled the upper pane" }
            else { Write-Fail "$tag D: wheel on screen row $($border-1): upper in_mode=$m0 lower in_mode=$m1, expected 1/0 (#1189)" }
            Cancel-Mode "$($script:S):0.0"; Cancel-Mode "$($script:S):0.1"
            $null = P select-pane -t "$($script:S):0.0"
        }

        # E: drag the border up two rows; the upper pane's height must shrink by two.
        if (Want "E") {
            $h0 = [int](((P display-message -t "$($script:S):0.0" -p '#{pane_height}') | Out-String).Trim())
            Drag 5 $border 5 ($border - 2)
            $h1 = [int](((P display-message -t "$($script:S):0.0" -p '#{pane_height}') | Out-String).Trim())
            if ($h1 -eq ($h0 - 2)) { Write-Pass "$tag E: border drag from row $border to $($border-2) resized upper pane $h0 -> $h1" }
            else { Write-Fail "$tag E: border drag from row $border to $($border-2) resized upper pane $h0 -> $h1, expected $($h0-2) (#1189)" }
            $null = P select-layout -t "$($script:S):0" even-vertical
            Start-Sleep -Milliseconds 400
        }

        # F: click the "wbeta" tab in the status line
        if ((Want "F") -and $case.Lines -ne "off") {
            $sr = Find-Row "1:wbeta"
            if ($sr -lt 0) { Write-Fail "$tag F: status tab '1:wbeta' not on screen" }
            else {
                $tc = (Screen)[$sr].IndexOf("1:wbeta") + 3
                Click $tc $sr
                $w = ((P display-message -t $script:S -p '#{window_index}') | Out-String).Trim()
                if ($w -eq "1") { Write-Pass "$tag F: click on status tab at screen row $sr col $tc selected window 1" }
                else { Write-Fail "$tag F: click on status tab at screen row $sr col $tc left window $w active (#1189)" }
                $null = P select-window -t "$($script:S):0"
                Start-Sleep -Milliseconds 400
            }
        }
    }

    & $PSMUX -L $script:NS kill-server 2>&1 | Out-Null
    Start-Sleep -Milliseconds 800
    if (Get-Process -Id $client.Id -EA SilentlyContinue) { Stop-Process -Id $client.Id -Force -EA SilentlyContinue }
}
Remove-Item Env:PSMUX_SERVER_MODE -EA SilentlyContinue
if ($null -ne $savedClip) { Set-Clipboard -Value $savedClip }

foreach ($id in $script:Opened) { if (Get-Process -Id $id -EA SilentlyContinue) { Stop-Process -Id $id -Force -EA SilentlyContinue } }
Write-Host "`n=== Issue #1189 summary ===" -ForegroundColor Cyan
Write-Host "  Passed:  $script:Pass" -ForegroundColor Green
Write-Host "  Failed:  $script:Fail" -ForegroundColor $(if ($script:Fail -gt 0) { "Red" } else { "Green" })
Write-Host "  Skipped: $script:Skip" -ForegroundColor Yellow
if ($script:Fail -gt 0) { exit 1 } else { exit 0 }
