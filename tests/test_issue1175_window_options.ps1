#!/usr/bin/env pwsh
# test_issue1175_window_options.ps1
#
# #1175 follow up: tmux keeps window-style, window-active-style,
# pane-border-style, pane-active-border-style, pane-border-format,
# pane-border-lines and pane-border-status per WINDOW too
# (OPTIONS_TABLE_WINDOW|OPTIONS_TABLE_PANE, options-table.c). `set -w -t @N`
# stores a value on that window only, `show -w` lists it, `show -wA` marks an
# inherited value with '*', `set -wu` removes it, and a window is drawn with
# pane > window > global. psmux wrote every one of these to the global store,
# so `set -w -t @2 pane-border-status top` changed every window. Claude Code's
# teammate backend runs exactly that (`set-option -w -t @1 pane-border-status top`).
#
# Expectations measured on tmux 3.4 (WSL). Own -L namespace only.

$ErrorActionPreference = 'Continue'
. "$PSScriptRoot\isolated_config.ps1"
$PSMUX = (Get-Command psmux -EA Stop).Source
$NS = "t1175wo$(Get-Random -Maximum 99999)"
$S = "wo"
$script:TestsPassed = 0
$script:TestsFailed = 0
function Write-Pass($m) { Write-Host "  [PASS] $m" -ForegroundColor Green; $script:TestsPassed++ }
function Write-Fail($m) { Write-Host "  [FAIL] $m" -ForegroundColor Red; $script:TestsFailed++ }
function P { & $PSMUX -L $NS @args 2>&1 | Out-String }
function Check($name, $actual, $expected) {
    $a = "$actual".TrimEnd("`r", "`n")
    if ($a -ceq $expected) { Write-Pass "$name -> '$a'" } else { Write-Fail "$name -> got '$a' want '$expected'" }
}

Write-Host "psmux: $PSMUX ($(& $PSMUX -V | Select-Object -Last 1)) namespace $NS"
& $PSMUX -L $NS kill-server 2>&1 | Out-Null
& $PSMUX -L $NS new-session -d -s $S -x 120 -y 30
Start-Sleep -Milliseconds 800
& $PSMUX -L $NS new-window -t $S
Start-Sleep -Milliseconds 600
$wins = (P list-windows -t $S -F '#{window_id}') -split "`r?`n" | Where-Object { $_ }
$W1 = $wins[0]; $W2 = $wins[1]
Write-Host "windows: $W1 $W2"

Write-Host "`n=== A. CLI: set -w stores on that window only ===" -ForegroundColor Cyan
$cases = [ordered]@{
    'window-style' = 'bg=colour52'
    'window-active-style' = 'bg=colour55'
    'pane-border-style' = 'fg=colour201'
    'pane-active-border-style' = 'fg=colour202'
    'pane-border-format' = 'WINLABEL-TWO'
    'pane-border-lines' = 'double'
    'pane-border-status' = 'top'
}
$globals = @{}
foreach ($n in $cases.Keys) { $globals[$n] = (P show -gwv $n).TrimEnd("`r", "`n") }
foreach ($n in $cases.Keys) {
    $v = $cases[$n]
    $out = P set -w -t $W2 $n $v
    if ($LASTEXITCODE -eq 0 -and -not $out.Trim()) { Write-Pass "set -w -t $W2 $n $v" } else { Write-Fail "set -w $n rc=$LASTEXITCODE '$($out.Trim())'" }
    Check "show -wv -t $W2 $n" (P show -wv -t $W2 $n) $v
    # tmux 3.4: a named query prints the window's own value only; -A adds
    # the inherited one with a '*' marker.
    Check "other window $W1 does not own $n" (P show -wv -t $W1 $n) ''
    Check "other window $W1 inherits $n with -vA" (P show -wvA -t $W1 $n) $globals[$n]
    Check "named show -wA marks the inherited $n" (P show -wA -t $W1 $n) "$n* $($globals[$n])"
    Check "named show -wA leaves $W2's own $n unmarked" (P show -wA -t $W2 $n) "$n $v"
    Check "global $n unchanged" (P show -gwv $n) $globals[$n]
}
$listing = P show -w -t $W2
foreach ($n in $cases.Keys) {
    if ($listing -match "(?m)^$([regex]::Escape($n)) ") { Write-Pass "show -w lists $n" } else { Write-Fail "show -w lacks $n" }
}
$l1 = P show -w -t $W1
if ($l1 -notmatch '(?m)^(window-style|pane-border-status) ') { Write-Pass "show -w on the other window lists none of them" } else { Write-Fail "other window lists them: $l1" }
$la = P show -wA -t $W1
if ($la -match "(?m)^pane-border-lines\* $([regex]::Escape($globals['pane-border-lines']))\r?$") { Write-Pass "show -wA marks the inherited pane-border-lines with *" } else { Write-Fail "show -wA lacks 'pane-border-lines* ...': $la" }
$la2 = P show -wA -t $W2
if ($la2 -match '(?m)^pane-border-lines double\r?$') { Write-Pass "show -wA shows $W2's own pane-border-lines unmarked" } else { Write-Fail "show -wA on $($W2): $la2" }
Check "show -wvA inherited value" (P show -wvA -t $W1 pane-border-status) $globals['pane-border-status']
Check "show -wvA own value" (P show -wvA -t $W2 pane-border-status) 'top'
& $PSMUX -L $NS set -wa -t $W2 pane-border-style ',bg=blue'
Check "set -wa appends a style with a comma" (P show -wv -t $W2 pane-border-style) 'fg=colour201,,bg=blue'
& $PSMUX -L $NS set -w -t $W2 pane-border-style 'fg=colour201'
$out = P set -w -t $W2 pane-border-lines bogus
if ($LASTEXITCODE -ne 0) { Write-Pass "bad pane-border-lines refused ($($out.Trim()))" } else { Write-Fail "bad pane-border-lines accepted" }
Check "refused value left the old one" (P show -wv -t $W2 pane-border-lines) 'double'

Write-Host "`n=== B. pane-border-status per window changes that window's pane height only ===" -ForegroundColor Cyan
$h1 = [int](P display -p -t "$($W1)" '#{pane_height}').Trim()
$h2 = [int](P display -p -t "$($W2)" '#{pane_height}').Trim()
if ($h2 -eq $h1 - 1) { Write-Pass "$W2 (status top) pane height $h2 = $W1 height $h1 - 1" } else { Write-Fail "pane heights $W1=$h1 $W2=$h2 (want $W2 one less)" }
& $PSMUX -L $NS set -wu -t $W2 pane-border-status
Start-Sleep -Milliseconds 400
$h2u = [int](P display -p -t "$($W2)" '#{pane_height}').Trim()
if ($h2u -eq $h1) { Write-Pass "after set -wu the height is back ($h2u)" } else { Write-Fail "after set -wu height $h2u want $h1" }
Check "set -wu removed it" (P show -wv -t $W2 pane-border-status) ''
& $PSMUX -L $NS set -w -t $W2 pane-border-status top
Start-Sleep -Milliseconds 400

Write-Host "`n=== C. Visual: the attached client draws window > global, pane > window ===" -ForegroundColor Cyan
$HOSTEXE = Join-Path $env:TEMP 'conpty_host_1175.exe'
$src = Join-Path $PSScriptRoot 'conpty_host_0xE.cs'
if (-not (Test-Path $src)) { $src = Join-Path (Get-Location) 'tests\conpty_host_0xE.cs' }
if (-not (Test-Path $HOSTEXE)) {
    & "C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo /optimize /out:$HOSTEXE $src 2>&1 | Out-Null
}
$BIN = Join-Path $env:TEMP "conpty_1175_$NS.bin"
$CTRL = Join-Path $env:TEMP "conpty_1175_$NS.ctrl"
function ConvertFrom-Win10Rgb([string]$s) {
    if ([Environment]::OSVersion.Version.Build -ge 22000) { return $s }
    $lv = @(0, 95, 135, 175, 215, 255); $map = @{}
    for ($i = 16; $i -le 231; $i++) { $n = $i - 16; $map["$($lv[[int][math]::Floor($n / 36)]);$($lv[[int][math]::Floor($n / 6) % 6]);$($lv[$n % 6])"] = $i }
    for ($i = 232; $i -le 255; $i++) { $g = 8 + 10 * ($i - 232); $map["$g;$g;$g"] = $i }
    return [regex]::Replace($s, '(38|48);2;(\d+);(\d+);(\d+)', { param($m) $k = "$($m.Groups[2].Value);$($m.Groups[3].Value);$($m.Groups[4].Value)"; if ($map.ContainsKey($k)) { "$($m.Groups[1].Value);5;$($map[$k])" } else { $m.Value } })
}
function Read-Out {
    if (-not (Test-Path $BIN)) { return '' }
    $fs = [IO.File]::Open($BIN, 'Open', 'Read', 'ReadWrite'); $buf = New-Object byte[] $fs.Length; [void]$fs.Read($buf, 0, $buf.Length); $fs.Close()
    return (ConvertFrom-Win10Rgb ([Text.Encoding]::UTF8.GetString($buf)))
}
function Get-AttachedOutput {
    Remove-Item $BIN, $CTRL -Force -EA SilentlyContinue
    $env:PSMUX_CONPTY_OUT = $BIN; $env:PSMUX_CONPTY_CTRL = $CTRL
    $env:PSMUX_CONPTY_LOG = "$BIN.log"; $env:PSMUX_CONPTY_PID = "$BIN.pid"
    $h = Start-Process -FilePath $HOSTEXE -ArgumentList "`"$PSMUX`" -L $NS attach-session -t $S" -PassThru -WindowStyle Hidden
    Start-Sleep -Seconds 4
    & $PSMUX -L $NS refresh-client 2>&1 | Out-Null
    Start-Sleep -Seconds 2
    $text = Read-Out
    Set-Content -Path $CTRL -Value "QUIT`n" -NoNewline
    Start-Sleep -Milliseconds 600
    if (-not $h.HasExited) { Stop-Process -Id $h.Id -Force -EA SilentlyContinue }
    return $text
}
if (-not (Test-Path $HOSTEXE)) { Write-Fail "could not compile the pseudoconsole host from $src" }
else {
    & $PSMUX -L $NS set -g status off
    & $PSMUX -L $NS split-window -h -t $W2
    Start-Sleep -Milliseconds 500
    & $PSMUX -L $NS split-window -h -t $W2
    Start-Sleep -Milliseconds 500
    & $PSMUX -L $NS split-window -h -t $W1
    Start-Sleep -Milliseconds 500
    & $PSMUX -L $NS set -g window-style bg=colour54
    & $PSMUX -L $NS select-window -t $W2
    $p2 = ((P list-panes -t $W2 -F '#{pane_id}') -split "`r?`n" | Where-Object { $_ })[0]
    & $PSMUX -L $NS set -p -t $p2 window-style bg=colour53
    $out2 = Get-AttachedOutput
    foreach ($k in @(
            @("$W2 window-style (window value, inactive pane)", '48;5;52', $true),
            @("$W2 window-active-style (window value, active pane)", '48;5;55', $true),
            @("$p2 pane value over the window's", '48;5;53', $true),
            @("global window-style is shadowed in $W2", '48;5;54', $false),
            @("$W2 pane-border-style", '38;5;201', $true),
            @("$W2 pane-active-border-style", '38;5;202', $true),
            @("$W2 pane-border-format label", 'WINLABEL-TWO', $true),
            @("$W2 pane-border-lines double", [string][char]0x2551, $true))) {
        $has = $out2.Contains($k[1])
        if ($has -eq $k[2]) { Write-Pass "$($k[0]): present=$has" } else { Write-Fail "$($k[0]): present=$has want $($k[2])" }
    }
    & $PSMUX -L $NS select-window -t $W1
    $out1 = Get-AttachedOutput
    foreach ($k in @(
            @("$W1 draws the global window-style", '48;5;54', $true),
            @("$W1 has no $W2 window-style", '48;5;52', $false),
            @("$W1 has no $W2 border style", '38;5;201', $false),
            @("$W1 has no $W2 label", 'WINLABEL-TWO', $false),
            @("$W1 has no double lines", [string][char]0x2551, $false))) {
        $has = $out1.Contains($k[1])
        if ($has -eq $k[2]) { Write-Pass "$($k[0]): present=$has" } else { Write-Fail "$($k[0]): present=$has want $($k[2])" }
    }
    Remove-Item $BIN, $CTRL, "$BIN.log", "$BIN.pid" -Force -EA SilentlyContinue
}

& $PSMUX -L $NS kill-server 2>&1 | Out-Null
Remove-PsmuxIsolatedConfig
Write-Host "`nResults: $($script:TestsPassed) passed, $($script:TestsFailed) failed"
if ($script:TestsFailed -gt 0) { exit 1 } else { exit 0 }
